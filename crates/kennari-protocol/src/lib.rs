//! Kennari shared IPC protocol.
//!
//! This crate carries **serde types only** — no UI strings, no ANSI codes. The daemon and (later)
//! the TUI both depend on it so the wire format has exactly one definition. Framing is
//! newline-delimited JSON: one `ClientCmd` or `DaemonEvent` per line.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Bumped when the wire format changes incompatibly.
pub const PROTOCOL_VERSION: u32 = 1;

/// The daemon's autonomy posture. Determines how aggressively the Risk Gate pauses for approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Default: run everything up to the Think-Twice tier unattended.
    #[default]
    Autopilot,
    /// Pause for External-tier actions and above.
    Copilot,
    /// Pause for Workspace-tier actions and above (mentor guardrails).
    Mentor,
}

/// Risk bucket for a proposed action. Score bands are fixed by the architecture plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    /// 0–20: reads, listings, in-workspace harmless commands.
    Safe,
    /// 21–45: writes/patches inside the workspace, ordinary builds.
    Workspace,
    /// 46–75: network/installs, paths escaping the workspace, dependency-manifest edits.
    External,
    /// 76–100: destructive, irreversible, or system-level actions.
    ThinkTwice,
}

impl RiskTier {
    /// Map a 0–100 risk score into its tier bucket.
    pub fn from_score(score: u8) -> Self {
        match score {
            0..=20 => RiskTier::Safe,
            21..=45 => RiskTier::Workspace,
            46..=75 => RiskTier::External,
            _ => RiskTier::ThinkTwice,
        }
    }
}

/// A scored assessment of a single proposed tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskReport {
    pub score: u8,
    pub tier: RiskTier,
    pub target: String,
    pub reason: String,
    pub impact: String,
}

/// The developer's answer to a `ThinkTwicePrompt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    AllowOnce,
    AllowSession,
    Abort,
}

/// Client → daemon commands.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ClientCmd {
    /// Open a session rooted at `cwd`. `mode` defaults to Autopilot.
    StartSession {
        cwd: String,
        #[serde(default)]
        mode: Mode,
    },
    /// Submit a user turn to the agent loop.
    SendTurn { session_id: String, prompt: String },
    /// Answer a `ThinkTwicePrompt` for a pending tool call.
    ApproveAction {
        session_id: String,
        call_id: String,
        decision: Decision,
    },
    /// Abort the in-flight turn without killing the session.
    CancelTurn { session_id: String },
    /// Switch autonomy posture for a live session.
    SetMode { session_id: String, mode: Mode },
    /// Ask for the supervisor's live background processes.
    ListProcesses { session_id: String },
    /// Stop a supervised background process by its id.
    StopProcess { session_id: String, id: String },
    /// Select the local vision model for this session, or `""`/`off` to disable eyes.
    SetVision { session_id: String, model: String },
    /// Arm or disarm opt-in desktop / full-PC control for this session.
    SetPcControl { session_id: String, enabled: bool },
    /// Enable or disable a scanned skill for this session.
    SetSkill { session_id: String, name: String, enabled: bool },
    /// Ask for the live status of the configured stdio MCP plugins (replies `PluginsStatus`).
    ListPlugins { session_id: String },
}

/// A supervised background process as reported to clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub id: String,
    pub pid: u32,
    pub command: String,
    pub cwd: String,
    pub log_path: String,
    /// Detected `http://localhost:<port>` URL, if any.
    pub url: Option<String>,
}

/// Which accelerator family the vision sidecar detected (drives the Ollama VLM tier).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuBackend {
    Nvidia,
    Amd,
    Apple,
    Cpu,
}

/// The local hardware/vision posture, emitted once on daemon start (and after `/vision`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareProfile {
    /// GPU name, if one was detected.
    pub gpu: Option<String>,
    /// Detected VRAM in MiB (0 for CPU/iGPU).
    pub vram_mb: u64,
    /// System RAM in MiB.
    pub ram_mb: u64,
    pub backend: GpuBackend,
    /// Human tier label: `cpu` | `4b` | `8b` | `32b`.
    pub tier: String,
    /// The Ollama VLM chosen for this tier, e.g. `qwen3-vl:4b`.
    pub model: String,
    /// `reachable` | `unreachable` — whether local Ollama answered.
    pub ollama: String,
    /// Setup hint when vision is unavailable (empty when ready).
    pub note: String,
}

