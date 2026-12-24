//! Kennari terminal client (`kennari`): a 2-column home screen, a docked full-width composer with
//! live `/` autocomplete, a single-line status bar, and boxed callouts for the key moments.
//!
//! Zone 1 is an append-only stream (home screen + plan / thinking / tool indicators / fallback /
//! Think-Twice cards / task summary). Zone 2 is the dock pinned at the bottom: rolling thinking
//! tail, a spinner row strictly above the top rule, the `›` composer (with the slash popup under
//! it) and the status bar. Renders inline (no alternate screen), so scrollback and copy-paste work.

mod complete;
mod dock;
mod ui;

use anyhow::{Context, Result};
use complete::{PAction, PKey};
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use crossterm::queue;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use dock::Dock;
use kennari_protocol::{
    decode_frame, encode_frame, ClientCmd, DaemonEvent, Decision, GpuBackend, HardwareProfile, Mode,
    PluginInfo, SkillInfo,
};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use ui::RunState;

const DEFAULT_SOCK_PATH: &str = "/tmp/kennari-daemon.sock";

/// After `CancelTurn`, how long to wait for the daemon's `TurnCancelled` before forcing the UI idle.
const CANCEL_SAFETY: Duration = Duration::from_secs(2);

fn sock_path() -> String {
    std::env::var("KENNARI_DAEMON_SOCK").unwrap_or_else(|_| DEFAULT_SOCK_PATH.to_string())
}

/// The live client state shared across turns.
struct App {
    session_id: String,
    mode: Mode,
    model: String,
    branch: String,
    cwd: String,
    /// Tokens used in the last OpenRouter response (status bar `ctx`).
    used: u64,
    /// Real model context window (status bar denominator).
    max: u64,
    /// Local eyes model (`"off"` when disabled).
    eyes: String,
    /// Latest hardware/vision posture, for `/hardware`.
    profile: Option<HardwareProfile>,
    /// Whether opt-in desktop / full-PC control is armed.
    pc_armed: bool,
    /// Compact skill index (names + descriptions).
    skills: Vec<SkillInfo>,
    /// Configured stdio MCP plugins (live status).
    plugins: Vec<PluginInfo>,
    /// A skill to pin for the next turn.
    pinned_skill: Option<String>,
    /// Cumulative token accounting for `/usage`.
    usage: ui::UsageStats,
    /// Tokens/second of the latest response, for the status bar.
    last_tps: Option<f64>,
    /// Wall time of the last finished turn, for the status bar.
    last_turn_ms: Option<u64>,
    /// `/think`: keep full thinking in the stream instead of a collapsed marker.
    think_expanded: bool,
    /// The most recent thinking text, so `/think` can show it on demand.
    last_thinking: String,
    started: Instant,
    /// A forced reset left an unacknowledged turn behind: swallow its late terminator.
    stale_end: bool,
    palette: complete::Palette,
    /// The composer buffer; it stays live (and keeps its text) while a turn runs.
    composer: Composer,
    /// Prompts submitted with Enter while busy; auto-submitted when the turn ends.
    queue: VecDeque<String>,
}

/// The daemon connection: a write half plus a channel of decoded events.
struct Conn {
    writer: OwnedWriteHalf,
    rx: mpsc::UnboundedReceiver<DaemonEvent>,
}

impl Conn {
    async fn send(&mut self, cmd: &ClientCmd) -> Result<()> {
        let frame = encode_frame(cmd)?;
        self.writer.write_all(frame.as_bytes()).await?;
        self.writer.flush().await?;
        Ok(())
    }
}

/// Connect to the daemon socket, auto-starting `kennarid` if it is not already running.
async fn connect_or_spawn(sock: &str) -> Result<Conn> {
    let stream = match UnixStream::connect(sock).await {
        Ok(s) => s,
        Err(_) => {
            spawn_daemon()?;
            let mut stream = None;
            for _ in 0..60 {
                if let Ok(s) = UnixStream::connect(sock).await {
                    stream = Some(s);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            stream.context("daemon did not come up on its socket")?
        }
    };
    let (reader, writer) = stream.into_split();
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(ev) = decode_frame::<DaemonEvent>(&line) {
                if tx.send(ev).is_err() {
                    break;
                }
            }
        }
    });
    Ok(Conn { writer, rx })
}

/// Locate the daemon binary: `KENNARI_DAEMON_BIN`, else a sibling of the current exe, else `PATH`.
fn find_daemon_bin() -> Option<String> {
    if let Ok(b) = std::env::var("KENNARI_DAEMON_BIN") {
        if !b.trim().is_empty() {
            return Some(b);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sib = dir.join("kennarid");
            if sib.exists() {
                return Some(sib.to_string_lossy().to_string());
            }
        }
    }
    let path = std::env::var("PATH").ok()?;
    for dir in path.split(':') {
        let cand = Path::new(dir).join("kennarid");
        if cand.exists() {
            return Some(cand.to_string_lossy().to_string());
        }
    }
    None
}

fn spawn_daemon() -> Result<()> {
    let bin = find_daemon_bin().context("could not find the `kennarid` daemon binary to auto-start")?;
    // Detach into a new session (via `setsid`) so the daemon survives the client's terminal
    // closing — otherwise a SIGHUP on the PTY would take it down with the CLI.
    let mut cmd = if which("setsid").is_some() {
        let mut c = std::process::Command::new("setsid");
        c.arg(&bin);
        c
    } else {
        std::process::Command::new(&bin)
    };
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("failed to launch the Kennari daemon")?;
    Ok(())
}

/// Whether an executable is found on `PATH`.
fn which(name: &str) -> Option<String> {
    let path = std::env::var("PATH").ok()?;
    for dir in path.split(':') {
        let cand = Path::new(dir).join(name);
        if cand.exists() {
            return Some(cand.to_string_lossy().to_string());
        }
    }
    None
}

fn git_branch(root: &str) -> String {
    let git = |args: &[&str]| -> Option<String> {
        std::process::Command::new("git")
            .args(["-C", root])
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    };
    // `branch --show-current` also works on a fresh repo with no commits (unborn HEAD).
    git(&["branch", "--show-current"])
        .or_else(|| git(&["rev-parse", "--short", "HEAD"]).map(|h| format!("detached@{}", h)))
        .or_else(|| git(&["rev-parse", "--is-inside-work-tree"]).map(|_| "(no commits)".to_string()))
        .unwrap_or_else(|| "no-git".to_string())
}


// -------------------------------------------------------------------------------------------
// Dock view
// -------------------------------------------------------------------------------------------

/// Everything that varies while a turn streams.
#[derive(Default)]
struct Live {
    reasoning: String,
    answer: String,
    /// Current action for the spinner row (`editing notes.py`); empty when idle.
    action: String,
    started: Option<Instant>,
    state: Option<RunState>,
}

impl Live {
    fn state(&self) -> RunState {
        self.state.unwrap_or(RunState::Ready)
    }
}

/// The dock rows + the composer cursor position for the current state.
struct DockView {
    rows: Vec<String>,
    cursor_row: usize,
    cursor_col: usize,
}

/// Rows the live (not yet flushed) thinking / answer may occupy so the dock never outgrows the
/// pane. `extra` = rows already taken by the popup and the queued indicator. Expanded thinking
/// (`Ctrl+T` / `/think`) gets the larger share.
fn live_budget(term_rows: usize, extra: usize, expanded: bool) -> (usize, usize) {
    let avail = term_rows.saturating_sub(6 + extra);
    if expanded {
        ((avail * 2 / 3).clamp(2, 20), (avail / 3).clamp(2, 10))
    } else {
        ((avail / 2).clamp(2, 8), (avail / 2).clamp(2, 10))
    }
}

fn spinner_text(live: &Live) -> String {
    let Some(t0) = live.started else { return String::new() };
    let elapsed = ui::fmt_dur(t0.elapsed().as_millis() as u64);
    match live.state() {
        RunState::Cancelling => format!("cancelling … · {} · forcing reset in ≤2s", elapsed),
        _ => format!("{} · {}", live.action, elapsed),
    }
}

/// Redraw at most this often while events stream in (~30 fps).
const FRAME: Duration = Duration::from_millis(33);
/// Redraw at least this often during a turn, so the elapsed time keeps moving.
const TICK: Duration = Duration::from_millis(100);
/// Longest wait for daemon events before the keyboard is polled again.
const INPUT_POLL: Duration = Duration::from_millis(30);
/// Daemon events taken from the channel between two keyboard polls.
const MAX_BATCH: usize = 256;

/// Decides when the dock is repainted, so a burst of deltas costs one frame instead of one
/// repaint each, and keystrokes never wait behind a backlog of repaints.
#[derive(Default)]
struct FramePacer {
    last: Option<Instant>,
    dirty: bool,
}

impl FramePacer {
    /// Something changed; it can wait for the next frame.
    fn mark(&mut self) {
        self.dirty = true;
    }
    /// Repaint right away (keystrokes, new stream rows).
    fn urgent(&mut self) {
        self.last = None;
    }
    fn next_due(&self) -> Option<Instant> {
        self.last.map(|t| t + if self.dirty { FRAME } else { TICK })
    }
    fn due(&self, now: Instant) -> bool {
        self.next_due().is_none_or(|t| now >= t)
    }
    fn drawn(&mut self, now: Instant) {
        self.last = Some(now);
        self.dirty = false;
    }
    /// How long to wait for daemon events.
    fn wait(&self, now: Instant) -> Duration {
        self.next_due().map_or(Duration::ZERO, |t| t.saturating_duration_since(now)).min(INPUT_POLL)
    }
}

/// Queue `ev`, merging a text delta into a directly preceding one of the same kind.
fn push_coalesced(inbox: &mut VecDeque<DaemonEvent>, ev: DaemonEvent) {
    match (inbox.back_mut(), ev) {
        (Some(DaemonEvent::ThinkingDelta { text, .. }), DaemonEvent::ThinkingDelta { text: more, .. })
        | (Some(DaemonEvent::AssistantDelta { text, .. }), DaemonEvent::AssistantDelta { text: more, .. }) => {
            text.push_str(&more)
        }
        (_, ev) => inbox.push_back(ev),
    }
}

/// Queue `first` plus whatever else already arrived: at most [`MAX_BATCH`] events, and nothing
/// past a turn terminator, so events after the turn stay in the channel.
fn fill_inbox(inbox: &mut VecDeque<DaemonEvent>, first: DaemonEvent, rx: &mut mpsc::UnboundedReceiver<DaemonEvent>) {
    push_coalesced(inbox, first);
    for _ in 1..MAX_BATCH {
        if matches!(inbox.back(), Some(DaemonEvent::TurnComplete { .. } | DaemonEvent::TurnCancelled { .. })) {
            return;
        }
        let Ok(ev) = rx.try_recv() else { return };
        push_coalesced(inbox, ev);
    }
}

/// Placeholder shown in the empty composer while a turn runs.
const BUSY_PLACEHOLDER: &str = "Type to queue your next prompt · Esc cancels";

