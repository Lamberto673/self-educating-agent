//! Deterministic loop / progress guardrails for the agent loop.
//!
//! Cheap, fast models tend to fail by *spinning* instead of erroring: re-running the same shell
//! command, paging a file with `sed -n 1,40p` / `41,80p` / …, or `for f in …; do cat $f; done`
//! sweeps that never lead to an edit. The guard watches every tool call and, without any model
//! call or randomness, decides whether to run it, run it with a corrective note appended to its
//! result, or block it; after each step it may nudge the model or stop the turn cleanly.
//!
//! Model of "progress": the workspace has an `epoch` that advances on every successful,
//! non-repeated mutation (`write_file`, `patch_file`, a mutating shell command, …). Re-running a
//! read or a build in the *same* epoch cannot produce new information, so it is a repeat; the same
//! call after an edit is legitimate.

use serde_json::Value;
use std::collections::VecDeque;

/// Tool calls remembered for repeat detection.
const WINDOW: usize = 12;
/// Near-identical shell commands (same shape, same epoch) tolerated before a nudge.
const NEAR_DUP_LIMIT: usize = 3;
/// Guard violations (repeats, failure streaks) without progress before the turn is stopped.
pub const MAX_STRIKES: u8 = 3;
/// Consecutive exploration-only steps before a corrective nudge.
pub const EXPLORE_SOFT: u8 = 8;
/// Consecutive exploration-only steps before the turn is stopped.
pub const EXPLORE_HARD: u8 = 15;
/// Consecutive failed tool calls before a corrective nudge (counts as a strike).
const FAIL_STREAK: u8 = 5;

/// What a tool call does to the workspace, as far as progress is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Reads state: listings, searches, file reads, read-only shell pipelines.
    Explore,
    /// Builds / tests / lints / probes a running server.
    Verify,
    /// May change the workspace (edits, unknown shell commands, installs, process control).
    Mutate,
    /// Neutral (skills, MCP plugins): neither progress nor exploration.
    Other,
}

/// Decision for a single call, taken before it executes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Run,
    /// Execute, then append this note to the tool result the model sees.
    RunWithNote(String),
    /// Do not execute; return this message as the tool result.
    Block(String),
}

/// Result of [`LoopGuard::check`].
#[derive(Debug, Clone)]
pub struct Check {
    pub kind: Kind,
    pub verdict: Verdict,
    key: String,
}

/// Decision taken after a whole step (one LLM response's tool calls) has run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepVerdict {
    Continue,
    /// Append this note to the step's last tool result.
    Nudge(String),
    /// End the turn with this user-facing reason.
    Stop(String),
}

#[derive(Debug, Clone)]
struct Entry {
    key: String,
    /// Digit-insensitive shape, only for exploration shell commands.
    shape: Option<String>,
    epoch: u32,
    summary: String,
}

#[derive(Debug, Default)]
pub struct LoopGuard {
    window: VecDeque<Entry>,
    epoch: u32,
    /// Key of the mutation that last advanced the epoch (an identical re-run is not progress).
    last_mutation: Option<String>,
    strikes: u8,
    explore_streak: u8,
    explore_nudged: bool,
    fail_streak: u8,
    fail_nudged: bool,
    // Per-step flags, reset by `end_step`.
    step_explored: bool,
    step_progressed: bool,
    step_notes: Vec<String>,
}

