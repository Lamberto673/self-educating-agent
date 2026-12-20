//! Background process supervisor for Kennari.
//!
//! Long-running dev servers are spawned in their OWN process group (so the whole tree — the shell
//! plus the server/watcher it launches — can be killed together), with combined stdout+stderr
//! redirected to `/tmp/kennari-proc-<id>.log`. Handles are tracked in a module-level registry so
//! stopped processes are reaped instead of lingering as zombies.

use kennari_protocol::ProcessInfo;
use std::os::unix::process::CommandExt; // Command::process_group
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

/// How long to wait after launching to catch an instant crash / first output.
pub const BG_STARTUP_MS: u64 = 2500;
/// Cap on the startup log tail reported back to the model.
pub const MAX_BG_LOG: usize = 4000;

/// A handle to a spawned background process.
#[derive(Debug, Clone)]
pub struct ProcHandle {
    pub id: String,
    pub pid: u32,
    pub command: String,
    pub cwd: String,
    pub log_path: String,
}

struct Entry {
    handle: ProcHandle,
    child: Child,
}

static REGISTRY: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

fn bg_id() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("bg{:x}", n as u64)
}

/// Spawn `<command>` via `sh -c` as its own process-group leader. Returns immediately.
pub fn spawn(id: &str, cwd: &str, command: &str) -> Result<ProcHandle, String> {
    let log_path = format!("/tmp/kennari-proc-{}.log", id);
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&log_path)
        .map_err(|e| format!("failed to open log file {}: {}", log_path, e))?;
    let err_file = log_file
        .try_clone()
        .map_err(|e| format!("failed to dup log file handle: {}", e))?;

    let child = Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(err_file))
        .process_group(0) // own process group: whole tree killable via `-<pid>`
        .spawn()
        .map_err(|e| format!("failed to spawn '{}': {}", command, e))?;

    let handle = ProcHandle {
        id: id.to_string(),
        pid: child.id(),
        command: command.to_string(),
        cwd: cwd.to_string(),
        log_path,
    };
    REGISTRY.lock().unwrap().push(Entry {
        handle: handle.clone(),
        child,
    });
    Ok(handle)
}

/// Launch a background process, wait briefly for startup output, and report id/pid/log/liveness
/// plus any detected dev-server URL. Returns `(alive, report)`.
pub async fn run_background(cwd: &str, command: &str) -> (bool, String) {
    if command.trim().is_empty() {
        return (false, "command is empty".into());
    }
    let id = bg_id();
    match spawn(&id, cwd, command) {
        Ok(h) => {
            tokio::time::sleep(Duration::from_millis(BG_STARTUP_MS)).await;
            let log = tail(&h.log_path, MAX_BG_LOG);
            let alive = pid_alive(h.pid);
            let url = detect_url(&log).or_else(|| detect_port(&log).map(|p| format!("http://localhost:{}", p)));
            let mut out = format!(
                "background process id={} pid={} status={} cwd={}\nlog: {}\n",
                h.id,
                h.pid,
                if alive { "running" } else { "exited" },
                h.cwd,
                h.log_path
            );
            if let Some(u) = url {
                out.push_str(&format!("url: {}\n", u));
            }
            if !alive {
                out.push_str(
                    "WARNING: process exited during startup — inspect the log below for the error.\n",
                );
            }
            out.push_str(&format!("--- startup log ---\n{}", log));
            (alive, out)
        }
        Err(e) => (false, format!("failed to start background process: {}", e)),
    }
}

/// List live supervised processes, pruning registry entries whose process has exited.
pub fn list_processes() -> Vec<ProcessInfo> {
    let mut reg = REGISTRY.lock().unwrap();
    reg.retain(|e| pid_alive(e.handle.pid));
    reg.iter()
        .map(|e| ProcessInfo {
            id: e.handle.id.clone(),
            pid: e.handle.pid,
            command: e.handle.command.clone(),
            cwd: e.handle.cwd.clone(),
            log_path: e.handle.log_path.clone(),
            url: detect_url(&tail(&e.handle.log_path, MAX_BG_LOG)),
        })
        .collect()
}

fn kill_group(child: &mut Child, pid: u32) {
    let _ = Command::new("sh")
        .arg("-c")
        .arg(format!(
            "kill -TERM -{} 2>/dev/null || kill -TERM {} 2>/dev/null",
            pid, pid
        ))
        .status();
    let _ = child.wait();
}

/// Stop a supervised process: SIGTERM its whole process group, then reap the shell.
pub fn stop_process(id: &str) -> Result<String, String> {
    let mut entry = {
        let mut reg = REGISTRY.lock().unwrap();
        match reg.iter().position(|e| e.handle.id == id) {
            Some(i) => reg.remove(i),
            None => return Err(format!("no supervised process with id '{}'", id)),
        }
    };
    let pid = entry.handle.pid;
    kill_group(&mut entry.child, pid);
    Ok(format!("stopped '{}' (pid {})", id, pid))
}

