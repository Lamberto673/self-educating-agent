//! Dynamic-`cwd` workspace tools for Kennari.
//!
//! Every tool takes the session `cwd` explicitly, so the daemon can drive a session rooted at any
//! directory — a git repo or a plain empty folder. Tools run server-side inside the daemon.

use crate::supervisor;
use crate::desktop;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

/// Result of a single tool invocation.
#[derive(Debug, Clone)]
pub struct ToolOutcome {
    pub success: bool,
    pub output: String,
}

impl ToolOutcome {
    fn ok(output: impl Into<String>) -> Self {
        Self {
            success: true,
            output: output.into(),
        }
    }
    fn err(output: impl Into<String>) -> Self {
        Self {
            success: false,
            output: output.into(),
        }
    }
}

/// Resolve a user-supplied relative path against the session `cwd`, rejecting escapes.
fn resolve(cwd: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() {
        return Ok(cwd.to_path_buf());
    }
    let p = Path::new(rel);
    if p.is_absolute() || rel.starts_with('~') {
        return Err(format!("path '{}' must be relative to the session cwd", rel));
    }
    if p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(format!("path '{}' must stay within the session cwd", rel));
    }
    Ok(cwd.join(p))
}

/// Environment variable with extra directories `read_file` may read from (colon-separated,
/// absolute). They are read-only: every other tool stays inside the session cwd.
pub const EXTRA_READ_ROOTS_ENV: &str = "KENNARI_EXTRA_READ_ROOTS";

/// The usable (existing, absolute) extra read roots, canonicalized.
pub fn extra_read_roots() -> Vec<PathBuf> {
    parse_read_roots(&std::env::var(EXTRA_READ_ROOTS_ENV).unwrap_or_default())
}

fn parse_read_roots(raw: &str) -> Vec<PathBuf> {
    raw.split(':')
        .map(str::trim)
        .filter(|p| Path::new(p).is_absolute())
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .collect()
}

/// Resolve a path to read: relative to `cwd` or absolute, `..` allowed. The check runs on the
/// canonical path, so neither `..` nor a symlink can leave `cwd` and the extra roots.
fn resolve_read(cwd: &Path, extra_roots: &[PathBuf], raw: &str) -> Result<PathBuf, String> {
    if raw.starts_with('~') {
        return Err(format!("path '{}': `~` is not expanded; use an absolute path", raw));
    }
    let real = std::fs::canonicalize(cwd.join(raw)).map_err(|e| e.to_string())?;
    let root = std::fs::canonicalize(cwd).map_err(|e| e.to_string())?;
    if real.starts_with(&root) || extra_roots.iter().any(|r| real.starts_with(r)) {
        Ok(real)
    } else {
        Err(format!(
            "path '{}' is outside the session cwd and {}",
            raw, EXTRA_READ_ROOTS_ENV
        ))
    }
}

/// Resolve a path to write: [`resolve`] plus a symlink check, so a link inside `cwd` cannot
/// redirect a write elsewhere. The file and its parent directories may not exist yet.
fn resolve_write(cwd: &Path, rel: &str) -> Result<PathBuf, String> {
    let path = resolve(cwd, rel)?;
    let root = std::fs::canonicalize(cwd).map_err(|e| e.to_string())?;
    let existing = path
        .ancestors()
        .find(|p| p.symlink_metadata().is_ok())
        .ok_or_else(|| format!("path '{}' cannot be resolved", rel))?;
    // A dangling symlink fails here, which is right: writing through it would create its target.
    let real = std::fs::canonicalize(existing).map_err(|e| format!("path '{}': {}", rel, e))?;
    if real.starts_with(&root) {
        Ok(path)
    } else {
        Err(format!("path '{}' links outside the session cwd; writes must stay within it", rel))
    }
}

async fn list_dir(cwd: &Path, rel: &str) -> ToolOutcome {
    let dir = match resolve(cwd, rel) {
        Ok(d) => d,
        Err(e) => return ToolOutcome::err(e),
    };
    match tokio::fs::read_dir(&dir).await {
        Ok(mut rd) => {
            let mut names: Vec<String> = Vec::new();
            while let Ok(Some(entry)) = rd.next_entry().await {
                let name = entry.file_name().to_string_lossy().to_string();
                let is_dir = entry.file_type().await.map(|t| t.is_dir()).unwrap_or(false);
                names.push(if is_dir { format!("{}/", name) } else { name });
            }
            names.sort();
            ToolOutcome::ok(names.join("\n"))
        }
        Err(e) => ToolOutcome::err(format!("{}: {}", dir.display(), e)),
    }
}

async fn search_files(cwd: &Path, pattern: &str, rel: &str) -> ToolOutcome {
    let needle = pattern.to_lowercase();
    let base = match resolve(cwd, rel) {
        Ok(b) => b,
        Err(e) => return ToolOutcome::err(e),
    };
    let mut hits: Vec<String> = Vec::new();
    let mut stack: Vec<PathBuf> = vec![base];
    'walk: while let Some(dir) = stack.pop() {
        let mut rd = match tokio::fs::read_dir(&dir).await {
            Ok(r) => r,
            Err(_) => continue,
        };
        while let Ok(Some(entry)) = rd.next_entry().await {
            let ft = match entry.file_type().await {
                Ok(f) => f,
                Err(_) => continue,
            };
            let name = entry.file_name().to_string_lossy().to_string();
            if ft.is_dir() {
                if matches!(name.as_str(), ".git" | "target" | "node_modules" | ".hermes") {
                    continue;
                }
                stack.push(entry.path());
            } else if ft.is_file() {
                if let Ok(content) = tokio::fs::read_to_string(entry.path()).await {
                    let pb = entry.path();
                    let relp = pb
                        .strip_prefix(cwd)
                        .unwrap_or(&pb)
                        .to_string_lossy()
                        .to_string();
                    for (i, line) in content.lines().enumerate() {
                        if line.to_lowercase().contains(&needle) {
                            hits.push(format!("{}:{}: {}", relp, i + 1, line.trim()));
                            if hits.len() >= 200 {
                                break 'walk;
                            }
                        }
                    }
                }
            }
        }
    }
    if hits.is_empty() {
        ToolOutcome::ok(format!("no matches for {:?}", pattern))
    } else {
        ToolOutcome::ok(hits.join("\n"))
    }
}

/// Default number of lines `read_file` returns when `limit` is omitted.
pub const READ_DEFAULT_LIMIT: usize = 400;
/// Upper clamp for `read_file`'s `limit`.
pub const READ_MAX_LIMIT: usize = 2000;
/// Cap on the returned body (numbered lines), applied after line selection; ends on a whole line.
pub const READ_MAX_BYTES: usize = 16_384;
/// Cap on one displayed line.
pub const READ_MAX_LINE_BYTES: usize = 2000;
/// `read_file` refuses files larger than this.
pub const READ_MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// How much of the file the binary (NUL byte) check looks at.
const READ_BINARY_PROBE: usize = 8 * 1024;

const READ_RANGE_ERR: &str = "invalid range: offset must be ≥ 1 and limit 1..=2000";

