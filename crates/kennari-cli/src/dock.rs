//! The two-zone terminal dock (Zone 2). It pins a fixed region — live reasoning, a dedicated
//! cleared spinner row, the top rule, the borderless composer and the footer — below the
//! append-only stream (Zone 1). The stream is printed with [`Dock::above`], which erases the dock,
//! prints the new stream rows, and repaints the dock underneath, so the composer is always visible
//! and rows never overlap.
//!
//! Rendering is inline with raw ANSI (no alternate screen); the real terminal width is re-queried
//! on every draw and every row is clamped, so a row can never soft-wrap and desync the redraw.

use crate::ui;
use crossterm::queue;
use crossterm::terminal::{Clear, ClearType};
use std::io::{self, Write};

#[derive(Default)]
pub struct Dock {
    /// The rows currently shown in the docked region, top to bottom.
    rows: Vec<String>,
    /// Where to leave the cursor: `(row_index_from_top, display_col)`.
    cursor: Option<(usize, usize)>,
    painted: bool,
    /// Rows above the terminal's current line to the dock's top (how far to move up to erase).
    cursor_row: usize,
}

impl Dock {
    /// Stage the dock's rows and the desired cursor position for the next [`Dock::draw`].
    pub fn set(&mut self, rows: Vec<String>, cursor: Option<(usize, usize)>) {
        self.rows = rows;
        self.cursor = cursor;
    }

    /// Erase the previously drawn dock region and park the cursor at its top-left.
    fn erase(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.painted {
            if self.cursor_row > 0 {
                write!(out, "\x1b[{}A", self.cursor_row)?;
            }
            write!(out, "\r")?;
            queue!(out, Clear(ClearType::FromCursorDown))?;
            self.painted = false;
        }
        Ok(())
    }

    /// (Re)draw the staged dock rows in place and park the cursor where requested.
    pub fn draw(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.erase(out)?;
        let cols = ui::term_cols();
        let rows: Vec<String> = self.rows.iter().map(|r| ui::clamp_line(r, cols)).collect();

        // The dedicated spinner row (index 0) is always cleared explicitly so a long status can
        // never leave residue and can never bleed into the rule below it.
        if !rows.is_empty() {
            queue!(out, Clear(ClearType::CurrentLine))?;
        }
        write!(out, "{}", rows.join("\r\n"))?;
        self.painted = true;

        let (crow, ccol) = self
            .cursor
            .unwrap_or((rows.len().saturating_sub(1), 0));
        let up = rows.len().saturating_sub(1).saturating_sub(crow);
        if up > 0 {
            write!(out, "\x1b[{}A", up)?;
        }
        write!(out, "\r")?;
        let col = ccol.min(cols.saturating_sub(1));
        if col > 0 {
            write!(out, "\x1b[{}C", col)?;
        }
        self.cursor_row = crow;
        out.flush()
    }

    /// Print `text` into the append-only stream (Zone 1), then repaint the dock beneath it.
    pub fn above(&mut self, out: &mut impl Write, text: &str) -> io::Result<()> {
        self.erase(out)?;
        write!(out, "{}", text.replace('\n', "\r\n"))?;
        if !text.ends_with('\n') {
            write!(out, "\r\n")?;
        }
        write!(out, "\r")?;
        self.draw(out)
    }

    /// Erase the dock without redrawing (used before a modal read).
    #[allow(dead_code)]
    pub fn clear(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.erase(out)?;
        out.flush()
    }

    /// Leave the terminal clean on exit.
    pub fn finish(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.erase(out)?;
        out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn first_draw_clears_spinner_row_and_positions_cursor() {
        let mut d = Dock::default();
        let mut out: Vec<u8> = Vec::new();
        d.set(s(&["spinner", "rule", "input", "footer"]), Some((2, 3)));
        d.draw(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        // dedicated cleared spinner row (ClearType::CurrentLine = CSI 2K)
        assert!(text.contains("\x1b[2K"), "{:?}", text);
        assert!(text.contains("spinner\r\nrule\r\ninput\r\nfooter"));
        // cursor is left on row 2 col 3: up 1 from the last row, then 3 columns right
        assert!(text.ends_with("\x1b[1A\r\x1b[3C"), "{:?}", text);
    }

    #[test]
    fn redraw_erases_previous_region_from_top() {
        let mut d = Dock::default();
        let mut out: Vec<u8> = Vec::new();
        d.set(s(&["a", "b", "c"]), Some((2, 0)));
        d.draw(&mut out).unwrap();
        out.clear();
        d.set(s(&["x", "y"]), Some((1, 0)));
        d.draw(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        // moves up to the dock top then clears down before repainting
        assert!(text.starts_with("\x1b[2A\r\x1b[J") || text.starts_with("\x1b[2A\r"), "{:?}", text);
        assert!(text.contains("\x1b[J"), "must clear from cursor down: {:?}", text);
    }

    #[test]
    fn above_prints_stream_then_repaints_dock() {
        let mut d = Dock::default();
        let mut out: Vec<u8> = Vec::new();
        d.set(s(&["spin", "rule", "input", "footer"]), Some((2, 0)));
        d.draw(&mut out).unwrap();
        out.clear();
        d.above(&mut out, "● READ src/main.rs").unwrap();
        let text = String::from_utf8(out).unwrap();
        let stream_at = text.find("● READ src/main.rs").unwrap();
        let dock_at = text.rfind("input").unwrap();
        assert!(stream_at < dock_at, "stream text must precede the repainted dock");
    }

    #[test]
    fn finish_erases_the_region() {
        let mut d = Dock::default();
        let mut out: Vec<u8> = Vec::new();
        d.set(s(&["a", "b"]), None);
        d.draw(&mut out).unwrap();
        out.clear();
        d.finish(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\x1b[J"), "{:?}", text);
    }
}
