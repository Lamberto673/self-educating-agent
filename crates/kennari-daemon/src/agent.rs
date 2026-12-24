//! The 50-step agent loop.
//!
//! One user turn: plan once, then iterate LLM ↔ tool execution until the model stops requesting
//! tools or the step budget is exhausted. Tool calls pass through the Risk Gate; Think-Twice calls
//! await an out-of-band `Decision`. Cancellation is cooperative via `CancellationToken`.

use crate::context;
use crate::guard::{LoopGuard, StepVerdict, Verdict};
use crate::llm::{self, LlmClient};
use crate::plugins;
use crate::policy;
use crate::skills;
use kennari_protocol::{DaemonEvent, Decision, Mode};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{mpsc::UnboundedSender, oneshot, Mutex};
use tokio_util::sync::CancellationToken;

/// Hard cap on steps per user turn.
pub const MAX_STEPS: u8 = 50;

/// Pending Think-Twice approvals, keyed by tool `call_id`.
pub type Approvals = Arc<Mutex<HashMap<String, oneshot::Sender<Decision>>>>;

/// Counts the LLM iterations actually taken in a turn (what `TurnComplete.steps` reports).
#[derive(Debug, Default)]
pub(crate) struct StepTracker {
    taken: u8,
}

impl StepTracker {
    fn new() -> Self {
        StepTracker { taken: 0 }
    }
    /// Reserve the next step. Returns `false` once the budget is exhausted.
    fn begin(&mut self) -> bool {
        if self.taken >= MAX_STEPS {
            return false;
        }
        self.taken = self.taken.saturating_add(1);
        true
    }
    fn taken(&self) -> u8 {
        self.taken
    }
}

/// Everything one user turn needs to run.
pub struct TurnCtx {
    pub session_id: String,
    pub cwd: PathBuf,
    pub mode: Mode,
    pub prompt: String,
    pub llm: Arc<LlmClient>,
    pub events: UnboundedSender<DaemonEvent>,
    pub cancel: CancellationToken,
    pub approvals: Approvals,
    /// Tools pre-approved for the rest of the session (via `AllowSession`).
    pub session_allows: Arc<Mutex<Vec<String>>>,
    /// Local VLM model for `inspect_screen` (`"off"` disables eyes).
    pub vision_model: String,
    /// Ollama base URL for `inspect_screen`.
    pub ollama_url: String,
    /// Whether opt-in desktop / full-PC control is armed for this session.
    pub pc_control_enabled: bool,
    /// Skills discovered for this session (project > user > bridge).
    pub skills: Arc<Vec<skills::Skill>>,
    /// Skill names disabled for this session.
    pub skills_disabled: Arc<Mutex<HashSet<String>>>,
    /// Stdio MCP plugin registry (daemon-wide).
    pub plugins: Arc<plugins::Hub>,
}

/// What `read_file`'s `path` accepts, naming the extra read roots when there are any.
fn read_path_description(extra_roots: &[PathBuf]) -> String {
    let mut d = "File path, relative to the session cwd or absolute inside it.".to_string();
    if !extra_roots.is_empty() {
        let roots: Vec<_> = extra_roots.iter().map(|r| r.to_string_lossy()).collect();
        d.push_str(&format!(" Files under these directories can be read too (never written): {}.", roots.join(", ")));
    }
    d
}

/// OpenAI-style tool definitions exposed to the model.
pub fn tool_specs() -> Value {
    let f = |name: &str, desc: &str, props: Value, required: Value| {
        json!({
            "type": "function",
            "function": {
                "name": name,
                "description": desc,
                "parameters": { "type": "object", "properties": props, "required": required }
            }
        })
    };
    json!([
        f("list_dir", "List entries of a directory relative to the session cwd.", json!({"path":{"type":"string"}}), json!([])),
        f("search_files", "Case-insensitive content search under the session cwd.", json!({"pattern":{"type":"string"},"path":{"type":"string"}}), json!(["pattern"])),
        f("read_file", "Read a text file. Returns numbered lines; use offset (1-based line) and limit (lines, default 400, max 2000) to read large files in ranges. Line numbers are not part of the file.", json!({
            "path":{"type":"string","description":read_path_description(&kennari_exec::tools::extra_read_roots())},
            "offset":{"type":"integer","minimum":1,"description":"First line to return, 1-based. Default 1. When the output ends with [more: offset=K], pass K to continue."},
            "limit":{"type":"integer","minimum":1,"maximum":2000,"description":"Maximum number of lines to return. Default 400, max 2000."}
        }), json!(["path"])),
        f("write_file", "Write (create/overwrite) a file relative to the session cwd.", json!({"path":{"type":"string"},"content":{"type":"string"}}), json!(["path","content"])),
        f("patch_file", "Replace a unique old_string with new_string in a file. old_string is the exact file text: never include the line-number prefixes shown by read_file.", json!({"path":{"type":"string"},"old_string":{"type":"string"},"new_string":{"type":"string"}}), json!(["path","old_string","new_string"])),
        f("run_shell", "Run a foreground shell command in the session cwd and stream its output.", json!({"command":{"type":"string"},"cwd":{"type":"string"}}), json!(["command"])),
        f("run_background", "Launch a detached long-running process (dev server).", json!({"command":{"type":"string"},"cwd":{"type":"string"}}), json!(["command"])),
        f("list_processes", "List supervised background processes.", json!({}), json!([])),
        f("stop_process", "Stop a supervised background process by id.", json!({"id":{"type":"string"}}), json!(["id"])),
        f("inspect_screen", "Use the local vision sidecar to inspect a running web page (URL) or an image file and return visible text, layout issues, and element coordinates. Prefer a localhost URL right after starting the app.", json!({"target":{"type":"string"},"prompt":{"type":"string"}}), json!(["target"])),
        f("load_skill", "Load the full instructions of a skill advertised in the system prompt (only names/descriptions are preloaded).", json!({"name":{"type":"string"}}), json!(["name"])),
        f("desktop_screenshot", "Capture the whole desktop to a PNG (opt-in PC control only).", json!({"path":{"type":"string"}}), json!([])),
        f("mouse_click", "Left-click at absolute desktop coordinates (opt-in PC control only).", json!({"x":{"type":"integer"},"y":{"type":"integer"}}), json!(["x","y"])),
        f("mouse_move", "Move the desktop pointer to absolute coordinates (opt-in PC control only).", json!({"x":{"type":"integer"},"y":{"type":"integer"}}), json!(["x","y"])),
        f("keyboard_type", "Type text into the focused window (opt-in PC control only).", json!({"text":{"type":"string"}}), json!(["text"])),
        f("key_press", "Press a key combo like ctrl+t (opt-in PC control only).", json!({"combo":{"type":"string"}}), json!(["combo"])),
        f("app_launch", "Launch an application or command detached (opt-in PC control only).", json!({"command":{"type":"string"}}), json!(["command"]))
    ])
}

