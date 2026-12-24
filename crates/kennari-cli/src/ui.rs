//! Kennari terminal rendering: the plum → banana palette, the half-block scorpion, the home card,
//! framed callouts and panels, the status bar and the composer/popup primitives.
//!
//! Everything renders inline with raw truecolor ANSI (no alternate screen) so terminal scrollback
//! and native mouse selection keep working. Colors switch off for non-TTY output and when
//! `NO_COLOR` is set. Render functions return `String`/`Vec<String>` so they can be unit-tested.

use console::{strip_ansi_codes, truncate_str};
use unicode_width::UnicodeWidthStr;
use kennari_protocol::{Mode, PluginInfo, RiskReport, SkillInfo};
use std::sync::atomic::{AtomicBool, Ordering};

pub type Rgb = (u8, u8, u8);

/// Visible display width of a styled string: ANSI escapes stripped, then `unicode-width`.
pub fn vis_width(s: &str) -> usize {
    UnicodeWidthStr::width(strip_ansi_codes(s).as_ref())
}

/// Wine Plum: inactive borders and panel accents. Too dark for text on a dark terminal.
pub const PLUM: Rgb = (88, 38, 48);
/// Dusty Mauve: default borders, secondary headers, the scorpion's body.
pub const MAUVE: Rgb = (165, 70, 87);
/// Sandy Brown: active borders, highlights, telemetry labels.
pub const SANDY: Rgb = (241, 166, 106);
/// Vibrant Coral: errors, guard rejections, alert accents, the scorpion's tail.
pub const CORAL: Rgb = (242, 97, 87);
/// Banana Cream: focused badges, high-contrast callouts, the stinger. Never a large fill.
pub const BANANA: Rgb = (247, 238, 127);
/// Neutral body text.
pub const CREAM: Rgb = (240, 226, 210);
/// Neutral secondary text.
pub const MUTED: Rgb = (176, 168, 156);

static COLOR: AtomicBool = AtomicBool::new(true);

pub fn set_color(on: bool) {
    COLOR.store(on, Ordering::Relaxed);
}
pub fn color_enabled() -> bool {
    COLOR.load(Ordering::Relaxed)
}

// -------------------------------------------------------------------------------------------
// Styling primitives
// -------------------------------------------------------------------------------------------

fn sty(s: &str, c: Rgb, bold: bool, italic: bool) -> String {
    if !color_enabled() || s.is_empty() {
        return s.to_string();
    }
    format!(
        "\x1b[{}{}38;2;{};{};{}m{}\x1b[0m",
        if bold { "1;" } else { "" },
        if italic { "3;" } else { "" },
        c.0,
        c.1,
        c.2,
        s
    )
}

pub fn paint(s: &str, c: Rgb) -> String {
    sty(s, c, false, false)
}
pub fn bold(s: &str, c: Rgb) -> String {
    sty(s, c, true, false)
}
pub fn italic(s: &str, c: Rgb) -> String {
    sty(s, c, false, true)
}
pub fn dim(s: &str) -> String {
    paint(s, MUTED)
}

/// A telemetry label (`ctx`, `vision:`, `Input tokens`).
pub fn label(s: &str) -> String {
    paint(s, SANDY)
}

pub fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Autopilot => "autopilot",
        Mode::Copilot => "copilot",
        Mode::Mentor => "mentor",
    }
}

pub fn parse_mode(s: &str) -> Option<Mode> {
    match s.trim().to_lowercase().as_str() {
        "autopilot" => Some(Mode::Autopilot),
        "copilot" => Some(Mode::Copilot),
        "mentor" => Some(Mode::Mentor),
        _ => None,
    }
}

/// Real terminal width via crossterm; `COLUMNS` as a fallback; 80 as the last resort.
pub fn term_cols() -> usize {
    crossterm::terminal::size()
        .ok()
        .map(|(c, _)| c as usize)
        .filter(|c| *c > 0)
        .or_else(|| std::env::var("COLUMNS").ok().and_then(|c| c.parse().ok()))
        .unwrap_or(80)
}

/// Real terminal height via crossterm; `LINES` as a fallback; 24 as the last resort.
pub fn term_rows() -> usize {
    crossterm::terminal::size()
        .ok()
        .map(|(_, r)| r as usize)
        .filter(|r| *r > 0)
        .or_else(|| std::env::var("LINES").ok().and_then(|r| r.parse().ok()))
        .unwrap_or(24)
}

/// Plain (uncolored) visible text of a rendered row.
#[allow(dead_code)]
pub fn plain(s: &str) -> String {
    strip_ansi_codes(s).to_string()
}

/// Truncate a styled row to at most `cols` display columns so it can never soft-wrap.
pub fn clamp_line(s: &str, cols: usize) -> String {
    if vis_width(s) > cols {
        truncate_str(s, cols, "").to_string()
    } else {
        s.to_string()
    }
}

/// Greedy word wrap on plain text to `width` display columns.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut out = Vec::new();
    for para in text.lines() {
        if para.trim().is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        for word in para.split_whitespace() {
            let need = if cur.is_empty() { 0 } else { 1 } + word.chars().count();
            if !cur.is_empty() && cur.chars().count() + need > width {
                out.push(std::mem::take(&mut cur));
            }
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(word);
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    out
}

// -------------------------------------------------------------------------------------------
// Home screen: scorpion | session info
// -------------------------------------------------------------------------------------------

/// `~`-relative path for display.
pub fn home_relative(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && path.starts_with(&h) => format!("~{}", &path[h.len()..]),
        _ => path.to_string(),
    }
}

pub fn clamp_str(s: &str, max: usize) -> String {
    truncate_str(s, max, "…").to_string()
}

/// Session facts shown in the home screen's right column.
pub struct HomeInfo<'a> {
    pub mode: Mode,
    pub model: &'a str,
    pub branch: &'a str,
    pub cwd: &'a str,
    /// Eyes summary, e.g. `off · tier cpu` or `qwen3-vl:4b · tier 4b`.
    pub eyes: &'a str,
    pub skills: usize,
    pub plugins: usize,
    pub mcp_tools: usize,
}

/// Pad (or clamp) a styled row to exactly `w` display columns.
fn pad_to(s: &str, w: usize) -> String {
    let s = clamp_line(s, w);
    let vis = vis_width(&s);
    format!("{}{}", s, " ".repeat(w.saturating_sub(vis)))
}

/// The scorpion, side on: open pincer left, tail arched over the back. One character is one
/// square pixel (`B` body, `T` tail, `S` stinger); two rows share a terminal row as half blocks.
const SCORPION: [&str; 12] = [
    "............TTTTT...",
    "..........TTT..TTT..",
    ".........SS......TT.",
    ".........S........TT",
    "BB..BB............TT",
    "B....BB..........TT.",
    "BB...BB.BBBBBBB.TTT.",
    ".BBBBB.BBBBBBBBBTT..",
    "...BBBBBBBBBBBBBB...",
    ".....BBBBBBBBBBB....",
    "....B..B..B..B..B...",
    "...B..B...B...B..B..",
];
const SCORPION_W: usize = 20;

/// The scorpion at `scale` cells per pixel: `20·scale` columns by `6·scale` rows.
fn scorpion(scale: usize) -> Vec<String> {
    let color = |x: usize, y: usize| match SCORPION[y / scale].as_bytes()[x / scale] {
        b'B' => Some(MAUVE),
        b'T' => Some(CORAL),
        b'S' => Some(BANANA),
        _ => None,
    };
    (0..SCORPION.len() * scale / 2)
        .map(|row| {
            (0..SCORPION_W * scale)
                .map(|x| match (color(x, row * 2), color(x, row * 2 + 1)) {
                    (None, None) => " ".to_string(),
                    (Some(c), None) => paint("▀", c),
                    (None, Some(c)) => paint("▄", c),
                    (Some(a), Some(b)) if a == b || !color_enabled() => paint("█", a),
                    // Two colors in one cell: the lower pixel is the background.
                    (Some(a), Some(b)) => format!("\x1b[48;2;{};{};{}m{}", b.0, b.1, b.2, paint("▀", a)),
                })
                .collect()
        })
        .collect()
}

/// `--splash`: the large scorpion, or the small one, or nothing, whatever fits `w` columns.
pub fn splash(w: usize) -> Vec<String> {
    match w / SCORPION_W {
        0 => Vec::new(),
        1 => scorpion(1),
        _ => scorpion(2),
    }
}

