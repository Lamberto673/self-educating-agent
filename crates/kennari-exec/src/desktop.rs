//! Opt-in desktop / full-PC control driver.
//!
//! Everything here is **guarded**: it is only ever reached after the PC-control permission is armed
//! and the Risk Gate has cleared a `ThinkTwice` approval. On a headless host (no `DISPLAY` /
//! `WAYLAND_DISPLAY`) the driver returns a clean, immediate error instead of hanging, so text-only
//! coding is never blocked. External tools are always run with a timeout.

use std::path::Path;
use std::time::Duration;

/// Which display server (if any) the session runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayKind {
    X11,
    Wayland,
    Headless,
}

impl DisplayKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DisplayKind::X11 => "x11",
            DisplayKind::Wayland => "wayland",
            DisplayKind::Headless => "headless",
        }
    }
}

/// Message returned by every desktop action on a display-less host.
pub const HEADLESS_MSG: &str = "no display server detected (DISPLAY/WAYLAND_DISPLAY unset) — desktop \
control is unavailable on this headless host; text-only coding continues normally";

const INPUT_TIMEOUT: Duration = Duration::from_secs(8);
const SHOT_TIMEOUT: Duration = Duration::from_secs(15);

/// Pure classifier (unit-tested): Wayland if a Wayland display or session type is present, else X11
/// if a `DISPLAY` is set, else headless.
pub fn classify(wayland: Option<&str>, display: Option<&str>, session_type: Option<&str>) -> DisplayKind {
    let has_wl = wayland.map(|s| !s.trim().is_empty()).unwrap_or(false);
    let has_x = display.map(|s| !s.trim().is_empty()).unwrap_or(false);
    let st = session_type.unwrap_or("").trim().to_lowercase();
    if has_wl || st == "wayland" {
        DisplayKind::Wayland
    } else if has_x || st == "x11" {
        DisplayKind::X11
    } else {
        DisplayKind::Headless
    }
}

/// Classify the current process environment.
pub fn session() -> DisplayKind {
    classify(
        std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
        std::env::var("DISPLAY").ok().as_deref(),
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
    )
}

/// One-line status for the CLI (e.g. `wayland · grim, ydotool` or `headless`).
pub fn status_line() -> String {
    match session() {
        DisplayKind::Headless => "headless".to_string(),
        kind => {
            let tools: Vec<&str> = match kind {
                DisplayKind::Wayland => vec!["grim", "gnome-screenshot", "ydotool", "wtype"],
                _ => vec!["maim", "scrot", "import", "xdotool"],
            };
            let present: Vec<&str> = tools.into_iter().filter(|t| which(t).is_some()).collect();
            if present.is_empty() {
                format!("{} · no tools", kind.as_str())
            } else {
                format!("{} · {}", kind.as_str(), present.join(", "))
            }
        }
    }
}

/// Whether the desktop driver can do anything useful right now.
pub fn available() -> bool {
    session() != DisplayKind::Headless
}

fn guard_display() -> Result<(), String> {
    if session() == DisplayKind::Headless {
        Err(HEADLESS_MSG.to_string())
    } else {
        Ok(())
    }
}

/// Locate an executable on `PATH`.
fn which(bin: &str) -> Option<String> {
    let path = std::env::var("PATH").ok()?;
    for dir in path.split(':') {
        let cand = Path::new(dir).join(bin);
        if cand.exists() {
            return Some(cand.to_string_lossy().to_string());
        }
    }
    None
}

/// Run a tool and return stdout, bounded by `timeout`.
async fn run_ok(bin: &str, args: &[String], timeout: Duration) -> Result<String, String> {
    let exe = which(bin).ok_or_else(|| format!("'{}' not found on PATH", bin))?;
    let fut = tokio::process::Command::new(&exe).args(args).output();
    match tokio::time::timeout(timeout, fut).await {
        Err(_) => Err(format!("'{}' timed out after {:?}", bin, timeout)),
        Ok(Ok(o)) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).to_string()),
        Ok(Ok(o)) => Err(format!(
            "'{}' failed: {}",
            bin,
            String::from_utf8_lossy(&o.stderr).trim()
        )),
        Ok(Err(e)) => Err(format!("failed to run '{}': {}", bin, e)),
    }
}