fn system_prompt(mode: Mode, cwd: &str, skills_index: &str) -> String {
    let posture = match mode {
        Mode::Autopilot => "You are in Autopilot: execute routine workspace edits, installs, builds and dev servers end-to-end without asking for approval.",
        Mode::Copilot => "You are in Copilot: pause for external or destructive actions, otherwise proceed.",
        Mode::Mentor => "You are in Mentor: explain tradeoffs and pause before mutating the workspace.",
    };
    let mut prompt = format!(
        "You are Kennari, an autonomous coding agent working inside {cwd}.\n\
         {posture}\n\
         Batch initial discovery into 1-2 tool calls max before you start writing code — do not \
         explore file-by-file. Prefer `search_files` over many `read_file` calls. When you have \
         enough context, make the edit and run a focused build/test to verify. Explain concisely \
         as you go. Never repeat a tool call whose output you already have; if the same approach \
         fails twice, change approach or stop and say what is blocking you. When the task is \
         complete, reply with a short summary and no further tool calls."
    );
    if !skills_index.trim().is_empty() {
        prompt.push_str(
            "\n\nAvailable skills (call `load_skill(name)` to load a skill's full instructions \
             before using it):\n",
        );
        prompt.push_str(skills_index.trim_end());
    }
    prompt
}

/// The concise `◈ PLAN` body: the user's goal, whitespace-collapsed and capped. Never echoes the
/// system prompt.
pub fn plan_summary(prompt: &str) -> String {
    const MAX: usize = 200;
    let flat = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat = flat.trim();
    if flat.is_empty() {
        return "Complete the user's request.".to_string();
    }
    let mut s: String = flat.chars().take(MAX).collect();
    if flat.chars().count() > MAX {
        s.push('…');
    }
    s
}

/// Build the OpenAI-style assistant message echoing a streamed turn.
fn assistant_message(turn: &crate::llm::AssistantTurn) -> Value {
    let tool_calls: Vec<Value> = turn
        .tool_calls
        .iter()
        .map(|tc| {
            json!({
                "id": tc.id,
                "type": "function",
                "function": { "name": tc.name, "arguments": tc.arguments }
            })
        })
        .collect();
    json!({ "role": "assistant", "content": turn.content, "tool_calls": tool_calls })
}

/// How a turn ended. Exactly one terminator (`TurnComplete` / `TurnCancelled`) follows from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TurnEnd {
    /// The model gave a final answer.
    Done,
    /// `CancelTurn`, a forced UI reset, an aborted approval, or a killed tool.
    Cancelled,
    /// Ended early by the daemon (loop guard, step budget): reported as an `Error`.
    Stopped(String),
    /// The LLM request failed (stall, wall-clock timeout, HTTP error): reported as an `Error`.
    Failed(String),
}

/// The terminal events for a finished turn, in order. Pure and deterministic, so every exit path
/// (guard stop, timeout, cancel, panic) resets the client the same way: at most one `Error` with
/// the reason, then exactly one terminator.
pub(crate) fn terminal_events(end: &TurnEnd, session_id: &str, steps: u8, elapsed_ms: u64) -> Vec<DaemonEvent> {
    let mut out = Vec::with_capacity(2);
    match end {
        TurnEnd::Cancelled => out.push(DaemonEvent::TurnCancelled {
            session_id: session_id.to_string(),
            steps,
            duration_ms: elapsed_ms,
        }),
        TurnEnd::Done | TurnEnd::Stopped(_) | TurnEnd::Failed(_) => {
            if let TurnEnd::Stopped(m) | TurnEnd::Failed(m) = end {
                out.push(DaemonEvent::Error { message: m.clone() });
            }
            out.push(DaemonEvent::TurnComplete {
                session_id: session_id.to_string(),
                steps,
            });
        }
    }
    out
}

/// User-facing reason for a failed LLM request: stalls and timeouts say which watchdog fired and
/// which knob controls it.
pub(crate) fn llm_failure_message(e: &anyhow::Error, model: &str) -> String {
    if let Some(t) = e.downcast_ref::<llm::TurnTimedOut>() {
        format!(
            "LLM turn timed out: {} produced no complete response within {}s (KENNARI_TURN_TIMEOUT_S). \
             The turn was reset; retry, or raise the limit for slow reasoning models.",
            model, t.0
        )
    } else if let Some(s) = e.downcast_ref::<llm::StreamStalled>() {
        format!(
            "LLM stream stalled: {} sent no tokens for {}s (KENNARI_STREAM_TIMEOUT_S). The turn was reset.",
            model, s.0
        )
    } else {
        format!("LLM error: {:#}", e)
    }
}

/// Grace period for a cancelled turn to unwind on its own before its task is aborted.
pub const CANCEL_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// Run a turn future as its own task and guarantee the client gets exactly one terminator:
/// * normal exit — the turn emitted its own terminator;
/// * panic — emit `Error` + `TurnComplete` on its behalf;
/// * cancelled but stuck past `grace` — abort the task (dropping its in-flight HTTP stream / child
///   process handles) and emit `TurnCancelled` on its behalf.
pub(crate) async fn supervise_turn<F>(
    turn: F,
    session_id: String,
    events: UnboundedSender<DaemonEvent>,
    cancel: CancellationToken,
    grace: std::time::Duration,
) where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let started = std::time::Instant::now();
    let mut task = tokio::spawn(turn);
    let joined = tokio::select! {
        r = &mut task => Some(r),
        _ = cancel.cancelled() => tokio::time::timeout(grace, &mut task).await.ok(),
    };
    let end = match joined {
        Some(Ok(())) => return,
        Some(Err(e)) if e.is_panic() => TurnEnd::Failed("internal error: the turn task panicked; turn reset.".into()),
        Some(Err(_)) => TurnEnd::Cancelled,
        None => {
            task.abort();
            let _ = task.await;
            TurnEnd::Cancelled
        }
    };
    for ev in terminal_events(&end, &session_id, 0, started.elapsed().as_millis() as u64) {
        let _ = events.send(ev);
    }
}