/// The home screen, rendered **once** at startup: a card at most 96 columns wide with the
/// scorpion beside the session facts. Below 60 columns the scorpion is dropped.
pub fn home_screen(info: &HomeInfo, w: usize, _rows: usize) -> Vec<String> {
    let width = w.clamp(12, 96);
    let vision = if info.eyes.starts_with("off") || info.eyes.is_empty() { "off" } else { "on" };
    let mark = if w >= 60 { scorpion(1) } else { Vec::new() };
    let room = width - 4 - if mark.is_empty() { 0 } else { SCORPION_W + 3 };
    let details = [
        paint(&clamp_str(info.model, room), CREAM),
        mode_badge(info.mode),
        dim(&clamp_str(&format!("{} · {}", home_relative(info.cwd), info.branch), room)),
        dim(&clamp_str(&format!("{} skills · vision {}", info.skills, vision), room)),
        String::new(),
        dim("/ for commands"),
    ];
    let _ = (info.plugins, info.mcp_tools);
    let body: Vec<String> = details
        .into_iter()
        .enumerate()
        .map(|(i, detail)| match mark.get(i) {
            Some(m) => format!("{}   {}", m, detail),
            None => detail,
        })
        .collect();
    boxed("◈ kennari", &body, width, Frame::Default)
}

/// The mode name; Autopilot is badged because it acts without asking.
pub fn mode_badge(mode: Mode) -> String {
    match mode {
        Mode::Autopilot => bold(mode_name(mode), BANANA),
        _ => paint(mode_name(mode), CREAM),
    }
}

// -------------------------------------------------------------------------------------------
// Per-turn stream items (Zone 1)
// -------------------------------------------------------------------------------------------

pub fn user_bubble(text: &str, w: usize) -> Vec<String> {
    let width = if w < 60 { w } else { (w * 70 / 100).min(76) }.max(12);
    let margin = " ".repeat(w.saturating_sub(width));
    let safe: String = text.chars().map(|c| if c == '\n' { c } else { display_char(c) }).collect();
    let body: Vec<String> = wrap(&safe, width.saturating_sub(4)).iter().map(|line| paint(line, CREAM)).collect();
    boxed("YOU", &body, width, Frame::Idle).into_iter().map(|row| format!("{}{}", margin, row)).collect()
}

/// Full left-accented `│` thinking block (shown when `/think` is on).
pub fn reasoning_block(text: &str, w: usize) -> Vec<String> {
    let bar = paint("│", MAUVE);
    let body_w = w.saturating_sub(3);
    let mut rows = Vec::new();
    for line in wrap(text.trim_end(), body_w) {
        rows.push(clamp_line(&format!("{} {}", bar, paint(&line, MUTED)), w));
    }
    rows
}

/// Number of wrapped lines `text` occupies at width `w`.
pub fn thinking_lines(text: &str, w: usize) -> usize {
    wrap(text.trim_end(), w.saturating_sub(3)).len()
}

/// Rolling live window: the last `max_rows` wrapped thinking lines (one row spent on an
/// `… N earlier lines` marker when older lines scrolled out).
pub fn thinking_tail(text: &str, w: usize, max_rows: usize) -> Vec<String> {
    let bar = paint("│", MAUVE);
    let lines = wrap(text.trim_end(), w.saturating_sub(3));
    let max_rows = max_rows.max(2);
    let (hidden, shown) = if lines.len() > max_rows {
        let keep = max_rows - 1;
        (lines.len() - keep, &lines[lines.len() - keep..])
    } else {
        (0, &lines[..])
    };
    let mut rows = Vec::new();
    if hidden > 0 {
        rows.push(clamp_line(&format!("{} {}", bar, dim(&format!("… {} earlier lines", hidden))), w));
    }
    for l in shown {
        rows.push(clamp_line(&format!("{} {}", bar, paint(l, MUTED)), w));
    }
    rows
}

/// One-line collapsed thinking marker left in the stream once a step finishes.
pub fn thinking_collapsed(lines: usize, w: usize) -> String {
    clamp_line(
        &format!("{} {}", paint("▸", MAUVE), paint(&format!("thinking · {} line{}", lines, if lines == 1 { "" } else { "s" }), MUTED)),
        w,
    )
}

/// Style inline `**bold**` and `` `code` `` spans. Markers are always stripped (even with color off)
/// so the plain text reads cleanly.
fn style_inline(line: &str) -> String {
    let mut out = String::new();
    let mut plain = String::new();
    let mut rest = line;
    loop {
        if rest.is_empty() {
            break;
        }
        if let Some(s) = rest.strip_prefix("**") {
            if let Some(end) = s.find("**") {
                if !plain.is_empty() {
                    out.push_str(&paint(&plain, CREAM));
                    plain.clear();
                }
                out.push_str(&bold(&s[..end], CREAM));
                rest = &s[end + 2..];
                continue;
            }
        }
        if let Some(s) = rest.strip_prefix('`') {
            if let Some(end) = s.find('`') {
                if !plain.is_empty() {
                    out.push_str(&paint(&plain, CREAM));
                    plain.clear();
                }
                out.push_str(&paint(&s[..end], SANDY));
                rest = &s[end + 1..];
                continue;
            }
        }
        let mut it = rest.chars();
        plain.push(it.next().unwrap());
        rest = it.as_str();
    }
    if !plain.is_empty() {
        out.push_str(&paint(&plain, CREAM));
    }
    out
}

/// Final assistant prose: no `│` gutter. Renders `#` headings, `-`/`*` bullets, fenced code
/// blocks and inline `**bold**` / `` `code` `` (markers are always stripped, even without color).
pub fn answer_block(text: &str, w: usize) -> Vec<String> {
    let w = w.max(8);
    let mut rows: Vec<String> = Vec::new();
    let mut in_code = false;
    for raw in text.trim_end().lines() {
        let t = raw.trim_start();
        if t.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            rows.push(clamp_line(&format!("  {}", paint(raw, CREAM)), w));
            continue;
        }
        if t.is_empty() {
            rows.push(String::new());
            continue;
        }
        if t.starts_with('#') {
            let title = t.trim_start_matches('#').trim();
            for l in wrap(title, w) {
                rows.push(clamp_line(&bold(&l.replace("**", ""), SANDY), w));
            }
            continue;
        }
        let bullet = ["- ", "* ", "+ "].iter().find_map(|m| t.strip_prefix(*m));
        if let Some(rest) = bullet {
            for (i, l) in wrap(rest, w.saturating_sub(2)).iter().enumerate() {
                let lead = if i == 0 { format!("{} ", paint("•", SANDY)) } else { "  ".to_string() };
                rows.push(clamp_line(&format!("{}{}", lead, style_inline(l)), w));
            }
            continue;
        }
        for l in wrap(t, w) {
            rows.push(clamp_line(&style_inline(&l), w));
        }
    }
    rows
}

/// `◈ SKILL · <name>` stream line emitted when a skill's instructions are loaded on demand.
pub fn skill_line(name: &str, source: &str, w: usize) -> String {
    clamp_line(
        &format!(
            "{} {} {}",
            paint("◈", SANDY),
            bold(&format!("SKILL · {}", name), SANDY),
            dim(&format!("({})", source))
        ),
        w,
    )
}

/// `↻ fallback → <to_model>` with the source and reason in muted text.
pub fn fallback_line(from: &str, to: &str, reason: &str, w: usize) -> String {
    clamp_line(
        &format!(
            "{} {} {}",
            paint("↻", CORAL),
            bold(&format!("fallback → {}", to), SANDY),
            dim(&format!("(from {} · {})", from, reason))
        ),
        w,
    )
}