fn dock_view(app: &mut App, live: &Live, w: usize, term_rows: usize) -> DockView {
    let mut rows = Vec::new();
    let busy = live.started.is_some();
    let input = app.composer.buf.clone();
    let text: String = input.iter().collect();
    let popup = {
        let items = app.palette.items(&text, &app.skills);
        ui::popup_rows(&items, app.palette.sel, w)
    };
    let queued = ui::queued_row(&app.queue.iter().cloned().collect::<Vec<_>>(), w);
    let extra = popup.len() + usize::from(!queued.is_empty());
    let (think_rows, answer_rows) = live_budget(term_rows, extra, app.think_expanded);
    if !live.reasoning.trim().is_empty() {
        rows.extend(ui::thinking_tail(&live.reasoning, w, think_rows));
    }
    if !live.answer.trim().is_empty() {
        let all = ui::answer_block(&live.answer, w);
        let skip = all.len().saturating_sub(answer_rows);
        rows.extend(all.into_iter().skip(skip));
    }
    if !queued.is_empty() {
        rows.push(queued);
    }
    rows.push(ui::spinner_row(&spinner_text(live), w));
    rows.push(ui::rule_line(w, live.state()));
    let cursor_row = rows.len();
    let placeholder = if busy { BUSY_PLACEHOLDER } else { ui::PLACEHOLDER };
    let (row, col) = ui::composer_row(&input, app.composer.cursor, w, placeholder);
    rows.push(row);
    rows.extend(popup);
    let elapsed_ms = match live.started {
        Some(t) => Some(t.elapsed().as_millis() as u64),
        None => app.last_turn_ms,
    };
    let footer_hint = "esc stop · ^T thinking";
    let mode = ui::mode_name(app.mode);
    let mode_seg = ui::mode_badge(app.mode);
    let info = ui::StatusInfo {
        model: &app.model,
        cwd: &app.cwd,
        used: app.used,
        max: app.max,
        tps: app.last_tps,
        elapsed_ms,
        eyes: &app.eyes,
        pc_armed: app.pc_armed,
        state: live.state(),
    };
    let state_word = match live.state() {
        RunState::Ready => "ready",
        RunState::Working => "working",
        RunState::Cancelling => "cancelling",
    };
    // The hotkey hint is the flexible tail: the status bar gets the room left after mode + hint,
    // grown (never beyond what mode alone leaves) until it shows cwd, context % and elapsed; if
    // they cannot all fit, context % and elapsed; and always the run state and `⚡ pc: ARMED`,
    // even at 50 cols. The hint clamps to whatever remains.
    let hint_w = ui::vis_width(footer_hint);
    let mode_w = ui::vis_width(mode);
    let tight = w.saturating_sub(mode_w + hint_w + 6);
    let cap = w.saturating_sub(mode_w + 3);
    let elapsed = elapsed_ms.map(ui::fmt_dur).unwrap_or_default();
    let cwd = ui::cwd_base(&app.cwd);
    // How much of the wanted fields a status bar `room` wide shows: 3 = everything.
    let level = |room: usize| -> u8 {
        let p = ui::plain(&ui::status_bar(&info, room));
        if !p.contains(state_word) || (app.pc_armed && !p.contains("pc: ARMED")) {
            0
        } else if !p.contains('%') || !p.contains(&elapsed) {
            1
        } else if !p.contains(&format!("{} · ", cwd)) {
            2
        } else {
            3
        }
    };
    let best = level(cap);
    let status_room = (tight..cap).find(|&room| level(room) >= best).unwrap_or(cap);
    let status = ui::status_bar(&info, status_room);
    let hint_room = w.saturating_sub(mode_w + 3 + ui::vis_width(&status) + 3);
    let mut footer = format!("{} · {}", mode_seg, status);
    if hint_room >= 9 {
        // Room for at least `esc stop…`.
        footer.push_str(&format!("   {}", ui::dim(&ui::clamp_str(footer_hint, hint_room))));
    }
    rows.push(ui::clamp_line(&footer, w));
    DockView {
        rows,
        cursor_row,
        cursor_col: col,
    }
}

// -------------------------------------------------------------------------------------------
// Idle composer
// -------------------------------------------------------------------------------------------

/// A minimal single-line composer editor.
#[derive(Default)]
struct Composer {
    buf: Vec<char>,
    cursor: usize,
}

impl Composer {
    fn text(&self) -> String {
        self.buf.iter().collect()
    }
    fn take(&mut self) -> String {
        let t = self.text();
        self.buf.clear();
        self.cursor = 0;
        t
    }
    fn insert(&mut self, c: char) {
        self.buf.insert(self.cursor, c);
        self.cursor += 1;
    }
    fn set(&mut self, text: &str) {
        self.buf = text.chars().collect();
        self.cursor = self.buf.len();
    }
    /// Insert a bracketed paste at the cursor — the full string, verbatim. Never submits.
    fn paste(&mut self, s: &str) {
        for ch in s.chars() {
            self.insert(ch);
        }
    }
}

/// Outcome of one composer interaction.
enum Prompted {
    Line(String),
    Quit,
}

fn popup_key(code: KeyCode) -> Option<PKey> {
    match code {
        KeyCode::Up => Some(PKey::Up),
        KeyCode::Down => Some(PKey::Down),
        KeyCode::Tab => Some(PKey::Tab),
        KeyCode::Enter => Some(PKey::Enter),
        KeyCode::Esc => Some(PKey::Esc),
        _ => None,
    }
}

/// What one keystroke asks the caller to do (the composer/palette are already updated).
#[derive(Debug, PartialEq, Eq)]
enum KeyAction {
    None,
    /// A finished line: run it (idle) or queue it (busy).
    Submit(String),
    /// Cancel the running turn (`Esc` / `Ctrl+C` / `/stop` while busy).
    Cancel,
    Quit,
    /// `Ctrl+T`: toggle expanded thinking.
    ToggleThink,
}

/// Apply one key to the composer + slash popup. The same editor serves both the idle prompt and
/// the busy turn; `busy` only changes what `Esc`, `Ctrl+C`, `Ctrl+D` and `Enter` mean:
/// busy `Esc`/`Ctrl+C` cancel the turn immediately (typed text is kept), idle ones clear the line.
fn apply_key(
    c: &mut Composer,
    palette: &mut complete::Palette,
    skills: &[SkillInfo],
    code: KeyCode,
    mods: KeyModifiers,
    busy: bool,
) -> KeyAction {
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    if ctrl && code == KeyCode::Char('t') {
        return KeyAction::ToggleThink;
    }
    if busy && (code == KeyCode::Esc || (ctrl && code == KeyCode::Char('c'))) {
        return KeyAction::Cancel;
    }
    let submit = |c: &mut Composer, text: String| -> KeyAction {
        if text.trim().is_empty() {
            return KeyAction::None;
        }
        c.take();
        if busy && text.trim() == "/stop" {
            KeyAction::Cancel
        } else {
            KeyAction::Submit(text)
        }
    };
    // The slash popup gets first refusal on Up/Down/Tab/Enter/Esc.
    if !ctrl {
        if let Some(pk) = popup_key(code) {
            match palette.handle(pk, &c.text(), skills) {
                PAction::Handled => return KeyAction::None,
                PAction::Fill(t) => {
                    c.set(&t);
                    return KeyAction::None;
                }
                PAction::Run(t) => return submit(c, t),
                PAction::Pass => {}
            }
        }
    }
    match code {
        KeyCode::Enter => {
            let t = c.text();
            return submit(c, t);
        }
        KeyCode::Char('d') if ctrl => {
            if !busy {
                return KeyAction::Quit;
            }
        }
        KeyCode::Char('c') if ctrl => {
            c.take();
        }
        KeyCode::Esc => {
            c.take();
        }
        KeyCode::Backspace => {
            if c.cursor > 0 {
                c.cursor -= 1;
                c.buf.remove(c.cursor);
            }
        }
        KeyCode::Delete => {
            if c.cursor < c.buf.len() {
                c.buf.remove(c.cursor);
            }
        }
        KeyCode::Left => c.cursor = c.cursor.saturating_sub(1),
        KeyCode::Right => c.cursor = (c.cursor + 1).min(c.buf.len()),
        KeyCode::Home => c.cursor = 0,
        KeyCode::End => c.cursor = c.buf.len(),
        KeyCode::Char('a') if ctrl => c.cursor = 0,
        KeyCode::Char('e') if ctrl => c.cursor = c.buf.len(),
        KeyCode::Char('u') if ctrl => {
            c.buf.drain(..c.cursor);
            c.cursor = 0;
        }
        KeyCode::Char(ch) if !ctrl => c.insert(ch),
        _ => {}
    }
    KeyAction::None
}

/// Apply one terminal event to the composer + popup. `Event::Paste` inserts the whole pasted
/// string as text and never submits, idle or busy; keys go through [`apply_key`].
fn apply_event(
    c: &mut Composer,
    palette: &mut complete::Palette,
    skills: &[SkillInfo],
    ev: &Event,
    busy: bool,
) -> KeyAction {
    match ev {
        Event::Paste(s) => {
            c.paste(s);
            KeyAction::None
        }
        Event::Key(k) if k.kind == KeyEventKind::Release => KeyAction::None,
        Event::Key(k) => apply_key(c, palette, skills, k.code, k.modifiers, busy),
        _ => KeyAction::None,
    }
}

/// How a turn ended. Only `Complete` (a normal `TurnComplete` from the daemon) releases the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnEnd {
    Complete,
    Cancelled,
    Forced,
    Failed,
}

/// Queue policy after a turn: pop the next queued prompt ONLY after a normal `TurnComplete`;
/// a server-side cancel, a forced reset, an error and a disconnect all drop the whole queue.
fn queue_after_turn(queue: &mut VecDeque<String>, end: TurnEnd) -> Option<String> {
    match end {
        TurnEnd::Complete => queue.pop_front(),
        TurnEnd::Cancelled | TurnEnd::Forced | TurnEnd::Failed => {
            queue.clear();
            None
        }
    }
}

/// Apply one busy-loop key action to the queue; returns true when a `CancelTurn` must be sent
/// (Esc / Ctrl+C exactly once). A cancel drops the queue; a prompt submitted after a cancel
/// request is dropped too instead of being queued.
fn busy_queue_update(queue: &mut VecDeque<String>, cancelling: bool, action: &KeyAction) -> bool {
    match action {
        KeyAction::Cancel => {
            queue.clear();
            !cancelling
        }
        KeyAction::Submit(t) => {
            if cancelling {
                queue.clear();
            } else {
                queue.push_back(t.clone());
            }
            false
        }
        _ => false,
    }
}

/// Flip expanded/collapsed thinking (`/think` and `Ctrl+T`), announcing it in the stream.
fn toggle_think(app: &mut App, dock: &mut Dock, out: &mut impl Write) -> Result<()> {
    app.think_expanded = !app.think_expanded;
    let w = ui::term_cols().max(20);
    let state = if app.think_expanded { "expanded" } else { "collapsed" };
    dock.above(out, &format!("{} {}", ui::dim("thinking →"), ui::bold(state, ui::MUTED)))?;
    if app.think_expanded && !app.last_thinking.trim().is_empty() {
        dock.above(out, &ui::reasoning_block(&app.last_thinking, w).join("\n"))?;
    }
    Ok(())
}

/// Read one line with the docked composer. Esc / Ctrl+C never exit; Ctrl+D exits cleanly.
fn read_prompt(app: &mut App, dock: &mut Dock, out: &mut impl Write) -> Result<Prompted> {
    let live = Live::default();
    loop {
        let w = ui::term_cols().max(20);
        let v = dock_view(app, &live, w, ui::term_rows());
        dock.set(v.rows, Some((v.cursor_row, v.cursor_col)));
        dock.draw(out)?;

        match apply_event(&mut app.composer, &mut app.palette, &app.skills, &event::read()?, false) {
            KeyAction::Submit(t) => return Ok(Prompted::Line(t)),
            KeyAction::Quit => return Ok(Prompted::Quit),
            KeyAction::ToggleThink => toggle_think(app, dock, out)?,
            KeyAction::Cancel | KeyAction::None => {}
        }
    }
}
// -------------------------------------------------------------------------------------------
// Slash commands
// -------------------------------------------------------------------------------------------