/// Human-readable size: `512 B`, `38.2 KB`, `3.0 MiB`.
fn fmt_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Parse an optional positive integer argument. `Ok(None)` when absent or null, `Err` when it is
/// present but not a non-negative integer (strings, floats, negatives).
fn opt_uint(args: &Value, key: &str) -> Result<Option<u64>, ()> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or(()),
    }
}

/// Validate `offset` / `limit` (spec §1.1): offset ≥ 1 (default 1), limit 1..=∞ clamped to
/// `READ_MAX_LIMIT` (default `READ_DEFAULT_LIMIT`).
fn read_range(args: &Value) -> Result<(usize, usize), String> {
    let err = || READ_RANGE_ERR.to_string();
    let offset = opt_uint(args, "offset").map_err(|_| err())?.unwrap_or(1);
    let limit = opt_uint(args, "limit").map_err(|_| err())?.unwrap_or(READ_DEFAULT_LIMIT as u64);
    if offset < 1 || limit < 1 {
        return Err(err());
    }
    let offset = usize::try_from(offset).unwrap_or(usize::MAX);
    let limit = usize::try_from(limit).unwrap_or(usize::MAX).min(READ_MAX_LIMIT);
    Ok((offset, limit))
}

/// Render the ranged view of `bytes` (spec §1.3–1.4). Pure, so it is testable without the FS.
fn render_read(display: &str, bytes: &[u8], offset: usize, limit: usize) -> ToolOutcome {
    let size = fmt_size(bytes.len() as u64);
    if bytes.is_empty() {
        return ToolOutcome::ok(format!("[read_file {} · empty file]", display));
    }
    if bytes[..bytes.len().min(READ_BINARY_PROBE)].contains(&0) {
        return ToolOutcome::err(format!("{} looks binary ({}); not read", display, size));
    }
    let lossy = std::str::from_utf8(bytes).is_err();
    let text = String::from_utf8_lossy(bytes);

    let mut total = 0usize;
    let mut body = String::new();
    let mut last = 0usize; // last line number included in `body`
    let mut capped = false;
    for (i, raw) in text.split_inclusive('\n').enumerate() {
        let n = i + 1;
        total = n;
        if n < offset || capped || n >= offset.saturating_add(limit) {
            continue;
        }
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let shown = if line.len() > READ_MAX_LINE_BYTES {
            format!(
                "{}… [line truncated, {} bytes]",
                &line[..line.floor_char_boundary(READ_MAX_LINE_BYTES)],
                line.len()
            )
        } else {
            line.to_string()
        };
        let entry = format!("{:>6}\t{}\n", n, shown);
        if last != 0 && body.len() + entry.len() > READ_MAX_BYTES {
            capped = true;
            continue;
        }
        body.push_str(&entry);
        last = n;
    }

    if offset > total {
        return ToolOutcome::err(format!(
            "offset {} is past the end of {} ({} lines)",
            offset, display, total
        ));
    }
    let mut out = format!(
        "[read_file {} · lines {}–{} of {} · {}{}]\n",
        display,
        offset,
        last,
        total,
        size,
        if lossy { " · non-UTF-8, lossy" } else { "" }
    );
    out.push_str(&body);
    if last < total {
        out.push_str(&format!("[more: offset={}]", last + 1));
    } else if out.ends_with('\n') {
        out.pop();
    }
    ToolOutcome::ok(out)
}

async fn read_file(cwd: &Path, extra_roots: &[PathBuf], args: &Value) -> ToolOutcome {
    let rel = args.get("path").and_then(Value::as_str).unwrap_or("");
    let path = match resolve_read(cwd, extra_roots, rel) {
        Ok(p) => p,
        Err(e) => return ToolOutcome::err(e),
    };
    let (offset, limit) = match read_range(args) {
        Ok(r) => r,
        Err(e) => return ToolOutcome::err(e),
    };
    match tokio::fs::metadata(&path).await {
        Ok(m) if m.is_file() && m.len() > READ_MAX_FILE_BYTES => {
            return ToolOutcome::err(format!(
                "file is {}; larger than 32 MiB — use search_files or run_shell with head/grep",
                fmt_size(m.len())
            ));
        }
        // A FIFO or device could block or never end.
        Ok(m) if !m.is_file() && !m.is_dir() => {
            return ToolOutcome::err(format!("{} is not a regular file", rel));
        }
        Ok(_) => {}
        Err(e) => return ToolOutcome::err(e.to_string()),
    }
    match tokio::fs::read(&path).await {
        Ok(bytes) => render_read(rel, &bytes, offset, limit),
        Err(e) => ToolOutcome::err(e.to_string()),
    }
}

async fn write_file(cwd: &Path, rel: &str, content: &str) -> ToolOutcome {
    let path = match resolve_write(cwd, rel) {
        Ok(p) => p,
        Err(e) => return ToolOutcome::err(e),
    };
    if let Some(parent) = path.parent() {
        if let Err(e) = tokio::fs::create_dir_all(parent).await {
            return ToolOutcome::err(e.to_string());
        }
    }
    match tokio::fs::write(&path, content).await {
        Ok(()) => ToolOutcome::ok(format!("wrote {}", path.display())),
        Err(e) => ToolOutcome::err(e.to_string()),
    }
}

async fn patch_file(cwd: &Path, rel: &str, old: &str, new: &str) -> ToolOutcome {
    let path = match resolve_write(cwd, rel) {
        Ok(p) => p,
        Err(e) => return ToolOutcome::err(e),
    };
    let content = match tokio::fs::read_to_string(&path).await {
        Ok(c) => c,
        Err(e) => return ToolOutcome::err(e.to_string()),
    };
    match content.matches(old).count() {
        1 => match tokio::fs::write(&path, content.replacen(old, new, 1)).await {
            Ok(()) => ToolOutcome::ok(format!("patched {}", path.display())),
            Err(e) => ToolOutcome::err(e.to_string()),
        },
        0 => ToolOutcome::err("old_string not found"),
        n => ToolOutcome::err(format!(
            "old_string matches {} times; add context to make it unique",
            n
        )),
    }
}

/// Default foreground `run_shell` timeout in seconds when `KENNARI_SHELL_TIMEOUT_S` is unset or
/// invalid.
pub const DEFAULT_SHELL_TIMEOUT_S: u64 = 120;
/// Largest accepted `KENNARI_SHELL_TIMEOUT_S` value (30 days) so `Instant::now() + timeout`
/// can never overflow.
const MAX_SHELL_TIMEOUT_S: u64 = 30 * 24 * 60 * 60;

/// Parse `KENNARI_SHELL_TIMEOUT_S` (whole seconds, 1..=30 days); anything else → default 120 s.
fn parse_shell_timeout(raw: Option<String>) -> Duration {
    match raw
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&s| s > 0 && s <= MAX_SHELL_TIMEOUT_S)
    {
        Some(s) => Duration::from_secs(s),
        None => Duration::from_secs(DEFAULT_SHELL_TIMEOUT_S),
    }
}

/// The configured foreground shell timeout (`KENNARI_SHELL_TIMEOUT_S`, default 120 s).
fn shell_timeout_from_env() -> Duration {
    parse_shell_timeout(std::env::var("KENNARI_SHELL_TIMEOUT_S").ok())
}

async fn run_shell(
    cwd: &Path,
    command: &str,
    sub_cwd: Option<&str>,
    cancel: Option<&CancellationToken>,
) -> ToolOutcome {
    run_shell_with_timeout(cwd, command, sub_cwd, cancel, shell_timeout_from_env()).await
}