/// Line-by-line diff of `old` → `new`: `(' ' | '-' | '+', line)`, removals before additions.
fn line_diff<'a>(old: &'a str, new: &'a str) -> Vec<(char, &'a str)> {
    /// Largest LCS table (old × new changed lines); beyond it the block is shown as replaced.
    const MAX_CELLS: usize = 250_000;
    let split = |s: &'a str| -> Vec<&'a str> { if s.is_empty() { Vec::new() } else { s.split('\n').collect() } };
    let (a, b) = (split(old), split(new));
    let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let foot = a[head..].iter().rev().zip(b[head..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (ma, mb) = (&a[head..a.len() - foot], &b[head..b.len() - foot]);

    let mut out: Vec<(char, &str)> = a[..head].iter().map(|l| (' ', *l)).collect();
    if ma.len().saturating_mul(mb.len()) > MAX_CELLS {
        out.extend(ma.iter().map(|l| ('-', *l)));
        out.extend(mb.iter().map(|l| ('+', *l)));
    } else {
        // lcs[i][j] = longest common subsequence of ma[i..] and mb[j..].
        let width = mb.len() + 1;
        let mut lcs = vec![0u32; (ma.len() + 1) * width];
        for i in (0..ma.len()).rev() {
            for j in (0..mb.len()).rev() {
                lcs[i * width + j] = if ma[i] == mb[j] {
                    lcs[(i + 1) * width + j + 1] + 1
                } else {
                    lcs[(i + 1) * width + j].max(lcs[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < ma.len() || j < mb.len() {
            if i < ma.len() && j < mb.len() && ma[i] == mb[j] {
                out.push((' ', ma[i]));
                i += 1;
                j += 1;
            } else if j == mb.len() || (i < ma.len() && lcs[(i + 1) * width + j] >= lcs[i * width + j + 1]) {
                out.push(('-', ma[i]));
                i += 1;
            } else {
                out.push(('+', mb[j]));
                j += 1;
            }
        }
    }
    out.extend(a[a.len() - foot..].iter().map(|l| (' ', *l)));
    out
}

/// Most diff rows shown for one edit.
const DIFF_MAX_ROWS: usize = 12;

/// A finished `patch_file` as an open panel: `╭─ ✓ Edited <path> +A −R ───`, then the changed
/// lines with one dim line of context around each change, capped at `DIFF_MAX_ROWS`.
pub fn patch_rows(path: &str, old: &str, new: &str, w: usize) -> Vec<String> {
    let w = box_width(w);
    let diff = line_diff(old, new);
    let count = |sign: char| diff.iter().filter(|(s, _)| *s == sign).count();
    let stat = format!("{} {}", bold(&format!("+{}", count('+')), BANANA), bold(&format!("−{}", count('-')), CORAL));
    let lead = format!("{} {} ", paint("✓", SANDY), bold("Edited", CREAM));
    let room = w.saturating_sub(vis_width(&lead) + vis_width(&stat) + 6).max(4);
    let header = format!("{}{} {}", lead, paint(&clamp_str(path, room), CREAM), stat);

    let changed = |i: usize| diff.get(i).is_some_and(|(s, _)| *s != ' ');
    let shown: Vec<usize> = (0..diff.len())
        .filter(|&i| {
            let context = changed(i + 1) || (i > 0 && changed(i - 1));
            changed(i) || (context && !diff[i].1.trim().is_empty())
        })
        .collect();
    if shown.is_empty() {
        return vec![clamp_line(&header, w)];
    }
    let mut rows = vec![open_top(&header, w, Frame::Default)];
    // Never replace a single leftover row by a "1 more" marker of the same height.
    let limit = if shown.len() > DIFF_MAX_ROWS { DIFF_MAX_ROWS - 1 } else { shown.len() };
    for &i in &shown[..limit] {
        let (sign, line) = diff[i];
        // Tabs become spaces; other control characters must not reach the terminal raw.
        let text: String = line.replace('\t', "    ").chars().map(display_char).collect();
        let text = clamp_str(&text, w.saturating_sub(4).max(1));
        let (mark, color) = match sign {
            '+' => (bold("+", BANANA), CREAM),
            '-' => (bold("-", CORAL), CORAL),
            _ => (" ".to_string(), MUTED),
        };
        rows.push(open_row(&format!("{} {}", mark, paint(&text, color)), w, Frame::Default));
    }
    let hidden = shown.len() - limit;
    let note = if hidden > 0 { dim(&format!("… {} more lines", hidden)) } else { String::new() };
    rows.push(open_bottom(&note, w, Frame::Default));
    rows
}

/// Risk bar `[■■■□□□□□□□] 30/100`.
fn risk_bar(score: u8) -> String {
    let score = score.min(100);
    let filled = ((score as usize + 5) / 10).min(10);
    let color = if score < 34 {
        SANDY
    } else if score < 67 {
        BANANA
    } else {
        CORAL
    };
    format!(
        "{}{}{}{} {}",
        paint("[", MUTED),
        paint(&"■".repeat(filled), color),
        paint(&"□".repeat(10 - filled), PLUM),
        paint("]", MUTED),
        bold(&format!("{}/100", score), color)
    )
}


// -------------------------------------------------------------------------------------------
// Boxed callouts
// -------------------------------------------------------------------------------------------

/// Width used for stream boxes: the terminal width, capped so they never stretch on ultrawides.
pub fn box_width(w: usize) -> usize {
    w.clamp(12, 100)
}

/// The state a card or panel border expresses. Every frame uses the same rounded glyphs; only
/// the colors differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    /// Past or inactive content.
    Idle,
    /// Ordinary panels.
    Default,
    /// The running turn and live guidance.
    Active,
    /// Needs a decision from the user.
    Alert,
    /// Failures and rejections.
    Error,
}

impl Frame {
    /// `(border, title)` colors.
    pub fn colors(self) -> (Rgb, Rgb) {
        match self {
            Frame::Idle => (PLUM, MAUVE),
            Frame::Default => (MAUVE, SANDY),
            Frame::Active => (SANDY, SANDY),
            Frame::Alert => (BANANA, BANANA),
            Frame::Error => (CORAL, CORAL),
        }
    }
}

/// A Unicode box `╭─ TITLE ───╮ │ body │ ╰───╯` exactly `w` columns wide. `body` rows are styled
/// strings; each is clamped/padded to the inner width (`w - 4`).
pub fn boxed(title: &str, body: &[String], w: usize, frame: Frame) -> Vec<String> {
    let w = w.max(12);
    let (border, title_color) = frame.colors();
    let title = clamp_str(title, w.saturating_sub(6));
    let fill = w.saturating_sub(vis_width(&title) + 5);
    let mut rows = vec![format!(
        "{}{}{}",
        paint("╭─ ", border),
        bold(&title, title_color),
        paint(&format!(" {}╮", "─".repeat(fill)), border),
    )];
    for line in body {
        rows.push(format!("{} {} {}", paint("│", border), pad_to(line, w - 4), paint("│", border)));
    }
    rows.push(paint(&format!("╰{}╯", "─".repeat(w - 2)), border));
    rows
}

/// Top of an open panel, `╭─ title ─────`, exactly `w` columns. Open panels have no right edge,
/// so their text can be selected cleanly. `title` is already styled.
pub fn open_top(title: &str, w: usize, frame: Frame) -> String {
    let border = frame.colors().0;
    let title = clamp_line(title, w.saturating_sub(4));
    let fill = w.saturating_sub(vis_width(&title) + 4);
    clamp_line(&format!("{}{}{}", paint("╭─ ", border), title, paint(&format!(" {}", "─".repeat(fill)), border)), w)
}

/// One body row of an open panel.
pub fn open_row(content: &str, w: usize, frame: Frame) -> String {
    clamp_line(&format!("{} {}", paint("│", frame.colors().0), content), w)
}

/// Bottom of an open panel: `╰──────`, or `╰─ note` when there is a (styled) closing note.
pub fn open_bottom(note: &str, w: usize, frame: Frame) -> String {
    let border = frame.colors().0;
    if note.is_empty() {
        paint(&format!("╰{}", "─".repeat(w.saturating_sub(1))), border)
    } else {
        clamp_line(&format!("{}{}", paint("╰─ ", border), note), w)
    }
}

/// Wrap plain `text` to the inner width of a box `w` wide, painting each row.
fn wrapped_body(text: &str, w: usize, color: Rgb) -> Vec<String> {
    wrap(text, w.saturating_sub(4)).iter().map(|l| paint(l, color)).collect()
}

/// `fmt_dur(14_200)` → `14.2s`; `fmt_dur(125_000)` → `2m 05s`.
pub fn fmt_dur(ms: u64) -> String {
    if ms >= 60_000 {
        format!("{}m {:02}s", ms / 60_000, (ms / 1000) % 60)
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

fn steps_label(steps: u8) -> String {
    format!("{} step{}", steps, if steps == 1 { "" } else { "s" })
}

/// Mentor guidance box: key explanations and trade-offs pop out of the stream.
pub fn mentor_box(text: &str, w: usize) -> Vec<String> {
    let w = box_width(w);
    let body: Vec<String> = answer_block(text, w.saturating_sub(4));
    boxed("◈ MENTOR · ARCHITECTURE & RISK", &body, w, Frame::Active)
}

/// Think-Twice prompt: alert (error at 85+) box with the action, impact and decision keys.
pub fn think_twice_card(report: &RiskReport, w: usize) -> Vec<String> {
    let w = box_width(w);
    let frame = if report.score >= 85 { Frame::Error } else { Frame::Alert };
    let mut body = vec![
        format!("{} {}", dim("risk  "), risk_bar(report.score)),
        format!("{} {}", dim("action"), paint(&clamp_str(&report.target, w.saturating_sub(13)), CREAM)),
    ];
    body.extend(wrapped_body(&report.reason, w, CREAM));
    for l in wrap(&report.impact, w.saturating_sub(4)) {
        body.push(italic(&l, MUTED));
    }
    body.push(String::new());
    body.push(format!(
        "{} {} {} {} {}",
        bold("[y]", BANANA),
        dim("allow once ·"),
        bold("[a]", BANANA),
        dim("allow session ·"),
        format!("{} {}", bold("[n]", BANANA), dim("abort")),
    ));
    boxed(&format!("⚠ THINK TWICE · risk {}/100", report.score), &body, w, frame)
}

/// End-of-turn card: outcome, modified files and any served URLs.
pub fn task_complete_box(steps: u8, duration_ms: u64, files: &[String], urls: &[String], outcome: &str, w: usize) -> Vec<String> {
    let w = box_width(w);
    let mut body: Vec<String> = Vec::new();
    for l in wrap(outcome.trim(), w.saturating_sub(4)).into_iter().take(3) {
        body.push(paint(&l, CREAM));
    }
    if body.is_empty() {
        body.push(dim("done"));
    }
    if files.is_empty() {
        body.push(dim("no files changed"));
    } else {
        for f in files.iter().take(6) {
            body.push(format!("{} {}", paint("▸", SANDY), paint(&clamp_str(f, w.saturating_sub(8)), CREAM)));
        }
        if files.len() > 6 {
            body.push(dim(&format!("… and {} more", files.len() - 6)));
        }
    }
    for u in urls.iter().take(3) {
        body.push(format!("{} {}", paint("⇗", SANDY), paint(&clamp_str(u, w.saturating_sub(8)), SANDY)));
    }
    boxed(
        &format!("✓ TASK COMPLETE · {} · {}", steps_label(steps), fmt_dur(duration_ms)),
        &body,
        w,
        Frame::Default,
    )
}

/// Failure card with the exact error and a next-step hint.
pub fn task_failed_box(error: &str, hint: &str, w: usize) -> Vec<String> {
    let w = box_width(w);
    let mut body = wrapped_body(error.trim(), w, CORAL);
    if !hint.is_empty() {
        body.push(String::new());
        for l in wrap(hint, w.saturating_sub(6)) {
            body.push(format!("{} {}", paint("→", SANDY), dim(&l)));
        }
    }
    boxed("✕ TASK FAILED", &body, w, Frame::Error)
}

/// Cancel card. `forced` is the CLI's 2-second safety reset (daemon never acknowledged).
pub fn turn_cancelled_box(steps: u8, duration_ms: u64, forced: bool, w: usize) -> Vec<String> {
    let w = box_width(w);
    let (title, note) = if forced {
        (
            "⚠ TURN CANCELLED (FORCED)".to_string(),
            "The daemon did not acknowledge within 2s; the UI was reset. Late events are discarded.",
        )
    } else {
        (
            format!("⚠ TURN CANCELLED · {} · {}", steps_label(steps), fmt_dur(duration_ms)),
            "Stopped. The session is still alive — send a new prompt.",
        )
    };
    boxed(&title, &wrapped_body(note, w, CREAM), w, if forced { Frame::Error } else { Frame::Idle })
}

/// Cumulative token accounting behind `/usage`.
#[derive(Debug, Default, Clone)]
pub struct UsageStats {
    pub prompt: u64,
    pub completion: u64,
    pub reasoning: u64,
    pub calls: u64,
    /// Total streamed-response wall time (for the average tok/s).
    pub gen_ms: u64,
    pub used: u64,
    pub max: u64,
}

impl UsageStats {
    /// Average completion tokens per second across all calls.
    pub fn avg_tps(&self) -> Option<f64> {
        (self.gen_ms > 0 && self.completion > 0).then(|| self.completion as f64 / (self.gen_ms as f64 / 1000.0))
    }
}

fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Compact Hermes-style usage summary box.
pub fn usage_box(u: &UsageStats, session_ms: u64, w: usize) -> Vec<String> {
    let w = box_width(w);
    let row = |k: &str, v: String| format!("{} {}", label(&format!("{:<17}", k)), paint(&v, CREAM));
    let pct = pct_of(u.used, u.max);
    let body = vec![
        row("Input tokens", thousands(u.prompt)),
        row("Output tokens", thousands(u.completion)),
        row("Reasoning tokens", thousands(u.reasoning)),
        row("API calls", u.calls.to_string()),
        format!(
            "{} {} {} {}",
            label(&format!("{:<17}", "Context")),
            ctx_bar(pct, 12),
            paint(&format!("{}%", pct), CREAM),
            dim(&format!("{}/{}", fmt_tokens(u.used), fmt_tokens(u.max))),
        ),
        row("Avg speed", u.avg_tps().map(|t| format!("{:.0} tok/s", t)).unwrap_or_else(|| "—".into())),
        row("Session time", fmt_dur(session_ms)),
    ];
    boxed("◈ USAGE", &body, w, Frame::Default)
}

/// `/plugins`: one row per plugin with live status, inside a box.
pub fn plugins_box(plugins: &[PluginInfo], w: usize) -> Vec<String> {
    let w = box_width(w);
    let inner = w.saturating_sub(4);
    let mut body: Vec<String> = Vec::new();
    if plugins.is_empty() {
        body.push(dim("no plugins configured"));
        body.push(dim("add stdio MCP servers to ~/.kennari/plugins.json:"));
        body.push(dim(r#"[{"name":"fs","command":"npx","args":["-y","<server>"],"enabled":true}]"#));
    }
    for p in plugins {
        let (mark, state) = match p.status.as_str() {
            "connected" => (
                paint("●", SANDY),
                paint(&format!("connected · {} tool{}", p.tools, if p.tools == 1 { "" } else { "s" }), SANDY),
            ),
            "connecting" => (paint("◌", BANANA), paint("connecting…", BANANA)),
            "active" => (paint("●", SANDY), paint("configured", SANDY)),
            "error" => (bold("✖", CORAL), paint("error", CORAL)),
            _ => (dim("○"), dim("disabled")),
        };
        let name_room = inner.saturating_sub(2 + vis_width(&state) + 2);
        body.push(format!(
            "{} {}  {}",
            mark,
            bold(&clamp_str(&p.name, name_room.max(4)), CREAM),
            state
        ));
        let sub = if p.status == "error" && !p.detail.is_empty() { &p.detail } else { &p.command };
        body.push(format!("  {}", dim(&clamp_str(sub, inner.saturating_sub(2)))));
    }
    boxed("◈ PLUGINS · MCP", &body, w, Frame::Default)
}

/// First line of `desc`, at most `max` display columns, with `...` when cut.
pub fn truncate_desc(desc: &str, max: usize) -> String {
    let first = desc.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if first.chars().count() > max {
        let cut: String = first.chars().take(max.saturating_sub(3)).collect();
        format!("{}...", cut.trim_end())
    } else {
        first.to_string()
    }
}

/// `/skills`: one compact line per skill (descriptions cut to ~70 chars).
pub fn skills_box(skills: &[SkillInfo], w: usize) -> Vec<String> {
    let w = box_width(w);
    let inner = w.saturating_sub(4);
    let mut body: Vec<String> = Vec::new();
    if skills.is_empty() {
        body.push(dim("no skills found (add <cwd>/.kennari/skills/<name>/SKILL.md)"));
    }
    for s in skills {
        let mark = if s.enabled { paint("•", SANDY) } else { dim("·") };
        let off = if s.enabled { "" } else { " (off)" };
        let name_w = vis_width(&s.name) + off.len();
        let room = inner.saturating_sub(name_w + 3).min(70);
        body.push(format!(
            "{} {}{} {}",
            mark,
            bold(&s.name, CREAM),
            dim(off),
            dim(&truncate_desc(&s.description, room.max(8)))
        ));
    }
    body.push(dim("/skill <name> pin · /skill <name> --info · /skills on|off <name>"));
    boxed(&format!("◈ SKILLS · {}", skills.len()), &body, w, Frame::Default)
}

/// `/skill <name> --info`: the full description, wrapped.
pub fn skill_info_box(s: &SkillInfo, w: usize) -> Vec<String> {
    let w = box_width(w);
    let mut body = vec![format!(
        "{} {}  {} {}",
        label("source"),
        paint(&s.source, CREAM),
        label("enabled"),
        paint(if s.enabled { "yes" } else { "no" }, CREAM)
    )];
    body.push(String::new());
    let desc = if s.description.is_empty() { "(no description)" } else { s.description.as_str() };
    body.extend(wrapped_body(desc, w, CREAM));
    boxed(&format!("◈ SKILL · {}", s.name), &body, w, Frame::Default)
}

/// A generic titled box for short slash-command output.
pub fn info_box(title: &str, lines: &[String], w: usize) -> Vec<String> {
    let w = box_width(w);
    boxed(title, lines, w, Frame::Default)
}

// -------------------------------------------------------------------------------------------
// Status bar (single line, never wraps)
// -------------------------------------------------------------------------------------------

/// Where the turn is, for the right-hand status field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Ready,
    Working,
    Cancelling,
}

impl RunState {
    pub fn frame(self) -> Frame {
        match self {
            RunState::Ready => Frame::Default,
            RunState::Working => Frame::Active,
            RunState::Cancelling => Frame::Error,
        }
    }
}

/// Everything the status bar shows.
pub struct StatusInfo<'a> {
    pub model: &'a str,
    pub cwd: &'a str,
    pub used: u64,
    pub max: u64,
    pub tps: Option<f64>,
    pub elapsed_ms: Option<u64>,
    pub eyes: &'a str,
    pub pc_armed: bool,
    pub state: RunState,
}

fn pct_of(used: u64, max: u64) -> u64 {
    if max == 0 {
        0
    } else {
        // Round up so any real usage shows at least 1%.
        ((used.saturating_mul(100) + max - 1) / max).min(100)
    }
}

/// `[██░░░░░░]` with `cells` cells; any usage lights at least one.
fn ctx_bar(pct: u64, cells: usize) -> String {
    let filled = ((pct as usize * cells + 99) / 100).min(cells);
    let color = if pct >= 85 { CORAL } else if pct >= 60 { BANANA } else { SANDY };
    format!(
        "{}{}{}{}",
        paint("[", MUTED),
        paint(&"█".repeat(filled), color),
        paint(&"░".repeat(cells - filled), PLUM),
        paint("]", MUTED)
    )
}

/// The last path component, for tight status bars.
pub fn cwd_base(cwd: &str) -> String {
    let base = cwd.trim_end_matches('/').rsplit('/').next().filter(|b| !b.is_empty()).unwrap_or("/");
    clamp_str(&base.chars().map(display_char).collect::<String>(), 18)
}

/// `~`-relative cwd; long paths keep only their last two components (`…/hermes-core/kennari`).
fn cwd_label(cwd: &str) -> String {
    let path: String = home_relative(cwd).chars().map(display_char).collect();
    if vis_width(&path) <= 28 {
        return path;
    }
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let short = format!("…/{}", parts[parts.len().saturating_sub(2)..].join("/"));
    if vis_width(&short) <= 28 {
        short
    } else {
        cwd_base(cwd)
    }
}

/// One-line status bar: `deepseek-v4.1-flash · ~/proj · 7.5k/1.0M [██░░░░░░] 1% · ↑ 142 t/s ·
/// 14.2s · vision: off · ✓ ready`. As the terminal narrows, vision and tok/s drop first, then the
/// context and cwd fields shorten (`ctx 1%`, last path component), then the model name shrinks and
/// cwd, elapsed and context drop. `⚡ pc: ARMED` and the run state are kept. Never wider than `w`.
pub fn status_bar(s: &StatusInfo, w: usize) -> String {
    let short_model = s.model.rsplit('/').next().unwrap_or(s.model);
    let pct = pct_of(s.used, s.max);
    let ctx_short = format!("{}/{}", fmt_tokens(s.used), fmt_tokens(s.max));
    let ctx_long = format!("{} {} {}", paint(&ctx_short, CREAM), ctx_bar(pct, 8), paint(&format!("{}%", pct), CREAM));
    let ctx_pct = format!("{} {}", label("ctx"), paint(&format!("{}%", pct), CREAM));
    let (cwd_long, cwd_short) = (cwd_label(s.cwd), cwd_base(s.cwd));
    let state = match s.state {
        RunState::Ready => format!("{} {}", paint("✓", MAUVE), dim("ready")),
        RunState::Working => format!("{} {}", paint("◈", SANDY), paint("working", SANDY)),
        RunState::Cancelling => format!("{} {}", paint("⚠", CORAL), paint("cancelling", CORAL)),
    };
    let eyes = if s.eyes.trim().is_empty() || s.eyes == "off" { "off".to_string() } else { clamp_str(s.eyes, 22) };

    // (keep-priority, rendered field). Higher priority survives longer.
    let build = |ctx: Option<&str>, cwd: &str, keep: u8, model_cap: usize| -> String {
        let mut f: Vec<(u8, String)> = vec![(9, paint(&clamp_str(short_model, model_cap), CREAM))];
        f.push((6, dim(cwd)));
        if let Some(c) = ctx {
            f.push((8, c.to_string()));
        }
        if let Some(t) = s.tps {
            f.push((4, format!("{} {}", label("↑"), dim(&format!("{:.0} t/s", t)))));
        }
        if let Some(ms) = s.elapsed_ms {
            f.push((7, dim(&fmt_dur(ms))));
        }
        f.push((3, format!("{} {}", label("vision:"), paint(&eyes, if eyes == "off" { MUTED } else { CREAM }))));
        if s.pc_armed {
            f.push((10, bold("⚡ pc: ARMED", CORAL)));
        }
        f.push((9, state.clone()));
        f.retain(|(p, _)| *p >= keep);
        f.into_iter().map(|(_, t)| t).collect::<Vec<_>>().join(&dim(" · "))
    };
    // Progressively degrade until the line fits.
    let (long, pct) = (Some(ctx_long.as_str()), Some(ctx_pct.as_str()));
    for (ctx, cwd, keep, model_cap) in [
        (long, &cwd_long, 0u8, 30),
        (long, &cwd_long, 4, 30),
        (long, &cwd_long, 6, 30),
        (pct, &cwd_long, 6, 30),
        (pct, &cwd_short, 6, 30),
        (pct, &cwd_short, 6, 14),
        (pct, &cwd_short, 6, 8),
        (pct, &cwd_short, 7, 14),
        (pct, &cwd_short, 7, 8),
        (pct, &cwd_short, 7, 5),
        (pct, &cwd_short, 8, 30),
        (None, &cwd_short, 9, 30),
    ] {
        let line = build(ctx, cwd, keep, model_cap);
        if vis_width(&line) <= w {
            return line;
        }
    }
    // Last resort: shrink the model name into whatever room the mandatory fields leave.
    let rest = vis_width(&build(None, "", 9, 1)).saturating_sub(1);
    let room = w.saturating_sub(rest + 3).max(1);
    clamp_line(&build(None, "", 9, room), w)
}

// -------------------------------------------------------------------------------------------
// Composer + slash-command popup
// -------------------------------------------------------------------------------------------

/// Placeholder shown (muted) while the composer is empty.
pub const PLACEHOLDER: &str = "Ask Kennari to build, edit, or inspect...";

/// Display glyph for one buffer char. Control characters (newline, tab, ESC, …) render as safe
/// single-cell glyphs so a pasted string can never inject terminal control sequences or break the
/// dock redraw. Display-only: the buffer itself is untouched, and every glyph is exactly one cell
/// wide, so cursor accounting is preserved.
pub fn display_char(c: char) -> char {
    match c {
        '\n' => '↵',
        '\r' => '␍',
        '\t' => '⇥',
        c if c.is_control() => '\u{FFFD}', // ESC, BEL, C1 … — kills ANSI sequence initiators too
        c => c,
    }
}

/// Map every control char in `s` to its safe display glyph (ANSI stripping alone is not enough:
/// the raw ESC must never reach the terminal).
#[cfg(test)]
pub fn sanitize_display(s: &str) -> String {
    s.chars().map(display_char).collect()
}

/// The `› ` composer row for `input` (a `char` buffer with `cursor` as a char index), windowed
/// horizontally so the cursor always stays visible within `w` columns. Returns `(row, cursor_col)`.
/// Control chars in `input` are rendered via [`display_char`] (never raw).
pub fn composer_row(input: &[char], cursor: usize, w: usize, placeholder: &str) -> (String, usize) {
    let prompt = paint("› ", SANDY);
    if input.is_empty() {
        let room = w.saturating_sub(2);
        return (format!("{}{}", prompt, paint(&clamp_str(placeholder, room), MUTED)), 2);
    }
    let cw = |c: char| vis_width(&display_char(c).to_string());
    let room = w.saturating_sub(3).max(1); // 2 for the prompt, 1 spare for the cursor cell
    let cursor = cursor.min(input.len());
    let mut start = 0;
    while input[start..cursor].iter().map(|c| cw(*c)).sum::<usize>() > room {
        start += 1;
    }
    let mut shown = String::new();
    let mut used = 0;
    for c in &input[start..] {
        if used + cw(*c) > room + 1 {
            break;
        }
        used += cw(*c);
        shown.push(display_char(*c));
    }
    let col = 2 + input[start..cursor].iter().map(|c| cw(*c)).sum::<usize>();
    (format!("{}{}", prompt, paint(&shown, CREAM)), col)
}

/// The slash popup rows (active item highlighted), at most `MAX_POPUP + 1` rows including a hint.
pub fn popup_rows(items: &[crate::complete::Item], sel: usize, w: usize) -> Vec<String> {
    if items.is_empty() {
        return Vec::new();
    }
    let visible = crate::complete::MAX_POPUP.min(items.len());
    let start = sel.saturating_sub(visible - 1).min(items.len() - visible);
    let name_w = items.iter().map(|i| vis_width(&i.label)).max().unwrap_or(0).min(24);
    let mut rows = Vec::new();
    for (i, it) in items.iter().enumerate().skip(start).take(visible) {
        let label = pad_to(&clamp_str(&it.label, name_w), name_w);
        let room = w.saturating_sub(name_w + 6);
        let desc = clamp_str(&it.desc, room);
        let row = if i == sel {
            format!("{} {}  {}", paint("▸", BANANA), bold(&label, BANANA), paint(&desc, CREAM))
        } else {
            format!("  {}  {}", paint(&label, CREAM), dim(&desc))
        };
        rows.push(clamp_line(&row, w));
    }
    let more = items.len().saturating_sub(start + visible);
    let hint = format!(
        "↑↓ select · Tab complete · Enter run · Esc close{}",
        if more > 0 { format!(" · +{} more", more) } else { String::new() }
    );
    rows.push(clamp_line(&format!("  {}", dim(&hint)), w));
    rows
}

// -------------------------------------------------------------------------------------------
// Zone 2 — spinner row, composer rule
// -------------------------------------------------------------------------------------------

/// Subtle one-line indicator for prompts typed while a turn runs (auto-submitted afterwards).
pub fn queued_row(queue: &[String], w: usize) -> String {
    let Some(first) = queue.first() else { return String::new() };
    let more = if queue.len() > 1 { format!(" (+{} more)", queue.len() - 1) } else { String::new() };
    let room = w.saturating_sub(18 + more.chars().count()).max(8);
    let flat = first.split_whitespace().collect::<Vec<_>>().join(" ");
    clamp_line(&dim(&format!("  ⏎ queued next: {}{}", clamp_str(&flat, room), more)), w)
}

/// The dedicated spinner row (strictly above the top rule). Empty text renders a blank row.
pub fn spinner_row(text: &str, w: usize) -> String {
    if text.is_empty() {
        return " ".repeat(w.min(0)); // blank row; no visible glyphs
    }
    clamp_line(
        &format!(
            "{} {}{}",
            paint("((◈", SANDY),
            bold(text, SANDY),
            paint("))", SANDY)
        ),
        w,
    )
}

/// `18.4k`, `1.0M`, `840`.
pub fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// The composer's full-width top rule, colored by what the turn is doing.
pub fn rule_line(w: usize, state: RunState) -> String {
    paint(&"─".repeat(w), state.frame().colors().0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kennari_protocol::RiskTier;


    fn home(w: usize, rows: usize) -> Vec<String> {
        home_screen(
            &HomeInfo {
                mode: Mode::Copilot,
                model: "deepseek/deepseek-v4.1-flash",
                branch: "main",
                cwd: "/home/u/proj",
                eyes: "off · tier cpu",
                skills: 3,
                plugins: 2,
                mcp_tools: 7,
            },
            w,
            rows,
        )
    }

    fn assert_no_wrap(rows: &[String], w: usize) {
        for r in rows {
            assert!(!r.contains('\n'), "row contains a newline: {:?}", r);
            assert!(vis_width(r) <= w, "row wider than {}: {:?}", w, plain(r));
        }
    }

    #[test]
    fn compact_welcome_has_eight_aligned_rows_and_the_scorpion() {
        for w in [120usize, 80, 50] {
            let rows = home(w, 50);
            assert_eq!(rows.len(), 8);
            assert!(rows.iter().all(|r| vis_width(r) == w.min(96)), "every row spans the card");
            let text = plain(&rows.join("\n"));
            assert!(text.starts_with("╭─ ◈ kennari"));
            assert_eq!(text.contains('▀'), w >= 60);
            assert!(text.contains("vision"));
        }
    }

    #[test]
    fn palette_and_frame_states() {
        let hex = |c: Rgb| format!("#{:02X}{:02X}{:02X}", c.0, c.1, c.2);
        assert_eq!([PLUM, MAUVE, SANDY, CORAL, BANANA].map(hex), ["#582630", "#A54657", "#F1A66A", "#F26157", "#F7EE7F"]);
        assert_eq!(Frame::Idle.colors().0, PLUM);
        assert_eq!(Frame::Default.colors().0, MAUVE);
        assert_eq!(Frame::Active.colors().0, SANDY);
        assert_eq!(Frame::Error.colors().0, CORAL);
        assert_eq!(RunState::Working.frame(), Frame::Active);
        assert_eq!(RunState::Cancelling.frame(), Frame::Error);
        // Plum is unreadable as text on a dark terminal: it may only draw borders.
        for f in [Frame::Idle, Frame::Default, Frame::Active, Frame::Alert, Frame::Error] {
            assert_ne!(f.colors().1, PLUM, "{f:?} title");
        }
    }

    #[test]
    fn scorpion_is_rectangular_and_scales_to_the_pane() {
        assert!(SCORPION.iter().all(|r| r.len() == SCORPION_W));
        for (w, rows, cols) in [(120usize, 12, 40), (40, 12, 40), (39, 6, 20), (20, 6, 20)] {
            let art = splash(w);
            assert_eq!(art.len(), rows, "{w} cols");
            assert!(art.iter().all(|r| vis_width(r) == cols), "{w} cols");
        }
        assert!(splash(19).is_empty());
        let small: Vec<String> = scorpion(1).iter().map(|r| plain(r)).collect();
        assert!(small.iter().all(|r| r.chars().all(|c| " ▀▄█".contains(c))));
    }

    #[test]
    fn open_panels_share_the_rounded_corners_and_never_wrap() {
        for w in [120usize, 80, 50, 20, 12] {
            for title in ["kennari", "日本語 — a long title that has to be cut somewhere"] {
                let top = open_top(title, w, Frame::Default);
                assert_eq!(vis_width(&open_bottom("", w, Frame::Default)), w);
                assert!(vis_width(&top) <= w && plain(&top).starts_with("╭─ "), "{w}: {}", plain(&top));
                assert_no_wrap(&[open_row(title, w, Frame::Error), open_bottom(title, w, Frame::Error)], w);
            }
            assert_eq!(vis_width(&open_top("ok", w, Frame::Active)), w);
        }
    }

    #[test]
    fn user_bubble_is_right_aligned_and_wraps() {
        set_color(true);
        for w in [120usize, 80, 50] {
            let rows = user_bubble("hello there", w);
            let bw = if w < 60 { w } else { (w * 70 / 100).min(76) };
            assert!(rows.iter().all(|r| vis_width(r) <= w), "{}", plain(&rows.join("\n")));
            let p: Vec<String> = rows.iter().map(|r| plain(r)).collect();
            assert!(p[0].contains("╭─ YOU"), "{}", p[0]);
            let trimmed: Vec<&str> = p.iter().map(|r| r.trim_end()).collect();
            let left_pad = trimmed.iter().map(|r| r.len() - r.trim_start().len()).min().unwrap();
            assert_eq!(left_pad, w.saturating_sub(bw), "bubble right-aligned at {}", w);
            assert!(p.iter().any(|r| r.contains("hello there")));
        }
        // Pasted control characters never reach the terminal raw.
        let rows = user_bubble("a\nb", 80);
        assert!(!plain(&rows.join("\n")).contains('\x1b'));
        let p2: Vec<String> = rows.iter().map(|r| plain(r)).collect();
        assert!(p2.iter().any(|r| r.contains(" a ")), "newline splits rows: {:?}", p2);
        assert!(p2.iter().any(|r| r.contains(" b ")));
        set_color(false);
    }

    #[test]
    fn status_bar_is_one_line_and_degrades_gracefully() {
        let mk = |pc: bool, state: RunState| StatusInfo {
            model: "deepseek/deepseek-v4.1-flash",
            cwd: "/srv/proj",
            used: 7_500,
            max: 1_048_576,
            tps: Some(142.0),
            elapsed_ms: Some(14_200),
            eyes: "off",
            pc_armed: pc,
            state,
        };
        let full = plain(&status_bar(&mk(false, RunState::Ready), 120));
        assert_eq!(
            full,
            "deepseek-v4.1-flash · /srv/proj · 7.5k/1.0M [█░░░░░░░] 1% · ↑ 142 t/s · 14.2s · vision: off · ✓ ready"
        );
        for w in [120usize, 100, 80, 60, 50, 40, 30] {
            for pc in [false, true] {
                let bar = status_bar(&mk(pc, RunState::Working), w);
                assert!(!bar.contains('\n'));
                assert!(vis_width(&bar) <= w, "{} cols: {:?}", w, plain(&bar));
                let p = plain(&bar);
                if w >= 100 {
                    assert!(p.contains("deepseek-v4.1-flash") && p.contains("working"), "{}: {}", w, p);
                } else if w >= 40 {
                    // narrow: the model name shrinks before ARMED / state are dropped
                    assert!(p.starts_with("deep") && p.contains("working"), "{}: {}", w, p);
                }
                if pc && w >= 40 {
                    assert!(p.contains("pc: ARMED"), "{}: {}", w, p);
                }
            }
        }
        // Trailing optional fields drop first; cwd, context % and elapsed outlive them.
        for (w, want) in [
            (84, "deepseek-v4.1-flash · /srv/proj · 7.5k/1.0M [█░░░░░░░] 1% · 14.2s · ✓ ready"),
            (62, "deepseek-v4.1-flash · /srv/proj · ctx 1% · 14.2s · ✓ ready"),
            (54, "deepseek-v4.1-flash · proj · ctx 1% · 14.2s · ✓ ready"),
            (50, "deepseek-v4.1… · proj · ctx 1% · 14.2s · ✓ ready"),
            (46, "deepsee… · proj · ctx 1% · 14.2s · ✓ ready"),
            (36, "deepsee… · ctx 1% · 14.2s · ✓ ready"),
        ] {
            assert_eq!(plain(&status_bar(&mk(false, RunState::Ready), w)), want, "{w} cols");
        }
        let p50 = plain(&status_bar(&mk(false, RunState::Ready), 50));
        assert!(p50.contains("ready") && !p50.contains("t/s"), "{}", p50);
        assert!(plain(&status_bar(&mk(false, RunState::Cancelling), 120)).contains("cancelling"));
        // No usage yet / unknown max never panics or divides by zero.
        let empty = StatusInfo { used: 0, max: 0, tps: None, elapsed_ms: None, ..mk(false, RunState::Ready) };
        assert!(plain(&status_bar(&empty, 80)).contains("0/0"));
    }

    #[test]
    fn cwd_labels_are_short_and_safe() {
        assert_eq!(cwd_label("/srv/proj"), "/srv/proj");
        assert_eq!(cwd_label("/very/long/path/to/some/hermes-core/kennari"), "…/hermes-core/kennari");
        assert_eq!(cwd_label(&format!("/a/{}/{}", "b".repeat(30), "日".repeat(30))), cwd_base(&"日".repeat(30)));
        assert!(vis_width(&cwd_base(&"日".repeat(30))) <= 18);
        assert_eq!((cwd_base("/"), cwd_label("/"), cwd_base("")), ("/".into(), "/".into(), "/".into()));
        assert!(!cwd_label("/a/\x1b[2Jx").contains('\x1b'));
    }

    #[test]
    fn patch_rows_show_a_compact_diff() {
        let old = "fn a() {\n    one();\n    two();\n    three();\n    four();\n}\n";
        let new = "fn a() {\n    one();\n    TWO();\n    three();\n    four();\n    five();\n}\n";
        let p: Vec<String> = patch_rows("src/a.rs", old, new, 80).iter().map(|r| plain(r)).collect();
        assert_eq!(
            p,
            [
                format!("╭─ ✓ Edited src/a.rs +2 −1 {}", "─".repeat(53)).as_str(),
                "│       one();",
                "│ -     two();",
                "│ +     TWO();",
                "│       three();",
                "│       four();",
                "│ +     five();",
                "│   }",
                format!("╰{}", "─".repeat(79)).as_str(),
            ]
        );
        // Pure insertion / deletion / no visible change.
        let body = |old: &str, new: &str| {
            let rows = patch_rows("f", old, new, 80);
            plain(&rows[1..rows.len() - 1].join("|"))
        };
        assert_eq!(body("", "x\ny"), "│ + x|│ + y");
        assert_eq!(body("x", ""), "│ - x");
        assert_eq!(plain(&patch_rows("f", "x", "x", 80).join("|")), "✓ Edited f +0 −0", "nothing to frame");
    }

    #[test]
    fn patch_rows_are_capped_and_never_wrap_or_inject() {
        let old: String = (0..40).map(|i| format!("old {i}\n")).collect();
        let new: String = (0..40).map(|i| format!("new {i}\n")).collect();
        let rows = patch_rows("f", &old, &new, 80);
        assert_eq!(rows.len(), 1 + DIFF_MAX_ROWS, "header, 11 lines, closing note");
        assert!(plain(&rows[0]).starts_with("╭─ ✓ Edited f +40 −40 ──"));
        assert_eq!(plain(rows.last().unwrap()), "╰─ … 69 more lines");
        // Past the LCS limit the block is shown as replaced, still counted exactly.
        let huge = |c: &str| (0..3000).map(|i| format!("{c}{i}\n")).collect::<String>();
        assert!(plain(&patch_rows("f", &huge("a"), &huge("b"), 80)[0]).contains("+3000 −3000 ─"));

        let evil = format!("\t\x1b[2J\x07{}\r", "日—✓é".repeat(50));
        for w in [120usize, 80, 50, 20, 12] {
            let rows = patch_rows(&"long/path/".repeat(20), &evil, &format!("{evil}!"), w);
            assert_no_wrap(&rows, w);
            assert!(rows.iter().all(|r| !plain(r).contains(['\x1b', '\x07', '\r', '\t'])));
        }
    }

    #[test]
    fn boxed_callouts_are_exact_width_with_unicode_borders_at_all_sizes() {
        let report = RiskReport {
            score: 85,
            tier: RiskTier::ThinkTwice,
            target: "rm -rf build/ && something-very-long-that-goes-on-and-on-and-on-and-on".into(),
            reason: "recursive delete of a directory tree outside the usual set".into(),
            impact: "data loss that cannot be undone from version control".into(),
        };
        for term in [120usize, 80, 50, 40] {
            let bw = box_width(term);
            let cards: Vec<(&str, Vec<String>)> = vec![
                ("MENTOR", mentor_box("Prefer a **small** diff.\n- trade-off one\n- `risk` two", term)),
                ("THINK TWICE", think_twice_card(&report, term)),
                (
                    "TASK COMPLETE",
                    task_complete_box(6, 14_200, &["src/a.rs".into(), "src/b.rs".into()], &["http://localhost:3000".into()], "Built and served the app.", term),
                ),
                ("TASK FAILED", task_failed_box("LLM error: OpenRouter error (401): invalid key", "Check OPENROUTER_API_KEY and retry.", term)),
                ("TURN CANCELLED", turn_cancelled_box(3, 2_100, false, term)),
                ("TURN CANCELLED (FORCED)", turn_cancelled_box(0, 0, true, term)),
                ("USAGE", usage_box(&UsageStats { prompt: 12345, completion: 678, reasoning: 90, calls: 4, gen_ms: 4000, used: 7500, max: 1_048_576 }, 125_000, term)),
                (
                    "PLUGINS",
                    plugins_box(
                        &[
                            PluginInfo { name: "fs".into(), command: "npx".into(), enabled: true, status: "connected".into(), tools: 3, detail: String::new() },
                            PluginInfo { name: "bad".into(), command: "x".into(), enabled: true, status: "error".into(), tools: 0, detail: "initialize timed out after 5000ms".into() },
                            PluginInfo { name: "off".into(), command: "y".into(), enabled: false, status: "disabled".into(), ..Default::default() },
                        ],
                        term,
                    ),
                ),
            ];
            for (name, rows) in cards {
                let p: Vec<String> = rows.iter().map(|r| plain(r)).collect();
                assert!(p[0].starts_with("╭─ ") && p[0].ends_with('╮'), "{} top: {}", name, p[0]);
                assert!(p.last().unwrap().starts_with('╰') && p.last().unwrap().ends_with('╯'), "{}", name);
                assert!(p[0].contains(name), "{} title missing: {}", name, p[0]);
                for (i, r) in p.iter().enumerate() {
                    assert_eq!(vis_width(r), bw, "{} @ {} cols row {}: {:?}", name, term, i, r);
                    if i > 0 && i < p.len() - 1 {
                        assert!(r.starts_with('│') && r.ends_with('│'), "{} body row {:?}", name, r);
                    }
                }
            }
        }
        let t = plain(&think_twice_card(&report, 80).join("\n"));
        assert!(t.contains("risk 85/100") && t.contains("[y]") && t.contains("allow once") && t.contains("allow session") && t.contains("abort"));
        let c = plain(&task_complete_box(1, 900, &[], &[], "", 80).join("\n"));
        assert!(c.contains("1 step ·") && c.contains("no files changed"), "{}", c);
        assert!(plain(&task_complete_box(6, 14_200, &[], &[], "x", 80)[0]).contains("TASK COMPLETE · 6 steps · 14.2s"));
        assert!(plain(&turn_cancelled_box(3, 0, false, 80)[0]).contains("TURN CANCELLED · 3 steps"));
    }

    #[test]
    fn composer_renders_control_chars_as_safe_single_cell_glyphs() {
        // Pasted newline/tab/ESC/BEL must never reach the terminal raw (dock redraw + control injection).
        let evil: Vec<char> = "a\nb\tc\x1b[31m\r\x07d".chars().collect();
        let (row, col) = composer_row(&evil, 4, 80, PLACEHOLDER);
        let revealed = plain(&row);
        assert!(
            !revealed.contains('\n')
                && !revealed.contains('\r')
                && !revealed.contains('\x1b')
                && !revealed.contains('\x07'),
            "raw control chars leaked: {:?}",
            row
        );
        // cursor accounting preserved: cursor=4 (after "a\nb\t") → col = 2 + 4 cells
        assert_eq!(col, 6);
        assert_eq!(vis_width(&row), 2 + 13);
        // the buffer itself is untouched
        assert_eq!(evil[1], '\n');
        assert_eq!(evil[5], '\x1b');
        // narrow widths still clamp and stay injection-free
        for w in [20usize, 12, 8] {
            let (r, c) = composer_row(&evil, evil.len(), w, PLACEHOLDER);
            let pr = plain(&r);
            assert!(vis_width(&r) <= w && c < w && !pr.contains('\x1b') && !pr.contains('\n'), "w={} {:?}", w, pr);
        }
        assert_eq!(sanitize_display("x\x1b[2J\n\t"), "x�[2J↵⇥");
        assert_eq!(display_char('\t'), '⇥');
        assert_eq!(display_char('\n'), '↵');
        assert_eq!(display_char('a'), 'a');
        assert_eq!(display_char('世'), '世');
    }

    #[test]
    fn composer_shows_muted_placeholder_that_vanishes_on_typing() {
        let (row, col) = composer_row(&[], 0, 80, PLACEHOLDER);
        assert!(plain(&row).starts_with("› Ask Kennari to build, edit, or inspect..."));
        assert_eq!(col, 2);
        let typed: Vec<char> = "hi".chars().collect();
        let (row, col) = composer_row(&typed, 2, 80, PLACEHOLDER);
        assert_eq!(plain(&row), "› hi");
        assert_eq!(col, 4);
        // Long input scrolls horizontally: the cursor column always stays on-screen.
        let long: Vec<char> = "x".repeat(200).chars().collect();
        for w in [80usize, 50, 20] {
            let (row, col) = composer_row(&long, 200, w, PLACEHOLDER);
            assert!(vis_width(&row) <= w && col < w, "w={} col={} row={}", w, col, vis_width(&row));
        }
        // Narrow placeholder is clamped, never wrapped.
        assert!(vis_width(&composer_row(&[], 0, 20, PLACEHOLDER).0) <= 20);
    }

    #[test]
    fn rule_spans_the_full_terminal_width() {
        for w in [120usize, 80, 50] {
            assert_eq!(vis_width(&rule_line(w, RunState::Ready)), w);
        }
    }

    #[test]
    fn popup_rows_highlight_the_active_match_and_fit_the_width() {
        let items = crate::complete::suggestions("/", &[]);
        for w in [120usize, 80, 50] {
            for sel in [0usize, 3, items.len() - 1] {
                let rows = popup_rows(&items, sel, w);
                assert!(rows.len() <= crate::complete::MAX_POPUP + 1);
                assert_no_wrap(&rows, w);
                let marked: Vec<&String> = rows.iter().filter(|r| plain(r).starts_with('▸')).collect();
                assert_eq!(marked.len(), 1, "exactly one active row");
                assert!(plain(marked[0]).contains(&items[sel].label), "active row shows the selection");
                assert!(plain(rows.last().unwrap()).contains("Tab complete"));
            }
        }
        assert!(popup_rows(&[], 0, 80).is_empty());
    }

    #[test]
    fn thinking_streams_as_a_rolling_tail_and_collapses_afterwards() {
        let long = (0..40).map(|i| format!("thought {}", i)).collect::<Vec<_>>().join("\n");
        let tail = thinking_tail(&long, 80, 8);
        assert_eq!(tail.len(), 8, "rolling window is capped at 8 rows");
        let p = plain(&tail.join("\n"));
        assert!(p.contains("thought 39") && !p.contains("thought 0\n") && p.contains("earlier lines"));
        assert!(tail.iter().all(|r| plain(r).starts_with('│')));
        let short = thinking_tail("a\nb", 80, 8);
        assert_eq!(short.len(), 2);
        assert_eq!(thinking_lines(&long, 80), 40);
        let c = plain(&thinking_collapsed(42, 80));
        assert_eq!(c, "▸ thinking · 42 lines");
        assert_eq!(plain(&thinking_collapsed(1, 80)), "▸ thinking · 1 line");
    }

    #[test]
    fn answer_block_renders_markdown_without_gutter() {
        let rows = answer_block("# Title\n\nSome **bold** and `code`.\n- one\n* two\n```rust\nlet x = 1;\n```\nafter", 60);
        let p: Vec<String> = rows.iter().map(|r| plain(r)).collect();
        assert_eq!(p[0], "Title");
        assert!(p.iter().any(|l| l == "Some bold and code."));
        assert!(p.iter().any(|l| l == "• one") && p.iter().any(|l| l == "• two"));
        assert!(p.iter().any(|l| l == "  let x = 1;"), "{:?}", p);
        assert!(!p.iter().any(|l| l.contains("```") || l.contains('#') || l.starts_with('│')));
    }

    #[test]
    fn skills_list_truncates_descriptions_to_one_line() {
        let long = "word ".repeat(60);
        let skills = vec![
            SkillInfo { name: "alpha".into(), description: long.clone(), source: "user".into(), enabled: true },
            SkillInfo { name: "beta".into(), description: "multi\nline description".into(), source: "user".into(), enabled: false },
        ];
        for w in [120usize, 80, 50] {
            let rows = skills_box(&skills, w);
            let p: Vec<String> = rows.iter().map(|r| plain(r)).collect();
            assert!(p.iter().all(|l| vis_width(l) == box_width(w)));
            let alpha = p.iter().find(|l| l.contains("alpha")).unwrap();
            assert!(alpha.contains("..."), "{}", alpha);
            assert!(!p.iter().any(|l| l.contains("line description")), "only the first line is shown");
            assert!(p.iter().any(|l| l.contains("beta") && l.contains("(off)")));
        }
        let t = truncate_desc(&long, 70);
        assert!(t.chars().count() <= 70 && t.ends_with("..."), "{:?}", t);
        assert_eq!(truncate_desc("short", 70), "short");
        // --info shows the entire text.
        let info = plain(&skill_info_box(&skills[0], 100).join("\n"));
        assert!(info.matches("word").count() >= 55, "full description expected");
    }

    #[test]
    fn usage_box_is_a_compact_hermes_summary() {
        let u = UsageStats { prompt: 12_345, completion: 4_000, reasoning: 90, calls: 4, gen_ms: 40_000, used: 7_500, max: 1_048_576 };
        let p = plain(&usage_box(&u, 125_000, 80).join("\n"));
        for k in ["USAGE", "Input tokens", "12,345", "Output tokens", "Reasoning tokens", "API calls", "Context", "7.5k/1.0M", "Avg speed", "100 tok/s", "2m 05s"] {
            assert!(p.contains(k), "missing {:?} in\n{}", k, p);
        }
        assert!(plain(&usage_box(&UsageStats::default(), 0, 80).join("\n")).contains("—"));
    }

    #[test]
    fn stream_items_render_expected_markers() {
        let reason = reasoning_block("step one\nstep two", 80);
        assert!(!reason.is_empty());
        assert!(plain(&reason[0]).starts_with('│'));
        let fb = fallback_line("a/b", "c/d", "HTTP 429", 80);
        assert!(plain(&fb).contains("fallback → c/d"));
        assert_eq!(fmt_dur(14_200), "14.2s");
        assert_eq!(fmt_dur(125_000), "2m 05s");
    }

    #[test]
    fn answer_block_has_no_reasoning_gutter_and_styles_markdown() {
        set_color(true);
        let rows = answer_block("Hello **world** and `code` here", 80);
        assert!(!rows.is_empty());
        for r in &rows {
            assert!(!plain(r).starts_with('│'), "answer must not use the reasoning gutter");
        }
        let styled = rows.join("\n");
        assert!(styled.contains("\x1b[1;"), "bold span must be styled");
        let pl = plain(&styled);
        assert!(pl.contains("Hello world and code here"), "markers must be stripped: {:?}", pl);
        assert!(!pl.contains("**") && !pl.contains('`'));

        set_color(false);
        let plainrows = answer_block("a **b** `c`", 80).join("");
        assert_eq!(plainrows, "a b c");
        set_color(true);
    }

    #[test]
    fn skill_line_renders_name_and_source() {
        let l = skill_line("rust", "user", 80);
        let p = plain(&l);
        assert!(p.contains("◈ SKILL · rust") && p.contains("(user)"), "{}", p);
    }

    #[test]
    fn reasoning_block_is_unclipped() {
        let long = (0..30).map(|i| format!("thought {}", i)).collect::<Vec<_>>().join("\n");
        let rows = reasoning_block(&long, 80);
        assert!(rows.len() >= 30, "reasoning must not be capped, got {}", rows.len());
        assert!(!plain(&rows.join("\n")).contains("more lines"));
    }

    #[test]
    fn spinner_row_sits_above_the_rule_and_idle_is_blank() {
        let sp = spinner_row("editing notes.py · 4.2s · Esc to cancel", 80);
        assert!(plain(&sp).contains("((◈ editing notes.py · 4.2s · Esc to cancel))"));
        assert!(spinner_row("", 80).trim().is_empty(), "idle spinner row is blank");
        assert!(fmt_tokens(18_400) == "18.4k" && fmt_tokens(1_000_000) == "1.0M" && fmt_tokens(840) == "840");
    }
}