/// Run one user turn to completion, emitting events throughout.
pub async fn run_turn(ctx: TurnCtx) {
    let session_id = ctx.session_id.clone();
    let events = ctx.events.clone();

    let skills_index = {
        let disabled = ctx.skills_disabled.lock().await.clone();
        skills::index_prompt(&ctx.skills, &disabled)
    };

    let mut messages: Vec<Value> = vec![
        json!({ "role": "system", "content": system_prompt(ctx.mode, &ctx.cwd.to_string_lossy(), &skills_index) }),
        json!({ "role": "user", "content": ctx.prompt }),
    ];

    let mut tracker = StepTracker::new();
    let mut planned = false;
    let started = std::time::Instant::now();
    // Set at every cancel checkpoint; a cancel always wins over any other ending.
    let mut cancelled = false;
    // Deterministic loop / progress guardrails (see `guard.rs`).
    let mut guard = LoopGuard::new();
    // Prompt size tracking for per-turn trimming (see `context.rs`).
    let mut est = context::Estimate::new();
    let budget = ctx.llm.prompt_budget();
    // Why the turn ended without a final answer, if it did (sent as `Error` before `TurnComplete`).
    let mut stop: Option<TurnEnd> = None;

    // Built-in tools plus whatever the connected MCP plugins discovered.
    let specs = {
        let mut all = tool_specs();
        if let Some(arr) = all.as_array_mut() {
            arr.extend(ctx.plugins.tool_specs().await);
        }
        all
    };

    loop {
        if ctx.cancel.is_cancelled() {
            cancelled = true;
            break;
        }
        if !tracker.begin() {
            stop = Some(TurnEnd::Stopped(format!(
                "step budget exhausted: {} steps without a final answer. Split the task or \
                 continue with a narrower follow-up prompt.",
                MAX_STEPS
            )));
            break;
        }

        if !planned {
            let _ = events.send(DaemonEvent::PlanSummary {
                session_id: session_id.clone(),
                steps: MAX_STEPS,
                summary: plan_summary(&ctx.prompt),
            });
            planned = true;
        }

        let trimmed = context::trim(&mut messages, budget, &est);
        if trimmed.triggered {
            eprintln!("{}", trimmed.log_line(&session_id, tracker.taken().into()));
        }
        // The stubs invite the model to re-run these, so the guard must not call that a repeat.
        for (tool, args) in &trimmed.rerunnable {
            guard.forget(tool, args);
        }
        if trimmed.exhausted() {
            stop = Some(TurnEnd::Stopped(trimmed.exhausted_message()));
            break;
        }

        let turn = match ctx
            .llm
            .stream_turn(&session_id, &messages, &specs, &events, &ctx.cancel)
            .await
        {
            Ok(t) => t,
            Err(e) if llm::is_cancelled(&e) || ctx.cancel.is_cancelled() => {
                cancelled = true;
                break;
            }
            Err(e) => {
                stop = Some(TurnEnd::Failed(llm_failure_message(&e, ctx.llm.model())));
                break;
            }
        };

        if turn.tool_calls.is_empty() {
            break;
        }
        est.observe(turn.prompt_tokens, &messages);

        // Some providers omit tool-call ids. Assign unique ones *before* echoing the assistant
        // message, so every `tool` result references an id the model actually emitted.
        let mut turn = turn;
        for (i, tc) in turn.tool_calls.iter_mut().enumerate() {
            if tc.id.is_empty() {
                tc.id = format!("call_{}_{}", tracker.taken(), i);
            }
        }
        messages.push(assistant_message(&turn));

        let mut aborted = false;
        for call in turn.tool_calls {
            let call_id = call.id.clone();
            let parsed = parse_args(&call.arguments);
            let check = match &parsed {
                Ok(a) => guard.check(&call.name, a),
                Err(_) => guard.check(&call.name, &json!({ "__raw": call.arguments })),
            };
            let note = match &check.verdict {
                Verdict::RunWithNote(n) => Some(n.clone()),
                _ => None,
            };

            // Malformed arguments: never execute with `{}` — tell the model exactly what broke.
            let mut args = match parsed {
                Ok(a) => a,
                Err(e) => {
                    let msg = format!(
                        "invalid JSON arguments for `{}`: {}. Re-issue the call with a valid JSON object.",
                        call.name, e
                    );
                    let _ = events.send(DaemonEvent::ToolFinished {
                        session_id: session_id.clone(),
                        call_id: call_id.clone(),
                        success: false,
                        output: msg.clone(),
                    });
                    est.record_result(messages.len(), false, msg.len());
                    messages.push(tool_message(&call_id, &with_note(&msg, note.as_deref())));
                    guard.record(&check, false);
                    continue;
                }
            };

            // Loop guard: refuse a call that cannot produce new information.
            if let Verdict::Block(msg) = &check.verdict {
                let _ = events.send(DaemonEvent::ToolStarted {
                    session_id: session_id.clone(),
                    call_id: call_id.clone(),
                    tool: call.name.clone(),
                    args: call.arguments.clone(),
                });
                let _ = events.send(DaemonEvent::ToolFinished {
                    session_id: session_id.clone(),
                    call_id: call_id.clone(),
                    success: false,
                    output: msg.clone(),
                });
                est.record_result(messages.len(), false, 0); // all guard note, no tool output
                messages.push(tool_message(&call_id, msg));
                guard.record(&check, false);
                continue;
            }

            // `load_skill` is safe and daemon-owned: resolve it inline, no Risk Gate.
            if call.name == "load_skill" {
                let sname = args.get("name").and_then(Value::as_str).unwrap_or("");
                let _ = events.send(DaemonEvent::ToolStarted {
                    session_id: session_id.clone(),
                    call_id: call_id.clone(),
                    tool: call.name.clone(),
                    args: call.arguments.clone(),
                });
                let (success, output) = match skills::find(&ctx.skills, sname) {
                    Some(s) => {
                        let _ = events.send(DaemonEvent::SkillLoaded {
                            session_id: session_id.clone(),
                            name: s.name.clone(),
                            source: s.source.as_str().to_string(),
                        });
                        (true, format!("# {}\n\n{}", s.name, s.body))
                    }
                    None => (false, format!("no skill named `{}` is available", sname)),
                };
                let _ = events.send(DaemonEvent::ToolFinished {
                    session_id: session_id.clone(),
                    call_id: call_id.clone(),
                    success,
                    output: truncate(&output, 8000),
                });
                let shown = truncate(&output, 8000);
                est.record_result(messages.len(), success, shown.len());
                messages.push(tool_message(&call_id, &with_note(&shown, note.as_deref())));
                guard.record(&check, success);
                continue;
            }

            // The vision sidecar model/endpoint are daemon-owned, not model-supplied.
            if call.name == "inspect_screen" {
                if let Some(obj) = args.as_object_mut() {
                    obj.entry("model")
                        .or_insert_with(|| json!(ctx.vision_model.clone()));
                    obj.entry("ollama_url")
                        .or_insert_with(|| json!(ctx.ollama_url.clone()));
                }
            }

            // Opt-in desktop control: default-deny before any risk prompt or execution.
            if is_desktop_tool(&call.name) && !ctx.pc_control_enabled {
                let msg = "PC control is disabled — enable it with `/pc-control on`. \
                           Desktop actions never run while off.";
                let _ = events.send(DaemonEvent::ToolFinished {
                    session_id: session_id.clone(),
                    call_id: call_id.clone(),
                    success: false,
                    output: msg.to_string(),
                });
                est.record_result(messages.len(), false, msg.len());
                messages.push(tool_message(&call_id, msg));
                guard.record(&check, false);
                continue;
            }
            if is_desktop_tool(&call.name) {
                if let Some(obj) = args.as_object_mut() {
                    obj.insert("pc_control_enabled".into(), json!(true));
                }
            }

            if !authorize(&ctx, &call_id, &call.name, &args).await {
                cancelled = true; // an aborted approval ends the turn like a cancel
                messages.push(tool_message(&call_id, "Action aborted by the operator."));
                let _ = events.send(DaemonEvent::ToolFinished {
                    session_id: session_id.clone(),
                    call_id,
                    success: false,
                    output: "aborted by operator".into(),
                });
                aborted = true;
                break;
            }

            let _ = events.send(DaemonEvent::ToolStarted {
                session_id: session_id.clone(),
                call_id: call_id.clone(),
                tool: call.name.clone(),
                args: call.arguments.clone(),
            });

            let outcome = if call.name.starts_with(plugins::TOOL_PREFIX) {
                let (success, output) = ctx.plugins.call(&call.name, &args, &ctx.cancel).await;
                kennari_exec::ToolOutcome { success, output }
            } else {
                kennari_exec::execute_tool_cancellable(&ctx.cwd, &call.name, &args, &ctx.cancel).await
            };

            if outcome.output.len() > 4000 {
                let _ = events.send(DaemonEvent::ToolOutputChunk {
                    session_id: session_id.clone(),
                    call_id: call_id.clone(),
                    chunk: outcome.output[..outcome.output.floor_char_boundary(4000)].to_string(),
                });
            }
            let _ = events.send(DaemonEvent::ToolFinished {
                session_id: session_id.clone(),
                call_id: call_id.clone(),
                success: outcome.success,
                output: truncate(&outcome.output, 8000),
            });

            let shown = model_output(&call.name, &outcome.output);
            est.record_result(messages.len(), outcome.success, shown.len());
            messages.push(tool_message(&call_id, &with_note(&shown, note.as_deref())));
            guard.record(&check, outcome.success);

            if ctx.cancel.is_cancelled() {
                cancelled = true;
                break;
            }
        }

        if aborted || cancelled {
            break;
        }

        match guard.end_step() {
            StepVerdict::Continue => {}
            StepVerdict::Nudge(n) => append_to_last_tool_message(&mut messages, &n),
            StepVerdict::Stop(reason) => {
                stop = Some(TurnEnd::Stopped(reason));
                break;
            }
        }
    }

    // A guard stop, exhausted budget or LLM failure is a clean, explained failure — never a silent
    // finish — unless the operator cancelled, which always wins.
    let end = if cancelled { TurnEnd::Cancelled } else { stop.unwrap_or(TurnEnd::Done) };
    for ev in terminal_events(&end, &session_id, tracker.taken(), started.elapsed().as_millis() as u64) {
        let _ = events.send(ev);
    }
}