/// Try candidate `(tool, args)` invocations in order; return the first success or the last error.
async fn try_tools(cands: &[(&str, Vec<String>)], timeout: Duration) -> Result<String, String> {
    let mut last = "no suitable tool found".to_string();
    for (bin, args) in cands {
        match run_ok(bin, args, timeout).await {
            Ok(out) => return Ok(out),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn s(x: i64) -> String {
    x.to_string()
}

/// Capture the whole desktop to a PNG file.
pub async fn screenshot(path: &Path) -> Result<(), String> {
    guard_display()?;
    let p = path.to_string_lossy().to_string();
    let cands: Vec<(&str, Vec<String>)> = match session() {
        DisplayKind::Wayland => vec![
            ("grim", vec![p.clone()]),
            ("gnome-screenshot", vec!["-f".into(), p.clone()]),
            ("spectacle", vec!["-b".into(), "-n".into(), "-o".into(), p.clone()]),
        ],
        _ => vec![
            ("maim", vec![p.clone()]),
            ("scrot", vec![p.clone()]),
            ("import", vec!["-window".into(), "root".into(), p.clone()]),
        ],
    };
    match try_tools(&cands, SHOT_TIMEOUT).await {
        Ok(_) if Path::new(&p).exists() => Ok(()),
        Ok(_) => Err("screenshot tool ran but produced no file".to_string()),
        Err(e) => Err(format!("desktop screenshot failed: {}", e)),
    }
}

/// Move the pointer to absolute `(x, y)`.
pub async fn mouse_move(x: i64, y: i64) -> Result<String, String> {
    guard_display()?;
    let cands: Vec<(&str, Vec<String>)> = match session() {
        DisplayKind::Wayland => vec![("ydotool", vec!["mousemove".into(), s(x), s(y)])],
        _ => vec![
            ("xdotool", vec!["mousemove".into(), s(x), s(y)]),
            ("ydotool", vec!["mousemove".into(), s(x), s(y)]),
        ],
    };
    try_tools(&cands, INPUT_TIMEOUT)
        .await
        .map(|_| format!("moved pointer to ({}, {})", x, y))
}

/// Left-click at absolute `(x, y)`.
pub async fn mouse_click(x: i64, y: i64) -> Result<String, String> {
    guard_display()?;
    let cands: Vec<(&str, Vec<String>)> = match session() {
        DisplayKind::Wayland => vec![
            ("ydotool", vec!["mousemove".into(), s(x), s(y)]),
            ("ydotool", vec!["click".into(), "1".into()]),
        ],
        _ => vec![(
            "xdotool",
            vec![
                "mousemove".into(),
                "--sync".into(),
                s(x),
                s(y),
                "click".into(),
                "1".into(),
            ],
        )],
    };
    // Wayland needs two steps (move then click); run them in sequence.
    if session() == DisplayKind::Wayland {
        run_ok("ydotool", &["mousemove".to_string(), s(x), s(y)], INPUT_TIMEOUT).await?;
        run_ok("ydotool", &["click".to_string(), "1".to_string()], INPUT_TIMEOUT).await?;
        return Ok(format!("clicked at ({}, {})", x, y));
    }
    try_tools(&cands, INPUT_TIMEOUT)
        .await
        .map(|_| format!("clicked at ({}, {})", x, y))
}

/// Type a text string into the focused window.
pub async fn keyboard_type(text: &str) -> Result<String, String> {
    guard_display()?;
    if text.is_empty() {
        return Err("keyboard_type requires non-empty text".to_string());
    }
    let cands: Vec<(&str, Vec<String>)> = match session() {
        DisplayKind::Wayland => vec![
            ("wtype", vec![text.to_string()]),
            ("ydotool", vec!["type".into(), text.to_string()]),
        ],
        _ => vec![("xdotool", vec!["type".into(), "--".into(), text.to_string()])],
    };
    try_tools(&cands, INPUT_TIMEOUT)
        .await
        .map(|_| format!("typed {} chars", text.chars().count()))
}

/// Press a key combo like `ctrl+t` or `Return`.
pub async fn key_press(combo: &str) -> Result<String, String> {
    guard_display()?;
    if combo.trim().is_empty() {
        return Err("key_press requires a combo (e.g. 'ctrl+t')".to_string());
    }
    let cands: Vec<(&str, Vec<String>)> = match session() {
        DisplayKind::Wayland => vec![
            ("wtype", vec!["-k".into(), combo.to_string()]),
            ("ydotool", vec!["key".into(), combo.to_string()]),
        ],
        _ => vec![("xdotool", vec!["key".into(), combo.to_string()])],
    };
    try_tools(&cands, INPUT_TIMEOUT)
        .await
        .map(|_| format!("pressed '{}'", combo))
}

/// Launch an application/command detached (works even before a window is mapped).
pub fn app_launch(cmd: &str) -> Result<String, String> {
    if cmd.trim().is_empty() {
        return Err("app_launch requires a command".to_string());
    }
    let spawned = std::process::Command::new("setsid")
        .arg("sh")
        .arg("-c")
        .arg(cmd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .or_else(|_| {
            std::process::Command::new("sh")
                .arg("-c")
                .arg(cmd)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
        })
        .map_err(|e| format!("failed to launch '{}': {}", cmd, e))?;
    Ok(format!("launched '{}' (pid {})", cmd, spawned.id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_display_servers() {
        assert_eq!(classify(Some("wayland-0"), None, None), DisplayKind::Wayland);
        assert_eq!(classify(None, Some(":0"), None), DisplayKind::X11);
        assert_eq!(classify(None, None, Some("x11")), DisplayKind::X11);
        assert_eq!(classify(None, None, Some("wayland")), DisplayKind::Wayland);
        // Wayland wins when XWayland also sets DISPLAY.
        assert_eq!(classify(Some("wayland-1"), Some(":0"), None), DisplayKind::Wayland);
        assert_eq!(classify(None, None, None), DisplayKind::Headless);
        assert_eq!(classify(Some(""), Some("  "), Some("")), DisplayKind::Headless);
        assert_eq!(DisplayKind::Headless.as_str(), "headless");
    }

    #[tokio::test]
    async fn headless_actions_error_cleanly() {
        // Only meaningful on a display-less host (this VM); skip if a display is present.
        if session() != DisplayKind::Headless {
            return;
        }
        assert!(!available());
        assert_eq!(status_line(), "headless");
        let results: Vec<Result<(), String>> = vec![
            screenshot(Path::new("/tmp/kennari-desktop-should-not-exist.png")).await,
            mouse_move(10, 10).await.map(|_| ()),
            mouse_click(10, 10).await.map(|_| ()),
            keyboard_type("hi").await.map(|_| ()),
            key_press("Return").await.map(|_| ()),
        ];
        for r in results {
            let e = r.expect_err("desktop action must fail headless");
            assert!(e.contains("headless"), "{}", e);
        }
        // app_launch does not need a display, but still validates its input.
        assert!(app_launch("").is_err());
    }
}