impl LoopGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Classify and screen a call before it runs. Always records it in the window.
    pub fn check(&mut self, tool: &str, args: &Value) -> Check {
        let kind = classify(tool, args);
        let key = call_key(tool, args);
        let summary = summarize(tool, args);
        let shape = (tool == "run_shell" && kind == Kind::Explore).then(|| shape_of(&key));

        let prior_same = self
            .window
            .iter()
            .filter(|e| e.key == key && e.epoch == self.epoch)
            .count();
        let repeated_mutation = kind == Kind::Mutate && self.last_mutation.as_deref() == Some(&key);
        let near = shape.as_ref().map_or(0, |s| {
            self.window
                .iter()
                .filter(|e| e.epoch == self.epoch && e.shape.as_ref() == Some(s))
                .count()
        });

        let verdict = if prior_same >= 2 || (repeated_mutation && prior_same >= 1) {
            self.strikes = self.strikes.saturating_add(1);
            Verdict::Block(format!(
                "[kennari guard] BLOCKED: `{summary}` already ran {} times with no workspace change \
                 since; its output is above and re-running it cannot change the result. Use that \
                 output, try a different approach, or stop and explain what is blocking you.",
                prior_same.max(1)
            ))
        } else if prior_same == 1 || repeated_mutation {
            self.strikes = self.strikes.saturating_add(1);
            Verdict::RunWithNote(
                "[kennari guard] You already ran this exact call with no workspace change since. \
                 Do not repeat it — act on the output you have."
                    .into(),
            )
        } else if near + 1 >= NEAR_DUP_LIMIT {
            self.strikes = self.strikes.saturating_add(1);
            Verdict::RunWithNote(format!(
                "[kennari guard] This is your {}th near-identical shell command. Stop paging/looping \
                 in the shell: use `read_file` with offset/limit to read a file in ranges, or one \
                 `search_files` for the pattern, then edit or answer.",
                near + 1
            ))
        } else {
            Verdict::Run
        };

        self.window.push_back(Entry {
            key: key.clone(),
            shape,
            epoch: self.epoch,
            summary,
        });
        while self.window.len() > WINDOW {
            self.window.pop_front();
        }
        Check { kind, verdict, key }
    }

    /// The output of this call was trimmed from the context, so running it once more is
    /// legitimate: drop its oldest occurrence from the repeat window.
    pub fn forget(&mut self, tool: &str, args: &Value) {
        let key = call_key(tool, args);
        if let Some(i) = self.window.iter().position(|e| e.key == key) {
            self.window.remove(i);
        }
    }

    /// Record how a call ended. Blocked calls count as failures that did not run.
    pub fn record(&mut self, check: &Check, success: bool) {
        let blocked = matches!(check.verdict, Verdict::Block(_));
        if success && !blocked {
            self.fail_streak = 0;
            self.fail_nudged = false;
        } else {
            self.fail_streak = self.fail_streak.saturating_add(1);
        }
        if blocked {
            return;
        }
        match check.kind {
            Kind::Explore => self.step_explored = true,
            Kind::Verify => self.step_progressed = true,
            Kind::Mutate => {
                // A failed edit attempt still ends an exploration streak; only a successful,
                // distinct mutation advances the epoch and forgives strikes.
                self.step_progressed = true;
                if success && self.last_mutation.as_deref() != Some(&check.key) {
                    self.epoch = self.epoch.wrapping_add(1);
                    self.last_mutation = Some(check.key.clone());
                    self.strikes = 0;
                }
            }
            Kind::Other => {}
        }
    }

    /// Evaluate the step that just finished.
    pub fn end_step(&mut self) -> StepVerdict {
        if self.step_progressed {
            self.explore_streak = 0;
            self.explore_nudged = false;
        } else if self.step_explored {
            self.explore_streak = self.explore_streak.saturating_add(1);
        }
        self.step_explored = false;
        self.step_progressed = false;

        let mut notes = std::mem::take(&mut self.step_notes);
        if self.fail_streak >= FAIL_STREAK && !self.fail_nudged {
            self.fail_nudged = true;
            self.strikes = self.strikes.saturating_add(1);
            notes.push(format!(
                "[kennari guard] {} tool calls in a row have failed. Stop retrying variations: \
                 re-read the exact file/error, fix the root cause, or explain what is blocking you.",
                self.fail_streak
            ));
        }

        if self.explore_streak >= EXPLORE_HARD {
            return StepVerdict::Stop(format!(
                "stopped by loop guard: {} consecutive exploration steps without an edit or a \
                 build/test. Recent calls: {}",
                self.explore_streak,
                self.recent()
            ));
        }
        if self.strikes >= MAX_STRIKES {
            return StepVerdict::Stop(format!(
                "stopped by loop guard: the model kept repeating calls without making progress \
                 ({} warnings ignored). Recent calls: {}",
                self.strikes,
                self.recent()
            ));
        }
        if self.explore_streak >= EXPLORE_SOFT && !self.explore_nudged {
            self.explore_nudged = true;
            notes.push(format!(
                "[kennari guard] {} steps of read-only exploration with no edit or build/test. You \
                 have enough context: make the change now and verify it, or — if this is a \
                 question — answer it now. The turn stops after {} such steps.",
                self.explore_streak, EXPLORE_HARD
            ));
        }
        if notes.is_empty() {
            StepVerdict::Continue
        } else {
            StepVerdict::Nudge(notes.join("\n"))
        }
    }

    /// The last few calls, for a stop message.
    fn recent(&self) -> String {
        let n = self.window.len();
        self.window
            .iter()
            .skip(n.saturating_sub(3))
            .map(|e| format!("`{}`", e.summary))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Classify a tool call.
pub fn classify(tool: &str, args: &Value) -> Kind {
    match tool {
        "list_dir" | "search_files" | "read_file" | "list_processes" | "inspect_screen"
        | "desktop_screenshot" => Kind::Explore,
        "write_file" | "patch_file" | "run_background" | "stop_process" | "mouse_click"
        | "mouse_move" | "keyboard_type" | "key_press" | "app_launch" => Kind::Mutate,
        "run_shell" => classify_shell(args.get("command").and_then(Value::as_str).unwrap_or("")),
        _ => Kind::Other,
    }
}

/// Commands that only read state.
const READ_ONLY: &[&str] = &[
    "ls", "cat", "head", "tail", "grep", "egrep", "fgrep", "rg", "ag", "find", "fd", "tree", "wc",
    "file", "stat", "pwd", "echo", "printf", "du", "df", "which", "type", "whereis", "sort",
    "uniq", "cut", "sed", "awk", "less", "more", "nl", "diff", "cmp", "cd", "true", "test", "[",
    "basename", "dirname", "realpath", "readlink", "env", "printenv", "uname", "whoami", "id",
    "date", "jq", "xxd", "od", "hexdump", "column", "tr", "ps", "lsof", "ss", "netstat", "read",
    "sleep", "bat", "exa", "eza", "md5sum", "sha256sum", "tac", "rev", "xargs",
];

/// Shell keywords that carry no meaning of their own for classification.
const KEYWORDS: &[&str] = &[
    "for", "while", "until", "if", "then", "else", "elif", "fi", "do", "done", "case", "esac",
    "{", "}", "(", ")", "!", "time",
];

/// Classify a shell command: write redirects / `sed -i` mutate; any build/test segment verifies;
/// all-read-only pipelines (including `for … do cat …; done`) explore; anything else may mutate.
pub fn classify_shell(cmd: &str) -> Kind {
    let scrubbed = scrub_redirects(cmd);
    if has_write_redirect(&scrubbed) {
        return Kind::Mutate;
    }
    let segments: Vec<Vec<&str>> = scrubbed
        .split(['\n', ';', '|', '&'])
        .map(|s| {
            // `for x in …` / `case … in` / `select …` headers are not commands.
            if matches!(s.split_whitespace().next(), Some("for" | "case" | "select")) {
                return Vec::new();
            }
            s.split_whitespace()
                .skip_while(|w| KEYWORDS.contains(w) || is_assignment(w))
                .collect::<Vec<_>>()
        })
        .filter(|w| !w.is_empty())
        .collect();
    if segments.is_empty() {
        return Kind::Explore;
    }
    if segments.iter().any(|w| is_verify(w)) {
        return Kind::Verify;
    }
    let read_only = segments.iter().all(|w| {
        let head = w[0].rsplit('/').next().unwrap_or(w[0]);
        let in_place = head == "sed" && w.iter().any(|a| a.starts_with("-i"));
        (READ_ONLY.contains(&head) && !in_place)
            || (head == "git" && is_read_only_git(w.get(1).copied().unwrap_or("")))
    });
    if read_only {
        Kind::Explore
    } else {
        Kind::Mutate
    }
}

fn is_assignment(w: &str) -> bool {
    w.split_once('=').is_some_and(|(k, _)| {
        !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn is_read_only_git(sub: &str) -> bool {
    matches!(
        sub,
        "status" | "log" | "diff" | "show" | "branch" | "ls-files" | "grep" | "blame"
            | "rev-parse" | "remote" | "describe" | "shortlog"
    )
}

fn is_verify(w: &[&str]) -> bool {
    let head = w[0].rsplit('/').next().unwrap_or(w[0]);
    let sub = w.get(1).copied().unwrap_or("");
    let sub2 = w.get(2).copied().unwrap_or("");
    match head {
        "cargo" => matches!(sub, "build" | "b" | "test" | "t" | "check" | "c" | "clippy" | "nextest" | "run" | "r" | "bench"),
        "npm" | "pnpm" | "yarn" | "bun" => {
            matches!(sub, "test" | "t") || (sub == "run" && matches!(sub2, "build" | "test" | "lint" | "typecheck" | "check"))
                || matches!(sub, "build" | "lint" | "typecheck")
        }
        "npx" | "pnpx" | "bunx" => matches!(sub, "tsc" | "jest" | "vitest" | "eslint" | "mocha" | "playwright"),
        "python" | "python3" => sub == "-m" && matches!(sub2, "pytest" | "unittest" | "mypy" | "py_compile" | "compileall"),
        "go" => matches!(sub, "build" | "test" | "vet"),
        "dotnet" => matches!(sub, "build" | "test"),
        "deno" | "node" => sub == "test" || sub == "--test",
        "pytest" | "tsc" | "jest" | "vitest" | "mypy" | "ruff" | "eslint" | "make" | "ctest"
        | "mvn" | "gradle" | "./gradlew" | "gradlew" | "rustc" | "gcc" | "clang" | "go-test"
        | "curl" | "wget" => true,
        _ => false,
    }
}

/// Remove redirects that never write a file: `2>&1`, `>&2`, and anything to `/dev/null`.
fn scrub_redirects(cmd: &str) -> String {
    cmd.replace("2>&1", " ")
        .replace(">&2", " ")
        .replace("&>/dev/null", " ")
        .replace("2>/dev/null", " ")
        .replace(">/dev/null", " ")
        .replace("> /dev/null", " ")
}

/// `>` / `>>` / `tee` writing to a real file (on an already-scrubbed command).
fn has_write_redirect(scrubbed: &str) -> bool {
    scrubbed.contains('>')
        || scrubbed
            .split(['|', ';', '&', '\n'])
            .any(|s| s.split_whitespace().next() == Some("tee"))
}

/// Exact identity of a call: tool + canonical (key-sorted, whitespace-collapsed) arguments.
fn call_key(tool: &str, args: &Value) -> String {
    format!("{}:{}", tool, canonical(args))
}

fn canonical(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let body: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{:?}:{}", k, canonical(&m[k])))
                .collect();
            format!("{{{}}}", body.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(canonical).collect::<Vec<_>>().join(",")),
        Value::String(s) => format!("{:?}", s.split_whitespace().collect::<Vec<_>>().join(" ")),
        other => other.to_string(),
    }
}

/// Digit-insensitive shape: `sed -n 1,40p a.rs` and `sed -n 41,80p a.rs` share a shape.
fn shape_of(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut in_digits = false;
    for c in key.chars() {
        if c.is_ascii_digit() {
            if !in_digits {
                out.push('#');
            }
            in_digits = true;
        } else {
            in_digits = false;
            out.push(c);
        }
    }
    out
}

/// A short human-readable label for a call.
fn summarize(tool: &str, args: &Value) -> String {
    let arg = ["command", "path", "pattern", "target", "name", "id"]
        .iter()
        .find_map(|k| args.get(*k).and_then(Value::as_str))
        .unwrap_or("");
    let flat = arg.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut s = if flat.is_empty() {
        tool.to_string()
    } else {
        format!("{} {}", tool, flat)
    };
    if s.chars().count() > 80 {
        s = s.chars().take(79).collect::<String>() + "…";
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shell(cmd: &str) -> Value {
        json!({ "command": cmd })
    }

    /// Run one call through the guard as a single-call step.
    fn step(g: &mut LoopGuard, tool: &str, args: Value, success: bool) -> (Verdict, StepVerdict) {
        let c = g.check(tool, &args);
        g.record(&c, success);
        (c.verdict, g.end_step())
    }

    #[test]
    fn classifies_shell_commands() {
        assert_eq!(classify_shell("ls -la src"), Kind::Explore);
        assert_eq!(classify_shell("for f in src/*.rs; do wc -l $f; done"), Kind::Explore);
        assert_eq!(classify_shell("cat a.rs | grep foo 2>&1 | head -n 20"), Kind::Explore);
        assert_eq!(classify_shell("git status && git diff"), Kind::Explore);
        assert_eq!(classify_shell("sed -n 1,40p src/main.rs"), Kind::Explore);
        assert_eq!(classify_shell("sed -i 's/a/b/' x"), Kind::Mutate);
        assert_eq!(classify_shell("echo hi > out.txt"), Kind::Mutate);
        assert_eq!(classify_shell("echo hi | tee out.txt"), Kind::Mutate);
        assert_eq!(classify_shell("cd crates && cargo test 2>&1 | tail -50"), Kind::Verify);
        assert_eq!(classify_shell("RUST_LOG=debug cargo build --release"), Kind::Verify);
        assert_eq!(classify_shell("npm run build"), Kind::Verify);
        assert_eq!(classify_shell("python3 -m pytest -q"), Kind::Verify);
        assert_eq!(classify_shell("npm install"), Kind::Mutate);
        assert_eq!(classify_shell("mkdir -p src && touch src/x.rs"), Kind::Mutate);
        assert_eq!(classify_shell("ls > /dev/null 2>&1"), Kind::Explore);
    }

    #[test]
    fn identical_call_is_noted_then_blocked_then_stops() {
        let mut g = LoopGuard::new();
        let (v, s) = step(&mut g, "run_shell", shell("ls src"), true);
        assert_eq!((v, s), (Verdict::Run, StepVerdict::Continue));
        let (v, _) = step(&mut g, "run_shell", shell("ls   src"), true); // whitespace-insensitive
        assert!(matches!(v, Verdict::RunWithNote(_)), "{v:?}");
        let (v, _) = step(&mut g, "run_shell", shell("ls src"), true);
        assert!(matches!(v, Verdict::Block(_)), "{v:?}");
        let (v, s) = step(&mut g, "run_shell", shell("ls src"), true);
        assert!(matches!(v, Verdict::Block(_)));
        match s {
            StepVerdict::Stop(r) => assert!(r.contains("loop guard") && r.contains("ls src"), "{r}"),
            other => panic!("expected stop, got {other:?}"),
        }
    }

    #[test]
    fn repeat_after_an_edit_is_legitimate() {
        let mut g = LoopGuard::new();
        for i in 0..5 {
            let (v, s) = step(&mut g, "run_shell", shell("cargo test"), false);
            assert_eq!(v, Verdict::Run, "iteration {i}");
            assert_eq!(s, StepVerdict::Continue);
            let edit = json!({"path":"a.rs","old_string":format!("v{i}"),"new_string":format!("v{}", i + 1)});
            let (v, _) = step(&mut g, "patch_file", edit, true);
            assert_eq!(v, Verdict::Run);
        }
        assert_eq!(g.strikes, 0);
    }

    #[test]
    fn key_order_does_not_hide_a_repeat() {
        let mut g = LoopGuard::new();
        step(&mut g, "search_files", json!({"pattern":"fn main","path":"src"}), true);
        let (v, _) = step(&mut g, "search_files", json!({"path":"src","pattern":"fn main"}), true);
        assert!(matches!(v, Verdict::RunWithNote(_)));
    }

    #[test]
    fn identical_rewrite_is_not_progress() {
        let mut g = LoopGuard::new();
        let w = json!({"path":"a.rs","content":"x"});
        assert_eq!(step(&mut g, "write_file", w.clone(), true).0, Verdict::Run);
        assert!(matches!(step(&mut g, "write_file", w.clone(), true).0, Verdict::RunWithNote(_)));
        assert!(matches!(step(&mut g, "write_file", w, true).0, Verdict::Block(_)));
    }

    #[test]
    fn alternating_unknown_command_and_read_is_caught() {
        let mut g = LoopGuard::new();
        let mut stopped = false;
        for _ in 0..6 {
            for (tool, args) in [("run_shell", shell("python app.py")), ("read_file", json!({"path":"app.py"}))] {
                if let (_, StepVerdict::Stop(_)) = step(&mut g, tool, args, true) {
                    stopped = true;
                }
            }
        }
        assert!(stopped, "an A/B loop must not run forever");
    }

    #[test]
    fn near_identical_paging_is_nudged() {
        let mut g = LoopGuard::new();
        assert_eq!(step(&mut g, "run_shell", shell("sed -n 1,40p a.rs"), true).0, Verdict::Run);
        assert_eq!(step(&mut g, "run_shell", shell("sed -n 41,80p a.rs"), true).0, Verdict::Run);
        match step(&mut g, "run_shell", shell("sed -n 81,120p a.rs"), true).0 {
            Verdict::RunWithNote(n) => assert!(n.contains("near-identical")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn near_identical_builds_are_fine() {
        let mut g = LoopGuard::new();
        for t in ["cargo test a", "cargo test b", "cargo test c", "cargo test d"] {
            assert_eq!(step(&mut g, "run_shell", shell(t), false).0, Verdict::Run);
        }
    }

    #[test]
    fn exploration_streak_nudges_then_stops() {
        let mut g = LoopGuard::new();
        let mut nudged_at = None;
        let mut stopped_at = None;
        for i in 1..=30u8 {
            let (_, s) = step(&mut g, "read_file", json!({"path": format!("f{i}.rs")}), true);
            match s {
                StepVerdict::Nudge(n) if nudged_at.is_none() => {
                    assert!(n.contains("exploration"));
                    nudged_at = Some(i);
                }
                StepVerdict::Stop(r) => {
                    assert!(r.contains("exploration steps"), "{r}");
                    stopped_at = Some(i);
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(nudged_at, Some(EXPLORE_SOFT));
        assert_eq!(stopped_at, Some(EXPLORE_HARD));
    }

    #[test]
    fn edit_or_build_resets_exploration_streak() {
        let mut g = LoopGuard::new();
        for round in 0..4 {
            for i in 0..(EXPLORE_SOFT - 1) {
                let (_, s) = step(&mut g, "read_file", json!({"path": format!("r{round}_{i}.rs")}), true);
                assert_eq!(s, StepVerdict::Continue);
            }
            step(&mut g, "run_shell", shell(&format!("cargo test t{round}")), true);
        }
    }

    #[test]
    fn failure_streak_is_nudged_once() {
        let mut g = LoopGuard::new();
        let mut nudges = 0;
        for i in 0..7 {
            let edit = json!({"path":"a.rs","old_string":format!("nope{i}"),"new_string":"x"});
            if let (_, StepVerdict::Nudge(n)) = step(&mut g, "patch_file", edit, false) {
                assert!(n.contains("failed"));
                nudges += 1;
            }
        }
        assert_eq!(nudges, 1);
    }

    #[test]
    fn neutral_tools_do_not_count() {
        assert_eq!(classify("load_skill", &json!({})), Kind::Other);
        assert_eq!(classify("mcp__x__y", &json!({})), Kind::Other);
    }

    #[test]
    fn a_trimmed_read_may_be_run_again() {
        let mut g = LoopGuard::new();
        let args = json!({"path":"a.rs"});
        assert_eq!(g.check("read_file", &args).verdict, Verdict::Run);
        g.forget("read_file", &args);
        assert_eq!(g.check("read_file", &args).verdict, Verdict::Run);
        assert!(matches!(g.check("read_file", &args).verdict, Verdict::RunWithNote(_)));
    }
}
