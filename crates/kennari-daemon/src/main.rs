//! Kennari daemon: binds `/tmp/kennari-daemon.sock`, accepts concurrent clients, and drives the
//! 50-step agent loop with the Risk Gate.

mod agent;
mod config;
mod context;
mod guard;
mod llm;
mod plugins;
mod policy;
mod skills;

use agent::Approvals;
use anyhow::Result;
use config::Config;
use kennari_protocol::{
    decode_frame, encode_frame, ClientCmd, DaemonEvent, Decision, HardwareProfile, Mode,
};
use llm::LlmClient;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;
use tracing::{error, info};
use uuid::Uuid;

/// Default IPC socket path; `KENNARI_DAEMON_SOCK` overrides it.
const DEFAULT_SOCK_PATH: &str = "/tmp/kennari-daemon.sock";

fn sock_path() -> String {
    std::env::var("KENNARI_DAEMON_SOCK").unwrap_or_else(|_| DEFAULT_SOCK_PATH.to_string())
}

/// The in-flight turn of a session.
struct LiveTurn {
    /// Distinguishes this turn from a later one when its supervisor clears the slot.
    id: u64,
    cancel: CancellationToken,
}

/// Monotonic turn ids.
static NEXT_TURN_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

struct Session {
    cwd: PathBuf,
    mode: Mode,
    /// The in-flight turn, if any (cleared by its supervisor when the turn ends).
    turn: Option<LiveTurn>,
    approvals: Approvals,
    session_allows: Arc<Mutex<Vec<String>>>,
    /// Session vision-model override (`None` = use the hardware default).
    vision_model: Option<String>,
    /// Opt-in desktop / full-PC control (default false).
    pc_control_enabled: bool,
    /// Skills discovered for this session's cwd.
    skills: Arc<Vec<skills::Skill>>,
    /// Skill names disabled for this session.
    skills_disabled: Arc<Mutex<HashSet<String>>>,
}

struct DaemonState {
    sessions: HashMap<String, Session>,
    profile: Arc<HardwareProfile>,
    ollama_url: String,
    plugins: Arc<plugins::Hub>,
}

type Shared = Arc<Mutex<DaemonState>>;

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvish();
    tracing_subscriber::fmt::init();

    let sock = sock_path();
    if Path::new(&sock).exists() {
        tokio::fs::remove_file(&sock).await.ok();
    }
    let listener = UnixListener::bind(&sock)?;
    info!("kennari-daemon listening on {}", sock);

    let cfg = Config::load();
    info!(
        "model={} fallbacks={:?} api_key={}",
        cfg.model,
        cfg.fallback_providers.iter().map(|p| &p.model).collect::<Vec<_>>(),
        if cfg.api_key.is_empty() { "MISSING" } else { "set" }
    );
    let llm = Arc::new(LlmClient::new(cfg));
    info!("active model: {}", llm.model());

    // Hardware probe + local VLM posture (non-blocking: never gates text-only coding).
    let ollama_url = std::env::var("KENNARI_OLLAMA_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| kennari_vision::DEFAULT_OLLAMA_URL.to_string());
    let mut profile = kennari_vision::probe();
    let vstatus = kennari_vision::status(&ollama_url, &profile.model).await;
    profile.ollama = if vstatus.reachable { "reachable" } else { "unreachable" }.to_string();
    profile.note = kennari_vision::setup_hint(&vstatus, &profile.model);
    info!(
        "hardware: backend={:?} vram={}MB ram={}MB tier={} eyes={} ollama={}",
        profile.backend, profile.vram_mb, profile.ram_mb, profile.tier, profile.model, profile.ollama
    );
    if !profile.note.is_empty() {
        info!("vision: {}", profile.note);
    }
    let profile = Arc::new(profile);

    // Stdio MCP plugins connect in the background under a strict per-plugin timeout, so a broken
    // plugin can never delay the socket or the first session.
    let hub = plugins::Hub::from_path(&plugins::default_path());
    {
        let hub = Arc::clone(&hub);
        tokio::spawn(async move {
            hub.connect_all(plugins::connect_timeout()).await;
            for p in hub.infos().await {
                info!("plugin {}: {} {} {}", p.name, p.status, p.tools, p.detail);
            }
        });
    }

    let state: Shared = Arc::new(Mutex::new(DaemonState {
        sessions: HashMap::new(),
        profile,
        ollama_url,
        plugins: Arc::clone(&hub),
    }));

    loop {
        let (stream, _) = listener.accept().await?;
        let state = Arc::clone(&state);
        let llm = Arc::clone(&llm);
        tokio::spawn(async move {
            if let Err(e) = handle_client(stream, state, llm).await {
                error!("client connection error: {}", e);
            }
        });
    }
}