/// Read the last `max_bytes` bytes of a log file (UTF-8 lossy). Empty on error.
pub fn tail(log_path: &str, max_bytes: usize) -> String {
    match std::fs::read(log_path) {
        Ok(bytes) => {
            let mut start = bytes.len().saturating_sub(max_bytes);
            // Never start mid-character: skip UTF-8 continuation bytes (0b10xx_xxxx) so a cut
            // through `—` / `✓` doesn't surface as a leading U+FFFD.
            while start < bytes.len() && (bytes[start] & 0xC0) == 0x80 {
                start += 1;
            }
            String::from_utf8_lossy(&bytes[start..]).into_owned()
        }
        Err(_) => String::new(),
    }
}

/// Find the first `http://` / `https://` URL in `text`, normalized to `http://host[:port]`.
///
/// Scans bytes, not `&str` slices: `i` walks every byte, including the inside of multibyte
/// characters (`—`, `✓`, `é`), where `text[i..]` would panic. The only `&str` slice taken,
/// `text[start..j]`, spans ASCII bytes after an ASCII scheme, so it is always on char boundaries.
pub fn detect_url(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        let start = if b[i..].starts_with(b"https://") {
            Some(i + 8)
        } else if b[i..].starts_with(b"http://") {
            Some(i + 7)
        } else {
            None
        };
        if let Some(start) = start {
            let mut j = start;
            while j < b.len()
                && (b[j].is_ascii_alphanumeric()
                    || matches!(b[j], b'.' | b'-' | b':' | b'/' | b'_' | b'~' | b'%' | b'?' | b'#'))
            {
                j += 1;
            }
            let authority = text[start..j].split('/').next().unwrap_or("");
            let hostport = authority.rsplit('@').next().unwrap_or(authority);
            if !hostport.is_empty() {
                return Some(format!("http://{}", hostport));
            }
            i = if j > start { j } else { start + 1 };
        } else {
            i += 1;
        }
    }
    None
}

fn digits_at(s: &str, mut i: usize) -> Option<(u64, usize)> {
    let b = s.as_bytes();
    while i < b.len() && matches!(b[i], b' ' | b'=' | b':') {
        i += 1;
    }
    let start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == start {
        return None;
    }
    s[start..i].parse::<u64>().ok().map(|n| (n, i))
}

fn valid_port(n: u64) -> Option<u16> {
    (1..=65535).contains(&n).then_some(n as u16)
}

/// Extract the first plausible port from common dev-server output patterns.
pub fn detect_port(text: &str) -> Option<u16> {
    let lower = text.to_lowercase();
    if let Some(pos) = lower.find("port") {
        if let Some((n, _)) = digits_at(&lower, pos + 4) {
            if let Some(p) = valid_port(n) {
                return Some(p);
            }
        }
    }
    for kw in ["listening on", "running on", "serving on"] {
        if let Some(pos) = lower.find(kw) {
            if let Some((n, _)) = digits_at(&lower, pos + kw.len()) {
                if let Some(p) = valid_port(n) {
                    return Some(p);
                }
            }
        }
    }
    let lb = lower.as_bytes();
    for i in 0..lb.len() {
        if lb[i] == b':' && i + 1 < lb.len() && lb[i + 1].is_ascii_digit() {
            let prev_ok = i == 0
                || lb[i - 1].is_ascii_alphanumeric()
                || matches!(lb[i - 1], b'.' | b']' | b' ');
            if prev_ok {
                if let Some((n, _)) = digits_at(&lower, i + 1) {
                    if let Some(p) = valid_port(n) {
                        return Some(p);
                    }
                }
            }
        }
    }
    None
}

/// True when the command is a standalone long-running dev server / watcher that should detach.
///
/// Installs, builds and tests are NEVER backgrounded — not even when chained with `&&` (e.g.
/// `npm install && npm run dev`) — because the turn must block on them to observe their output.
/// Only a standalone server command auto-backgrounds; explicit `run_background` bypasses this.
pub fn is_background_command(cmd: &str) -> bool {
    let c = cmd.to_lowercase();
    const NEVER_BG: &[&str] = &[
        "install",
        "npm ci",
        "yarn add",
        "pnpm add",
        "cargo build",
        "cargo check",
        "cargo test",
        "cargo clippy",
        "go build",
        "go test",
        "go get",
        "make ",
        "gradle",
        "./gradlew",
        "mvn ",
        "tsc",
        "webpack build",
        "vite build",
        "next build",
    ];
    if NEVER_BG.iter().any(|t| c.contains(t)) {
        return false;
    }
    const SERVERS: &[&str] = &[
        "next dev",
        "vite",
        "npm run dev",
        "npm start",
        "pnpm dev",
        "yarn dev",
        "bun dev",
        "uvicorn",
        "gunicorn",
        "flask run",
        "python -m http.server",
        "python3 -m http.server",
        "nodemon",
        "webpack serve",
        "rails server",
        "php -s",
        "http-server",
        "ng serve",
        "astro dev",
    ];
    SERVERS.iter().any(|t| c.contains(t))
}

