//! Deterministic per-turn context trimming (`docs/v0.2-spec.md` §2).
//!
//! A turn's `messages` vector only grows. Before every LLM request [`trim`] checks its estimated
//! size against the turn budget and, past 80 %, rewrites old tool output into short stubs until it
//! is back at 60 %. It never adds, removes or reorders messages, so every `tool_call_id` keeps its
//! result. It is a pure function of its inputs, and trimming twice changes nothing.

use crate::guard::{self, Kind};
use crate::plugins;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

/// Tokens kept free for the response and the tool specs.
pub const RESERVE_TOKENS: usize = 16_384;
/// Default cap on a turn's prompt; `KENNARI_TURN_CTX_BUDGET` overrides it.
pub const DEFAULT_TURN_BUDGET: usize = 160_000;
/// Trim when the estimate exceeds this share of the budget …
const TRIGGER_PCT: usize = 80;
/// … and stop once it is at or below this share.
const TARGET_PCT: usize = 60;
/// The newest steps (assistant message + all its tool results) that are never touched.
const PROTECTED_STEPS: usize = 3;
/// Bytes of older `act` output kept (exit codes, final lines).
const ACT_TAIL: usize = 400;
/// Bytes of older failed output kept.
const FAIL_TAIL: usize = 1000;
/// Characters of older assistant narration kept.
const NARRATION_HEAD: usize = 400;
/// Tool-call arguments up to this many bytes are left alone.
const ARGS_MAX: usize = 2048;
/// Bytes kept of each long string inside larger arguments.
const ARG_HEAD: usize = 512;
/// Characters of a command shown in a stub.
const TARGET_CHARS: usize = 80;
/// Characters of skill headings / plugin output kept as a summary.
const SUMMARY_CHARS: usize = 200;

/// Slot of `TrimReport::tiers` counting shortened tool-call arguments.
const ARGS_SLOT: usize = 7;

const STUB_PREFIX: &str = "[trimmed";
const NARRATION_SUFFIX: &str = "… [trimmed]";
const ARG_SUFFIX: &str = " bytes trimmed]";

/// `KENNARI_TURN_CTX_BUDGET` (positive integer, `_` allowed), else the default.
pub fn turn_budget_from_env() -> usize {
    parse_budget(std::env::var("KENNARI_TURN_CTX_BUDGET").ok())
}

fn parse_budget(raw: Option<String>) -> usize {
    raw.and_then(|v| v.trim().replace('_', "").parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_TURN_BUDGET)
}

/// Prompt budget for a model window of `ctx_max` tokens. A window too small for the full reserve
/// (e.g. a low `KENNARI_CTX_MAX`) gives up half of itself instead of leaving no budget at all.
pub fn budget(ctx_max: usize, turn_budget: usize) -> usize {
    (ctx_max - RESERVE_TOKENS.min(ctx_max / 2)).min(turn_budget)
}

/// What the message contents alone do not say about a tool result.
#[derive(Debug, Clone, Copy)]
struct ResultMeta {
    success: bool,
    /// Bytes of tool output; everything after it is `[kennari guard]` notes.
    body_len: usize,
}

/// Size estimate plus tool-result metadata for one turn. Results are keyed by message index: it is
/// stable (messages are never moved), while providers may reuse tool-call ids.
#[derive(Debug, Default)]
pub struct Estimate {
    /// Provider-reported prompt tokens, and the byte size of the messages they covered.
    known_tokens: usize,
    known_bytes: usize,
    results: HashMap<usize, ResultMeta>,
}

impl Estimate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Anchor the estimate to the prompt size the provider reported for exactly `messages`.
    /// `0` (no usage sent) keeps the previous anchor.
    pub fn observe(&mut self, prompt_tokens: usize, messages: &[Value]) {
        if prompt_tokens > 0 {
            self.known_tokens = prompt_tokens;
            self.known_bytes = total_bytes(messages);
        }
    }

    /// Record the outcome of the tool result stored at `messages[index]`, whose first `body_len`
    /// bytes are the tool's own output (0 when it is only a guard message).
    pub fn record_result(&mut self, index: usize, success: bool, body_len: usize) {
        self.results.insert(index, ResultMeta { success, body_len });
    }

    /// Estimated prompt tokens for `messages`.
    #[cfg(test)]
    pub fn tokens(&self, messages: &[Value]) -> usize {
        self.tokens_for(total_bytes(messages))
    }

    /// Last known size, plus or minus `bytes / 4` for whatever was appended or trimmed since.
    fn tokens_for(&self, bytes: usize) -> usize {
        if bytes >= self.known_bytes {
            self.known_tokens + (bytes - self.known_bytes).div_ceil(4)
        } else {
            self.known_tokens.saturating_sub((self.known_bytes - bytes) / 4)
        }
    }
}