/// Classify a slash command typed by the user.
#[derive(Debug, PartialEq, Eq)]
enum Slash {
    Quit,
    Mode(String),
    Model,
    Usage,
    Hardware,
    Vision(String),
    PcControl(String),
    Skills(String),
    Skill(String),
    Plugins,
    Think,
    Diff,
    Stop,
    Help,
    /// `/word` that is not a command (typo). Paths like `/etc/hosts` are sent to the agent.
    Unknown(String),
    Send,
}

fn parse_slash(input: &str) -> Option<Slash> {
    let t = input.trim();
    if !t.starts_with('/') {
        return None;
    }
    let (head, rest) = match t.split_once(char::is_whitespace) {
        Some((h, r)) => (h, r.trim()),
        None => (t, ""),
    };
    Some(match head {
        "/quit" | "/exit" | "/q" => Slash::Quit,
        "/mode" => Slash::Mode(rest.to_string()),
        "/model" => Slash::Model,
        "/usage" => Slash::Usage,
        "/hardware" => Slash::Hardware,
        "/vision" => Slash::Vision(rest.to_string()),
        "/pc-control" | "/pc" => Slash::PcControl(rest.to_string()),
        "/skills" => Slash::Skills(rest.to_string()),
        "/skill" => Slash::Skill(rest.to_string()),
        "/plugins" => Slash::Plugins,
        "/think" => Slash::Think,
        "/diff" => Slash::Diff,
        "/stop" => Slash::Stop,
        "/help" | "/?" => Slash::Help,
        h if h.len() > 1 && h[1..].chars().all(|c| c.is_ascii_alphanumeric() || c == '-') => {
            Slash::Unknown(h.to_string())
        }
        _ => Slash::Send,
    })
}

// -------------------------------------------------------------------------------------------
// Turn loop
// -------------------------------------------------------------------------------------------

/// Apply the events that update client state regardless of whether a turn is running.
/// Returns true when `ev` was consumed.
fn apply_state_event(app: &mut App, ev: &DaemonEvent) -> bool {
    match ev {
        DaemonEvent::UsageUpdate { used, max, .. } => {
            app.used = *used as u64;
            if *max > 0 {
                app.max = *max as u64;
            }
            app.usage.used = app.used;
            app.usage.max = app.max;
        }
        DaemonEvent::UsageDetail {
            prompt_tokens,
            completion_tokens,
            reasoning_tokens,
            elapsed_ms,
            ..
        } => {
            let u = &mut app.usage;
            u.prompt += *prompt_tokens as u64;
            u.completion += *completion_tokens as u64;
            u.reasoning += *reasoning_tokens as u64;
            u.calls += 1;
            u.gen_ms += *elapsed_ms;
            app.last_tps = (*elapsed_ms > 0 && *completion_tokens > 0)
                .then(|| *completion_tokens as f64 / (*elapsed_ms as f64 / 1000.0));
        }
        DaemonEvent::HardwareProfile { profile, .. } => {
            app.eyes = if profile.ollama == "reachable" { profile.model.clone() } else { "off".to_string() };
            app.profile = Some(profile.clone());
        }
        DaemonEvent::VisionUpdate { model, enabled, .. } => {
            app.eyes = if *enabled { model.clone() } else { "off".to_string() };
        }
        DaemonEvent::PcControlUpdate { enabled, .. } => app.pc_armed = *enabled,
        DaemonEvent::SkillsIndex { skills, .. } => app.skills = skills.clone(),
        DaemonEvent::PluginsStatus { plugins, .. } => app.plugins = plugins.clone(),
        _ => return false,
    }
    true
}

/// The first `http(s)://localhost…` style URLs in tool output (served dev servers).
fn local_urls(output: &str) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    for tok in output.split_whitespace() {
        let tok = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '/' && c != ':' && c != '.');
        if (tok.starts_with("http://") || tok.starts_with("https://"))
            && (tok.contains("localhost") || tok.contains("127.0.0.1") || tok.contains("0.0.0.0"))
            && !urls.iter().any(|u| u == tok)
        {
            urls.push(tok.to_string());
        }
    }
    urls
}

/// The one-line outcome shown in the green card: the first sentence-ish line of the final answer.
fn outcome_line(answer: &str) -> String {
    let line = answer
        .lines()
        .map(|l| l.trim().trim_start_matches(|c| c == '#' || c == '-' || c == '*' || c == ' '))
        .find(|l| !l.is_empty() && !l.starts_with("```"))
        .unwrap_or("");
    let plain = line.replace("**", "").replace('`', "");
    ui::clamp_str(&plain, 160)
}

fn failure_hint(error: &str) -> &'static str {
    let e = error.to_lowercase();
    if e.contains("401") || e.contains("403") || e.contains("api key") || e.contains("unauthorized") {
        "Set OPENROUTER_API_KEY in ~/.hermes/.env, then retry."
    } else if e.contains("429") || e.contains("503") || e.contains("reach") || e.contains("timed out") {
        "The provider is unavailable — retry shortly or set HERMES_LLM_MODEL."
    } else if e.contains("disconnected") {
        "Restart the daemon (`kennarid`) and relaunch kennari."
    } else {
        "Check the error above, then retry or rephrase the task."
    }
}

/// What the spinner says for a running tool.
fn action_label(tool: &str, args: &str) -> String {
    let target = ui::clamp_str(&tool_display_target(tool, args).unwrap_or_default(), 40);
    let verb = match tool {
        "write_file" | "patch_file" => "editing",
        "read_file" => "reading",
        "run_shell" => "running",
        "run_background" => "starting",
        "list_dir" => "listing",
        "search_files" => "searching",
        "inspect_screen" => "inspecting",
        "load_skill" => "loading skill",
        t if t.starts_with("mcp__") => return format!("plugin {}", t.trim_start_matches("mcp__").replace("__", ":")),
        other => other,
    };
    if target.is_empty() {
        verb.to_string()
    } else {
        format!("{} {}", verb, target)
    }
}

const THINKING: &str = "thinking";

/// Flush the live thinking + answer buffers into the append-only stream.
/// `guidance`: render the answer text as a Mentor box (text that precedes a tool call in Mentor mode).
fn flush_live(
    app: &mut App,
    dock: &mut Dock,
    out: &mut impl Write,
    live: &mut Live,
    guidance: bool,
) -> Result<()> {
    let w = ui::term_cols().max(20);
    if !live.reasoning.trim().is_empty() {
        let text = std::mem::take(&mut live.reasoning);
        let block = if app.think_expanded {
            ui::reasoning_block(&text, w).join("\n")
        } else {
            ui::thinking_collapsed(ui::thinking_lines(&text, w), w)
        };
        dock.above(out, &block)?;
        app.last_thinking = text;
    }
    if !live.answer.trim().is_empty() {
        let text = std::mem::take(&mut live.answer);
        let rows = if guidance { ui::mentor_box(&text, w) } else {
            let mut rows = vec![ui::open_top(&ui::bold("kennari", ui::MAUVE), w, ui::Frame::Idle)];
            rows.extend(ui::answer_block(&text, w));
            rows.push(ui::open_bottom("", w, ui::Frame::Idle));
            rows
        };
        dock.above(out, &format!("\n{}\n", rows.join("\n")))?;
    }
    Ok(())
}

#[derive(Default)]
struct ToolGroup {
    category: &'static str,
    count: usize,
    target: String,
}

fn group_kind(tool: &str) -> &'static str {
    match tool {
        "list_dir" | "search_files" => "Explored",
        "read_file" => "Read",
        "run_shell" => "Ran",
        "write_file" | "patch_file" => "Edited",
        _ => "Other",
    }
}

impl ToolGroup {
    fn take_row(&mut self, w: usize) -> Option<String> {
        if self.count == 0 { return None; }
        let detail = if self.count == 1 { self.target.clone() } else {
            let noun = match self.category { "Read" => "files", "Ran" => "commands", "Edited" => "files", _ => "actions" };
            format!("{} {} ▸", self.count, noun)
        };
        let row = ui::clamp_line(&format!("{} {} {}", ui::paint("✓", ui::SANDY), ui::bold(self.category, ui::CREAM), ui::paint(&detail, ui::CREAM)), w);
        *self = Self::default();
        Some(row)
    }
}

/// Zone-1 rows produced by finished tool calls, kept I/O-free so the grouping rules are
/// unit-testable with real `ToolStarted`/`ToolFinished` events. Consecutive successes of one
/// category accumulate into a single [`ToolGroup`] row; a category change, an `Other` tool, or
/// any failure flushes the pending group first, and a failure prints as its own error panel
/// carrying the exit status and the first stderr line.
#[derive(Default)]
struct ToolActivity {
    group: ToolGroup,
}