/// How the foreground shell ended: exited on its own, was cancelled, or hit the deadline.
enum ShellEnd {
    Exited(std::io::Result<std::process::ExitStatus>),
    Cancelled,
    TimedOut,
}

/// Grace period for the pipe collectors after the process group was killed — a descendant that
/// escaped the group (`setsid`) may still hold the pipes open, so collectors get a bounded
/// shutdown, never an unbounded wait.
const COLLECTOR_GRACE: Duration = Duration::from_millis(500);

/// Foreground `run_shell` with an explicit timeout (the env-configured value is applied by
/// [`run_shell`]; tests pass their own).
///
/// The WHOLE call is bounded by `timeout` — waiting for the shell AND draining its
/// stdout/stderr: the shell can exit early while a descendant keeps the pipes open, which would
/// otherwise hang the collectors forever. On the deadline the child's entire process group gets
/// `SIGTERM` then `SIGKILL`, and whatever output was captured so far is returned (partial
/// bytes included). On cancel the group is killed the same way and no output is reported.
async fn run_shell_with_timeout(
    cwd: &Path,
    command: &str,
    sub_cwd: Option<&str>,
    cancel: Option<&CancellationToken>,
    timeout: Duration,
) -> ToolOutcome {
    let workdir = match sub_cwd {
        Some(c) if !c.is_empty() => match resolve(cwd, c) {
            Ok(d) => d,
            Err(e) => return ToolOutcome::err(e),
        },
        _ => cwd.to_path_buf(),
    };
    // A standalone dev server would block the turn until timeout — detach it instead.
    if supervisor::is_background_command(command) {
        let (_, report) = supervisor::run_background(&workdir.to_string_lossy(), command).await;
        return ToolOutcome::ok(report);
    }
    // Own process group so a cancel AND a timeout reach the shell AND everything it spawned.
    let mut child = match Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(&workdir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return ToolOutcome::err(e.to_string()),
    };
    let pid = child.id();
    // Shared buffers: partial bytes (even without a trailing newline) survive an aborted
    // collector, so a killed run still reports the output captured so far.
    let out_buf = Arc::new(Mutex::new(String::new()));
    let err_buf = Arc::new(Mutex::new(String::new()));
    let mut out_task = tokio::spawn(pump_pipe(child.stdout.take(), out_buf.clone()));
    let mut err_task = tokio::spawn(pump_pipe(child.stderr.take(), err_buf.clone()));

    let never = CancellationToken::new();
    let token = cancel.unwrap_or(&never);
    let deadline = tokio::time::Instant::now() + timeout;

    // Phase 1: wait for the shell itself (or a cancel) — bounded by the deadline.
    let end = tokio::time::timeout_at(deadline, async {
        tokio::select! {
            s = child.wait() => ShellEnd::Exited(s),
            _ = token.cancelled() => ShellEnd::Cancelled,
        }
    })
    .await
    .unwrap_or(ShellEnd::TimedOut);

    if matches!(&end, ShellEnd::Cancelled) {
        kill_process_group(&mut child, pid).await;
        out_task.abort();
        err_task.abort();
        return ToolOutcome::err("cancelled: foreground command killed");
    }

    let killed = matches!(&end, ShellEnd::TimedOut);
    if killed {
        kill_process_group(&mut child, pid).await;
    }

    // The shell can exit while descendants retain its pipes. Race the drain against both
    // cancellation and the original deadline, tracking each completed task exactly once.
    let (mut out_done, mut err_done) = (false, false);
    let mut timed_out = killed;
    while !timed_out && !(out_done && err_done) {
        tokio::select! {
            _ = token.cancelled() => {
                kill_process_group(&mut child, pid).await;
                out_task.abort();
                err_task.abort();
                return ToolOutcome::err("cancelled: foreground command killed");
            }
            _ = tokio::time::sleep_until(deadline) => timed_out = true,
            _ = &mut out_task, if !out_done => out_done = true,
            _ = &mut err_task, if !err_done => err_done = true,
        }
    }
    if timed_out {
        if !killed {
            kill_process_group(&mut child, pid).await;
        }
        let grace = tokio::time::Instant::now() + COLLECTOR_GRACE;
        while !(out_done && err_done) {
            tokio::select! {
                _ = tokio::time::sleep_until(grace) => break,
                _ = &mut out_task, if !out_done => out_done = true,
                _ = &mut err_task, if !err_done => err_done = true,
            }
        }
        out_task.abort();
        err_task.abort();
    }

    let out = std::mem::take(&mut *out_buf.lock().unwrap());
    let err = std::mem::take(&mut *err_buf.lock().unwrap());
    let code = match &end {
        ShellEnd::Exited(s) => s.as_ref().ok().and_then(|st| st.code()).unwrap_or(-1),
        _ => -1,
    };

    let mut output = String::new();
    if timed_out {
        output.push_str(&format!(
            "timed out after {}; sent SIGTERM then SIGKILL to process group -{} (pid {})\n",
            fmt_timeout(timeout),
            pid.unwrap_or(0),
            pid.unwrap_or(0)
        ));
        output.push_str(
            "Long-running dev servers (npm run dev, vite, http.server, etc.) must be started detached: \
             nohup <command> > /tmp/app.log 2>&1 & (or use run_background).\n",
        );
    }
    output.push_str(&format!("exit={}\nstdout:\n{}\nstderr:\n{}", code, out, err));
    ToolOutcome {
        success: !timed_out && code == 0,
        output,
    }
}

/// Kill a foreground child's whole process group: `SIGTERM`, a short grace period, then `SIGKILL`.
async fn kill_process_group(child: &mut tokio::process::Child, pid: Option<u32>) {
    if let Some(pid) = pid {
        // SAFETY: plain signal delivery to the process group we created with `process_group(0)`.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGTERM);
        }
        if tokio::time::timeout(Duration::from_millis(250), child.wait()).await.is_ok() {
            // Leader is gone; sweep stragglers that ignored TERM in the same group.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
            return;
        }
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
}

/// Read a child pipe to EOF into a shared buffer, preserving partial bytes (no newline needed).
async fn pump_pipe(pipe: Option<impl tokio::io::AsyncRead + Unpin>, buf: Arc<Mutex<String>>) {
    let Some(mut pipe) = pipe else {
        return;
    };
    let mut chunk = [0u8; 8192];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.lock().unwrap().push_str(&String::from_utf8_lossy(&chunk[..n])),
        }
    }
}

/// Render a timeout compactly ("120s", "800ms").
fn fmt_timeout(d: Duration) -> String {
    if d.as_secs() > 0 {
        format!("{}s", d.as_secs())
    } else {
        format!("{}ms", d.as_millis())
    }
}

/// Execute a tool by name against the session `cwd`. Unknown tools fail cleanly.
pub async fn execute_tool(cwd: &Path, tool: &str, args: &Value) -> ToolOutcome {
    execute_inner(cwd, tool, args, None).await
}

