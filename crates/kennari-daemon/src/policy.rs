//! Risk Gate: score every tool call into one of the four `RiskTier` buckets and decide whether the
//! active `Mode` requires a Think-Twice pause. The default posture is `Autopilot`, which runs
//! everything up to (but not including) the ThinkTwice tier unattended.

use kennari_protocol::{Mode, RiskReport, RiskTier};
use serde_json::Value;

fn report(score: u8, target: String, reason: String, impact: String) -> RiskReport {
    RiskReport {
        score: score.min(100),
        tier: RiskTier::from_score(score.min(100)),
        target,
        reason,
        impact,
    }
}

/// Score a proposed tool call `(tool, args)` into a `RiskReport`.
pub fn score_tool_call(tool: &str, args: &Value) -> RiskReport {
    let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("");
    let target = s("path").to_string();
    match tool {
        // Read-only / inspection tools are always Safe.
        "read_file" | "list_dir" | "search_files" | "list_processes" => report(
            5,
            if target.is_empty() { tool.into() } else { target },
            "Read-only workspace inspection".into(),
            "No mutation; information gathering only".into(),
        ),

        "stop_process" => report(
            15,
            s("id").to_string(),
            "Stops a supervised background process".into(),
            "Reversible: the process can be relaunched".into(),
        ),

        "write_file" | "patch_file" => {
            let mut score = 30u8;
            let mut reason = "Writes/patches a file inside the workspace".to_string();
            if target.ends_with("Cargo.toml") || target.ends_with("package.json") {
                score = 55;
                reason = "Modifies a dependency manifest".into();
            }
            report(
                score,
                target,
                reason,
                "Localized to the session workspace; recoverable via version control".into(),
            )
        }

        "run_background" => report(
            35,
            s("command").to_string(),
            "Detaches a long-running process".into(),
            "Runs until explicitly stopped; output captured to a log".into(),
        ),

        "run_shell" => score_shell(s("command")),

        // Desktop / full-PC control: always Think-Twice (80–95), opt-in only.
        "mouse_click" | "mouse_move" => report(
            85,
            format!(
                "({}, {})",
                args.get("x").and_then(Value::as_i64).unwrap_or(0),
                args.get("y").and_then(Value::as_i64).unwrap_or(0)
            ),
            "Desktop pointer control".into(),
            "Moves/clicks the real cursor anywhere on your screen — outside the workspace".into(),
        ),
        "keyboard_type" => report(
            88,
            s("text").to_string(),
            "Synthesizes keyboard input".into(),
            "Types into whatever window has focus — outside the workspace".into(),
        ),
        "key_press" => report(
            90,
            s("combo").to_string(),
            "Synthesizes a key combo".into(),
            "Can trigger shortcuts/commands in any focused application".into(),
        ),
        "app_launch" => report(
            85,
            s("command").to_string(),
            "Launches an application".into(),
            "Starts a process outside the session workspace".into(),
        ),
        "desktop_screenshot" => report(
            80,
            "whole desktop".into(),
            "Captures the entire desktop".into(),
            "Reads everything on screen — outside the workspace".into(),
        ),

        "inspect_screen" => {
            let target = s("target").to_string();
            let local = target.contains("localhost")
                || target.contains("127.0.0.1")
                || target.starts_with("file:")
                || !target.starts_with("http");
            report(
                if local { 25 } else { 60 },
                target,
                if local {
                    "Inspects a local page or screenshot with the vision sidecar"
                } else {
                    "Fetches a remote URL for visual inspection"
                }
                .into(),
                "Read-only observation; does not mutate the workspace".into(),
            )
        }

        // Discovered stdio MCP plugin tools: External by default (Autopilot runs them, Copilot and
        // Mentor pause). The target is the tool name so `AllowSession` covers repeat calls.
        n if n.starts_with(crate::plugins::TOOL_PREFIX) => {
            let preview: String = args.to_string().chars().take(80).collect();
            report(
                55,
                n.to_string(),
                format!("Calls an external MCP plugin tool with {}", preview),
                "Runs code outside the workspace sandbox; effects depend on the plugin".into(),
            )
        }

        other => report(
            30,
            other.to_string(),
            format!("Unclassified tool '{}'", other),
            "Treating unknown tools conservatively".into(),
        ),
    }
}

/// Score a shell command by its destructive/network/privilege profile.
pub fn score_shell(cmd: &str) -> RiskReport {
    let c = cmd.to_lowercase();
    let target = cmd.trim().to_string();

    // Think-Twice: irreversible or system-level.
    if (c.contains("rm ") && (c.contains("-rf") || c.contains("-fr") || c.contains("-r ")))
        || c.contains("rm -rf")
    {
        return report(
            95,
            target,
            "Recursive filesystem deletion".into(),
            "Permanently unlinks files, bypassing trash and version control".into(),
        );
    }
    if c.contains("git reset --hard") || c.contains("git clean -fd") || c.contains("git push --force")
    {
        return report(
            85,
            target,
            "Destructive git history/working-tree operation".into(),
            "Uncommitted work may be permanently lost".into(),
        );
    }
    if c.contains("sudo ") || c.contains("chmod ") || c.contains("chown ") || c.contains("mkfs") {
        return report(
            80,
            target,
            "Privilege escalation or permission/system mutation".into(),
            "Widens blast radius beyond the user's workspace".into(),
        );
    }
    if c.contains("dd if=") || c.contains(":(){") || c.trim_start().starts_with("shutdown") {
        return report(
            90,
            target,
            "Low-level disk or system-destructive command".into(),
            "Can corrupt devices or halt the machine".into(),
        );
    }

    // External: network / installs / bootstrapping remote code.
    if c.contains("install")
        || c.contains("curl ")
        || c.contains("wget ")
        || c.contains("pip ")
        || c.contains("git clone")
        || c.contains("| sh")
        || c.contains("| bash")
    {
        return report(
            60,
            target,
            "Network access or package installation".into(),
            "Fetches/executes remote code; supply-chain surface".into(),
        );
    }

    // Workspace: ordinary in-workspace build/test/run commands.
    if c.contains("cargo ") || c.contains("npm ") || c.contains("pytest") || c.contains("make ") {
        return report(
            30,
            target,
            "Builds or runs project tooling inside the workspace".into(),
            "Confined to the workspace; output captured to the log".into(),
        );
    }

    // Safe: simple read-only / benign commands.
    report(
        10,
        target,
        "Simple in-workspace command".into(),
        "No network, no privilege change, no recursive deletion".into(),
    )
}