impl ToolActivity {
    /// Fold one finished tool call into the stream; returns the rows to print now
    /// (empty while the success is still being grouped).
    fn finished(&mut self, tool: &str, args: &str, success: bool, output: &str, w: usize) -> Vec<String> {
        let mut rows = Vec::new();
        let target = tool_display_target(tool, args).unwrap_or_default();
        let meta = tool_meta(tool, output);
        let category = group_kind(tool);
        if success && tool == "patch_file" {
            // Every edit shows its own diff, so patches are not grouped.
            rows.extend(self.group.take_row(w));
            let args: Value = serde_json::from_str(args).unwrap_or_default();
            let text = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("");
            rows.extend(ui::patch_rows(&target, text("old_string"), text("new_string"), w));
            return rows;
        }
        if !success {
            if let Some(row) = self.group.take_row(w) {
                rows.push(row);
            }
            let verb = if output.starts_with("[kennari guard]") { "Blocked" } else { "Failed" };
            let header = format!("✗ {} {}{}", verb, target, if meta.is_empty() { String::new() } else { format!(" · {}", meta) });
            let detail = output
                .split_once("stderr:\n")
                .map(|(_, s)| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or(output.trim());
            let w = ui::box_width(w);
            let detail = ui::clamp_str(detail.lines().next().unwrap_or(""), w.saturating_sub(3));
            rows.push(ui::open_top(&ui::bold(&ui::clamp_str(&header, w.saturating_sub(4)), ui::CORAL), w, ui::Frame::Error));
            rows.push(ui::open_bottom(&ui::paint(&detail, ui::CORAL), w, ui::Frame::Error));
        } else {
            if self.group.count > 0 && (self.group.category != category || category == "Other") {
                if let Some(row) = self.group.take_row(w) {
                    rows.push(row);
                }
            }
            self.group.category = category;
            self.group.count += 1;
            self.group.target = if category == "Other" { format!("{} {}", tool, target) } else { target };
        }
        rows
    }

    /// Emit any pending success group (end of turn).
    fn flush(&mut self, w: usize) -> Vec<String> {
        self.group.take_row(w).into_iter().collect()
    }
}

/// Drive one turn to completion, streaming Zone 1 items and keeping Zone 2 docked.
async fn run_turn(app: &mut App, conn: &mut Conn, dock: &mut Dock, out: &mut impl Write) -> Result<TurnEnd> {
    let t0 = Instant::now();
    let mut live = Live {
        action: THINKING.to_string(),
        started: Some(t0),
        state: Some(RunState::Working),
        ..Default::default()
    };
    let mut pending: HashMap<String, (String, String)> = HashMap::new();
    let mut activity = ToolActivity::default();
    let mut files: Vec<String> = Vec::new();
    let mut urls: Vec<String> = Vec::new();
    let mut error: Option<String> = None;
    let mut last_answer = String::new();
    let mut cancel_sent: Option<Instant> = None;
    let mut cancelled: Option<(u8, u64)> = None;
    let mut forced = false;
    let mut steps: u8 = 0;
    // A force-reset turn may still deliver its terminator late: ignore exactly one.
    let mut skip_terminator = std::mem::take(&mut app.stale_end);
    let mut inbox: VecDeque<DaemonEvent> = VecDeque::new();
    let mut pacer = FramePacer::default();

    loop {
        // Events already received are applied first; the keyboard is polled between batches.
        if let Some(ev) = inbox.pop_front() {
            pacer.mark();
            if apply_state_event(app, &ev) {
                continue;
            }
            if !matches!(ev, DaemonEvent::ThinkingDelta { .. } | DaemonEvent::AssistantDelta { .. }) {
                pacer.urgent();
            }
            let w = ui::term_cols().max(20);
            match ev {
                DaemonEvent::PlanSummary { steps: s, .. } => {
                    steps = s;
                }
                DaemonEvent::ThinkingDelta { text, .. } => live.reasoning.push_str(&text),
                DaemonEvent::AssistantDelta { text, .. } => {
                    live.answer.push_str(&text);
                    last_answer.push_str(&text);
                }
                DaemonEvent::ToolStarted { call_id, tool, args, .. } => {
                    // Prose before a tool call is narration (Mentor mode boxes it as guidance).
                    flush_live(app, dock, out, &mut live, app.mode == Mode::Mentor)?;
                    last_answer.clear();
                    live.action = action_label(&tool, &args);
                    pending.insert(call_id, (tool, args));
                }
                DaemonEvent::ToolOutputChunk { .. } => {}
                DaemonEvent::ToolFinished { call_id, success, output, .. } => {
                    let (tool, args) = pending.remove(&call_id).unwrap_or_default();
                    let target = tool_display_target(&tool, &args).unwrap_or_default();
                    if success && (tool == "write_file" || tool == "patch_file") && !target.is_empty() && !files.contains(&target) {
                        files.push(target.clone());
                    }
                    if matches!(tool.as_str(), "run_background" | "run_shell") {
                        for u in local_urls(&output) {
                            if !urls.contains(&u) {
                                urls.push(u);
                            }
                        }
                    }
                    let rows = activity.finished(&tool, &args, success, &output, w);
                    if !rows.is_empty() {
                        dock.above(out, &format!("\n{}", rows.join("\n")))?;
                    }
                    live.action = THINKING.to_string();
                }
                DaemonEvent::FallbackNotice { from_model, to_model, reason, .. } => {
                    dock.above(out, &ui::fallback_line(&from_model, &to_model, &reason, w))?;
                }
                DaemonEvent::ThinkTwicePrompt { call_id, report, .. } => {
                    flush_live(app, dock, out, &mut live, false)?;
                    dock.above(out, &ui::think_twice_card(&report, w).join("\n"))?;
                    live.action = "waiting for approval".to_string();
                    let decision = read_decision()?;
                    conn.send(&ClientCmd::ApproveAction {
                        session_id: app.session_id.clone(),
                        call_id,
                        decision,
                    })
                    .await?;
                    live.action = THINKING.to_string();
                }
                DaemonEvent::Error { message } => error = Some(message),
                DaemonEvent::SkillLoaded { name, source, .. } => {
                    flush_live(app, dock, out, &mut live, false)?;
                    dock.above(out, &ui::skill_line(&name, &source, w))?;
                }
                DaemonEvent::TurnComplete { .. } | DaemonEvent::TurnCancelled { .. } if skip_terminator => {
                    skip_terminator = false;
                }
                DaemonEvent::TurnComplete { steps: n, .. } => {
                    steps = n;
                    break;
                }
                DaemonEvent::TurnCancelled { steps: n, duration_ms, .. } => {
                    cancelled = Some((n, duration_ms));
                    break;
                }
                _ => {}
            }
            continue;
        }

        // Keep the composer live while the turn streams: typing, `/` popup, queueing on Enter,
        // `Ctrl+T`, and an immediate cancel on Esc / Ctrl+C (which also drops the queue).
        while event::poll(Duration::ZERO)? {
            pacer.urgent();
            let action = apply_event(&mut app.composer, &mut app.palette, &app.skills, &event::read()?, true);
            if busy_queue_update(&mut app.queue, cancel_sent.is_some(), &action) {
                cancel_sent = Some(Instant::now());
                live.state = Some(RunState::Cancelling);
                conn.send(&ClientCmd::CancelTurn {
                    session_id: app.session_id.clone(),
                })
                .await?;
            }
            if action == KeyAction::ToggleThink {
                app.think_expanded = !app.think_expanded;
            }
        }
        // Safety net: the daemon never acknowledged the cancel — force the UI back to idle.
        if cancel_sent.map(|t| t.elapsed() >= CANCEL_SAFETY).unwrap_or(false) {
            forced = true;
            break;
        }

        if pacer.due(Instant::now()) {
            let v = dock_view(app, &live, ui::term_cols().max(20), ui::term_rows());
            dock.set(v.rows, Some((v.cursor_row, v.cursor_col)));
            dock.draw(out)?;
            pacer.drawn(Instant::now());
        }

        match tokio::time::timeout(pacer.wait(Instant::now()), conn.rx.recv()).await {
            Err(_) => {}
            Ok(None) => {
                error = Some("daemon disconnected".to_string());
                break;
            }
            Ok(Some(ev)) => fill_inbox(&mut inbox, ev, &mut conn.rx),
        }
    }

    // Final prose (never boxed, never guttered), then the end-of-turn card.
    live.state = Some(RunState::Ready);
    let w = ui::term_cols().max(20);
    let rows = activity.flush(w);
    if !rows.is_empty() {
        dock.above(out, &format!("\n{}", rows.join("\n")))?;
    }
    flush_live(app, dock, out, &mut live, false)?;
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    app.last_turn_ms = Some(elapsed_ms);
    let card = if forced {
        app.stale_end = true;
        ui::turn_cancelled_box(steps, elapsed_ms, true, w)
    } else if let Some((n, ms)) = cancelled {
        ui::turn_cancelled_box(n, ms, false, w)
    } else if let Some(err) = &error {
        ui::task_failed_box(err, failure_hint(err), w)
    } else {
        ui::task_complete_box(steps, elapsed_ms, &files, &urls, &outcome_line(&last_answer), w)
    };
    dock.above(out, &card.join("\n"))?;
    // Report how the turn ended so the main loop only releases the queue on a normal TurnComplete.
    Ok(if forced {
        TurnEnd::Forced
    } else if cancelled.is_some() || cancel_sent.is_some() {
        TurnEnd::Cancelled
    } else if error.is_some() {
        TurnEnd::Failed
    } else {
        TurnEnd::Complete
    })
}

/// Read a `y` / `a` / `n` decision at a Think-Twice card. Esc / Ctrl+C abort.
fn read_decision() -> Result<Decision> {
    loop {
        if let Event::Key(k) = event::read()? {
            if k.kind == KeyEventKind::Release {
                continue;
            }
            let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
            match k.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => return Ok(Decision::AllowOnce),
                KeyCode::Char('a') | KeyCode::Char('A') => return Ok(Decision::AllowSession),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => return Ok(Decision::Abort),
                KeyCode::Char('c') if ctrl => return Ok(Decision::Abort),
                _ => {}
            }
        }
    }
}

// -------------------------------------------------------------------------------------------
// Terminal safety
// -------------------------------------------------------------------------------------------

fn enable_bracketed_paste(out: &mut impl Write) -> io::Result<()> {
    queue!(out, EnableBracketedPaste)?;
    out.flush()
}

fn disable_bracketed_paste(out: &mut impl Write) -> io::Result<()> {
    queue!(out, DisableBracketedPaste)?;
    out.flush()
}

fn recovery_bytes() -> &'static [u8] {
    b"\x1b[?2004l\x1b[0m\r\n"
}

/// Raw-mode guard: restores the terminal on every exit path (return, `?`, unwinding).
struct RawGuard;
impl RawGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        if let Err(err) = enable_bracketed_paste(&mut io::stdout()) {
            let _ = disable_raw_mode();
            return Err(err.into());
        }
        Ok(RawGuard)
    }
}
impl Drop for RawGuard {
    fn drop(&mut self) {
        let _ = disable_bracketed_paste(&mut io::stdout());
        let _ = disable_raw_mode();
    }
}

/// Restore the terminal on panic and on SIGTERM/SIGHUP so a crash never leaves it in raw mode.
fn install_terminal_safety() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = io::stdout().write_all(recovery_bytes());
        let _ = io::stdout().flush();
        prev(info);
    }));
    tokio::spawn(async {
        use tokio::signal::unix::{signal, SignalKind};
        let (Ok(mut term), Ok(mut hup)) = (signal(SignalKind::terminate()), signal(SignalKind::hangup())) else {
            return;
        };
        let exit_code = tokio::select! {
            _ = term.recv() => 143,
            _ = hup.recv() => 129,
        };
        let _ = disable_raw_mode();
        let _ = io::stdout().write_all(recovery_bytes());
        let _ = io::stdout().flush();
        std::process::exit(exit_code);
    });
}

// -------------------------------------------------------------------------------------------
// Entry point
// -------------------------------------------------------------------------------------------

fn home_info(app: &App) -> ui::HomeInfo<'_> {
    ui::HomeInfo {
        mode: app.mode,
        model: &app.model,
        branch: &app.branch,
        cwd: &app.cwd,
        eyes: "",
        skills: app.skills.len(),
        plugins: app.plugins.iter().filter(|p| p.enabled).count(),
        mcp_tools: app.plugins.iter().map(|p| p.tools).sum(),
    }
}

/// `off · tier cpu` / `qwen3-vl:4b · tier 4b`.
fn eyes_summary(app: &App) -> String {
    match &app.profile {
        Some(p) => format!("{} · tier {}", if app.eyes == "off" { "off" } else { app.eyes.as_str() }, p.tier),
        None => app.eyes.clone(),
    }
}

/// Drain events that arrived while idle; swallow the late terminator of a force-reset turn.
fn drain_idle(app: &mut App, conn: &mut Conn) {
    while let Ok(ev) = conn.rx.try_recv() {
        if apply_state_event(app, &ev) {
            continue;
        }
        if matches!(ev, DaemonEvent::TurnCancelled { .. } | DaemonEvent::TurnComplete { .. }) {
            app.stale_end = false;
        }
    }
}

/// After `ListPlugins`, wait (bounded) for the fresh `PluginsStatus`.
async fn refresh_plugins(app: &mut App, conn: &mut Conn) -> Result<()> {
    conn.send(&ClientCmd::ListPlugins {
        session_id: app.session_id.clone(),
    })
    .await?;
    let deadline = Instant::now() + Duration::from_millis(1500);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match tokio::time::timeout(left, conn.rx.recv()).await {
            Ok(Some(ev)) => {
                let is_plugins = matches!(ev, DaemonEvent::PluginsStatus { .. });
                apply_state_event(app, &ev);
                if is_plugins {
                    break;
                }
            }
            _ => break,
        }
    }
    Ok(())
}

fn help_lines() -> Vec<String> {
    complete::COMMANDS
        .iter()
        .map(|(n, d, _)| format!("{} {}", ui::paint(&format!("{:<12}", n), ui::SANDY), ui::dim(d)))
        .collect()
}