/// Like [`execute_tool`], but aborts promptly when `cancel` fires: foreground shell commands have
/// their whole process group killed (`SIGTERM` → `SIGKILL`); every other tool is simply abandoned.
pub async fn execute_tool_cancellable(
    cwd: &Path,
    tool: &str,
    args: &Value,
    cancel: &CancellationToken,
) -> ToolOutcome {
    if tool == "run_shell" {
        return execute_inner(cwd, tool, args, Some(cancel)).await;
    }
    tokio::select! {
        o = execute_inner(cwd, tool, args, Some(cancel)) => o,
        _ = cancel.cancelled() => ToolOutcome::err("cancelled"),
    }
}

async fn execute_inner(
    cwd: &Path,
    tool: &str,
    args: &Value,
    cancel: Option<&CancellationToken>,
) -> ToolOutcome {
    let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("");
    match tool {
        "list_dir" => list_dir(cwd, s("path")).await,
        "search_files" => search_files(cwd, s("pattern"), s("path")).await,
        "read_file" => read_file(cwd, &extra_read_roots(), args).await,
        "write_file" => write_file(cwd, s("path"), s("content")).await,
        "patch_file" => patch_file(cwd, s("path"), s("old_string"), s("new_string")).await,
        "run_shell" => {
            run_shell(cwd, s("command"), args.get("cwd").and_then(Value::as_str), cancel).await
        }
        "run_background" => {
            let sub = args.get("cwd").and_then(Value::as_str);
            let workdir = match sub {
                Some(c) if !c.is_empty() => match resolve(cwd, c) {
                    Ok(d) => d,
                    Err(e) => return ToolOutcome::err(e),
                },
                _ => cwd.to_path_buf(),
            };
            let (_, report) =
                supervisor::run_background(&workdir.to_string_lossy(), s("command")).await;
            ToolOutcome::ok(report)
        }
        "list_processes" => {
            let ps = supervisor::list_processes();
            if ps.is_empty() {
                ToolOutcome::ok("no background processes running")
            } else {
                let mut o = String::new();
                for p in ps {
                    o.push_str(&format!(
                        "{}  pid {}  {}\n    cwd {}\n",
                        p.id, p.pid, p.command, p.cwd
                    ));
                }
                ToolOutcome::ok(o)
            }
        }
        "stop_process" => match supervisor::stop_process(s("id")) {
            Ok(m) => ToolOutcome::ok(m),
            Err(e) => ToolOutcome::err(e),
        },
        "inspect_screen" => {
            inspect_screen(
                cwd,
                s("target"),
                s("prompt"),
                s("model"),
                args.get("ollama_url").and_then(Value::as_str).unwrap_or(""),
            )
            .await
        }
        "desktop_screenshot" => {
            if !pc_enabled(args) {
                return ToolOutcome::err(PC_DISABLED);
            }
            let nanos = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let out = args
                .get("path")
                .and_then(Value::as_str)
                .filter(|p| !p.is_empty())
                .map(|p| {
                    let pb = PathBuf::from(p);
                    if pb.is_absolute() {
                        pb
                    } else {
                        cwd.join(pb)
                    }
                })
                .unwrap_or_else(|| std::env::temp_dir().join(format!("kennari-desktop-{}.png", nanos)));
            match desktop::screenshot(&out).await {
                Ok(()) => ToolOutcome::ok(format!(
                    "captured desktop to {}\n(use inspect_screen with this image path to analyze it)",
                    out.display()
                )),
                Err(e) => ToolOutcome::err(e),
            }
        }
        "mouse_click" => {
            if !pc_enabled(args) {
                return ToolOutcome::err(PC_DISABLED);
            }
            let (x, y) = coord(args);
            match desktop::mouse_click(x, y).await {
                Ok(m) => ToolOutcome::ok(m),
                Err(e) => ToolOutcome::err(e),
            }
        }
        "mouse_move" => {
            if !pc_enabled(args) {
                return ToolOutcome::err(PC_DISABLED);
            }
            let (x, y) = coord(args);
            match desktop::mouse_move(x, y).await {
                Ok(m) => ToolOutcome::ok(m),
                Err(e) => ToolOutcome::err(e),
            }
        }
        "keyboard_type" => {
            if !pc_enabled(args) {
                return ToolOutcome::err(PC_DISABLED);
            }
            match desktop::keyboard_type(s("text")).await {
                Ok(m) => ToolOutcome::ok(m),
                Err(e) => ToolOutcome::err(e),
            }
        }
        "key_press" => {
            if !pc_enabled(args) {
                return ToolOutcome::err(PC_DISABLED);
            }
            match desktop::key_press(s("combo")).await {
                Ok(m) => ToolOutcome::ok(m),
                Err(e) => ToolOutcome::err(e),
            }
        }
        "app_launch" => {
            if !pc_enabled(args) {
                return ToolOutcome::err(PC_DISABLED);
            }
            match desktop::app_launch(s("command")) {
                Ok(m) => ToolOutcome::ok(m),
                Err(e) => ToolOutcome::err(e),
            }
        }
        other => ToolOutcome::err(format!("unknown tool {}", other)),
    }
}

/// Locate a headless Chromium/Chrome binary for screenshot capture, if any.
fn find_browser() -> Option<String> {
    let candidates = [
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
        "chrome",
        "headless-shell",
    ];
    let path = std::env::var("PATH").unwrap_or_default();
    let dirs: Vec<&str> = path.split(':').collect();
    for bin in candidates {
        for dir in &dirs {
            let cand = Path::new(dir).join(bin);
            if cand.exists() {
                return Some(cand.to_string_lossy().to_string());
            }
        }
    }
    None
}

/// Capture a URL/file into `out` (PNG) with headless Chromium. Bounded by a timeout.
async fn capture_screenshot(bin: &str, target: &str, out: &str) -> Result<(), String> {
    let _ = tokio::fs::remove_file(out).await;
    for flag in ["--headless=new", "--headless"] {
        let mut cmd = Command::new(bin);
        cmd.args([
            flag,
            "--disable-gpu",
            "--no-sandbox",
            "--hide-scrollbars",
            "--window-size=1280,900",
            &format!("--screenshot={}", out),
            target,
        ]);
        let _ = tokio::time::timeout(Duration::from_secs(25), cmd.status()).await;
        if Path::new(out).exists() {
            return Ok(());
        }
    }
    Err(format!("headless browser '{}' produced no screenshot", bin))
}

fn is_image_path(p: &str) -> bool {
    let p = p.to_lowercase();
    p.ends_with(".png") || p.ends_with(".jpg") || p.ends_with(".jpeg") || p.ends_with(".webp")
}