/// A parsed `SKILL.md` index entry (progressive disclosure: only name/description are preloaded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    /// `project` | `user` | `bridge`.
    pub source: String,
    pub enabled: bool,
}

/// An external stdio tool plugin from `~/.kennari/plugins.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginInfo {
    pub name: String,
    pub command: String,
    pub enabled: bool,
    /// `connected` | `connecting` | `disabled` | `error` (legacy daemons: `active`).
    pub status: String,
    /// Number of MCP tools discovered via `tools/list` (0 unless connected).
    #[serde(default)]
    pub tools: usize,
    /// Failure reason when `status == "error"`; empty otherwise.
    #[serde(default)]
    pub detail: String,
}

/// Daemon → client events.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum DaemonEvent {
    SessionReady {
        session_id: String,
        cwd: String,
        mode: Mode,
        /// Resolved primary model id (so the UI never guesses `(default)`).
        model: String,
    },
    /// Emitted at most once, on step 0 of a user turn.
    PlanSummary {
        session_id: String,
        steps: u8,
        summary: String,
    },
    /// Streamed reasoning (`reasoning`, `reasoning_content`, or ` thinking` blocks).
    ThinkingDelta { session_id: String, text: String },
    ToolStarted {
        session_id: String,
        call_id: String,
        tool: String,
        args: String,
    },
    ToolOutputChunk {
        session_id: String,
        call_id: String,
        chunk: String,
    },
    ToolFinished {
        session_id: String,
        call_id: String,
        success: bool,
        output: String,
    },
    /// A tool call scored into the ThinkTwice tier is awaiting a `Decision`.
    ThinkTwicePrompt {
        session_id: String,
        call_id: String,
        report: RiskReport,
    },
    /// The primary model failed and the daemon failed over to another.
    FallbackNotice {
        session_id: String,
        from_model: String,
        to_model: String,
        reason: String,
    },
    /// Streamed assistant answer text.
    AssistantDelta { session_id: String, text: String },
    TurnComplete { session_id: String, steps: u8 },
    /// The in-flight turn was cancelled (`CancelTurn`, an aborted approval, or a killed tool).
    /// This is the turn's terminator **instead of** `TurnComplete`.
    TurnCancelled {
        session_id: String,
        steps: u8,
        duration_ms: u64,
    },
    ProcessInfo {
        session_id: String,
        processes: Vec<ProcessInfo>,
    },
    /// Token accounting after an OpenRouter response (feeds the composer footer).
    UsageUpdate {
        session_id: String,
        used: usize,
        max: usize,
    },
    /// Per-response token breakdown, emitted right after `UsageUpdate` (feeds `/usage`).
    UsageDetail {
        session_id: String,
        prompt_tokens: usize,
        completion_tokens: usize,
        reasoning_tokens: usize,
        /// Wall time of the streamed response in milliseconds.
        elapsed_ms: u64,
    },
    /// Hardware + local VLM posture, emitted once on session start.
    HardwareProfile {
        session_id: String,
        profile: HardwareProfile,
    },
    /// The session's vision model changed (or was turned off).
    VisionUpdate {
        session_id: String,
        model: String,
        enabled: bool,
    },
    /// Opt-in desktop / full-PC control was armed or disarmed for the session.
    PcControlUpdate {
        session_id: String,
        enabled: bool,
    },
    /// The compact skill index scanned for this session (names + descriptions only).
    SkillsIndex {
        session_id: String,
        skills: Vec<SkillInfo>,
    },
    /// A skill's full instructions were loaded on demand via `load_skill`.
    SkillLoaded {
        session_id: String,
        name: String,
        source: String,
    },
    /// Status of configured external tool plugins.
    PluginsStatus {
        session_id: String,
        plugins: Vec<PluginInfo>,
    },
    Error { message: String },
}

/// Encode any serializable value as a single newline-delimited JSON frame.
pub fn encode_frame<T: Serialize>(value: &T) -> serde_json::Result<String> {
    let mut s = serde_json::to_string(value)?;
    s.push('\n');
    Ok(s)
}