/// What one [`trim`] call did.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TrimReport {
    pub before: usize,
    pub after: usize,
    pub budget: usize,
    /// Whether the estimate was past the trigger, i.e. a trim pass ran.
    pub triggered: bool,
    /// Rewrites per tier (tier 1 first); the last slot is shortened tool-call arguments.
    pub tiers: [usize; ARGS_SLOT + 1],
    /// Calls whose output is gone, so running them again is not a pointless repeat.
    pub rerunnable: Vec<(String, Value)>,
}

impl TrimReport {
    pub fn stubbed(&self) -> usize {
        self.tiers.iter().sum()
    }

    /// Still over the whole budget with nothing left to trim: the request must not be sent.
    pub fn exhausted(&self) -> bool {
        self.after > self.budget
    }

    pub fn exhausted_message(&self) -> String {
        format!(
            "context budget exhausted: ~{} tokens of {}; the last {} steps alone exceed it",
            self.after, self.budget, PROTECTED_STEPS
        )
    }

    /// The daemon-log line for this pass.
    pub fn log_line(&self, session_id: &str, step: usize) -> String {
        let tiers: Vec<String> = self
            .tiers
            .iter()
            .enumerate()
            .filter(|(_, n)| **n > 0)
            .map(|(i, n)| if i == ARGS_SLOT { format!("args:{n}") } else { format!("{}:{n}", i + 1) })
            .collect();
        format!(
            "trim session={} step={} before={} after={} stubbed={} tiers={}",
            session_id,
            step,
            self.before,
            self.after,
            self.stubbed(),
            if tiers.is_empty() { "-".to_string() } else { tiers.join(",") }
        )
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn message_bytes(m: &Value) -> usize {
    let calls = m["tool_calls"].as_array().map_or(0, |calls| {
        calls
            .iter()
            .map(|c| {
                str_of(c, "id").len() + str_of(&c["function"], "name").len() + str_of(&c["function"], "arguments").len()
            })
            .sum()
    });
    str_of(m, "content").len() + str_of(m, "tool_call_id").len() + calls
}

fn total_bytes(messages: &[Value]) -> usize {
    messages.iter().map(message_bytes).sum()
}

/// One executed tool call and where its result lives.
struct Call {
    index: usize,
    step: usize,
    tool: String,
    args: Value,
    kind: Kind,
    success: bool,
    body_len: usize,
}

impl Call {
    /// Short label for stubs, taken from the call's arguments.
    fn target(&self) -> String {
        match self.tool.as_str() {
            "read_file" => read_label(&self.args),
            _ => self.identity(),
        }
    }

    /// What the call acted on, ignoring read ranges.
    fn identity(&self) -> String {
        let named = ["command", "path", "pattern", "target", "name", "id"]
            .iter()
            .map(|k| str_of(&self.args, k))
            .find(|s| !s.is_empty());
        match named {
            Some(s) => s.chars().take(TARGET_CHARS).collect(),
            None if self.args.as_object().is_some_and(|o| !o.is_empty()) => {
                self.args.to_string().chars().take(TARGET_CHARS).collect()
            }
            None => String::new(),
        }
    }
}

/// Output of a loaded skill or an MCP plugin: neither exploration nor workspace progress.
fn is_skill_or_plugin(tool: &str) -> bool {
    tool == "load_skill" || tool.starts_with(plugins::TOOL_PREFIX)
}

/// Whitespace-collapsed text of at most `max` characters.
fn one_line(s: &str, max: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", &flat[..cut]),
        None => flat,
    }
}

/// The section headings of a skill body, without its `# name` title or anything in code fences.
fn skill_sections(body: &str) -> Vec<&str> {
    let mut fenced = false;
    body.lines()
        .skip(1)
        .filter_map(|l| {
            if l.trim_start().starts_with("```") {
                fenced = !fenced;
            }
            let title = l.trim_start_matches('#');
            (!fenced && title.len() < l.len() && title.starts_with(' ')).then(|| title.trim())
        })
        .collect()
}

/// Header plus one-line summary for a skill (what it covers, how to get it back) or a plugin
/// result (which call, how it began). Plugins may have side effects, so no re-run is suggested.
fn skill_or_plugin_stub(c: &Call, body: &str) -> String {
    if c.tool == "load_skill" {
        let name = c.identity();
        let sections = one_line(&skill_sections(body).join("; "), SUMMARY_CHARS);
        let covers = if sections.is_empty() { String::new() } else { format!(" — sections: {sections}") };
        return format!(
            "[trimmed: skill {} (step {}, {} bytes){}; call load_skill again if its instructions are needed]",
            name,
            c.step,
            body.len(),
            covers
        );
    }
    let name = c.tool.trim_start_matches(plugins::TOOL_PREFIX).replacen("__", ":", 1);
    let label = format!("{} {}", name, one_line(&c.identity(), TARGET_CHARS));
    format!(
        "[trimmed: plugin {} (step {}, {} bytes) — began: {}]",
        label.trim_end(),
        c.step,
        body.len(),
        one_line(body, SUMMARY_CHARS)
    )
}

/// Pair every tool result with its call. Results are pushed in call order, so position decides and
/// duplicate ids are harmless. Also returns the number of steps.
fn index_calls(messages: &[Value], est: &Estimate) -> (Vec<Call>, usize) {
    let mut calls = Vec::new();
    let mut step = 0;
    let mut pending: &[Value] = &[];
    for (index, m) in messages.iter().enumerate() {
        match str_of(m, "role") {
            "assistant" => {
                step += 1;
                pending = m["tool_calls"].as_array().map_or(&[], Vec::as_slice);
            }
            "tool" => {
                let Some((call, rest)) = pending.split_first() else { continue };
                pending = rest;
                let tool = str_of(&call["function"], "name").to_string();
                let args = serde_json::from_str(str_of(&call["function"], "arguments")).unwrap_or(Value::Null);
                let meta = est.results.get(&index).copied().unwrap_or(ResultMeta {
                    success: true,
                    body_len: usize::MAX,
                });
                calls.push(Call {
                    index,
                    step,
                    kind: guard::classify(&tool, &args),
                    tool,
                    args,
                    success: meta.success,
                    body_len: meta.body_len,
                });
            }
            _ => {}
        }
    }
    (calls, step)
}

/// `./src//a.rs` and `src/a.rs` are the same file.
fn norm_path(p: &str) -> String {
    std::path::Path::new(p)
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect::<std::path::PathBuf>()
        .to_string_lossy()
        .into_owned()
}

/// `offset` / `limit` of a read, with `read_file`'s own defaults.
fn read_span(args: &Value) -> (u64, u64) {
    use kennari_exec::tools::{READ_DEFAULT_LIMIT, READ_MAX_LIMIT};
    let n = |k: &str, default: u64| args.get(k).and_then(Value::as_u64).unwrap_or(default);
    (n("offset", 1), n("limit", READ_DEFAULT_LIMIT as u64).min(READ_MAX_LIMIT as u64))
}

fn read_label(args: &Value) -> String {
    let (offset, limit) = read_span(args);
    let last = offset.saturating_add(limit).saturating_sub(1);
    format!("{} lines {}–{}", str_of(args, "path"), offset, last)
}

/// The single file whose content a call printed: `read_file`, or a plain `cat` / `head` / `tail` /
/// `sed -n` / `nl` of one file. Anything more complex is `None`, i.e. never assumed stale.
fn file_read(c: &Call) -> Option<String> {
    if c.tool == "read_file" {
        return Some(norm_path(str_of(&c.args, "path")));
    }
    if c.tool != "run_shell" || c.kind != Kind::Explore {
        return None;
    }
    let cmd = str_of(&c.args, "command");
    if cmd.contains([';', '|', '&', '<', '>', '\n', '$', '`', '*', '?']) {
        return None;
    }
    let mut words = cmd.split_whitespace();
    let max_operands = match words.next()? {
        "cat" | "nl" => 1,
        "head" | "tail" | "sed" => 2, // `-n 20 file`, `-n 1,40p file`
        _ => return None,
    };
    let operands: Vec<&str> = words.filter(|w| !w.starts_with('-')).collect();
    if operands.is_empty() || operands.len() > max_operands {
        return None;
    }
    let file = operands.last()?.trim_matches(['"', '\'']);
    if file.starts_with('/') {
        return None;
    }
    Some(norm_path(&std::path::Path::new(str_of(&c.args, "cwd")).join(file).to_string_lossy()))
}

/// The last `max` bytes of `s`, starting on a character boundary.
fn tail(s: &str, max: usize) -> &str {
    &s[s.ceil_char_boundary(s.len().saturating_sub(max))..]
}

/// Shorten every long string inside `v`; returns whether anything changed.
fn shorten_strings(v: &mut Value) -> bool {
    match v {
        Value::String(s) => {
            let cut = s.floor_char_boundary(ARG_HEAD);
            let short = format!("{}… [{}{}", &s[..cut], s.len() - cut, ARG_SUFFIX);
            if s.ends_with(ARG_SUFFIX) || short.len() >= s.len() {
                return false;
            }
            *s = short;
            true
        }
        Value::Array(a) => a.iter_mut().fold(false, |acc, x| shorten_strings(x) | acc),
        Value::Object(o) => o.values_mut().fold(false, |acc, x| shorten_strings(x) | acc),
        _ => false,
    }
}

/// Shorten large tool-call arguments. Cuts the strings *inside* the JSON object, not the encoded
/// text, because providers may parse `arguments` and reject a history holding broken JSON.
fn shorten_args(raw: &str) -> Option<String> {
    if raw.len() <= ARGS_MAX {
        return None;
    }
    let mut v: Value = serde_json::from_str(raw).ok()?;
    if !shorten_strings(&mut v) {
        return None;
    }
    let short = v.to_string();
    (short.len() < raw.len()).then_some(short)
}

/// Applies rewrites and keeps the running size, so the target check stays cheap.
struct Trimmer<'a> {
    messages: &'a mut [Value],
    est: &'a Estimate,
    bytes: usize,
    target: usize,
    report: TrimReport,
}