fn git_diff_stat(cwd: &str) -> Vec<String> {
    let out = std::process::Command::new("git")
        .args(["-C", cwd, "diff", "--stat", "--no-color"])
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout).to_string();
            if text.trim().is_empty() {
                vec![ui::dim("no unstaged changes")]
            } else {
                text.lines().map(|l| ui::paint(l, ui::CREAM)).collect()
            }
        }
        _ => vec![ui::dim("not a git repository")],
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let color = std::env::var_os("FORCE_COLOR").is_some()
        || (std::env::var_os("NO_COLOR").is_none() && io::stdout().is_terminal());
    ui::set_color(color);
    install_terminal_safety();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let splash = args.iter().any(|arg| arg == "--splash");
    let mode = args.iter().find_map(|arg| ui::parse_mode(arg)).unwrap_or(Mode::Autopilot);

    let sock = sock_path();
    let mut conn = connect_or_spawn(&sock).await?;

    let cwd = std::env::current_dir()?.to_string_lossy().to_string();
    conn.send(&ClientCmd::StartSession {
        cwd: cwd.clone(),
        mode,
    })
    .await?;

    // Await the handshake.
    let (session_id, mode, cwd, model) = loop {
        match conn.rx.recv().await.context("daemon closed before handshake")? {
            DaemonEvent::SessionReady { session_id, cwd, mode, model } => break (session_id, mode, cwd, model),
            DaemonEvent::Error { message } => anyhow::bail!("daemon error: {}", message),
            _ => {}
        }
    };

    let branch = git_branch(&cwd);
    let mut app = App {
        session_id,
        mode,
        model,
        branch,
        cwd: cwd.clone(),
        used: 0,
        max: 0,
        eyes: "…".to_string(),
        profile: None,
        pc_armed: false,
        skills: Vec::new(),
        plugins: Vec::new(),
        pinned_skill: None,
        usage: ui::UsageStats::default(),
        last_tps: None,
        last_turn_ms: None,
        think_expanded: false,
        last_thinking: String::new(),
        started: Instant::now(),
        stale_end: false,
        palette: complete::Palette::default(),
        composer: Composer::default(),
        queue: VecDeque::new(),
    };

    // The daemon emits usage/hardware/skills/plugins immediately after SessionReady. Drain them
    // (bounded) so the home screen shows real counts.
    let (mut got_profile, mut got_skills, mut got_plugins, mut got_usage) = (false, false, false, false);
    for _ in 0..8 {
        if got_profile && got_skills && got_plugins && got_usage {
            break;
        }
        match tokio::time::timeout(Duration::from_millis(400), conn.rx.recv()).await {
            Ok(Some(ev)) => {
                match &ev {
                    DaemonEvent::HardwareProfile { .. } => got_profile = true,
                    DaemonEvent::SkillsIndex { .. } => got_skills = true,
                    DaemonEvent::PluginsStatus { .. } => got_plugins = true,
                    DaemonEvent::UsageUpdate { .. } => got_usage = true,
                    _ => {}
                }
                apply_state_event(&mut app, &ev);
            }
            Ok(None) | Err(_) => break,
        }
    }

    let mut out = io::stdout();
    // Home screen (Zone 1), rendered once.
    let eyes = eyes_summary(&app);
    let mut info = home_info(&app);
    info.eyes = &eyes;
    let home = ui::home_screen(&info, ui::term_cols(), ui::term_rows());
    if splash {
        write!(out, "{}\r\n", ui::splash(ui::term_cols()).join("\r\n"))?;
    }
    write!(out, "{}\r\n", home.join("\r\n"))?;
    out.flush()?;

    let mut dock = Dock::default();
    let guard = RawGuard::enter()?;

    // Interactive loop. Only a normal turn completion releases one queued prompt.
    let mut next_queued: Option<String> = None;
    let result: Result<()> = 'main: loop {
        drain_idle(&mut app, &mut conn);
        let text = if let Some(next) = next_queued.take() {
            let note = format!("{} {}", ui::dim("▸ running queued prompt:"), ui::paint(&ui::clamp_str(&next, 80), ui::CREAM));
            dock.above(&mut out, &note)?;
            next
        } else {
            match read_prompt(&mut app, &mut dock, &mut out)? {
                Prompted::Quit => {
                    dock.finish(&mut out)?;
                    break 'main Ok(());
                }
                Prompted::Line(text) => text,
            }
        };
        let w = ui::term_cols().max(20);
        match parse_slash(&text) {
            Some(Slash::Quit) => {
                dock.finish(&mut out)?;
                break 'main Ok(());
            }
            Some(Slash::Mode(arg)) => {
                if let Some(m) = ui::parse_mode(&arg) {
                    conn.send(&ClientCmd::SetMode {
                        session_id: app.session_id.clone(),
                        mode: m,
                    })
                    .await?;
                    app.mode = m;
                    dock.above(
                        &mut out,
                        &format!("{} {}", ui::dim("mode →"), ui::mode_badge(m)),
                    )?;
                } else {
                    dock.above(&mut out, &ui::dim("usage: /mode autopilot|copilot|mentor"))?;
                }
            }
            Some(Slash::Model) => {
                dock.above(
                    &mut out,
                    &format!("{} {}", ui::dim("model:"), ui::paint(&app.model, ui::CREAM)),
                )?;
            }
            Some(Slash::Usage) => {
                let b = ui::usage_box(&app.usage, app.started.elapsed().as_millis() as u64, w);
                dock.above(&mut out, &b.join("\n"))?;
            }
            Some(Slash::Hardware) => {
                let msg = match &app.profile {
                    Some(p) => hardware_report(p),
                    None => ui::dim("hardware profile not available").to_string(),
                };
                dock.above(&mut out, &msg)?;
            }
            Some(Slash::Vision(arg)) => {
                let a = arg.trim();
                if a.is_empty() {
                    dock.above(&mut out, &ui::dim("usage: /vision <model>  ·  /vision off"))?;
                } else {
                    conn.send(&ClientCmd::SetVision {
                        session_id: app.session_id.clone(),
                        model: a.to_string(),
                    })
                    .await?;
                }
            }
            Some(Slash::PcControl(arg)) => {
                let enabled = match arg.trim().to_lowercase().as_str() {
                    "on" | "arm" | "enable" => true,
                    "off" | "disarm" | "disable" => false,
                    _ => {
                        dock.above(&mut out, &ui::dim("usage: /pc-control on  ·  /pc-control off"))?;
                        continue;
                    }
                };
                conn.send(&ClientCmd::SetPcControl {
                    session_id: app.session_id.clone(),
                    enabled,
                })
                .await?;
                let msg = if enabled {
                    format!(
                        "{} {}",
                        ui::bold("⚡ PC control ARMED", ui::CORAL),
                        ui::dim("— desktop actions now require a Think-Twice approval each")
                    )
                } else {
                    format!("{} {}", ui::dim("pc control →"), ui::paint("off", ui::MUTED))
                };
                dock.above(&mut out, &msg)?;
            }
            Some(Slash::Skills(arg)) => {
                let a = arg.trim().to_lowercase();
                // `/skills on|off <name>` toggles a skill; a bare `/skills` lists them.
                if let Some((verb, name)) = a.split_once(char::is_whitespace) {
                    let name = name.trim().to_string();
                    if (verb == "on" || verb == "off") && !name.is_empty() {
                        conn.send(&ClientCmd::SetSkill {
                            session_id: app.session_id.clone(),
                            name,
                            enabled: verb == "on",
                        })
                        .await?;
                        // The daemon re-emits the index; fold it in before the next prompt.
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        drain_idle(&mut app, &mut conn);
                        continue;
                    }
                }
                if a == "on" || a == "off" {
                    dock.above(&mut out, &ui::dim("usage: /skills on|off <name>"))?;
                    continue;
                }
                dock.above(&mut out, &ui::skills_box(&app.skills, w).join("\n"))?;
            }
            Some(Slash::Skill(arg)) => {
                let mut parts = arg.split_whitespace();
                let name = parts.next().unwrap_or("").to_string();
                let info = parts.any(|p| p == "--info" || p == "-i");
                if name.is_empty() {
                    dock.above(&mut out, &ui::dim("usage: /skill <name>  ·  /skill <name> --info"))?;
                } else if info {
                    match app.skills.iter().find(|s| s.name == name) {
                        Some(s) => dock.above(&mut out, &ui::skill_info_box(s, w).join("\n"))?,
                        None => dock.above(&mut out, &ui::paint(&format!("no skill named `{}`", name), ui::CORAL))?,
                    }
                } else {
                    app.pinned_skill = Some(name.clone());
                    dock.above(
                        &mut out,
                        &format!("{} {}", ui::dim("skill pinned for next turn →"), ui::bold(&name, ui::SANDY)),
                    )?;
                }
            }
            Some(Slash::Plugins) => {
                refresh_plugins(&mut app, &mut conn).await?;
                dock.above(&mut out, &ui::plugins_box(&app.plugins, w).join("\n"))?;
            }
            Some(Slash::Think) => toggle_think(&mut app, &mut dock, &mut out)?,
            Some(Slash::Diff) => {
                let lines = git_diff_stat(&app.cwd);
                dock.above(&mut out, &ui::info_box("◈ DIFF", &lines, w).join("\n"))?;
            }
            Some(Slash::Stop) => {
                dock.above(
                    &mut out,
                    &ui::dim("no turn is running — Esc / Ctrl+C cancels a running turn"),
                )?;
            }
            Some(Slash::Help) => {
                dock.above(&mut out, &ui::info_box("◈ COMMANDS", &help_lines(), w).join("\n"))?;
            }
            Some(Slash::Unknown(cmd)) => {
                dock.above(
                    &mut out,
                    &format!("{} {}", ui::paint(&format!("unknown command {}", cmd), ui::CORAL), ui::dim("— try /help")),
                )?;
            }
            Some(Slash::Send) | None => {
                dock.above(&mut out, &format!("\n{}\n", ui::user_bubble(&text, w).join("\n")))?;
                let prompt = match app.pinned_skill.take() {
                    Some(sk) => format!("[use skill '{}' for this task]\n{}", sk, text),
                    None => text,
                };
                // Fold in (and discard) any late terminator from a force-reset turn first.
                drain_idle(&mut app, &mut conn);
                conn.send(&ClientCmd::SendTurn {
                    session_id: app.session_id.clone(),
                    prompt,
                })
                .await?;
                let end = run_turn(&mut app, &mut conn, &mut dock, &mut out).await?;
                next_queued = queue_after_turn(&mut app.queue, end);
            }
        }
    };

    drop(guard);
    result
}


fn tool_display_target(tool: &str, args_json: &str) -> Option<String> {
    if tool == "search_files" {
        if let Ok(v) = serde_json::from_str::<Value>(args_json) {
            if let Some(query) = v.get("pattern").or_else(|| v.get("query")).and_then(Value::as_str) {
                return Some(query.split_whitespace().collect::<Vec<_>>().join(" "));
            }
        }
    }
    tool_target(args_json)
}

fn tool_target(args_json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(args_json).ok()?;
    v.get("path")
        .or_else(|| v.get("command"))
        .or_else(|| v.get("target"))
        .or_else(|| v.get("url"))
        .or_else(|| v.get("text"))
        .or_else(|| v.get("combo"))
        .or_else(|| v.get("name"))
        .or_else(|| v.get("id"))
        .and_then(|x| x.as_str())
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn tool_meta(tool: &str, output: &str) -> String {
    match tool {
        "run_shell" => output
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("exit="))
            .map(|c| format!("exit {}", c.trim()))
            .unwrap_or_default(),
        "read_file" => format!("{} lines", output.lines().count()),
        _ => String::new(),
    }
}