/// Whether the active `Mode` requires a Think-Twice pause for this report.
///
/// - Autopilot: pause only at the ThinkTwice tier.
/// - Copilot: pause at External and above.
/// - Mentor: pause at Workspace and above.
pub fn requires_approval(risk: &RiskReport, mode: Mode) -> bool {
    match mode {
        Mode::Autopilot => risk.tier == RiskTier::ThinkTwice,
        Mode::Copilot => risk.tier == RiskTier::External || risk.tier == RiskTier::ThinkTwice,
        Mode::Mentor => risk.tier != RiskTier::Safe,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mcp_plugin_tools_default_to_external_tier() {
        let r = score_tool_call("mcp__mock__echo", &json!({"text": "hi"}));
        assert_eq!(r.tier, RiskTier::External);
        assert_eq!(r.target, "mcp__mock__echo");
        // Autopilot runs External unattended; Copilot and Mentor pause.
        assert!(!requires_approval(&r, Mode::Autopilot));
        assert!(requires_approval(&r, Mode::Copilot));
        assert!(requires_approval(&r, Mode::Mentor));
    }

    #[test]
    fn scores_all_four_tiers() {
        let safe = score_tool_call("read_file", &json!({"path": "src/main.rs"}));
        assert_eq!(safe.tier, RiskTier::Safe);

        let workspace = score_tool_call("write_file", &json!({"path": "src/x.rs", "content": "y"}));
        assert_eq!(workspace.tier, RiskTier::Workspace);

        let external = score_tool_call("run_shell", &json!({"command": "pip install requests"}));
        assert_eq!(external.tier, RiskTier::External);

        let think_twice = score_tool_call("run_shell", &json!({"command": "rm -rf /"}));
        assert_eq!(think_twice.tier, RiskTier::ThinkTwice);
    }

    #[test]
    fn manifest_edit_escalates_to_external() {
        let r = score_tool_call("write_file", &json!({"path": "Cargo.toml", "content": "x"}));
        assert_eq!(r.tier, RiskTier::External);
    }

    #[test]
    fn autopilot_vs_mentor_gate() {
        let workspace = score_tool_call("write_file", &json!({"path": "a.rs", "content": "x"}));
        assert_eq!(workspace.tier, RiskTier::Workspace);
        // Autopilot runs workspace edits unattended; Mentor stops for them.
        assert!(!requires_approval(&workspace, Mode::Autopilot));
        assert!(requires_approval(&workspace, Mode::Mentor));

        let think_twice = score_tool_call("run_shell", &json!({"command": "git reset --hard"}));
        assert_eq!(think_twice.tier, RiskTier::ThinkTwice);
        // Even Autopilot pauses forThink-Twice actions.
        assert!(requires_approval(&think_twice, Mode::Autopilot));
    }

    #[test]
    fn copilot_pauses_at_external() {
        let external = score_tool_call("run_shell", &json!({"command": "curl https://example.com"}));
        assert_eq!(external.tier, RiskTier::External);
        assert!(!requires_approval(&external, Mode::Autopilot));
        assert!(requires_approval(&external, Mode::Copilot));
        assert!(requires_approval(&external, Mode::Mentor));
    }

    #[test]
    fn inspect_screen_is_local_safe_remote_external() {
        let local = score_tool_call("inspect_screen", &json!({"target": "http://localhost:3000"}));
        assert_eq!(local.tier, RiskTier::Workspace);
        let remote = score_tool_call("inspect_screen", &json!({"target": "https://example.com"}));
        assert_eq!(remote.tier, RiskTier::External);
    }

    #[test]
    fn desktop_actions_are_think_twice_scored_80_to_95() {
        let calls = [
            ("mouse_click", json!({"x": 10, "y": 20})),
            ("mouse_move", json!({"x": 10, "y": 20})),
            ("keyboard_type", json!({"text": "hello"})),
            ("key_press", json!({"combo": "ctrl+t"})),
            ("app_launch", json!({"command": "firefox"})),
            ("desktop_screenshot", json!({})),
        ];
        for (tool, args) in calls {
            let r = score_tool_call(tool, &args);
            assert_eq!(r.tier, RiskTier::ThinkTwice, "{} must be ThinkTwice", tool);
            assert!((80..=95).contains(&r.score), "{} score {} out of band", tool, r.score);
            // Think-Twice requires approval even in Autopilot.
            assert!(requires_approval(&r, Mode::Autopilot), "{} must gate", tool);
        }
        // Pointer coordinates surface in the report target.
        let mv = score_tool_call("mouse_click", &json!({"x": 640, "y": 480}));
        assert!(mv.target.contains("640") && mv.target.contains("480"), "{}", mv.target);
    }
}