fn tool_message(call_id: &str, content: &str) -> Value {
    json!({ "role": "tool", "tool_call_id": call_id, "content": content })
}

/// Whether a tool is an opt-in desktop / full-PC control action.
fn is_desktop_tool(name: &str) -> bool {
    matches!(
        name,
        "desktop_screenshot"
            | "mouse_click"
            | "mouse_move"
            | "keyboard_type"
            | "key_press"
            | "app_launch"
    )
}

/// Parse model-supplied tool arguments. Empty means "no arguments"; anything else must be a JSON
/// object.
fn parse_args(raw: &str) -> Result<Value, String> {
    if raw.trim().is_empty() {
        return Ok(json!({}));
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(v @ Value::Object(_)) => Ok(v),
        Ok(other) => Err(format!("expected a JSON object, got `{}`", truncate(&other.to_string(), 80))),
        Err(e) => Err(e.to_string()),
    }
}

fn with_note(content: &str, note: Option<&str>) -> String {
    match note {
        Some(n) => format!("{}\n\n{}", content, n),
        None => content.to_string(),
    }
}

/// Attach a guard nudge to the step's last tool result (portable across providers, unlike a
/// mid-conversation `system` message).
fn append_to_last_tool_message(messages: &mut [Value], note: &str) {
    if let Some(m) = messages.iter_mut().rev().find(|m| m["role"] == "tool") {
        let content = m["content"].as_str().unwrap_or("").to_string();
        m["content"] = json!(with_note(&content, Some(note)));
    }
}

/// The tool output as the model sees it. `read_file` results are already bounded and
/// line-aligned (`READ_MAX_BYTES` body + header/footer), so they skip the generic head+tail cut,
/// which would drop the middle lines and the `[more: offset=K]` footer. Other tools keep it.
fn model_output(tool: &str, output: &str) -> String {
    if tool == "read_file" {
        output.to_string()
    } else {
        truncate(output, 8000)
    }
}

/// Cap `s` at about `max` bytes, keeping the head AND the tail: build/test errors and `exit=`
/// lines are usually at the end, and losing them makes models re-run the same command.
/// Always cuts on UTF-8 character boundaries (slicing mid-character would panic the turn task).
fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let head_end = s.floor_char_boundary(max * 2 / 5);
    let tail_start = s.ceil_char_boundary(s.len() - (max - max * 2 / 5));
    format!(
        "{}\n… [truncated {} bytes] …\n{}",
        &s[..head_end],
        tail_start - head_end,
        &s[tail_start..]
    )
}