/// Human-readable hardware/vision report for `/hardware`.
fn hardware_report(p: &HardwareProfile) -> String {
    let backend = match p.backend {
        GpuBackend::Nvidia => "nvidia",
        GpuBackend::Amd => "amd",
        GpuBackend::Apple => "apple",
        GpuBackend::Cpu => "cpu",
    };
    let gpu = p.gpu.clone().unwrap_or_else(|| "none (CPU)".to_string());
    let mut lines = vec![
        format!("{}", ui::bold("◈ HARDWARE", ui::SANDY)),
        format!("{} {} {} {}", ui::label("backend:"), ui::paint(backend, ui::CREAM), ui::dim("· gpu:"), ui::paint(&gpu, ui::SANDY)),
        format!("{} {} MB {}", ui::label("vram:"), p.vram_mb, ui::dim(&format!("· ram: {} MB", p.ram_mb))),
        format!("{} {} {} {}", ui::label("vision tier:"), ui::paint(&p.tier, ui::SANDY), ui::dim("· model:"), ui::paint(&p.model, ui::CREAM)),
        format!("{} {}", ui::label("ollama:"), ui::paint(&p.ollama, ui::CREAM)),
    ];
    if !p.note.is_empty() {
        lines.push(format!("{} {}", ui::bold("setup:", ui::CORAL), ui::dim(&p.note)));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_tool_target_shows_query_before_path() {
        assert_eq!(tool_display_target("search_files", r#"{"path":"src","pattern":"TODO"}"#).as_deref(), Some("TODO"));
        assert_eq!(tool_display_target("read_file", r#"{"path":"src/main.rs"}"#).as_deref(), Some("src/main.rs"));
    }

    #[test]
    fn slash_parsing_covers_every_command_and_keeps_paths_as_prompts() {
        assert_eq!(parse_slash("/usage"), Some(Slash::Usage));
        assert_eq!(parse_slash("/think"), Some(Slash::Think));
        assert_eq!(parse_slash("/stop"), Some(Slash::Stop));
        assert_eq!(parse_slash("/help"), Some(Slash::Help));
        assert_eq!(parse_slash("/diff"), Some(Slash::Diff));
        assert_eq!(parse_slash("/model"), Some(Slash::Model));
        assert_eq!(parse_slash("/plugins"), Some(Slash::Plugins));
        assert_eq!(parse_slash("/mode  mentor "), Some(Slash::Mode("mentor".into())));
        assert_eq!(parse_slash("/skill rust --info"), Some(Slash::Skill("rust --info".into())));
        assert_eq!(parse_slash("/skils"), Some(Slash::Unknown("/skils".into())));
        assert_eq!(parse_slash("/etc/hosts is odd"), Some(Slash::Send), "paths go to the agent");
        assert_eq!(parse_slash("hello"), None);
    }

    #[test]
    fn local_urls_and_outcome_and_hints() {
        let out = "ready on http://localhost:3000/, also (https://127.0.0.1:8080) but not https://example.com";
        assert_eq!(local_urls(out), vec!["http://localhost:3000/", "https://127.0.0.1:8080"]);
        assert_eq!(outcome_line("## Done\n\nBuilt the **app** with `vite`."), "Done");
        assert_eq!(outcome_line(""), "");
        assert!(failure_hint("OpenRouter error (401): bad key").contains("OPENROUTER_API_KEY"));
        assert!(failure_hint("HTTP 429").contains("unavailable"));
        assert!(failure_hint("weird").contains("retry"));
    }

    #[test]
    fn live_budget_keeps_the_dock_inside_small_panes() {
        for rows in [10usize, 24, 40, 80] {
            for (extra, expanded) in [(0usize, false), (8, false), (9, true), (0, true)] {
                let (t, a) = live_budget(rows, extra, expanded);
                assert!((2..=20).contains(&t) && (2..=10).contains(&a));
                if rows >= 40 {
                    // thinking + answer + spinner + rule + composer + status + popup/queue fit the pane
                    assert!(t + a + 4 + extra <= rows, "{} rows, extra {}: {}+{}", rows, extra, t, a);
                }
            }
        }
        assert!(live_budget(50, 0, true).0 > live_budget(50, 0, false).0);
    }

    #[test]
    fn action_labels_name_what_is_running() {
        assert_eq!(action_label("write_file", r#"{"path":"notes.py"}"#), "editing notes.py");
        assert_eq!(action_label("run_shell", r#"{"command":"cargo  test"}"#), "running cargo test");
        assert_eq!(action_label("mcp__fs__read", "{}"), "plugin fs:read");
        assert_eq!(action_label("list_processes", "{}"), "list_processes");
    }

    fn test_app() -> App {
        App {
            session_id: "s".into(),
            mode: Mode::Autopilot,
            model: "deepseek/deepseek-v4.1-flash".into(),
            branch: "main".into(),
            cwd: "/srv/proj".into(),
            used: 7_500,
            max: 1_048_576,
            eyes: "off".into(),
            profile: None,
            pc_armed: false,
            skills: Vec::new(),
            plugins: Vec::new(),
            pinned_skill: None,
            usage: ui::UsageStats::default(),
            last_tps: Some(142.0),
            last_turn_ms: Some(14_200),
            think_expanded: false,
            last_thinking: String::new(),
            started: Instant::now(),
            stale_end: false,
            palette: complete::Palette::default(),
            composer: Composer::default(),
            queue: VecDeque::new(),
        }
    }

    fn skills_for_tests() -> Vec<SkillInfo> {
        vec![SkillInfo {
            name: "rust-review".into(),
            description: "Review Rust".into(),
            source: "user".into(),
            enabled: true,
        }]
    }

    /// Feed a string of plain characters through `apply_key`.
    fn type_str(c: &mut Composer, p: &mut complete::Palette, busy: bool, text: &str) {
        for ch in text.chars() {
            let a = apply_key(c, p, &[], KeyCode::Char(ch), KeyModifiers::NONE, busy);
            assert_eq!(a, KeyAction::None);
        }
    }

    #[test]
    fn busy_composer_edits_live_queues_on_enter_and_never_blocks_cancel() {
        let (mut c, mut p) = (Composer::default(), complete::Palette::default());
        let none = KeyModifiers::NONE;
        type_str(&mut c, &mut p, true, "fix teh");
        // Left / Backspace / Home / End / Right all work mid-turn.
        for code in [KeyCode::Left, KeyCode::Left] {
            apply_key(&mut c, &mut p, &[], code, none, true);
        }
        apply_key(&mut c, &mut p, &[], KeyCode::Backspace, none, true); // removes `t`
        type_str(&mut c, &mut p, true, "t");
        assert_eq!(c.text(), "fix teh");
        apply_key(&mut c, &mut p, &[], KeyCode::Home, none, true);
        assert_eq!(c.cursor, 0);
        apply_key(&mut c, &mut p, &[], KeyCode::End, none, true);
        assert_eq!(c.cursor, 7);
        apply_key(&mut c, &mut p, &[], KeyCode::Left, none, true);
        apply_key(&mut c, &mut p, &[], KeyCode::Right, none, true);
        assert_eq!(c.cursor, 7);

        // Esc and Ctrl+C cancel immediately and keep what the user typed.
        assert_eq!(apply_key(&mut c, &mut p, &[], KeyCode::Esc, none, true), KeyAction::Cancel);
        assert_eq!(apply_key(&mut c, &mut p, &[], KeyCode::Char('c'), KeyModifiers::CONTROL, true), KeyAction::Cancel);
        assert_eq!(c.text(), "fix teh", "busy cancel must not eat the draft");
        // Ctrl+D never quits mid-turn.
        assert_eq!(apply_key(&mut c, &mut p, &[], KeyCode::Char('d'), KeyModifiers::CONTROL, true), KeyAction::None);

        // Enter queues the text and clears the composer; blank Enter does nothing.
        assert_eq!(apply_key(&mut c, &mut p, &[], KeyCode::Enter, none, true), KeyAction::Submit("fix teh".into()));
        assert_eq!(c.text(), "");
        assert_eq!(apply_key(&mut c, &mut p, &[], KeyCode::Enter, none, true), KeyAction::None);

        // `/stop` typed while busy is a cancel, not a queued prompt.
        type_str(&mut c, &mut p, true, "/stop");
        assert_eq!(apply_key(&mut c, &mut p, &[], KeyCode::Enter, none, true), KeyAction::Cancel);

        // Idle keeps its old meaning: Esc / Ctrl+C clear the line, Ctrl+D quits.
        type_str(&mut c, &mut p, false, "draft");
        assert_eq!(apply_key(&mut c, &mut p, &[], KeyCode::Esc, none, false), KeyAction::None);
        assert_eq!(c.text(), "");
        assert_eq!(apply_key(&mut c, &mut p, &[], KeyCode::Char('d'), KeyModifiers::CONTROL, false), KeyAction::Quit);
    }

    #[test]
    fn slash_autocomplete_works_while_busy_but_esc_still_cancels() {
        let skills = skills_for_tests();
        let (mut c, mut p) = (Composer::default(), complete::Palette::default());
        let none = KeyModifiers::NONE;
        type_str(&mut c, &mut p, true, "/sk");
        // Down moves the selection, Tab fills `/skill ` — all without leaving the turn.
        assert_eq!(apply_key(&mut c, &mut p, &skills, KeyCode::Down, none, true), KeyAction::None);
        assert_eq!(apply_key(&mut c, &mut p, &skills, KeyCode::Tab, none, true), KeyAction::None);
        assert_eq!(c.text(), "/skill ");
        type_str(&mut c, &mut p, true, "rust");
        // Enter on the popup row runs the completed command → queued as the next prompt.
        assert_eq!(
            apply_key(&mut c, &mut p, &skills, KeyCode::Enter, none, true),
            KeyAction::Submit("/skill rust-review".into())
        );
        // Even with a popup open, Esc cancels the turn (it does not just close the popup).
        type_str(&mut c, &mut p, true, "/h");
        assert_eq!(apply_key(&mut c, &mut p, &skills, KeyCode::Esc, none, true), KeyAction::Cancel);
    }

    #[test]
    fn ctrl_t_toggles_thinking_idle_and_busy_in_sync_with_slash_think() {
        let (mut c, mut p) = (Composer::default(), complete::Palette::default());
        for busy in [false, true] {
            assert_eq!(
                apply_key(&mut c, &mut p, &[], KeyCode::Char('t'), KeyModifiers::CONTROL, busy),
                KeyAction::ToggleThink
            );
        }
        assert_eq!(c.text(), "", "Ctrl+T must not insert a character");

        // The idle path flips the same flag as `/think` and announces the new state.
        let mut app = test_app();
        let mut dock = Dock::default();
        let mut out: Vec<u8> = Vec::new();
        app.last_thinking = "step one\nstep two".into();
        assert!(!app.think_expanded);
        toggle_think(&mut app, &mut dock, &mut out).unwrap();
        assert!(app.think_expanded);
        let text = ui::plain(&String::from_utf8_lossy(&out));
        assert!(text.contains("thinking → expanded") && text.contains("step two"), "{}", text);
        toggle_think(&mut app, &mut dock, &mut out).unwrap();
        assert!(!app.think_expanded);
        assert!(ui::plain(&String::from_utf8_lossy(&out)).contains("thinking → collapsed"));

        // Expanded thinking shows more live rows, and the footer advertises the hotkey.
        let long = (0..40).map(|i| format!("t{}", i)).collect::<Vec<_>>().join("\n");
        let live = Live {
            reasoning: long,
            action: "thinking".into(),
            started: Some(Instant::now()),
            state: Some(RunState::Working),
            ..Default::default()
        };
        let collapsed = dock_view(&mut app, &live, 80, 50);
        app.think_expanded = true;
        let expanded = dock_view(&mut app, &live, 80, 50);
        assert!(expanded.rows.len() > collapsed.rows.len(), "{} vs {}", expanded.rows.len(), collapsed.rows.len());
        assert!(ui::plain(&expanded.rows.join("\n")).contains("esc stop · ^T thinking"));
    }

    #[test]
    fn busy_dock_repaints_typed_text_and_queue_without_a_working_placeholder() {
        let mut app = test_app();
        app.composer.set("next idea");
        app.queue.push_back("run the tests again".into());
        let live = Live {
            action: "editing notes.py".into(),
            started: Some(Instant::now()),
            state: Some(RunState::Working),
            ..Default::default()
        };
        for w in [120usize, 80, 50] {
            let v = dock_view(&mut app, &live, w, 40);
            let p: Vec<String> = v.rows.iter().map(|r| ui::plain(r)).collect();
            for r in &v.rows {
                assert!(console::measure_text_width(r) <= w, "{} cols: {:?}", w, ui::plain(r));
            }
            assert_eq!(p[v.cursor_row], "› next idea");
            assert_eq!(v.cursor_col, 11);
            assert!(!p.join("\n").contains("working…"), "no static working placeholder");
            // queued indicator → spinner → rule → composer, in that order
            assert!(p[v.cursor_row - 3].contains("queued next: run the tests again"), "{:?}", p);
            assert!(p[v.cursor_row - 2].contains("((◈ editing notes.py"));
        }
        // Empty busy composer hints how to queue.
        app.composer.take();
        let v = dock_view(&mut app, &live, 120, 40);
        assert!(ui::plain(&v.rows[v.cursor_row]).contains("Type to queue your next prompt"));
    }

    #[test]
    fn dock_layout_never_wraps_and_orders_rows_at_120_80_50_cols() {
        let long_think = (0..40).map(|i| format!("thinking line {}", i)).collect::<Vec<_>>().join("\n");
        for w in [120usize, 80, 50] {
            let mut app = test_app();
            // Idle with a slash popup open.
            let idle = Live::default();
            app.composer.set("/");
            let v = dock_view(&mut app, &idle, w, 40);
            let plain: Vec<String> = v.rows.iter().map(|r| ui::plain(r)).collect();
            for r in &v.rows {
                assert!(console::measure_text_width(r) <= w, "{} cols: {:?}", w, ui::plain(r));
                assert!(!r.contains('\n'));
            }
            // spinner row (blank) → rule → composer → popup → status bar (last, single line)
            assert_eq!(plain[v.cursor_row - 2].len(), 0, "idle spinner row is blank");
            assert_eq!(console::measure_text_width(&v.rows[v.cursor_row - 1]), w, "rule spans the full width");
            assert!(plain[v.cursor_row].starts_with("› /"));
            assert!(plain[v.cursor_row + 1].starts_with('▸'), "popup right under the composer");
            assert!(plain.last().unwrap().contains("ready"));
            assert_eq!((v.cursor_col, v.rows.len() - 1 > v.cursor_row), (3, true));

            // Running: rolling thinking tail + spinner strictly above the rule.
            let live = Live {
                reasoning: long_think.clone(),
                action: "editing notes.py".into(),
                started: Some(Instant::now()),
                state: Some(RunState::Working),
                ..Default::default()
            };
            app.composer.take();
            let v = dock_view(&mut app, &live, w, 40);
            let p: Vec<String> = v.rows.iter().map(|r| ui::plain(r)).collect();
            for r in &v.rows {
                assert!(console::measure_text_width(r) <= w);
            }
            let spin = p.iter().position(|l| l.contains("((◈ editing notes.py")).expect("spinner row");
            assert_eq!(spin + 1, v.cursor_row - 1, "spinner directly above the rule");
            assert!(p[..spin].iter().all(|l| l.starts_with('│')), "thinking tail above the spinner");
            assert!(p[..spin].len() <= 8, "rolling tail capped at 8 rows");
            assert!(p[v.cursor_row].starts_with("› Type to queue"), "{:?}", p[v.cursor_row]);
            assert!(p.last().unwrap().contains("working"));
        }
    }

    #[test]
    fn footer_keeps_mode_state_pc_armed_and_hotkey_hint_inside_the_term_width_at_120_80_50() {
        for w in [120usize, 80, 50] {
            for pc_armed in [false, true] {
                for state in [RunState::Ready, RunState::Working, RunState::Cancelling] {
                    let mut app = test_app();
                    app.pc_armed = pc_armed;
                    let live = Live {
                        action: "editing notes.py".into(),
                        started: Some(Instant::now()),
                        state: Some(state),
                        ..Default::default()
                    };
                    let v = dock_view(&mut app, &live, w, 40);
                    let footer = v.rows.last().unwrap();
                    assert!(console::measure_text_width(footer) <= w, "{} cols: {:?}", w, ui::plain(footer));
                    let p = ui::plain(footer);
                    let state_word = match state {
                        RunState::Ready => "ready",
                        RunState::Working => "working",
                        RunState::Cancelling => "cancelling",
                    };
                    assert!(p.contains("autopilot"), "{} cols pc={}: {:?}", w, pc_armed, p);
                    assert!(p.contains(state_word), "{} cols pc={}: {:?}", w, pc_armed, p);
                    if pc_armed {
                        assert!(p.contains("pc: ARMED"), "{} cols: {:?}", w, p);
                    }
                    // cwd, context % and elapsed win over the hotkey hint when space is short.
                    if w >= 80 || !pc_armed {
                        assert!(p.contains("1%") && p.contains("0.0s"), "{} cols pc={}: {:?}", w, pc_armed, p);
                    }
                    if w >= 80 {
                        assert!(p.contains(" · proj · ") || p.contains("/srv/proj · "), "{} cols pc={}: {:?}", w, pc_armed, p);
                    }
                    if w == 120 {
                        assert!(p.contains("esc stop · ^T thinking"), "{} cols pc={}: {:?}", w, pc_armed, p);
                    }
                }
            }
        }
        // Idle (no running turn): `ready` and the elapsed time of the last turn.
        let mut app = test_app();
        for w in [120usize, 80, 50] {
            let v = dock_view(&mut app, &Live::default(), w, 40);
            let footer = v.rows.last().unwrap();
            assert!(console::measure_text_width(footer) <= w, "{} cols: {:?}", w, ui::plain(footer));
            let p = ui::plain(footer);
            assert!(p.contains("autopilot") && p.contains("ready"), "{} cols: {:?}", w, p);
            assert!(p.contains("1%") && p.contains("14.2s"), "{} cols: {:?}", w, p);
            assert_eq!(p.contains("proj"), w >= 80, "{} cols: {:?}", w, p);
        }
    }

    fn key_ev(code: KeyCode, mods: KeyModifiers) -> Event {
        Event::Key(crossterm::event::KeyEvent::new(code, mods))
    }

    fn ev_start(id: &str, tool: &str, args: &str) -> DaemonEvent {
        DaemonEvent::ToolStarted { session_id: "s".into(), call_id: id.into(), tool: tool.into(), args: args.into() }
    }

    fn ev_fin(id: &str, success: bool, output: &str) -> DaemonEvent {
        DaemonEvent::ToolFinished { session_id: "s".into(), call_id: id.into(), success, output: output.into() }
    }

    /// Drive real `ToolStarted`/`ToolFinished` events through the same pending-map bookkeeping
    /// `run_turn` uses, and collect the Zone-1 rows the tool activity emits.
    fn drive_tool_events(events: &[DaemonEvent], w: usize) -> Vec<String> {
        let mut activity = ToolActivity::default();
        let mut pending: HashMap<String, (String, String)> = HashMap::new();
        let mut rows = Vec::new();
        for ev in events {
            match ev {
                DaemonEvent::ToolStarted { call_id, tool, args, .. } => {
                    pending.insert(call_id.clone(), (tool.clone(), args.clone()));
                }
                DaemonEvent::ToolFinished { call_id, success, output, .. } => {
                    let (tool, args) = pending.remove(call_id).unwrap_or_default();
                    rows.extend(activity.finished(&tool, &args, *success, output, w));
                }
                _ => {}
            }
        }
        rows.extend(activity.flush(w));
        rows
    }

    #[test]
    fn patches_print_their_own_diff_and_flush_the_group() {
        let patch = r#"{"path":"src/a.rs","old_string":"let x = 1;","new_string":"let x = 2;"}"#;
        let rows = drive_tool_events(
            &[
                ev_start("1", "read_file", r#"{"path":"src/a.rs"}"#),
                ev_fin("1", true, "ok"),
                ev_start("2", "patch_file", patch),
                ev_fin("2", true, "patched"),
                ev_start("3", "patch_file", patch),
                ev_fin("3", false, "old_string not found"),
            ],
            80,
        );
        let p: Vec<String> = rows.iter().map(|r| ui::plain(r)).collect();
        assert_eq!(
            p[..4],
            [
                "✓ Read src/a.rs".to_string(),
                format!("╭─ ✓ Edited src/a.rs +1 −1 {}", "─".repeat(53)),
                "│ - let x = 1;".into(),
                "│ + let x = 2;".into(),
            ]
        );
        assert!(p[5].starts_with("╭─ ✗ Failed src/a.rs ─") && p[6] == "╰─ old_string not found", "{p:?}");
        assert_eq!(p.len(), 7, "a failed patch shows no diff");
    }

    fn think(t: &str) -> DaemonEvent {
        DaemonEvent::ThinkingDelta { session_id: "s".into(), text: t.into() }
    }
    fn say(t: &str) -> DaemonEvent {
        DaemonEvent::AssistantDelta { session_id: "s".into(), text: t.into() }
    }

    #[test]
    fn event_bursts_coalesce_without_losing_text_or_order() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut want = (String::new(), String::new());
        for i in 0..1000 {
            want.0.push_str(&format!("t{i}—"));
            tx.send(think(&format!("t{i}—"))).unwrap();
        }
        for i in 0..1000 {
            want.1.push_str(&format!("a{i}✓"));
            tx.send(say(&format!("a{i}✓"))).unwrap();
        }
        tx.send(ev_start("1", "read_file", "{}")).unwrap();
        tx.send(say("after")).unwrap();
        tx.send(DaemonEvent::TurnComplete { session_id: "s".into(), steps: 1 }).unwrap();
        tx.send(think("next turn")).unwrap();

        let (mut got, mut order, mut batches) = ((String::new(), String::new()), Vec::new(), 0);
        'all: loop {
            let mut inbox = VecDeque::new();
            let first = rx.try_recv().unwrap();
            fill_inbox(&mut inbox, first, &mut rx);
            batches += 1;
            assert!(inbox.len() <= 4, "a burst collapses to a few events: {}", inbox.len());
            for ev in inbox {
                match ev {
                    DaemonEvent::ThinkingDelta { text, .. } => got.0.push_str(&text),
                    DaemonEvent::AssistantDelta { text, .. } if order.is_empty() => got.1.push_str(&text),
                    DaemonEvent::AssistantDelta { text, .. } => order.push(text),
                    DaemonEvent::ToolStarted { .. } => order.push("tool".into()),
                    DaemonEvent::TurnComplete { .. } => break 'all,
                    other => panic!("{other:?}"),
                }
            }
        }
        assert_eq!(got, want);
        assert_eq!(order, ["tool", "after"]);
        assert_eq!(batches, 2003usize.div_ceil(MAX_BATCH), "input is polled between bounded batches");
        assert!(matches!(rx.try_recv(), Ok(DaemonEvent::ThinkingDelta { .. })), "later events stay queued");
    }

    #[test]
    fn frames_are_throttled_but_input_is_immediate() {
        let mut p = FramePacer::default();
        let t0 = Instant::now();
        assert!(p.due(t0), "first frame");
        p.drawn(t0);
        // A steady stream of deltas for one second: ~30 frames, not one per delta.
        let mut frames = 0;
        for ms in 1..=1000 {
            let now = t0 + Duration::from_millis(ms);
            p.mark();
            if p.due(now) {
                frames += 1;
                p.drawn(now);
            }
        }
        assert_eq!(frames, 1000 / FRAME.as_millis() as usize);
        // Quiet: only the clock ticks, and waiting never delays a key by more than INPUT_POLL.
        let t1 = t0 + Duration::from_secs(5);
        p.drawn(t1);
        assert!(!p.due(t1 + FRAME) && p.due(t1 + TICK));
        assert_eq!(p.wait(t1), INPUT_POLL);
        p.urgent();
        assert!(p.due(t1) && p.wait(t1).is_zero());
    }

    #[test]
    fn consecutive_successes_group_into_one_row_and_a_category_change_flushes() {
        let rows = drive_tool_events(
            &[
                ev_start("1", "read_file", r#"{"path":"src/a.rs"}"#),
                ev_start("2", "read_file", r#"{"path":"src/b.rs"}"#),
                ev_fin("1", true, "ok"),
                ev_fin("2", true, "ok"),
                ev_start("3", "run_shell", r#"{"command":"cargo test"}"#),
                ev_fin("3", true, "exit=0\nok"),
            ],
            80,
        );
        let p: Vec<String> = rows.iter().map(|r| ui::plain(r)).collect();
        assert_eq!(p.len(), 2, "{:?}", p);
        assert!(p[0].contains("✓ Read") && p[0].contains("2 files"), "{}", p[0]);
        assert!(p[1].contains("✓ Ran") && p[1].contains("cargo test"), "{}", p[1]);
    }

    #[test]
    fn failures_are_separate_rows_with_exit_status_and_stderr_detail() {
        let rows = drive_tool_events(
            &[
                ev_start("1", "read_file", r#"{"path":"src/a.rs"}"#),
                ev_fin("1", true, "ok"),
                ev_start("2", "run_shell", r#"{"command":"cargo test"}"#),
                ev_fin("2", false, "exit=1\nstdout: running\nstderr:\nboom: 3 tests failed"),
                ev_start("3", "read_file", r#"{"path":"src/b.rs"}"#),
                ev_fin("3", true, "ok"),
            ],
            80,
        );
        let p: Vec<String> = rows.iter().map(|r| ui::plain(r)).collect();
        // The pending success group flushes before the failure; the failure is its own red
        // rows (header with exit status + first stderr line); the later success starts a NEW
        // group instead of merging across the failure.
        assert_eq!(p.len(), 4, "{:?}", p);
        assert!(p[0].contains("✓ Read") && p[0].contains("src/a.rs"), "{}", p[0]);
        assert!(p[1].contains("✗ Failed cargo test") && p[1].contains("exit 1"), "{}", p[1]);
        assert!(p[2].contains("boom: 3 tests failed"), "{}", p[2]);
        assert!(p[3].contains("✓ Read") && p[3].contains("src/b.rs"), "{}", p[3]);
        // Failure rows are red, success rows are not.
        assert!(rows[1].contains("\x1b[") && rows[2].contains("\x1b["), "failure rows must be painted");
        assert!(!rows[0].contains("\x1b[38;2;242;97;87m"), "success row must not be coral");
    }

    #[test]
    fn guard_rejections_read_as_blocked() {
        let out = "[kennari guard] BLOCKED: `ls` already ran 2 times";
        let rows = drive_tool_events(&[ev_start("1", "run_shell", r#"{"command":"ls"}"#), ev_fin("1", false, out)], 80);
        let p: Vec<String> = rows.iter().map(|r| ui::plain(r)).collect();
        assert!(p[0].starts_with("╭─ ✗ Blocked ls ─") && p[1] == format!("╰─ {out}"), "{p:?}");
    }

    #[test]
    fn search_query_is_retained_as_the_grouped_target() {
        let rows = drive_tool_events(
            &[ev_start("1", "search_files", r#"{"pattern":"TODO","path":"src"}"#), ev_fin("1", true, "3 matches")],
            80,
        );
        assert_eq!(rows.len(), 1, "{:?}", rows.iter().map(|r| ui::plain(r)).collect::<Vec<_>>());
        let p = ui::plain(&rows[0]);
        assert!(p.contains("✓ Explored") && p.contains("TODO"), "{}", p);
        assert!(!p.contains("src"), "the query, not the path, is the shown target: {}", p);
    }

    #[test]
    fn other_category_tools_never_merge_and_each_gets_its_own_row() {
        let rows = drive_tool_events(
            &[
                ev_start("1", "mcp__fs__read", r#"{"path":"x"}"#),
                ev_fin("1", true, "ok"),
                ev_start("2", "mcp__fs__write", r#"{"path":"y"}"#),
                ev_fin("2", true, "ok"),
            ],
            80,
        );
        let p: Vec<String> = rows.iter().map(|r| ui::plain(r)).collect();
        assert_eq!(p.len(), 2, "{:?}", p);
        assert!(p[0].contains("mcp__fs__read") && p[0].contains('x'), "{}", p[0]);
        assert!(p[1].contains("mcp__fs__write") && p[1].contains('y'), "{}", p[1]);
    }

    #[test]
    fn failure_without_stderr_section_still_shows_exit_status_and_output() {
        let rows = drive_tool_events(&[ev_start("1", "run_shell", r#"{"command":"make"}"#), ev_fin("1", false, "exit=2")], 80);
        let p: Vec<String> = rows.iter().map(|r| ui::plain(r)).collect();
        assert_eq!(p.len(), 2, "{:?}", p);
        assert!(p[0].contains("✗ Failed make") && p[0].contains("exit 2"), "{}", p[0]);
        assert!(p[1].contains("exit=2"), "{}", p[1]);
    }

    #[test]
    fn bracketed_paste_is_enabled_on_raw_entry_and_disabled_on_every_exit_path() {
        let mut on: Vec<u8> = Vec::new();
        enable_bracketed_paste(&mut on).unwrap();
        assert_eq!(on, b"\x1b[?2004h", "raw-mode entry advertises bracketed paste");
        let mut off: Vec<u8> = Vec::new();
        disable_bracketed_paste(&mut off).unwrap();
        assert_eq!(off, b"\x1b[?2004l", "raw-mode exit (Drop guard) disables it");
        // Panic hook and SIGTERM/SIGHUP write the same disable sequence plus the SGR reset.
        assert_eq!(recovery_bytes(), b"\x1b[?2004l\x1b[0m\r\n");
    }

    #[test]
    fn paste_event_inserts_the_full_string_verbatim_and_never_submits() {
        let (mut c, mut p) = (Composer::default(), complete::Palette::default());
        let pasted = "first line\nsecond line with --flags and /slashes".to_string();
        // Idle and busy both take the whole paste as text; neither submits it.
        for busy in [false, true] {
            c.take();
            assert_eq!(
                apply_event(&mut c, &mut p, &[], &Event::Paste(pasted.clone()), busy),
                KeyAction::None,
                "paste must never submit (busy={busy})"
            );
            assert_eq!(c.text(), pasted, "full string inserted verbatim");
        }
        assert_eq!(c.cursor, pasted.chars().count());
        // A paste inserts at the cursor, not only at the end.
        c.cursor = 5;
        assert_eq!(apply_event(&mut c, &mut p, &[], &Event::Paste("XX".into()), false), KeyAction::None);
        assert_eq!(c.text(), "firstXX line\nsecond line with --flags and /slashes");
        // Only an explicit Enter afterwards submits the pasted text.
        let a = apply_event(&mut c, &mut p, &[], &key_ev(KeyCode::Enter, KeyModifiers::NONE), false);
        assert_eq!(a, KeyAction::Submit("firstXX line\nsecond line with --flags and /slashes".into()));
        // Key releases stay no-ops through the shared event path.
        let mut rel = crossterm::event::KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
        rel.kind = KeyEventKind::Release;
        assert_eq!(apply_event(&mut c, &mut p, &[], &Event::Key(rel), false), KeyAction::None);
        assert_eq!(c.text(), "");
    }

    #[test]
    fn busy_cancel_clears_queue_and_submit_after_cancel_request_is_dropped() {
        let mut q: VecDeque<String> = VecDeque::new();
        // A normal Enter while busy queues the prompt and does not request a cancel.
        assert!(!busy_queue_update(&mut q, false, &KeyAction::Submit("one".into())));
        assert_eq!(q.len(), 1);
        // Esc / Ctrl+C (KeyAction::Cancel) clears the queue and asks for the daemon cancel once.
        assert!(busy_queue_update(&mut q, false, &KeyAction::Cancel));
        assert!(q.is_empty(), "Esc/Ctrl+C cancel drops queued prompts");
        // A prompt typed AFTER the cancel request must not survive either.
        assert!(!busy_queue_update(&mut q, true, &KeyAction::Submit("two".into())));
        assert!(q.is_empty(), "submit after a cancel request clears instead of queueing");
        // A second cancel while already cancelling must not re-send CancelTurn.
        assert!(!busy_queue_update(&mut q, true, &KeyAction::Cancel));
        // Unrelated actions leave the queue untouched.
        let mut q: VecDeque<String> = VecDeque::from(["keep".to_string()]);
        assert!(!busy_queue_update(&mut q, false, &KeyAction::None));
        assert!(!busy_queue_update(&mut q, false, &KeyAction::ToggleThink));
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn queue_releases_only_after_a_normal_turn_complete() {
        // A normal TurnComplete dequeues exactly one queued prompt.
        let mut q: VecDeque<String> = VecDeque::from(["a".to_string(), "b".to_string()]);
        assert_eq!(queue_after_turn(&mut q, TurnEnd::Complete).as_deref(), Some("a"));
        assert_eq!(queue_after_turn(&mut q, TurnEnd::Complete).as_deref(), Some("b"));
        assert_eq!(queue_after_turn(&mut q, TurnEnd::Complete), None);
        // Server-side TurnCancelled (no local Esc) drops everything left in the queue.
        let mut q: VecDeque<String> = VecDeque::from(["a".to_string()]);
        assert_eq!(queue_after_turn(&mut q, TurnEnd::Cancelled), None);
        assert!(q.is_empty(), "server cancellation clears the queue");
        // Forced reset (the 2s cancel safety timer) drops everything.
        let mut q: VecDeque<String> = VecDeque::from(["a".to_string()]);
        assert_eq!(queue_after_turn(&mut q, TurnEnd::Forced), None);
        assert!(q.is_empty(), "forced reset clears the queue");
        // Error / daemon disconnect drops everything.
        let mut q: VecDeque<String> = VecDeque::from(["a".to_string()]);
        assert_eq!(queue_after_turn(&mut q, TurnEnd::Failed), None);
        assert!(q.is_empty(), "error/disconnect clears the queue");
    }
}