impl Trimmer<'_> {
    fn done(&self) -> bool {
        self.est.tokens_for(self.bytes) <= self.target
    }

    /// Replace the output of `c` with `stub(body)`, keeping any guard notes after it. Skips
    /// output that is already a stub or would not get smaller.
    fn stub(&mut self, tier: usize, c: &Call, stub: impl FnOnce(&str) -> String) -> bool {
        let content = str_of(&self.messages[c.index], "content");
        if content.starts_with(STUB_PREFIX) {
            return false;
        }
        let (body, notes) = content.split_at_checked(c.body_len).unwrap_or((content, ""));
        let new_body = stub(body);
        if new_body.len() >= body.len() {
            return false;
        }
        self.bytes -= body.len() - new_body.len();
        let content = new_body + notes;
        self.messages[c.index]["content"] = json!(content);
        self.report.tiers[tier - 1] += 1;
        true
    }
}

/// Bring `messages` back to 60 % of `budget_tokens` if they exceed 80 % of it, stubbing the least
/// useful old content first (spec §2.4). The system message, the user prompt, the last
/// [`PROTECTED_STEPS`] steps, guard notes and the latest failure per tool + target stay intact.
pub fn trim(messages: &mut [Value], budget_tokens: usize, est: &Estimate) -> TrimReport {
    let bytes = total_bytes(messages);
    let before = est.tokens_for(bytes);
    let mut report = TrimReport { before, after: before, budget: budget_tokens, ..Default::default() };
    if before <= budget_tokens * TRIGGER_PCT / 100 {
        return report;
    }
    report.triggered = true;

    let (calls, steps) = index_calls(messages, est);
    let last_old_step = steps.saturating_sub(PROTECTED_STEPS);
    let old = || calls.iter().filter(|c| c.step <= last_old_step);
    // `body_len == 0` is a guard refusal, not an error the model is trying to fix.
    let latest_failures: HashSet<usize> = calls
        .iter()
        .filter(|c| !c.success && c.body_len > 0)
        .map(|c| ((c.tool.as_str(), c.identity()), c.index))
        .collect::<HashMap<_, _>>()
        .into_values()
        .collect();

    let mut t = Trimmer { messages, est, bytes, target: budget_tokens * TARGET_PCT / 100, report };

    // Tier 1: reads of a file that was edited afterwards.
    for c in old().filter(|c| c.success) {
        if t.done() {
            break;
        }
        let Some(path) = file_read(c) else { continue };
        let edit = calls.iter().find(|w| {
            w.index > c.index
                && w.success
                && matches!(w.tool.as_str(), "write_file" | "patch_file")
                && norm_path(str_of(&w.args, "path")) == path
        });
        let Some(edit) = edit else { continue };
        let stubbed = t.stub(1, c, |_| {
            format!(
                "[trimmed: {} {} (step {}) — file was modified at step {}; re-read if needed]",
                c.tool,
                c.target(),
                c.step,
                edit.step
            )
        });
        if stubbed {
            t.report.rerunnable.push((c.tool.clone(), c.args.clone()));
        }
    }

    // Tier 2: the same range read again later; the newest copy stays.
    for c in old().filter(|c| c.success && c.tool == "read_file") {
        if t.done() {
            break;
        }
        let same = |o: &&Call| {
            o.index > c.index
                && o.success
                && o.tool == "read_file"
                && norm_path(str_of(&o.args, "path")) == norm_path(str_of(&c.args, "path"))
                && read_span(&o.args) == read_span(&c.args)
        };
        if let Some(newest) = calls.iter().rev().find(same) {
            t.stub(2, c, |_| format!("[trimmed: duplicate of step {}'s read of {}]", newest.step, c.target()));
        }
    }

    // Tier 3: other exploration output.
    for c in old().filter(|c| c.success && c.kind == Kind::Explore) {
        if t.done() {
            break;
        }
        let stubbed = t.stub(3, c, |body| {
            let label = format!("{} {}", c.tool, c.target());
            format!("[trimmed: {} (step {}, {} bytes) — re-run if needed]", label.trim_end(), c.step, body.len())
        });
        if stubbed {
            t.report.rerunnable.push((c.tool.clone(), c.args.clone()));
        }
    }

    // Tier 4: builds, tests and edits.
    for c in old().filter(|c| c.success && c.kind != Kind::Explore && !is_skill_or_plugin(&c.tool)) {
        if t.done() {
            break;
        }
        t.stub(4, c, |body| {
            let kept = tail(body, ACT_TAIL);
            format!("[trimmed {} bytes of {} output from step {}] …\n{}", body.len() - kept.len(), c.tool, c.step, kept)
        });
    }

    // Tier 5: skills and plugins. After tier 4, because skill instructions still steer the work.
    for c in old().filter(|c| c.success && is_skill_or_plugin(&c.tool)) {
        if t.done() {
            break;
        }
        if t.stub(5, c, |body| skill_or_plugin_stub(c, body)) {
            t.report.rerunnable.push((c.tool.clone(), c.args.clone()));
        }
    }

    // Tier 6: failures superseded by a newer failure of the same call target.
    for c in old().filter(|c| !c.success && !latest_failures.contains(&c.index)) {
        if t.done() {
            break;
        }
        t.stub(6, c, |body| {
            let kept = tail(body, FAIL_TAIL);
            format!(
                "[trimmed {} bytes of failed {} output from step {}] …\n{}",
                body.len() - kept.len(),
                c.tool,
                c.step,
                kept
            )
        });
    }

    // Assistant messages outside the protected window, oldest first.
    let old_assistant: Vec<usize> = t
        .messages
        .iter()
        .enumerate()
        .filter(|(_, m)| str_of(m, "role") == "assistant")
        .map(|(i, _)| i)
        .take(last_old_step)
        .collect();

    // Tier 7: narration.
    for &i in &old_assistant {
        if t.done() {
            break;
        }
        let content = str_of(&t.messages[i], "content");
        if content.ends_with(NARRATION_SUFFIX) {
            continue;
        }
        let head: String = content.chars().take(NARRATION_HEAD).collect();
        let short = head + NARRATION_SUFFIX;
        if short.len() < content.len() {
            t.bytes -= content.len() - short.len();
            t.messages[i]["content"] = json!(short);
            t.report.tiers[6] += 1;
        }
    }

    // Last: large call arguments (spec §2.3 rule 3); the file on disk is the source of truth.
    for &i in &old_assistant {
        let n = t.messages[i]["tool_calls"].as_array().map_or(0, Vec::len);
        for k in 0..n {
            if t.done() {
                break;
            }
            let raw = str_of(&t.messages[i]["tool_calls"][k]["function"], "arguments");
            if let Some(short) = shorten_args(raw) {
                t.bytes -= raw.len() - short.len();
                t.messages[i]["tool_calls"][k]["function"]["arguments"] = json!(short);
                t.report.tiers[ARGS_SLOT] += 1;
            }
        }
    }

    t.report.after = est.tokens_for(t.bytes);
    t.report
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a turn the way `run_turn` does.
    struct Turn {
        messages: Vec<Value>,
        est: Estimate,
        steps: usize,
    }

    impl Turn {
        fn new() -> Self {
            Turn {
                messages: vec![
                    json!({"role":"system","content":"sys — ✓"}),
                    json!({"role":"user","content":"do é it"}),
                ],
                est: Estimate::new(),
                steps: 0,
            }
        }

        fn step(&mut self, tool: &str, args: Value, success: bool, body: &str) -> usize {
            self.step_with("", tool, args, success, body, "")
        }

        /// One step with narration and a guard note; returns the tool message's index.
        fn step_with(&mut self, say: &str, tool: &str, args: Value, success: bool, body: &str, note: &str) -> usize {
            self.steps += 1;
            let id = format!("c{}", self.steps);
            self.messages.push(json!({"role":"assistant","content":say,"tool_calls":[
                {"id":id,"type":"function","function":{"name":tool,"arguments":args.to_string()}}]}));
            let index = self.messages.len();
            self.messages.push(json!({"role":"tool","tool_call_id":id,"content":format!("{body}{note}")}));
            self.est.record_result(index, success, body.len());
            index
        }

        /// Three small steps, so everything before them is outside the protected window.
        fn pad(&mut self) {
            for i in 0..PROTECTED_STEPS {
                self.step("run_shell", json!({"command": format!("./pad {i}")}), true, "ok");
            }
        }

        fn content(&self, i: usize) -> &str {
            str_of(&self.messages[i], "content")
        }

        /// Trim everything that can be trimmed.
        fn trim_all(&mut self) -> TrimReport {
            trim(&mut self.messages, 1, &self.est)
        }

        /// Trim with a budget the turn only just exceeds: about a quarter of it has to go.
        fn trim_some(&mut self) -> TrimReport {
            let budget = self.est.tokens(&self.messages) * 100 / (TRIGGER_PCT + 1);
            trim(&mut self.messages, budget, &self.est)
        }
    }

    fn read(path: &str) -> Value {
        json!({ "path": path })
    }

    fn build(n: usize) -> Value {
        json!({ "command": format!("cargo test case_{n}") })
    }

    fn big(c: &str, bytes: usize) -> String {
        c.repeat(bytes.div_ceil(c.len()))
    }

    #[test]
    fn budget_reserves_room_and_is_capped() {
        assert_eq!(budget(128_000, DEFAULT_TURN_BUDGET), 128_000 - RESERVE_TOKENS);
        assert_eq!(budget(1_048_576, DEFAULT_TURN_BUDGET), 160_000);
        assert_eq!(budget(1_048_576, 50_000), 50_000);
        assert_eq!(budget(8_000, DEFAULT_TURN_BUDGET), 4_000, "a tiny window still leaves a budget");
        assert_eq!(parse_budget(Some("200_000".into())), 200_000);
        for bad in [None, Some("0".into()), Some("x".into())] {
            assert_eq!(parse_budget(bad), DEFAULT_TURN_BUDGET);
        }
    }

    #[test]
    fn estimate_uses_reported_usage_plus_bytes_since() {
        let mut m = vec![json!({"role":"user","content":"x".repeat(400)})];
        let mut est = Estimate::new();
        assert_eq!(est.tokens(&m), 100, "no usage yet: bytes / 4");
        est.observe(250, &m);
        assert_eq!(est.tokens(&m), 250);
        m.push(json!({"role":"assistant","content":"y".repeat(40)}));
        assert_eq!(est.tokens(&m), 260);
        est.observe(0, &m);
        assert_eq!(est.tokens(&m), 260, "a response without usage keeps the anchor");
        m[0]["content"] = json!("");
        assert_eq!(est.tokens(&m), 160, "trimmed bytes are given back");
    }

    #[test]
    fn triggers_only_above_80_percent_and_lands_at_60() {
        let mut t = Turn::new();
        for i in 0..20 {
            t.step("run_shell", build(i), true, &big("x", 4000));
        }
        t.est.observe(80_000, &t.messages);
        let original = t.messages.clone();
        let r = trim(&mut t.messages, 100_000, &t.est);
        assert!(!r.triggered && r.before == 80_000 && r.after == 80_000);
        assert_eq!(t.messages, original, "exactly 80 % does not trigger");

        // Real sizes: ~20k tokens of content.
        t.est = Estimate { results: std::mem::take(&mut t.est.results), ..Estimate::new() };
        let now = t.est.tokens(&t.messages);
        let budget = now * 100 / (TRIGGER_PCT + 1);
        let r = trim(&mut t.messages, budget, &t.est);
        assert!(r.triggered && r.stubbed() > 0 && !r.exhausted());
        assert!(r.after <= budget * TARGET_PCT / 100, "{r:?}");
        assert_eq!(r.after, t.est.tokens(&t.messages), "reported size matches the messages");
        // It stops at the target: one more stub than necessary would save another ~900 tokens.
        assert!(r.after + 1000 > budget * TARGET_PCT / 100, "over-trimmed: {r:?}");
    }

    #[test]
    fn protected_regions_are_untouched() {
        let mut t = Turn::new();
        t.messages[0]["content"] = json!(big("sys — ", 9000));
        t.messages[1]["content"] = json!(big("user ✓ ", 9000));
        let note = "\n\n[kennari guard] You already ran this exact call.";
        let noted = t.step_with("", "read_file", read("a.rs"), true, &big("a", 9000), note);
        let old_fail = t.step("run_shell", build(1), false, &big("old ", 9000));
        let last_fail = t.step("run_shell", build(1), false, &big("new ", 9000));
        let blocked = t.step_with("", "run_shell", build(1), false, "", "[kennari guard] BLOCKED: already ran");
        let from = t.messages.len();
        for i in 0..PROTECTED_STEPS {
            t.step_with(&big("say ", 5000), "write_file", json!({"path":"b.rs","content":big("w", 9000)}), i != 1, &big("z", 9000), "");
        }
        let before = t.messages.clone();
        let r = t.trim_all();
        assert_eq!(t.messages[..2], before[..2], "system + user prompt");
        assert_eq!(t.messages[from..], before[from..], "last 3 steps");
        assert_eq!(t.messages[last_fail], before[last_fail], "latest failure per target");
        assert_eq!(t.messages[blocked], before[blocked], "guard refusal");
        assert!(t.content(noted).starts_with("[trimmed: read_file a.rs lines 1–400 (step 1, 9000 bytes)"), "{}", t.content(noted));
        assert!(t.content(noted).ends_with(note));
        assert!(t.content(old_fail).starts_with("[trimmed 8000 bytes of failed run_shell output from step 2]"));
        assert_eq!(r.tiers, [0, 0, 1, 0, 0, 1, 0, 0]);
    }

    #[test]
    fn message_structure_is_preserved() {
        let mut t = Turn::new();
        for i in 0..10 {
            t.step_with(&big("é", 2000), "write_file", json!({"path":format!("f{i}"),"content":big("—", 6000)}), true, &big("✓", 3000), "");
        }
        let shape = |m: &[Value]| -> Vec<(String, String, Vec<(String, String)>)> {
            m.iter()
                .map(|m| {
                    let calls = m["tool_calls"].as_array().map_or(vec![], |c| {
                        c.iter().map(|c| (str_of(c, "id").into(), str_of(&c["function"], "name").into())).collect()
                    });
                    (str_of(m, "role").into(), str_of(m, "tool_call_id").into(), calls)
                })
                .collect()
        };
        let before = shape(&t.messages);
        let r = t.trim_all();
        assert!(r.stubbed() > 0);
        assert_eq!(shape(&t.messages), before);
        // Arguments stay valid JSON and keep their short fields.
        for m in &t.messages {
            for c in m["tool_calls"].as_array().into_iter().flatten() {
                let a: Value = serde_json::from_str(str_of(&c["function"], "arguments")).unwrap();
                assert!(str_of(&a, "path").starts_with('f'));
            }
        }
        assert!(str_of(&t.messages[2]["tool_calls"][0]["function"], "arguments").contains("bytes trimmed]"));
        assert_eq!(r.tiers, [0, 0, 0, 7, 0, 0, 7, 7]);
    }

    #[test]
    fn stale_reads_go_before_older_unrelated_reads() {
        let mut t = Turn::new();
        let unrelated = t.step("read_file", read("other.rs"), true, &big("o", 8000));
        let stale = t.step("read_file", read("./a.rs"), true, &big("a", 8000));
        t.step("patch_file", json!({"path":"a.rs","old_string":"x","new_string":"y"}), true, "patched");
        t.pad();
        let r = t.trim_some();
        assert_eq!(r.tiers, [1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            t.content(stale),
            "[trimmed: read_file ./a.rs lines 1–400 (step 2) — file was modified at step 3; re-read if needed]"
        );
        assert!(t.content(unrelated).starts_with("ooo"));
        assert_eq!(r.rerunnable, vec![("read_file".to_string(), read("./a.rs"))]);
    }

    #[test]
    fn stale_detection_covers_cat_and_ignores_failed_or_earlier_edits() {
        let edit = || json!({"path":"src/a.rs","content":"x"});
        let mut t = Turn::new();
        t.step("write_file", edit(), true, "wrote");
        let mut stale = Vec::new();
        for cmd in ["cat src/a.rs", "sed -n '1,40p' src/a.rs", "head -n 20 \"src/a.rs\""] {
            stale.push(t.step("run_shell", json!({"command": cmd}), true, &big("a", 1000)));
        }
        stale.push(t.step("run_shell", json!({"command":"cat a.rs","cwd":"src"}), true, &big("a", 1000)));
        let fresh: Vec<usize> = ["cat src/a.rs src/b.rs", "cat src/a.rs | wc", "cat /src/a.rs", "cat src/b.rs"]
            .iter()
            .map(|cmd| t.step("run_shell", json!({"command": cmd}), true, &big("a", 1000)))
            .collect();
        t.step("write_file", edit(), true, "wrote");
        let after = t.step("read_file", read("src/a.rs"), true, &big("a", 1000));
        t.step("write_file", edit(), false, "denied");
        t.pad();
        t.trim_all();
        for i in stale {
            assert!(t.content(i).contains("file was modified at step 10"), "{}", t.content(i));
        }
        for i in fresh.into_iter().chain([after]) {
            assert!(t.content(i).contains("re-run if needed"), "{}", t.content(i));
        }
    }

    #[test]
    fn duplicate_reads_keep_only_the_newest() {
        let mut t = Turn::new();
        let first = t.step("read_file", read("a.rs"), true, &big("a", 8000));
        let other_range = t.step("read_file", json!({"path":"a.rs","offset":401}), true, &big("b", 8000));
        // Same range, spelled out.
        let newest = t.step("read_file", json!({"path":"a.rs","offset":1,"limit":400}), true, &big("a", 8000));
        t.pad();
        let r = t.trim_some();
        assert_eq!(r.tiers, [0, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(t.content(first), "[trimmed: duplicate of step 3's read of a.rs lines 1–400]");
        assert!(t.content(other_range).starts_with("bbb") && t.content(newest).starts_with("aaa"));
        assert!(r.rerunnable.is_empty(), "the newest copy is still in context");
    }

    #[test]
    fn explore_output_goes_before_older_act_output() {
        let mut t = Turn::new();
        let act = t.step("run_shell", build(1), true, &format!("{}exit=0", big("t", 8000)));
        let explore = t.step("search_files", json!({"pattern":"foo"}), true, &big("s", 8000));
        t.pad();
        let r = t.trim_some();
        assert_eq!(r.tiers, [0, 0, 1, 0, 0, 0, 0, 0]);
        assert_eq!(t.content(explore), "[trimmed: search_files foo (step 2, 8000 bytes) — re-run if needed]");
        assert!(t.content(act).starts_with("ttt"));
        t.trim_all();
        assert!(t.content(act).starts_with("[trimmed 7606 bytes of run_shell output from step 1] …\n"));
        assert!(t.content(act).ends_with("exit=0"));
    }

    #[test]
    fn skills_and_plugins_compact_to_a_header_after_act_output() {
        let skill = format!(
            "# rust\n\nintro\n## Errors\n{}\n```sh\n# not a heading\n```\n### Testing  tips\n#hashtag\nLAST LINE",
            big("use anyhow. ", 6000)
        );
        let note = "\n\n[kennari guard] note";
        let mut t = Turn::new();
        let s = t.step_with("", "load_skill", json!({"name":"rust"}), true, &skill, note);
        let p = t.step("mcp__fs__read__all", json!({"path":"/srv/x"}), true, &format!("line one\n  line two\n{}END", big("p", 5000)));
        let small = t.step("mcp__fs__stat", json!({}), true, "42 bytes");
        let act = t.step("run_shell", build(1), true, &big("t", 9000));
        t.pad();

        let r = t.trim_some();
        assert_eq!(r.tiers, [0, 0, 0, 1, 0, 0, 0, 0], "act output goes first");
        assert!(t.content(act).starts_with("[trimmed 8600 bytes"));

        let r = t.trim_all();
        assert_eq!(r.tiers, [0, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(
            t.content(s),
            format!(
                "[trimmed: skill rust (step 1, {} bytes) — sections: Errors; Testing tips; call load_skill again \
                 if its instructions are needed]{note}",
                skill.len()
            )
        );
        let plugin = t.content(p);
        assert!(plugin.starts_with("[trimmed: plugin fs:read__all /srv/x (step 2, 5023 bytes) — began: line one line two ppp"), "{plugin}");
        assert!(plugin.ends_with("p…]") && plugin.len() < 300, "{plugin}");
        assert_eq!(t.content(small), "42 bytes", "short output is cheaper than a stub");
        assert_eq!(r.rerunnable.len(), 2);
        assert_eq!(r.rerunnable[0], ("load_skill".to_string(), json!({"name":"rust"})));

        // Already compacted: nothing left to do.
        let before = t.messages.clone();
        assert_eq!(t.trim_all().stubbed(), 0);
        assert_eq!(t.messages, before);
    }

    #[test]
    fn trimming_twice_changes_nothing() {
        let mut t = Turn::new();
        for i in 0..12 {
            let path = format!("f{}.rs", i % 3);
            t.step_with(&big("naïve ", 900), "read_file", read(&path), true, &big("日", 5000), "\n\n[kennari guard] note");
            t.step("write_file", json!({"path":path,"content":big("é", 4000)}), i % 4 != 0, &big("✓", 2500));
            t.step("run_shell", build(i % 2), i % 2 == 0, &big("—", 5000));
        }
        for budget in [1, 5_000, 20_000, 30_000] {
            let mut once = t.messages.clone();
            let first = trim(&mut once, budget, &t.est);
            assert!(first.stubbed() > 0, "{budget}");
            let mut again = t.messages.clone();
            assert_eq!((trim(&mut again, budget, &t.est), &again), (first, &once), "deterministic");
            let mut twice = once.clone();
            assert_eq!(trim(&mut twice, budget, &t.est).stubbed(), 0, "{budget}");
            assert_eq!(twice, once, "{budget}");
        }
    }

    #[test]
    fn multibyte_content_is_safe_at_every_cut_point() {
        for ch in ["—", "✓", "é", "日", "🦂"] {
            for shift in 0..4 {
                let text = |bytes| format!("{}{}{}", "a".repeat(shift), big(ch, bytes), "z".repeat(shift));
                let mut t = Turn::new();
                t.step_with(&text(3000), "read_file", read(&text(300)), true, &text(3000), "\n\n[kennari guard] — ✓");
                t.step("run_shell", json!({"command": format!("cargo test {}", text(3000))}), true, &text(3000));
                t.step("run_shell", build(1), false, &text(3000));
                t.step("run_shell", build(1), false, &text(3000));
                t.step("load_skill", json!({"name": text(300)}), true, &format!("# s\n\n## {}", text(3000)));
                t.step("mcp__fs__read", json!({"x": text(300)}), true, &text(3000));
                t.pad();
                let r = t.trim_all(); // a bad cut would panic
                assert_eq!(r.tiers, [0, 0, 1, 1, 2, 1, 1, 1], "{ch} {shift}");
                assert!(!t.messages.iter().any(|m| m.to_string().contains('\u{FFFD}')));
            }
        }
    }

    #[test]
    fn exhausted_when_protected_steps_alone_exceed_the_budget() {
        let mut t = Turn::new();
        t.step("read_file", read("a.rs"), true, &big("a", 8000));
        for i in 0..PROTECTED_STEPS {
            t.step("run_shell", build(i), true, &big("b", 8000));
        }
        let r = trim(&mut t.messages, 5_000, &t.est);
        assert!(r.exhausted() && r.tiers[2] == 1, "{r:?}");
        assert_eq!(
            r.exhausted_message(),
            format!("context budget exhausted: ~{} tokens of 5000; the last 3 steps alone exceed it", r.after)
        );
        // Over the 60 % target but within the budget: the turn goes on.
        let r = trim(&mut t.messages, 7_000, &t.est);
        assert!(r.triggered && !r.exhausted(), "{r:?}");
    }

    #[test]
    fn log_line_format() {
        let r = TrimReport { before: 900, after: 500, tiers: [2, 0, 5, 0, 0, 0, 0, 1], ..Default::default() };
        assert_eq!(r.log_line("s", 7), "trim session=s step=7 before=900 after=500 stubbed=8 tiers=1:2,3:5,args:1");
    }
}