/// `inspect_screen(target, prompt)`: capture a URL (or read an image file) and ask the local VLM
/// for a structured observation. Non-blocking: a missing browser or Ollama yields a clear setup
/// hint instead of failing the turn.
async fn inspect_screen(
    cwd: &Path,
    target: &str,
    prompt: &str,
    model: &str,
    ollama_url: &str,
) -> ToolOutcome {
    if target.trim().is_empty() {
        return ToolOutcome::err("inspect_screen requires a target (a URL or an image path)");
    }
    if model.trim().is_empty() || model.eq_ignore_ascii_case("off") {
        return ToolOutcome::err(
            "vision is off — enable it with `/vision <model>` (e.g. `/vision qwen3-vl:4b`). \
             Text-only coding continues normally.",
        );
    }
    let base_url = if ollama_url.trim().is_empty() {
        kennari_vision::DEFAULT_OLLAMA_URL
    } else {
        ollama_url.trim()
    };

    let mut cleanup = false;
    let image_path: PathBuf = if is_image_path(target) && !target.starts_with("http") {
        match resolve(cwd, target) {
            Ok(p) => p,
            Err(e) => return ToolOutcome::err(e),
        }
    } else {
        let Some(bin) = find_browser() else {
            return ToolOutcome::err(
                "no headless browser found (install chromium / google-chrome / playwright). \
                 Eyes are unavailable on this host; text-only coding continues normally.",
            );
        };
        let target_url = if target.starts_with("http") || target.starts_with("file:") {
            target.to_string()
        } else {
            match resolve(cwd, target) {
                Ok(p) => format!("file://{}", p.display()),
                Err(e) => return ToolOutcome::err(e),
            }
        };
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let out = std::env::temp_dir().join(format!("kennari-shot-{}.png", nanos));
        match capture_screenshot(&bin, &target_url, &out.to_string_lossy()).await {
            Ok(()) => {
                cleanup = true;
                out
            }
            Err(e) => return ToolOutcome::err(format!("screenshot failed: {}", e)),
        }
    };

    if !image_path.exists() {
        return ToolOutcome::err(format!("image not found: {}", image_path.display()));
    }
    let b64 = match kennari_vision::image_to_base64(&image_path) {
        Ok(b) => b,
        Err(e) => return ToolOutcome::err(e.to_string()),
    };

    let obs = match kennari_vision::observe(base_url, model, &b64, prompt).await {
        Ok(o) => o,
        Err(e) => {
            if cleanup {
                let _ = tokio::fs::remove_file(&image_path).await;
            }
            return ToolOutcome::err(format!(
                "vision error: {}. If Ollama is not running, install it from \
                 https://ollama.com/download and run `ollama pull {}`. \
                 Text-only coding continues normally.",
                e, model
            ));
        }
    };
    if cleanup {
        let _ = tokio::fs::remove_file(&image_path).await;
    }
    ToolOutcome::ok(format!(
        "eyes ({}) observation:\n{}",
        model,
        kennari_vision::format_observation(&obs)
    ))
}

/// Default-deny hint for desktop tools when PC control is not armed.
const PC_DISABLED: &str = "PC control is disabled — enable it with `/pc-control on` (every desktop action stays ThinkTwice-gated, default off).";