/// True if the pid is alive. Uses /proc on Linux (treats zombies as dead); falls back to `kill -0`.
pub fn pid_alive(pid: u32) -> bool {
    let proc = format!("/proc/{}", pid);
    if let Ok(stat) = std::fs::read_to_string(format!("{}/stat", proc)) {
        if let Some(pos) = stat.rfind(')') {
            let rest = stat[pos + 1..].trim_start();
            if let Some(state) = rest.chars().next() {
                return state != 'Z' && state != 'X' && state != 'x';
            }
        }
        return true;
    }
    if std::path::Path::new(&proc).exists() {
        return true;
    }
    Command::new("sh")
        .arg("-c")
        .arg(format!("kill -0 {} 2>/dev/null", pid))
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_and_builds_stay_foreground() {
        // Installs/builds/tests never detach, even chained with a server step.
        assert!(!is_background_command("npm install && npm run build"));
        assert!(!is_background_command("npm install && npm run dev"));
        assert!(!is_background_command("npm ci && vite"));
        assert!(!is_background_command("pip install -r requirements.txt && uvicorn app:main"));
        assert!(!is_background_command("cargo build && cargo run"));
        assert!(!is_background_command("cargo build"));
        assert!(!is_background_command("cargo test"));
        assert!(!is_background_command("npm run build"));
        assert!(!is_background_command("tsc --noEmit"));
    }

    #[test]
    fn standalone_servers_detach() {
        assert!(is_background_command("python3 -m http.server 8080"));
        assert!(is_background_command("uvicorn main:app --port 8000"));
        assert!(is_background_command("vite --port 5173"));
        assert!(is_background_command("next dev"));
        assert!(is_background_command("npm run dev"));
    }

    #[test]
    fn plain_commands_stay_foreground() {
        assert!(!is_background_command("ls -la"));
        assert!(!is_background_command("git status"));
        assert!(!is_background_command("echo hi"));
    }

    #[test]
    fn detects_urls_and_ports() {
        assert_eq!(
            detect_url("Local: http://localhost:5173/"),
            Some("http://localhost:5173".to_string())
        );
        assert_eq!(detect_port("Listening on 3000"), Some(3000));
        assert_eq!(detect_port("no port here"), None);
    }

    #[test]
    fn tail_reads_suffix() {
        let path = std::env::temp_dir().join("kennari_supervisor_tail.log");
        std::fs::write(&path, b"hello world this is a long line").unwrap();
        let p = path.to_str().unwrap();
        assert_eq!(tail(p, 4), "line");
        assert_eq!(tail("/nonexistent/kennari-nope.log", 10), "");
        std::fs::remove_file(&path).ok();
    }

    /// Regression: `detect_url` panicked with "start byte index 107 is not a char boundary; it is
    /// inside '—'" on dev-server output containing multibyte characters.
    #[test]
    fn multibyte_utf8_output_never_panics() {
        let out = "✓ Compiled — ready in 1.2s\n  ➜  Local:   http://localhost:5173/ — café ✓\n";
        assert_eq!(detect_url(out), Some("http://localhost:5173".to_string()));
        assert_eq!(detect_port(out), Some(5173));
        assert_eq!(detect_url("é—✓ https://127.0.0.1:8080/x—y"), Some("http://127.0.0.1:8080".to_string()));
        assert_eq!(detect_url("——✓✓éé no url here — é"), None);
        assert_eq!(detect_port("——✓ port — é"), None);
        // Every byte offset, including mid-character ones, must be safe.
        let s = "a—b✓c é http://h:1 —";
        for i in 0..s.len() {
            let _ = detect_url(&s[s.floor_char_boundary(i)..]);
            let _ = detect_port(&s[s.floor_char_boundary(i)..]);
        }

        // `tail` cutting through a multibyte character starts at the next whole character.
        let path = std::env::temp_dir().join(format!("kennari_supervisor_utf8_{}.log", std::process::id()));
        std::fs::write(&path, "build — ok ✓ é").unwrap();
        let p = path.to_str().unwrap();
        for n in 1..=20 {
            let t = tail(p, n);
            assert!(!t.contains('\u{FFFD}'), "tail({n}) = {t:?}");
            assert!("build — ok ✓ é".ends_with(&t), "tail({n}) = {t:?}");
        }
        assert_eq!(tail(p, 2), "é");
        assert_eq!(tail(p, 3), " é");
        std::fs::remove_file(&path).ok();
    }
}