/// Minimal `~/.hermes/.env`-style loader (no external crate): sets vars not already present.
fn dotenvish() -> Option<()> {
    let home = std::env::var_os("HOME")?;
    let path = Path::new(&home).join(".hermes").join(".env");
    let text = std::fs::read_to_string(path).ok()?;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let k = k.trim();
            if std::env::var_os(k).is_none() {
                let v = v.trim().trim_matches('"').trim_matches('\'');
                std::env::set_var(k, v);
            }
        }
    }
    Some(())
}

async fn handle_client(stream: UnixStream, state: Shared, llm: Arc<LlmClient>) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let (tx, mut rx) = mpsc::unbounded_channel::<DaemonEvent>();

    // Dedicated writer task: serialize every event as a newline-delimited JSON frame.
    let writer_task = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            match encode_frame(&ev) {
                Ok(frame) => {
                    if writer.write_all(frame.as_bytes()).await.is_err() {
                        break;
                    }
                    let _ = writer.flush().await;
                }
                Err(e) => error!("failed to encode event: {}", e),
            }
        }
    });

    let mut lines = BufReader::new(reader).lines();
    let mut owned: Vec<String> = Vec::new();
    let result = client_loop(&mut lines, &tx, &llm, &state, &mut owned).await;
    // The client is gone: nobody can see or cancel its turns any more, so stop them now rather
    // than let them stream (and run tools) unobserved.
    {
        let st = state.lock().await;
        for id in &owned {
            if let Some(t) = st.sessions.get(id).and_then(|s| s.turn.as_ref()) {
                t.cancel.cancel();
            }
        }
    }
    drop(tx);
    let _ = writer_task.await;
    result
}