/// Whether the daemon injected the armed flag for this desktop call.
fn pc_enabled(args: &Value) -> bool {
    args.get("pc_control_enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Extract `(x, y)` with a safe default of `(0, 0)`.
fn coord(args: &Value) -> (i64, i64) {
    (
        args.get("x").and_then(Value::as_i64).unwrap_or(0),
        args.get("y").and_then(Value::as_i64).unwrap_or(0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn file_tools_work_in_any_directory() {
        let dir = std::env::temp_dir().join(format!("kennari-tools-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();

        let o = execute_tool(&dir, "write_file", &json!({"path": "a/b.txt", "content": "hello"})).await;
        assert!(o.success, "{}", o.output);

        let o = execute_tool(&dir, "read_file", &json!({"path": "a/b.txt"})).await;
        assert!(o.success, "{}", o.output);
        assert_eq!(o.output, "[read_file a/b.txt · lines 1–1 of 1 · 5 B]\n     1\thello");

        let o = execute_tool(&dir, "list_dir", &json!({"path": "a"})).await;
        assert!(o.success && o.output.contains("b.txt"), "{}", o.output);

        let o = execute_tool(&dir, "patch_file", &json!({"path": "a/b.txt", "old_string": "hello", "new_string": "world"})).await;
        assert!(o.success, "{}", o.output);

        let o = execute_tool(&dir, "search_files", &json!({"pattern": "world"})).await;
        assert!(o.success && o.output.contains("world"), "{}", o.output);

        tokio::fs::remove_dir_all(&dir).await.ok();
    }

    fn numbered(lines: std::ops::RangeInclusive<usize>, text: impl Fn(usize) -> String) -> String {
        lines.map(|n| format!("{:>6}\t{}", n, text(n))).collect::<Vec<_>>().join("\n")
    }

    fn body_of(out: &str) -> Vec<&str> {
        out.split('\n').filter(|l| !l.starts_with("[read_file") && !l.starts_with("[more:")).collect()
    }

    fn thousand_lines() -> Vec<u8> {
        (1..=1000).map(|n| format!("line {n}\n")).collect::<String>().into_bytes()
    }

    #[test]
    fn read_range_returns_only_the_requested_lines() {
        let f = thousand_lines();
        let o = render_read("big.txt", &f, 10, 3);
        assert!(o.success, "{}", o.output);
        let want = format!(
            "[read_file big.txt · lines 10–12 of 1000 · {}]\n{}\n[more: offset=13]",
            fmt_size(f.len() as u64),
            numbered(10..=12, |n| format!("line {n}"))
        );
        assert_eq!(o.output, want);
    }

    #[test]
    fn read_defaults_and_paging() {
        let f = thousand_lines();
        let o = render_read("big.txt", &f, 1, READ_DEFAULT_LIMIT);
        assert!(o.output.contains("lines 1–400 of 1000"), "{}", o.output);
        assert!(o.output.ends_with("[more: offset=401]"), "{}", o.output);
        assert_eq!(body_of(&o.output).len(), 400);

        let o = render_read("big.txt", &f, 801, READ_DEFAULT_LIMIT);
        assert!(o.output.contains("lines 801–1000 of 1000"), "{}", o.output);
        assert!(!o.output.contains("[more:"), "{}", o.output);
        assert_eq!(body_of(&o.output).last().copied(), Some("  1000\tline 1000"));
    }

    #[test]
    fn read_small_file_whole_by_default() {
        let o = render_read("a.txt", b"one\ntwo\n", 1, READ_DEFAULT_LIMIT);
        assert_eq!(o.output, format!("[read_file a.txt · lines 1–2 of 2 · 8 B]\n{}", numbered(1..=2, |n| ["one", "two"][n - 1].into())));
    }

    #[test]
    fn read_range_args_are_validated() {
        assert_eq!(read_range(&json!({"path": "a"})), Ok((1, READ_DEFAULT_LIMIT)));
        assert_eq!(read_range(&json!({"offset": 5, "limit": 5000})), Ok((5, READ_MAX_LIMIT)));
        assert_eq!(read_range(&json!({"offset": null, "limit": null})), Ok((1, READ_DEFAULT_LIMIT)));
        for bad in [
            json!({"offset": 0}),
            json!({"limit": 0}),
            json!({"offset": "3"}),
            json!({"offset": -1}),
            json!({"limit": 2.5}),
        ] {
            assert_eq!(read_range(&bad), Err(READ_RANGE_ERR.to_string()), "{bad}");
        }
    }

    #[test]
    fn read_clamped_limit_returns_at_most_2000_lines() {
        // Empty lines: 2000 × 8-byte entries (`"     N\t\n"`) stays under the byte cap.
        let f = vec![b'\n'; 2500];
        let (off, lim) = read_range(&json!({"limit": 5000})).unwrap();
        let o = render_read("n.txt", &f, off, lim);
        assert!(o.output.contains("lines 1–2000 of 2500"), "{}", o.output.lines().next().unwrap());
        assert!(o.output.ends_with("[more: offset=2001]"));
    }

    #[test]
    fn read_out_of_bounds() {
        let f: Vec<u8> = (1..=812).map(|n| format!("{n}\n")).collect::<String>().into_bytes();
        let o = render_read("src/a.rs", &f, 900, 10);
        assert!(!o.success);
        assert_eq!(o.output, "offset 900 is past the end of src/a.rs (812 lines)");
        // A range that runs past the end is cut at the last line, no footer.
        let o = render_read("src/a.rs", &f, 810, 100);
        assert!(o.success && o.output.contains("lines 810–812 of 812"), "{}", o.output);
        assert!(!o.output.contains("[more:"));
        // Empty file accepts any offset.
        let o = render_read("e.txt", b"", 50, 10);
        assert!(o.success);
        assert_eq!(o.output, "[read_file e.txt · empty file]");
    }

    #[test]
    fn read_byte_cap_ends_on_a_whole_line() {
        let line = "x".repeat(99);
        let f: Vec<u8> = (0..300).map(|_| format!("{line}\n")).collect::<String>().into_bytes();
        let o = render_read("w.txt", &f, 1, READ_DEFAULT_LIMIT);
        let body = body_of(&o.output);
        let body_bytes: usize = body.iter().map(|l| l.len() + 1).sum();
        assert!(body_bytes <= READ_MAX_BYTES, "{body_bytes}");
        let entry = format!("{:>6}\t{}\n", 1, line).len(); // 107
        let k = READ_MAX_BYTES / entry;
        assert_eq!(body.len(), k);
        assert!(body.iter().all(|l| l.ends_with(&line)), "partial line in body");
        assert!(o.output.contains(&format!("lines 1–{k} of 300")));
        assert!(o.output.ends_with(&format!("[more: offset={}]", k + 1)), "{}", o.output);
    }

    #[test]
    fn read_multibyte_utf8_lines_and_cuts() {
        // Ranged slicing over multibyte lines returns exactly those lines.
        let f = "α—1\n✓ two\né three\n日本語 four\n".as_bytes();
        let o = render_read("u.txt", f, 2, 2);
        assert!(o.success);
        assert_eq!(body_of(&o.output), vec!["     2\t✓ two", "     3\té three"]);
        assert!(o.output.ends_with("[more: offset=4]"));

        // A 10 KB single line whose cut point falls inside each multibyte char: no panic.
        for ch in ["—", "✓", "é", "日"] {
            for pad in 0..4 {
                let s = format!("{}{}", "a".repeat(READ_MAX_LINE_BYTES - 1 - pad), ch.repeat(4000));
                let o = render_read("long.txt", s.as_bytes(), 1, 10);
                assert!(o.success);
                let body = body_of(&o.output)[0];
                assert!(body.ends_with(&format!("… [line truncated, {} bytes]", s.len())), "{body}");
            }
        }
    }

    #[test]
    fn read_crlf_no_trailing_newline_binary_lossy() {
        let o = render_read("c.txt", b"a\r\nb\r\n", 1, 10);
        assert_eq!(body_of(&o.output), vec!["     1\ta\r", "     2\tb\r"]);

        let o = render_read("t.txt", b"a\nb", 1, 10);
        assert!(o.output.contains("lines 1–2 of 2"), "{}", o.output);
        assert!(o.output.ends_with("     2\tb"));

        let o = render_read("src/x.png", b"\x89PNG\0\0", 1, 10);
        assert!(!o.success);
        assert_eq!(o.output, "src/x.png looks binary (6 B); not read");

        let o = render_read("l.txt", b"caf\xe9\nok\n", 1, 10);
        assert!(o.success);
        assert!(o.output.starts_with("[read_file l.txt · lines 1–2 of 2 · 8 B · non-UTF-8, lossy]"), "{}", o.output);
    }

    #[tokio::test]
    async fn read_file_tool_passes_range_args() {
        let dir = std::env::temp_dir().join(format!("kennari-read-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(dir.join("r.txt"), thousand_lines()).await.unwrap();
        let o = execute_tool(&dir, "read_file", &json!({"path": "r.txt", "offset": 500, "limit": 2})).await;
        assert!(o.success, "{}", o.output);
        assert_eq!(body_of(&o.output), vec!["   500\tline 500", "   501\tline 501"]);
        let o = execute_tool(&dir, "read_file", &json!({"path": "r.txt", "offset": "x"})).await;
        assert!(!o.success && o.output == READ_RANGE_ERR);
        let o = execute_tool(&dir, "read_file", &json!({"path": "missing.txt"})).await;
        assert!(!o.success);
        tokio::fs::remove_dir_all(&dir).await.ok();
    }

    #[tokio::test]
    async fn rejects_paths_escaping_cwd() {
        let dir = std::env::temp_dir();
        let o = execute_tool(&dir, "read_file", &json!({"path": "../etc/passwd"})).await;
        assert!(!o.success);
        let o = execute_tool(&dir, "read_file", &json!({"path": "/etc/passwd"})).await;
        assert!(!o.success);
    }

    /// `<tmp>/<name>/{repo,docs,secret}`, each holding `f.txt`.
    fn read_scope_fixture(name: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("kennari-{}-{}", name, std::process::id()));
        std::fs::remove_dir_all(&base).ok();
        for d in ["repo/src", "docs", "docs-private", "secret"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
            std::fs::write(base.join(d).join("f.txt"), format!("in {d}\n")).unwrap();
        }
        (base.join("repo"), base)
    }

    #[tokio::test]
    async fn read_file_is_scoped_to_cwd_plus_extra_roots() {
        let (repo, base) = read_scope_fixture("scope");
        let abs = |p: &str| base.join(p).to_string_lossy().to_string();
        std::os::unix::fs::symlink(base.join("secret/f.txt"), repo.join("leak")).unwrap();
        std::os::unix::fs::symlink(base.join("docs"), repo.join("docs")).unwrap();
        let docs = parse_read_roots(&format!("relative::{}:/no/such/dir", abs("docs")));
        assert_eq!(docs.len(), 1, "only existing absolute roots count: {docs:?}");

        // (path, readable without extra roots, readable with `docs`)
        for (path, plain, extra) in [
            ("src/f.txt".to_string(), true, true),
            ("src/../src/f.txt".into(), true, true),
            (abs("repo/src/f.txt"), true, true),
            ("../docs/f.txt".into(), false, true),
            (abs("docs/f.txt"), false, true),
            ("docs/f.txt".into(), false, true),
            (abs("docs/../secret/f.txt"), false, false),
            (abs("docs-private/f.txt"), false, false),
            ("../secret/f.txt".into(), false, false),
            ("leak".into(), false, false),
            ("~/f.txt".into(), false, false),
        ] {
            for (roots, want) in [(&[][..], plain), (&docs[..], extra)] {
                let o = read_file(&repo, roots, &json!({ "path": path })).await;
                assert_eq!(o.success, want, "{path} with {roots:?}: {}", o.output);
            }
        }
        // Ranges work the same in an extra root.
        let o = read_file(&repo, &docs, &json!({"path": abs("docs/f.txt"), "offset": 2})).await;
        assert!(!o.success && o.output.contains("past the end"), "{}", o.output);
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn writes_never_leave_the_cwd() {
        let (repo, base) = read_scope_fixture("writes");
        std::os::unix::fs::symlink(base.join("docs"), repo.join("docs")).unwrap();
        std::os::unix::fs::symlink(base.join("docs/new.txt"), repo.join("dangling")).unwrap();
        std::os::unix::fs::symlink(repo.join("src"), repo.join("inner")).unwrap();
        let abs = base.join("docs/f.txt").to_string_lossy().to_string();
        for path in [abs.as_str(), "../docs/f.txt", "docs/f.txt", "docs/sub/new.txt", "dangling"] {
            let w = write_file(&repo, path, "x").await;
            assert!(!w.success, "write {path}: {}", w.output);
            let p = patch_file(&repo, path, "in", "x").await;
            assert!(!p.success, "patch {path}: {}", p.output);
        }
        assert_eq!(std::fs::read_to_string(base.join("docs/f.txt")).unwrap(), "in docs\n");
        assert!(!base.join("docs/new.txt").exists() && !base.join("docs/sub").exists());
        // New directories and links that stay inside still work.
        assert!(write_file(&repo, "a/b/c.txt", "x").await.success);
        assert!(patch_file(&repo, "inner/f.txt", "in", "at").await.success);
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn run_shell_streams_foreground_output() {
        let dir = std::env::temp_dir();
        let o = execute_tool(&dir, "run_shell", &json!({"command": "echo one; echo two"})).await;
        assert!(o.success, "{}", o.output);
        assert!(o.output.contains("one") && o.output.contains("two"), "{}", o.output);
    }

    #[tokio::test]
    async fn background_tools_lifecycle() {
        let dir = std::env::temp_dir();
        let o = execute_tool(&dir, "list_processes", &json!({})).await;
        assert!(o.success);
    }

    #[tokio::test]
    async fn inspect_screen_guards_are_non_blocking() {
        let dir = std::env::temp_dir();
        // Vision explicitly off → clear hint, no capture attempted.
        let o = execute_tool(
            &dir,
            "inspect_screen",
            &json!({"target": "http://localhost:1", "model": "off"}),
        )
        .await;
        assert!(!o.success);
        assert!(o.output.contains("vision is off"), "{}", o.output);

        // Missing target → clear error.
        let o = execute_tool(&dir, "inspect_screen", &json!({"model": "qwen3-vl:4b"})).await;
        assert!(!o.success && o.output.contains("requires a target"), "{}", o.output);

        // A named image that does not exist → clear error (no browser, no VLM call).
        let o = execute_tool(
            &dir,
            "inspect_screen",
            &json!({"target": "definitely-missing-shot.png", "model": "qwen3-vl:4b"}),
        )
        .await;
        assert!(!o.success && o.output.contains("image not found"), "{}", o.output);
    }

    #[tokio::test]
    async fn smoke_inspect_local_page_via_background_server() {
        let dir = std::env::temp_dir().join(format!("kennari-vision-smoke-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(dir.join("index.html"), b"<h1>Kennari vision smoke</h1>")
            .await
            .unwrap();
        let cwd = dir.to_string_lossy().to_string();

        // Serve the page via the background supervisor (exercises run_background + URL detection).
        // Port 0 lets the OS pick a free port, so repeated/failed runs never collide.
        let (_alive, report) =
            supervisor::run_background(&cwd, "python3 -u -m http.server 0").await;
        assert!(report.contains("url: http://"), "server report missing URL: {}", report);
        let port: u16 = report
            .lines()
            .find_map(|l| l.trim().strip_prefix("url: http://"))
            .and_then(|u| u.rsplit(':').next())
            .and_then(|p| p.trim_end_matches('/').parse().ok())
            .unwrap_or_else(|| panic!("could not parse port from report: {}", report));

        // Eyes must never hang the turn: with no browser/Ollama this returns a clear hint; with a
        // full local stack it returns an observation. Either way it does not panic or block.
        let target = format!("http://127.0.0.1:{}", port);
        let o = execute_tool(
            &dir,
            "inspect_screen",
            &json!({"target": target, "prompt": "find issues", "model": "qwen3-vl:4b"}),
        )
        .await;
        let non_blocking = o.success
            || o.output.contains("browser")
            || o.output.contains("vision error")
            || o.output.contains("ollama");
        assert!(non_blocking, "inspect_screen did not fail gracefully: {}", o.output);

        // Text-only coding continues normally alongside the sidecar.
        let echo = execute_tool(&dir, "run_shell", &json!({"command": "echo text-only-ok"})).await;
        assert!(echo.success && echo.output.contains("text-only-ok"), "{}", echo.output);

        for p in supervisor::list_processes() {
            let _ = supervisor::stop_process(&p.id);
        }
        tokio::fs::remove_dir_all(&dir).await.ok();
    }

    #[tokio::test]
    async fn desktop_actions_default_denied_and_headless_safe() {
        let dir = std::env::temp_dir();
        let cases = [
            ("mouse_click", json!({"x": 1, "y": 2})),
            ("mouse_move", json!({"x": 1, "y": 2})),
            ("keyboard_type", json!({"text": "hi"})),
            ("key_press", json!({"combo": "Return"})),
            ("desktop_screenshot", json!({})),
            ("app_launch", json!({"command": "true"})),
        ];
        // pc_control_enabled == false (absent) → every desktop action is refused.
        for (tool, args) in &cases {
            let o = execute_tool(&dir, tool, args).await;
            assert!(!o.success, "{} must be blocked when disabled", tool);
            assert!(o.output.contains("disabled"), "{}: {}", tool, o.output);
        }

        // Armed: on this headless host the driver must error cleanly (no hang), never succeed.
        let o = execute_tool(
            &dir,
            "mouse_click",
            &json!({"x": 1, "y": 2, "pc_control_enabled": true}),
        )
        .await;
        assert!(!o.success);
        let ok = o.output.contains("headless")
            || o.output.contains("not found")
            || o.output.contains("failed")
            || o.output.contains("timed out");
        assert!(ok, "armed headless action was not a clean error: {}", o.output);
    }

    #[tokio::test]
    async fn cancel_kills_sleeping_shell_group_in_under_500ms() {
        let dir = std::env::temp_dir();
        let token = CancellationToken::new();
        let t2 = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            t2.cancel();
        });
        let started = std::time::Instant::now();
        // A grandchild (`sleep` under `sh -c`) must die with the group, not just the shell.
        let out = execute_tool_cancellable(
            &dir,
            "run_shell",
            &serde_json::json!({"command": "sleep 30; echo unreachable"}),
            &token,
        )
        .await;
        let took = started.elapsed();
        assert!(!out.success && out.output.contains("cancelled"), "{:?}", out);
        assert!(took < Duration::from_millis(500), "cancel took {:?}", took);
    }

    #[tokio::test]
    async fn cancelled_tools_other_than_shell_return_immediately() {
        let token = CancellationToken::new();
        token.cancel();
        let out = execute_tool_cancellable(
            &std::env::temp_dir(),
            "list_dir",
            &serde_json::json!({"path": ""}),
            &token,
        )
        .await;
        // Either the (instant) tool finished or the select observed the cancel — never a hang.
        assert!(out.success || out.output == "cancelled");
    }

    // ---- Foreground run_shell timeout (`KENNARI_SHELL_TIMEOUT_S`, default 120s) ----

    #[test]
    fn shell_timeout_parsing_defaults_and_overrides() {
        assert_eq!(DEFAULT_SHELL_TIMEOUT_S, 120);
        assert_eq!(
            parse_shell_timeout(None),
            Duration::from_secs(DEFAULT_SHELL_TIMEOUT_S)
        );
        assert_eq!(parse_shell_timeout(Some("5".into())), Duration::from_secs(5));
        assert_eq!(parse_shell_timeout(Some(" 7 ".into())), Duration::from_secs(7));
        assert_eq!(parse_shell_timeout(Some("3600".into())), Duration::from_secs(3600));
        // Invalid, zero, negative or absurdly large values fall back to the default.
        for bad in ["abc", "0", "-3", "", "99999999999999"] {
            assert_eq!(
                parse_shell_timeout(Some(bad.into())),
                Duration::from_secs(DEFAULT_SHELL_TIMEOUT_S),
                "input {:?}",
                bad
            );
        }
    }

    /// Test the env-configured public path in a subprocess to avoid changing other tests' env.
    #[tokio::test]
    async fn shell_timeout_env_var_drives_foreground_run_shell() {
        if std::env::var_os("KENNARI_TIMEOUT_ENV_TEST_CHILD").is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tools::tests::shell_timeout_env_var_drives_foreground_run_shell"])
                .env("KENNARI_TIMEOUT_ENV_TEST_CHILD", "1")
                .env("KENNARI_SHELL_TIMEOUT_S", "1")
                .output()
                .unwrap();
            assert!(result.status.success(), "{}\n{}", String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));
            return;
        }
        let dir = std::env::temp_dir();
        let t0 = std::time::Instant::now();
        let o = execute_tool(&dir, "run_shell", &json!({"command": "sleep 8"})).await;
        let took = t0.elapsed();
        assert!(!o.success, "timed-out shell must not report success: {}", o.output);
        assert!(o.output.contains("timed out after 1s"), "{}", o.output);
        assert!(
            took >= Duration::from_millis(900) && took < Duration::from_secs(10),
            "took {:?}",
            took
        );
    }

    /// Read `desc.pid` written by the command and assert the descendant is dead (with a
    /// short retry — SIGKILL delivery/reaping is async).
    async fn assert_descendant_dead(dir: &std::path::Path) {
        let pid: u32 = tokio::fs::read_to_string(dir.join("desc.pid"))
            .await
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut dead = false;
        for _ in 0..20 {
            if !supervisor::pid_alive(pid) {
                dead = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(dead, "descendant pid {} survived the group kill", pid);
    }

    #[tokio::test]
    async fn cancel_while_descendant_holds_pipe_returns_promptly() {
        let token = CancellationToken::new();
        let t = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            t.cancel();
        });
        let start = std::time::Instant::now();
        let out = run_shell_with_timeout(&std::env::temp_dir(), "sleep 30 & exit 0", None, Some(&token), Duration::from_secs(2)).await;
        assert!(!out.success && out.output.contains("cancelled"), "{}", out.output);
        assert!(start.elapsed() < Duration::from_millis(600));
    }

    #[tokio::test]
    async fn timeout_when_only_one_pipe_remains_open_is_safe() {
        let out = run_shell_with_timeout(&std::env::temp_dir(), "sleep 30 1>&- & exit 0", None, None, Duration::from_millis(100)).await;
        assert!(!out.success && out.output.contains("timed out"), "{}", out.output);
        assert!(out.output.contains("nohup"), "{}", out.output);
    }

    /// On the deadline the WHOLE process group (shell + sleeping descendant) gets
    /// SIGTERM→SIGKILL, and partial stdout (no trailing newline) is preserved.
    #[tokio::test]
    async fn timeout_kills_whole_sleeping_descendant_group_and_keeps_partial_output() {
        let dir = std::env::temp_dir().join(format!("kennari-to1-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        // `printf` without a newline: partial bytes must survive the mid-stream kill.
        // `sleep 300 &` is a descendant in the same process group; `wait` keeps the shell up.
        let cmd = "printf 'partial-no-newline'; sleep 300 & echo $! > desc.pid; wait";
        let t0 = std::time::Instant::now();
        let o = run_shell_with_timeout(&dir, cmd, None, None, Duration::from_secs(1)).await;
        let took = t0.elapsed();
        assert!(!o.success, "{}", o.output);
        assert!(o.output.contains("timed out after 1s"), "{}", o.output);
        assert!(o.output.contains("SIGTERM"), "{}", o.output);
        assert!(
            o.output.contains("partial-no-newline"),
            "partial bytes lost: {}",
            o.output
        );
        assert!(
            took >= Duration::from_millis(900) && took < Duration::from_secs(10),
            "took {:?}",
            took
        );
        // The sleeping descendant must be dead, not orphaned, and every timeout has the hint.
        assert_descendant_dead(&dir).await;
        assert!(o.output.contains("nohup"), "{}", o.output);
        tokio::fs::remove_dir_all(&dir).await.ok();
    }

    /// The shell can exit early while a backgrounded descendant keeps the stdout/stderr pipes
    /// open — the deadline must cover the collector wait too: kill the group, return partial.
    #[tokio::test]
    async fn timeout_covers_descendant_holding_pipes_after_shell_exits() {
        let dir = std::env::temp_dir().join(format!("kennari-to2-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        // Shell exits 0 immediately, but `sleep 300 &` inherits the pipes → collectors would
        // hang forever without the deadline killing the group.
        let cmd = "echo early-output; sleep 300 & echo $! > desc.pid; exit 0";
        let t0 = std::time::Instant::now();
        let o = run_shell_with_timeout(&dir, cmd, None, None, Duration::from_secs(1)).await;
        let took = t0.elapsed();
        assert!(!o.success, "{}", o.output);
        assert!(o.output.contains("timed out after 1s"), "{}", o.output);
        assert!(
            o.output.contains("early-output"),
            "partial output lost: {}",
            o.output
        );
        assert!(o.output.contains("exit=0"), "shell itself exited 0: {}", o.output);
        assert!(
            took >= Duration::from_millis(900) && took < Duration::from_secs(10),
            "took {:?}",
            took
        );
        assert_descendant_dead(&dir).await;
        tokio::fs::remove_dir_all(&dir).await.ok();
    }

    /// A timed-out command that printed a server banner gets the detached-server hint.
    #[tokio::test]
    async fn timeout_hints_run_background_for_server_like_output() {
        let dir = std::env::temp_dir();
        // Not in the auto-detach list, but prints a URL → hint to use run_background instead.
        let cmd = "echo 'Listening on http://localhost:3000'; sleep 300";
        let o = run_shell_with_timeout(&dir, cmd, None, None, Duration::from_secs(1)).await;
        assert!(!o.success && o.output.contains("timed out after 1s"), "{}", o.output);
        assert!(
            o.output.contains("Listening on http://localhost:3000"),
            "{}",
            o.output
        );
        assert!(
            o.output.contains("run_background"),
            "missing detached-server hint: {}",
            o.output
        );
    }
}