/// Decode one newline-delimited JSON frame (trailing whitespace tolerated).
pub fn decode_frame<T: DeserializeOwned>(line: &str) -> serde_json::Result<T> {
    serde_json::from_str(line.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_tier_bands() {
        assert_eq!(RiskTier::from_score(0), RiskTier::Safe);
        assert_eq!(RiskTier::from_score(20), RiskTier::Safe);
        assert_eq!(RiskTier::from_score(21), RiskTier::Workspace);
        assert_eq!(RiskTier::from_score(45), RiskTier::Workspace);
        assert_eq!(RiskTier::from_score(46), RiskTier::External);
        assert_eq!(RiskTier::from_score(75), RiskTier::External);
        assert_eq!(RiskTier::from_score(76), RiskTier::ThinkTwice);
        assert_eq!(RiskTier::from_score(100), RiskTier::ThinkTwice);
    }

    #[test]
    fn mode_defaults_to_autopilot() {
        assert_eq!(Mode::default(), Mode::Autopilot);
        let cmd: ClientCmd = decode_frame(r#"{"cmd":"start_session","cwd":"/w"}"#).unwrap();
        assert!(matches!(
            cmd,
            ClientCmd::StartSession {
                mode: Mode::Autopilot,
                ..
            }
        ));
    }

    #[test]
    fn frames_round_trip() {
        let cmd = ClientCmd::ApproveAction {
            session_id: "s".into(),
            call_id: "c1".into(),
            decision: Decision::AllowOnce,
        };
        let frame = encode_frame(&cmd).unwrap();
        assert!(frame.ends_with('\n'));
        let back: ClientCmd = decode_frame(&frame).unwrap();
        assert!(matches!(
            back,
            ClientCmd::ApproveAction {
                decision: Decision::AllowOnce,
                ..
            }
        ));

        let ev = DaemonEvent::ThinkTwicePrompt {
            session_id: "s".into(),
            call_id: "c1".into(),
            report: RiskReport {
                score: 90,
                tier: RiskTier::ThinkTwice,
                target: "/".into(),
                reason: "rm -rf".into(),
                impact: "deletes everything".into(),
            },
        };
        let frame = encode_frame(&ev).unwrap();
        assert!(frame.contains(r#""event":"think_twice_prompt""#));
        let _: DaemonEvent = decode_frame(&frame).unwrap();
    }

    #[test]
    fn process_list_round_trips() {
        let ev = DaemonEvent::ProcessInfo {
            session_id: "s".into(),
            processes: vec![ProcessInfo {
                id: "bg1".into(),
                pid: 42,
                command: "sleep 30".into(),
                cwd: "/tmp".into(),
                log_path: "/tmp/kennari-proc-bg1.log".into(),
                url: Some("http://localhost:8080".into()),
            }],
        };
        let frame = encode_frame(&ev).unwrap();
        assert!(matches!(
            decode_frame::<DaemonEvent>(&frame).unwrap(),
            DaemonEvent::ProcessInfo { processes, .. } if processes.len() == 1
        ));
    }

    #[test]
    fn usage_hardware_and_vision_round_trip() {
        let usage = DaemonEvent::UsageUpdate {
            session_id: "s".into(),
            used: 12_345,
            max: 128_000,
        };
        let frame = encode_frame(&usage).unwrap();
        assert!(frame.contains(r#""event":"usage_update""#));
        assert!(matches!(
            decode_frame::<DaemonEvent>(&frame).unwrap(),
            DaemonEvent::UsageUpdate { used: 12_345, max: 128_000, .. }
        ));

        let prof = HardwareProfile {
            gpu: Some("NVIDIA GeForce RTX 3050".into()),
            vram_mb: 8192,
            ram_mb: 32_768,
            backend: GpuBackend::Nvidia,
            tier: "4b".into(),
            model: "qwen3-vl:4b".into(),
            ollama: "reachable".into(),
            note: String::new(),
        };
        let ev = DaemonEvent::HardwareProfile {
            session_id: "s".into(),
            profile: prof.clone(),
        };
        let frame = encode_frame(&ev).unwrap();
        match decode_frame::<DaemonEvent>(&frame).unwrap() {
            DaemonEvent::HardwareProfile { profile, .. } => assert_eq!(profile, prof),
            _ => panic!("wrong variant"),
        }

        let cmd = ClientCmd::SetVision {
            session_id: "s".into(),
            model: "off".into(),
        };
        let frame = encode_frame(&cmd).unwrap();
        assert!(frame.contains(r#""cmd":"set_vision""#));

        let cmd = ClientCmd::SetPcControl {
            session_id: "s".into(),
            enabled: true,
        };
        let frame = encode_frame(&cmd).unwrap();
        assert!(frame.contains(r#""cmd":"set_pc_control""#));

        let ev = DaemonEvent::PcControlUpdate {
            session_id: "s".into(),
            enabled: true,
        };
        let frame = encode_frame(&ev).unwrap();
        assert!(frame.contains(r#""event":"pc_control_update""#));
        assert!(matches!(
            decode_frame::<DaemonEvent>(&frame).unwrap(),
            DaemonEvent::PcControlUpdate { enabled: true, .. }
        ));
    }

    #[test]
    fn skills_and_plugins_round_trip() {
        let ev = DaemonEvent::SessionReady {
            session_id: "s".into(),
            cwd: "/w".into(),
            mode: Mode::Autopilot,
            model: "deepseek/x".into(),
        };
        assert!(encode_frame(&ev).unwrap().contains(r#""model":"deepseek/x""#));

        let idx = DaemonEvent::SkillsIndex {
            session_id: "s".into(),
            skills: vec![SkillInfo {
                name: "rust".into(),
                description: "Rust idioms".into(),
                source: "user".into(),
                enabled: true,
            }],
        };
        let frame = encode_frame(&idx).unwrap();
        assert!(frame.contains(r#""event":"skills_index""#));
        assert!(matches!(
            decode_frame::<DaemonEvent>(&frame).unwrap(),
            DaemonEvent::SkillsIndex { skills, .. } if skills.len() == 1
        ));

        let loaded = DaemonEvent::SkillLoaded {
            session_id: "s".into(),
            name: "rust".into(),
            source: "user".into(),
        };
        assert!(encode_frame(&loaded).unwrap().contains(r#""event":"skill_loaded""#));

        let plugins = DaemonEvent::PluginsStatus {
            session_id: "s".into(),
            plugins: vec![PluginInfo {
                name: "lint".into(),
                command: "true".into(),
                enabled: true,
                status: "active".into(),
                ..Default::default()
            }],
        };
        assert!(encode_frame(&plugins).unwrap().contains(r#""event":"plugins_status""#));

        let cmd = ClientCmd::SetSkill {
            session_id: "s".into(),
            name: "rust".into(),
            enabled: false,
        };
        assert!(encode_frame(&cmd).unwrap().contains(r#""cmd":"set_skill""#));
    }

    #[test]
    fn phase5_events_round_trip_and_legacy_plugin_payloads_parse() {
        let ev = DaemonEvent::TurnCancelled {
            session_id: "s".into(),
            steps: 3,
            duration_ms: 1500,
        };
        let frame = encode_frame(&ev).unwrap();
        assert!(frame.contains(r#""event":"turn_cancelled""#));
        assert!(matches!(
            decode_frame::<DaemonEvent>(&frame).unwrap(),
            DaemonEvent::TurnCancelled { steps: 3, duration_ms: 1500, .. }
        ));

        let ev = DaemonEvent::UsageDetail {
            session_id: "s".into(),
            prompt_tokens: 10,
            completion_tokens: 5,
            reasoning_tokens: 2,
            elapsed_ms: 900,
        };
        assert!(encode_frame(&ev).unwrap().contains(r#""event":"usage_detail""#));

        // A phase-4/5a daemon sent plugins without `tools`/`detail`: must still decode.
        let legacy = r#"{"name":"lint","command":"sh","enabled":true,"status":"active"}"#;
        let p: PluginInfo = serde_json::from_str(legacy).unwrap();
        assert_eq!((p.tools, p.detail.as_str()), (0, ""));

        let cmd = ClientCmd::ListPlugins { session_id: "s".into() };
        assert!(encode_frame(&cmd).unwrap().contains(r#""cmd":"list_plugins""#));
    }
}