async fn client_loop(
    lines: &mut tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    tx: &mpsc::UnboundedSender<DaemonEvent>,
    llm: &Arc<LlmClient>,
    state: &Shared,
    owned: &mut Vec<String>,
) -> Result<()> {
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let cmd: ClientCmd = match decode_frame(&line) {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(DaemonEvent::Error {
                    message: format!("invalid command: {}", e),
                });
                continue;
            }
        };

        match cmd {
            ClientCmd::StartSession { cwd, mode } => {
                let session_id = Uuid::new_v4().to_string();
                owned.push(session_id.clone());
                let approvals: Approvals = Arc::new(Mutex::new(HashMap::new()));
                let session_allows = Arc::new(Mutex::new(Vec::new()));
                // Skills are scanned per session from the session cwd (project > user > bridge).
                let skills = Arc::new(skills::scan(Path::new(&cwd)));
                let skills_disabled: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
                let (profile, hub, skills_infos) = {
                    let mut st = state.lock().await;
                    let disabled = skills_disabled.lock().await;
                    let infos = skills::infos(&skills, &disabled);
                    st.sessions.insert(
                        session_id.clone(),
                        Session {
                            cwd: PathBuf::from(&cwd),
                            mode,
                            turn: None,
                            approvals,
                            session_allows,
                            vision_model: None,
                            pc_control_enabled: false,
                            skills: Arc::clone(&skills),
                            skills_disabled: Arc::clone(&skills_disabled),
                        },
                    );
                    (Arc::clone(&st.profile), Arc::clone(&st.plugins), infos)
                };
                // Give still-connecting plugins a brief window so the first status is real.
                hub.wait_ready(Duration::from_millis(1500)).await;
                let plugins = hub.infos().await;
                let _ = tx.send(DaemonEvent::SessionReady {
                    session_id: session_id.clone(),
                    cwd,
                    mode,
                    model: llm.model().to_string(),
                });
                // Real context window for the status bar before the first response arrives.
                let _ = tx.send(DaemonEvent::UsageUpdate {
                    session_id: session_id.clone(),
                    used: 0,
                    max: llm.ctx_max(),
                });
                // Emit the hardware/vision posture once, right after the session opens.
                let _ = tx.send(DaemonEvent::HardwareProfile {
                    session_id: session_id.clone(),
                    profile: (*profile).clone(),
                });
                // PC control starts disarmed every session.
                let _ = tx.send(DaemonEvent::PcControlUpdate {
                    session_id: session_id.clone(),
                    enabled: false,
                });
                // Compact skill index (names + descriptions only) and plugin status.
                let _ = tx.send(DaemonEvent::SkillsIndex {
                    session_id: session_id.clone(),
                    skills: skills_infos,
                });
                let _ = tx.send(DaemonEvent::PluginsStatus {
                    session_id,
                    plugins,
                });
            }

            ClientCmd::SendTurn { session_id, prompt } => {
                let session = {
                    let mut st = state.lock().await;
                    let default_model = st.profile.model.clone();
                    let ollama_url = st.ollama_url.clone();
                    let plugins_hub = Arc::clone(&st.plugins);
                    match st.sessions.get_mut(&session_id) {
                        Some(s) => {
                            // One turn per session: a still-running (e.g. force-reset) turn is
                            // cancelled before the new one starts, never left running alongside.
                            if let Some(old) = s.turn.take() {
                                old.cancel.cancel();
                            }
                            let cancel = CancellationToken::new();
                            let turn_id = NEXT_TURN_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            s.turn = Some(LiveTurn { id: turn_id, cancel: cancel.clone() });
                            let vision_model = s.vision_model.clone().unwrap_or(default_model);
                            Some((
                                turn_id,
                                s.cwd.clone(),
                                s.mode,
                                Arc::clone(&s.approvals),
                                Arc::clone(&s.session_allows),
                                cancel,
                                vision_model,
                                ollama_url,
                                s.pc_control_enabled,
                                Arc::clone(&s.skills),
                                Arc::clone(&s.skills_disabled),
                                plugins_hub,
                            ))
                        }
                        None => None,
                    }
                };
                let Some((
                    turn_id,
                    cwd,
                    mode,
                    approvals,
                    session_allows,
                    cancel,
                    vision_model,
                    ollama_url,
                    pc_control_enabled,
                    skills,
                    skills_disabled,
                    plugins_hub,
                )) = session
                else {
                    let _ = tx.send(DaemonEvent::Error {
                        message: "unknown session_id".into(),
                    });
                    continue;
                };
                let ctx = agent::TurnCtx {
                    session_id: session_id.clone(),
                    cwd,
                    mode,
                    prompt,
                    llm: Arc::clone(llm),
                    events: tx.clone(),
                    cancel: cancel.clone(),
                    approvals: Arc::clone(&approvals),
                    session_allows,
                    vision_model,
                    ollama_url,
                    pc_control_enabled,
                    skills,
                    skills_disabled,
                    plugins: plugins_hub,
                };
                let events = tx.clone();
                let state = Arc::clone(state);
                tokio::spawn(async move {
                    agent::supervise_turn(agent::run_turn(ctx), session_id.clone(), events, cancel, agent::CANCEL_GRACE)
                        .await;
                    end_turn(&state, &session_id, turn_id, &approvals).await;
                });
            }

            ClientCmd::ApproveAction {
                session_id,
                call_id,
                decision,
            } => {
                let approvals = {
                    let st = state.lock().await;
                    st.sessions.get(&session_id).map(|s| Arc::clone(&s.approvals))
                };
                let sender = match approvals {
                    Some(a) => a.lock().await.remove(&call_id),
                    None => None,
                };
                match sender {
                    Some(s) => {
                        let _ = s.send(decision);
                    }
                    None => {
                        let _ = tx.send(DaemonEvent::Error {
                            message: format!("no pending approval for call_id {}", call_id),
                        });
                    }
                }
            }

            ClientCmd::CancelTurn { session_id } => {
                let st = state.lock().await;
                if let Some(t) = st.sessions.get(&session_id).and_then(|s| s.turn.as_ref()) {
                    t.cancel.cancel();
                }
            }

            ClientCmd::SetMode { session_id, mode } => {
                let mut st = state.lock().await;
                match st.sessions.get_mut(&session_id) {
                    Some(s) => s.mode = mode,
                    None => {
                        drop(st);
                        let _ = tx.send(DaemonEvent::Error {
                            message: "unknown session_id".into(),
                        });
                    }
                }
            }

            ClientCmd::ListProcesses { session_id } => {
                let processes = kennari_exec::supervisor::list_processes();
                let _ = tx.send(DaemonEvent::ProcessInfo {
                    session_id,
                    processes,
                });
            }

            ClientCmd::StopProcess { session_id, id } => {
                match kennari_exec::supervisor::stop_process(&id) {
                    Ok(_) => {
                        let processes = kennari_exec::supervisor::list_processes();
                        let _ = tx.send(DaemonEvent::ProcessInfo {
                            session_id,
                            processes,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(DaemonEvent::Error { message: e });
                    }
                }
            }

            ClientCmd::SetVision { session_id, model } => {
                let enabled = !(model.trim().is_empty() || model.eq_ignore_ascii_case("off"));
                let mut st = state.lock().await;
                match st.sessions.get_mut(&session_id) {
                    Some(s) => {
                        s.vision_model = Some(model.clone());
                        drop(st);
                        let _ = tx.send(DaemonEvent::VisionUpdate {
                            session_id,
                            model,
                            enabled,
                        });
                    }
                    None => {
                        drop(st);
                        let _ = tx.send(DaemonEvent::Error {
                            message: "unknown session_id".into(),
                        });
                    }
                }
            }

            ClientCmd::SetPcControl { session_id, enabled } => {
                let mut st = state.lock().await;
                match st.sessions.get_mut(&session_id) {
                    Some(s) => {
                        s.pc_control_enabled = enabled;
                        drop(st);
                        let _ = tx.send(DaemonEvent::PcControlUpdate {
                            session_id,
                            enabled,
                        });
                    }
                    None => {
                        drop(st);
                        let _ = tx.send(DaemonEvent::Error {
                            message: "unknown session_id".into(),
                        });
                    }
                }
            }

            ClientCmd::ListPlugins { session_id } => {
                let hub = Arc::clone(&state.lock().await.plugins);
                let plugins = hub.infos().await;
                let _ = tx.send(DaemonEvent::PluginsStatus { session_id, plugins });
            }

            ClientCmd::SetSkill {
                session_id,
                name,
                enabled,
            } => {
                let pair = {
                    let st = state.lock().await;
                    st.sessions
                        .get(&session_id)
                        .map(|s| (Arc::clone(&s.skills), Arc::clone(&s.skills_disabled)))
                };
                let Some((skills, disabled_arc)) = pair else {
                    let _ = tx.send(DaemonEvent::Error {
                        message: "unknown session_id".into(),
                    });
                    continue;
                };
                let infos = {
                    let mut disabled = disabled_arc.lock().await;
                    if enabled {
                        disabled.remove(&name);
                    } else {
                        disabled.insert(name.clone());
                    }
                    skills::infos(&skills, &disabled)
                };
                // Re-emit the index so the client reflects the new enabled/disabled state.
                let _ = tx.send(DaemonEvent::SkillsIndex {
                    session_id,
                    skills: infos,
                });
            }
        }
    }
    Ok(())
}

/// Post-turn cleanup: clear the session's live-turn slot (only if it still holds *this* turn) and
/// drop approval entries whose turn is gone, so nothing from a finished, stopped, timed-out or
/// aborted turn lingers.
async fn end_turn(state: &Shared, session_id: &str, turn_id: u64, approvals: &Approvals) {
    {
        let mut st = state.lock().await;
        if let Some(s) = st.sessions.get_mut(session_id) {
            if s.turn.as_ref().map(|t| t.id) == Some(turn_id) {
                s.turn = None;
            }
        }
    }
    approvals.lock().await.retain(|_, tx| !tx.is_closed());
}

/// Suppress "unused" for re-exported helper used only in tests / future phases.
#[allow(dead_code)]
fn _touch(_: Decision) {}