/// Run the Risk Gate. Returns true if the call may proceed (auto-allow or operator-approved).
async fn authorize(ctx: &TurnCtx, call_id: &str, tool: &str, args: &Value) -> bool {
    let report = policy::score_tool_call(tool, args);
    let fingerprint = format!("{}:{}", tool, report.target);

    if ctx.session_allows.lock().await.iter().any(|f| f == &fingerprint) {
        return true;
    }
    if !policy::requires_approval(&report, ctx.mode) {
        return true;
    }

    let (tx, rx) = oneshot::channel();
    ctx.approvals.lock().await.insert(call_id.to_string(), tx);
    let _ = ctx.events.send(DaemonEvent::ThinkTwicePrompt {
        session_id: ctx.session_id.clone(),
        call_id: call_id.to_string(),
        report,
    });

    let decision = tokio::select! {
        d = rx => d.unwrap_or(Decision::Abort),
        _ = ctx.cancel.cancelled() => Decision::Abort,
    };
    ctx.approvals.lock().await.remove(call_id);

    match decision {
        Decision::AllowOnce => true,
        Decision::AllowSession => {
            ctx.session_allows.lock().await.push(fingerprint);
            true
        }
        Decision::Abort => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_specs_are_well_formed() {
        let specs = tool_specs();
        let arr = specs.as_array().unwrap();
        assert_eq!(arr.len(), 17);
        let names: Vec<&str> = arr.iter().map(|s| s["function"]["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"load_skill"));
        for s in arr {
            assert_eq!(s["type"], "function");
            assert!(s["function"]["name"].as_str().is_some());
        }
    }

    #[test]
    fn read_file_spec_names_the_extra_roots() {
        assert!(!read_path_description(&[]).contains("directories"));
        let d = read_path_description(&["/srv/docs".into(), "/opt/ref".into()]);
        assert!(d.contains("/srv/docs, /opt/ref") && d.contains("never written"), "{d}");
    }

    #[test]
    fn max_steps_is_50() {
        assert_eq!(MAX_STEPS, 50);
    }

    #[test]
    fn step_tracker_counts_actual_iterations_and_caps() {
        // Accuracy: the count equals the iterations actually taken.
        let mut t = StepTracker::new();
        for _ in 0..3 {
            assert!(t.begin());
        }
        assert_eq!(t.taken(), 3);
        // The value reported on the wire matches the tracker.
        let ev = DaemonEvent::TurnComplete {
            session_id: "s".into(),
            steps: t.taken(),
        };
        let frame = kennari_protocol::encode_frame(&ev).unwrap();
        assert!(frame.contains("\"steps\":3"), "{}", frame);

        // Cap: never exceeds MAX_STEPS.
        let mut t = StepTracker::new();
        let mut n = 0;
        while t.begin() {
            n += 1;
            if n > 1000 {
                break;
            }
        }
        assert_eq!(t.taken(), MAX_STEPS);
    }

    #[test]
    fn system_prompt_mentions_batching_and_skills() {
        let p = system_prompt(Mode::Autopilot, "/w", "- rust: Rust idioms");
        assert!(p.contains("1-2 tool calls"));
        assert!(p.contains("Autopilot"));
        assert!(p.contains("- rust: Rust idioms"));
        assert!(p.contains("load_skill"));
        assert!(p.contains("Never repeat a tool call"));
    }

    #[test]
    fn plan_summary_is_concise_task_not_system_prompt() {
        let s = plan_summary("Add a health endpoint\nand a test");
        assert_eq!(s, "Add a health endpoint and a test");
        assert!(!s.contains("Batch discovery"), "must not echo system prompt");
        assert!(!s.contains("Plan up to 50 steps"), "must not mention the step budget");
        assert_eq!(plan_summary("   "), "Complete the user's request.");
        let long = "x".repeat(300);
        let s = plan_summary(&long);
        assert!(s.chars().count() <= 201);
        assert!(s.ends_with('…'));
    }

    // ---- CancelTurn end-to-end against a mock OpenRouter -----------------------------------

    use crate::config::{Config, DEFAULT_CTX_MAX};
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    /// A mock chat-completions server. `tool_call` replies with one `run_shell sleep 30` call
    /// (then closes); otherwise it sends one content delta and stalls forever.
    async fn mock_openrouter(tool_call: bool) -> std::net::SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = l.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 65536];
                    let _ = sock.read(&mut buf).await;
                    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
                    let _ = sock.write_all(head.as_bytes()).await;
                    if tool_call {
                        let args = r#"{\"command\":\"sleep 30\"}"#;
                        let chunk = format!(
                            "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"c1\",\"function\":{{\"name\":\"run_shell\",\"arguments\":\"{}\"}}}}]}}}}]}}\n\ndata: [DONE]\n\n",
                            args
                        );
                        let _ = sock.write_all(chunk.as_bytes()).await;
                        let _ = sock.shutdown().await;
                    } else {
                        let c = "data: {\"choices\":[{\"delta\":{\"content\":\"thinking...\"}}]}\n\n";
                        let _ = sock.write_all(c.as_bytes()).await;
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    }
                });
            }
        });
        addr
    }

    fn turn_ctx(addr: std::net::SocketAddr) -> (TurnCtx, mpsc::UnboundedReceiver<DaemonEvent>, CancellationToken) {
        turn_ctx_with(addr, |c| c)
    }

    fn turn_ctx_with(
        addr: std::net::SocketAddr,
        tune: impl FnOnce(LlmClient) -> LlmClient,
    ) -> (TurnCtx, mpsc::UnboundedReceiver<DaemonEvent>, CancellationToken) {
        let cfg = Config {
            api_key: String::new(),
            base_url: format!("http://{}", addr),
            model: "m/primary".into(),
            fallback_providers: Vec::new(),
            ctx_max: DEFAULT_CTX_MAX,
        };
        let (tx, rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let ctx = TurnCtx {
            session_id: "s".into(),
            cwd: std::env::temp_dir(),
            mode: Mode::Autopilot,
            prompt: "go".into(),
            llm: Arc::new(tune(LlmClient::new(cfg))),
            events: tx,
            cancel: cancel.clone(),
            approvals: Arc::new(Mutex::new(HashMap::new())),
            session_allows: Arc::new(Mutex::new(Vec::new())),
            vision_model: "off".into(),
            ollama_url: String::new(),
            pc_control_enabled: false,
            skills: Arc::new(Vec::new()),
            skills_disabled: Arc::new(Mutex::new(HashSet::new())),
            plugins: plugins::Hub::from_path(std::path::Path::new("/nonexistent/plugins.json")),
        };
        (ctx, rx, cancel)
    }

    /// Wait for an event matching `pred`, panicking after 5s.
    async fn next_matching(
        rx: &mut mpsc::UnboundedReceiver<DaemonEvent>,
        pred: impl Fn(&DaemonEvent) -> bool,
    ) -> DaemonEvent {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let ev = rx.recv().await.expect("event channel closed");
                if pred(&ev) {
                    return ev;
                }
            }
        })
        .await
        .expect("timed out waiting for event")
    }

    #[tokio::test]
    async fn cancel_turn_aborts_sleep_30_shell_in_under_500ms_and_emits_turn_cancelled() {
        let addr = mock_openrouter(true).await;
        let (ctx, mut rx, cancel) = turn_ctx(addr);
        let task = tokio::spawn(run_turn(ctx));

        next_matching(&mut rx, |e| matches!(e, DaemonEvent::ToolStarted { tool, .. } if tool == "run_shell")).await;
        tokio::time::sleep(Duration::from_millis(150)).await; // let `sleep 30` actually start
        let t0 = Instant::now();
        cancel.cancel();
        let ev = next_matching(&mut rx, |e| {
            matches!(e, DaemonEvent::TurnCancelled { .. } | DaemonEvent::TurnComplete { .. })
        })
        .await;
        let took = t0.elapsed();
        assert!(took < Duration::from_millis(500), "cancel took {:?}", took);
        match ev {
            DaemonEvent::TurnCancelled { steps, .. } => assert_eq!(steps, 1),
            other => panic!("expected TurnCancelled, got {:?}", other),
        }
        tokio::time::timeout(Duration::from_secs(1), task).await.unwrap().unwrap();
    }

    /// A mock that answers EVERY request with the same tool calls (`(id, name, args_json)`)
    /// and records each request body.
    async fn mock_repeating(
        calls: Vec<(&'static str, &'static str, &'static str)>,
    ) -> (std::net::SocketAddr, Arc<std::sync::Mutex<Vec<Value>>>) {
        mock_scripted(move |_| {
            let calls = calls.iter().map(|(i, n, a)| (i.to_string(), n.to_string(), a.to_string())).collect();
            (calls, 0)
        })
        .await
    }

    /// `(id, name, args_json)` calls to answer with, and the `prompt_tokens` to report (0 = none).
    type Reply = (Vec<(String, String, String)>, usize);

    /// A mock that answers the n-th request (from 0) with `script(n)` and records each request
    /// body. No calls means a final answer.
    async fn mock_scripted(
        script: impl Fn(usize) -> Reply + Send + Sync + 'static,
    ) -> (std::net::SocketAddr, Arc<std::sync::Mutex<Vec<Value>>>) {
        let script = Arc::new(script);
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = l.accept().await else { return };
                let script = Arc::clone(&script);
                let log = Arc::clone(&log);
                tokio::spawn(async move {
                    // Read headers, then exactly Content-Length bytes of body.
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 8192];
                    let body_start = loop {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 { return; }
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") { break i + 4; }
                    };
                    let head = String::from_utf8_lossy(&buf[..body_start]).to_lowercase();
                    let len: usize = head.lines()
                        .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0)))
                        .unwrap_or(0);
                    while buf.len() < body_start + len {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 { break; }
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let n = {
                        let mut log = log.lock().unwrap();
                        log.push(serde_json::from_slice::<Value>(&buf[body_start..]).expect("request body is JSON"));
                        log.len() - 1
                    };
                    let (calls, prompt_tokens) = script(n);
                    let tcs: Vec<Value> = calls.iter().enumerate().map(|(i, (id, name, args))| {
                        let mut tc = json!({"index": i, "function": {"name": name, "arguments": args}});
                        if !id.is_empty() { tc["id"] = json!(id); }
                        tc
                    }).collect();
                    let mut delta = json!({"choices":[{"delta": if tcs.is_empty() {
                        json!({"content": "done"})
                    } else {
                        json!({"tool_calls": tcs})
                    }}]});
                    if prompt_tokens > 0 {
                        delta["usage"] = json!({"prompt_tokens": prompt_tokens, "completion_tokens": 1});
                    }
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {}\n\ndata: [DONE]\n\n",
                        delta
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (addr, seen)
    }

    /// Drain events until the turn ends; returns (error message if any, terminator).
    async fn run_to_end(ctx: TurnCtx, mut rx: mpsc::UnboundedReceiver<DaemonEvent>) -> (Option<String>, DaemonEvent, usize) {
        let task = tokio::spawn(run_turn(ctx));
        let mut error = None;
        let mut blocked = 0;
        let end = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match rx.recv().await.expect("event channel closed") {
                    DaemonEvent::Error { message } => error = Some(message),
                    DaemonEvent::ToolFinished { output, .. } if output.contains("BLOCKED") => blocked += 1,
                    e @ (DaemonEvent::TurnComplete { .. } | DaemonEvent::TurnCancelled { .. }) => return e,
                    _ => {}
                }
            }
        })
        .await
        .expect("turn never ended");
        task.await.unwrap();
        (error, end, blocked)
    }

    #[tokio::test]
    async fn blind_shell_loop_is_stopped_cleanly_by_the_guard() {
        // The "cheap model" failure mode: the same exploration command, every single step.
        let (addr, seen) = mock_repeating(vec![("c", "run_shell", r#"{"command":"ls -la"}"#)]).await;
        let (ctx, rx, _cancel) = turn_ctx(addr);
        let (error, end, blocked) = run_to_end(ctx, rx).await;
        let err = error.expect("a guard stop must surface an Error");
        assert!(err.contains("loop guard"), "{err}");
        match end {
            DaemonEvent::TurnComplete { steps, .. } => assert!(steps <= 5, "took {steps} steps, not stopped early"),
            other => panic!("expected TurnComplete, got {other:?}"),
        }
        assert!(blocked >= 1, "repeats past the first warning must not execute");
        // The model was told, in-band, before being stopped.
        let reqs = seen.lock().unwrap();
        let last = reqs.last().unwrap().to_string();
        assert!(last.contains("[kennari guard]"), "nudge never reached the model");
    }

    #[tokio::test]
    async fn missing_tool_call_ids_get_unique_matching_ids() {
        let (addr, seen) = mock_repeating(vec![
            ("", "list_dir", r#"{"path":""}"#),
            ("", "read_file", "{not json"),
        ])
        .await;
        let (ctx, rx, _cancel) = turn_ctx(addr);
        let _ = run_to_end(ctx, rx).await;
        let reqs = seen.lock().unwrap();
        let second = &reqs[1]["messages"];
        let assistant = second.as_array().unwrap().iter().find(|m| m["role"] == "assistant").unwrap();
        let ids: Vec<&str> = assistant["tool_calls"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap()).collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.iter().all(|i| !i.is_empty()) && ids[0] != ids[1], "{ids:?}");
        let results: Vec<&Value> = second.as_array().unwrap().iter().filter(|m| m["role"] == "tool").collect();
        let result_ids: Vec<&str> = results.iter().map(|m| m["tool_call_id"].as_str().unwrap()).collect();
        assert_eq!(ids, result_ids);
        assert!(results[1]["content"].as_str().unwrap().contains("invalid JSON arguments"));
    }

    /// A distinct ~8 KB non-exploration command per step.
    fn noisy_step(n: usize) -> Vec<(String, String, String)> {
        let args = json!({"command": format!("sh -c 'printf \"%08000d\" {n}'")}).to_string();
        vec![(format!("c{n}"), "run_shell".into(), args)]
    }

    #[tokio::test]
    async fn long_turn_stays_under_the_context_budget() {
        const BUDGET: usize = 20_000;
        let (addr, seen) = mock_scripted(|n| (if n < 40 { noisy_step(n) } else { Vec::new() }, 0)).await;
        let (ctx, rx, _cancel) = turn_ctx_with(addr, |c| c.with_turn_budget(BUDGET));
        let evs = all_events(ctx, rx).await;
        assert_eq!(assert_clean_end(&evs), Vec::<String>::new());
        assert!(matches!(evs.last(), Some(DaemonEvent::TurnComplete { steps: 41, .. })), "{:?}", evs.last());

        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 41);
        for (i, r) in reqs.iter().enumerate() {
            let m = r["messages"].as_array().unwrap();
            assert_eq!(m.len(), 2 + 2 * i, "no message is ever dropped");
            let tokens = context::Estimate::new().tokens(m);
            assert!(tokens <= BUDGET * 80 / 100, "request {i}: ~{tokens} tokens");
        }
        let last = reqs.last().unwrap()["messages"].as_array().unwrap();
        assert!(last[3]["content"].as_str().unwrap().starts_with("[trimmed "), "{}", last[3]);
        assert!(!last.last().unwrap()["content"].as_str().unwrap().contains("[trimmed "));
    }

    #[tokio::test]
    async fn exhausted_context_budget_stops_the_turn_cleanly() {
        // The provider reports a prompt far larger than bytes / 4 suggests; nothing is trimmable.
        let (addr, seen) = mock_scripted(|n| (noisy_step(n), 500_000)).await;
        let (ctx, rx, _cancel) = turn_ctx(addr);
        let evs = all_events(ctx, rx).await;
        let errors = assert_clean_end(&evs);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].starts_with("context budget exhausted: ~50"), "{}", errors[0]);
        assert!(errors[0].ends_with("the last 3 steps alone exceed it"), "{}", errors[0]);
        assert!(matches!(evs.last(), Some(DaemonEvent::TurnComplete { .. })));
        assert_eq!(seen.lock().unwrap().len(), 1, "the over-budget request was never sent");
    }

    #[test]
    fn truncate_is_utf8_safe_and_keeps_the_tail() {
        let s = format!("{}{}error[E0308]: mismatched types\nexit=101", "é".repeat(5000), "─".repeat(3000));
        let t = truncate(&s, 8000); // would panic on a byte slice mid-character
        assert!(t.len() < 8100);
        assert!(t.ends_with("exit=101"));
        assert!(t.contains("truncated"));
        assert_eq!(truncate("short", 8000), "short");
    }

    #[test]
    fn read_file_output_reaches_the_model_untruncated() {
        let big = "x".repeat(20_000);
        assert_eq!(model_output("read_file", &big), big);
        let shell = model_output("run_shell", &big);
        assert!(shell.len() < 8_100 && shell.contains("[truncated"), "{}", shell.len());
    }

    #[test]
    fn parse_args_rejects_non_objects_and_garbage() {
        assert_eq!(parse_args("").unwrap(), json!({}));
        assert_eq!(parse_args(r#"{"a":1}"#).unwrap(), json!({"a":1}));
        assert!(parse_args("{oops").is_err());
        assert!(parse_args("[1,2]").is_err());
    }

    #[tokio::test]
    async fn cancel_turn_aborts_stalled_sse_stream_and_emits_turn_cancelled() {
        let addr = mock_openrouter(false).await;
        let (ctx, mut rx, cancel) = turn_ctx(addr);
        let task = tokio::spawn(run_turn(ctx));

        next_matching(&mut rx, |e| matches!(e, DaemonEvent::AssistantDelta { .. })).await;
        let t0 = Instant::now();
        cancel.cancel();
        let ev = next_matching(&mut rx, |e| {
            matches!(e, DaemonEvent::TurnCancelled { .. } | DaemonEvent::TurnComplete { .. } | DaemonEvent::Error { .. })
        })
        .await;
        assert!(t0.elapsed() < Duration::from_millis(500), "cancel took {:?}", t0.elapsed());
        assert!(matches!(ev, DaemonEvent::TurnCancelled { .. }), "got {:?}", ev);
        tokio::time::timeout(Duration::from_secs(1), task).await.unwrap().unwrap();
    }

    // ---- terminal state: watchdogs, guard stop, supervisor -----------------------------------

    /// Run a turn and collect EVERY event until the channel closes (the turn task is gone).
    async fn all_events(ctx: TurnCtx, mut rx: mpsc::UnboundedReceiver<DaemonEvent>) -> Vec<DaemonEvent> {
        let task = tokio::spawn(run_turn(ctx));
        let evs = tokio::time::timeout(Duration::from_secs(20), async {
            let mut v = Vec::new();
            while let Some(e) = rx.recv().await {
                v.push(e);
            }
            v
        })
        .await
        .expect("turn never released its event sender");
        task.await.unwrap();
        evs
    }

    fn is_terminator(e: &DaemonEvent) -> bool {
        matches!(e, DaemonEvent::TurnComplete { .. } | DaemonEvent::TurnCancelled { .. })
    }

    /// Exactly one terminator, and it is the very last event; returns the `Error`s seen.
    fn assert_clean_end(evs: &[DaemonEvent]) -> Vec<String> {
        assert_eq!(evs.iter().filter(|e| is_terminator(e)).count(), 1, "{evs:?}");
        assert!(is_terminator(evs.last().unwrap()), "terminator must be last: {evs:?}");
        evs.iter()
            .filter_map(|e| match e {
                DaemonEvent::Error { message } => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn terminal_events_are_deterministic_per_ending() {
        let stop = TurnEnd::Stopped("stopped by loop guard: x".into());
        let evs = terminal_events(&stop, "s", 4, 10);
        assert!(matches!(&evs[..], [DaemonEvent::Error { message }, DaemonEvent::TurnComplete { steps: 4, .. }] if message == "stopped by loop guard: x"));
        assert_eq!(format!("{:?}", evs), format!("{:?}", terminal_events(&stop, "s", 4, 10)));

        let evs = terminal_events(&TurnEnd::Failed("LLM stream stalled".into()), "s", 1, 0);
        assert!(matches!(&evs[..], [DaemonEvent::Error { .. }, DaemonEvent::TurnComplete { .. }]));
        let evs = terminal_events(&TurnEnd::Done, "s", 2, 0);
        assert!(matches!(&evs[..], [DaemonEvent::TurnComplete { steps: 2, .. }]));
        let evs = terminal_events(&TurnEnd::Cancelled, "s", 3, 99);
        assert!(matches!(&evs[..], [DaemonEvent::TurnCancelled { steps: 3, duration_ms: 99, .. }]));
    }

    #[test]
    fn llm_failure_messages_name_the_watchdog_and_its_knob() {
        let m = llm_failure_message(&llm::StreamStalled(60).into(), "deepseek/x");
        assert!(m.contains("stream stalled") && m.contains("60s") && m.contains("KENNARI_STREAM_TIMEOUT_S") && m.contains("deepseek/x"), "{m}");
        let m = llm_failure_message(&llm::TurnTimedOut(180).into(), "deepseek/x");
        assert!(m.contains("timed out") && m.contains("180s") && m.contains("KENNARI_TURN_TIMEOUT_S"), "{m}");
        let m = llm_failure_message(&anyhow::anyhow!("HTTP 401"), "m");
        assert_eq!(m, "LLM error: HTTP 401");
    }

    #[tokio::test]
    async fn guard_stop_leaves_no_orphan_state() {
        let (addr, _seen) = mock_repeating(vec![("c", "run_shell", r#"{"command":"ls -la"}"#)]).await;
        let (ctx, rx, cancel) = turn_ctx(addr);
        let approvals = Arc::clone(&ctx.approvals);
        let evs = all_events(ctx, rx).await;
        let errors = assert_clean_end(&evs);
        assert_eq!(errors.len(), 1, "exactly one stop reason: {errors:?}");
        assert!(errors[0].starts_with("stopped by loop guard:"), "{}", errors[0]);
        // The reason is the event immediately before the terminator.
        assert!(matches!(&evs[evs.len() - 2], DaemonEvent::Error { .. }));
        assert!(matches!(evs.last(), Some(DaemonEvent::TurnComplete { .. })));
        // Every started tool finished; no approval is left pending; the token was never needed.
        let started = evs.iter().filter(|e| matches!(e, DaemonEvent::ToolStarted { .. })).count();
        let finished = evs.iter().filter(|e| matches!(e, DaemonEvent::ToolFinished { .. })).count();
        assert!(finished >= started, "started={started} finished={finished}");
        assert!(approvals.lock().await.is_empty());
        assert!(!cancel.is_cancelled());
    }

    #[tokio::test]
    async fn stalled_stream_ends_the_turn_with_a_terminal_error() {
        // One delta then silence: before the fix the UI sat in `thinking` indefinitely.
        let addr = mock_openrouter(false).await;
        let (ctx, rx, _cancel) = turn_ctx_with(addr, |c| {
            c.with_stream_timeout(Duration::from_millis(300)).with_turn_timeout(Duration::from_secs(30))
        });
        let t0 = Instant::now();
        let evs = all_events(ctx, rx).await;
        assert!(t0.elapsed() < Duration::from_secs(3), "took {:?}", t0.elapsed());
        let errors = assert_clean_end(&evs);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].starts_with("LLM stream stalled"), "{}", errors[0]);
        assert!(matches!(evs.last(), Some(DaemonEvent::TurnComplete { steps: 1, .. })));
    }

    #[tokio::test]
    async fn wall_clock_turn_timeout_ends_the_turn_with_a_terminal_error() {
        let addr = mock_openrouter(false).await;
        let (ctx, rx, _cancel) = turn_ctx_with(addr, |c| {
            c.with_stream_timeout(Duration::from_secs(30)).with_turn_timeout(Duration::from_millis(400))
        });
        let t0 = Instant::now();
        let evs = all_events(ctx, rx).await;
        assert!(t0.elapsed() < Duration::from_secs(3), "took {:?}", t0.elapsed());
        let errors = assert_clean_end(&evs);
        assert!(errors.len() == 1 && errors[0].starts_with("LLM turn timed out"), "{errors:?}");
    }

    #[tokio::test]
    async fn supervisor_passes_through_a_normal_turn_untouched() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        supervise_turn(async {}, "s".into(), tx, CancellationToken::new(), Duration::from_millis(100)).await;
        assert!(rx.try_recv().is_err(), "a turn that ended itself gets no extra terminator");
    }

    #[tokio::test]
    async fn supervisor_reports_a_panicked_turn() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        supervise_turn(async { panic!("boom") }, "s".into(), tx, CancellationToken::new(), Duration::from_millis(100)).await;
        let evs: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        let errors = assert_clean_end(&evs);
        assert!(errors.len() == 1 && errors[0].contains("panicked"), "{errors:?}");
    }

    #[tokio::test]
    async fn supervisor_aborts_a_turn_that_ignores_cancel() {
        struct Dropped(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Dropped(Arc::clone(&dropped));
        // A wedged turn: holds a resource and never looks at its cancel token.
        let wedged = async move {
            let _held = flag;
            tokio::time::sleep(Duration::from_secs(60)).await;
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let token = CancellationToken::new();
        let t2 = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            t2.cancel();
        });
        let t0 = Instant::now();
        supervise_turn(wedged, "s".into(), tx, token, Duration::from_millis(200)).await;
        assert!(t0.elapsed() < Duration::from_secs(1), "took {:?}", t0.elapsed());
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst), "the wedged task was not aborted");
        let evs: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(assert_clean_end(&evs).is_empty());
        assert!(matches!(evs.last(), Some(DaemonEvent::TurnCancelled { .. })));
    }

    #[tokio::test]
    async fn supervisor_lets_a_cooperative_cancel_emit_its_own_terminator() {
        let addr = mock_openrouter(false).await;
        let (ctx, mut rx, cancel) = turn_ctx(addr);
        let events = ctx.events.clone();
        let sup = tokio::spawn(supervise_turn(run_turn(ctx), "s".into(), events, cancel.clone(), CANCEL_GRACE));
        next_matching(&mut rx, |e| matches!(e, DaemonEvent::AssistantDelta { .. })).await;
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), sup).await.unwrap().unwrap();
        let mut evs = Vec::new();
        while let Ok(e) = rx.try_recv() {
            evs.push(e);
        }
        assert!(assert_clean_end(&evs).is_empty(), "{evs:?}");
        assert!(matches!(evs.last(), Some(DaemonEvent::TurnCancelled { steps: 1, .. })));
    }
}
