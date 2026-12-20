//! Slash-command autocomplete: the live, filterable `/` popup shown under the composer.
//!
//! Pure logic only (no terminal I/O) so filtering, selection and key handling are unit-testable.
//! `suggestions` computes the candidate list for the current input; [`Palette`] owns the selection
//! and the Esc-dismissal state and turns `Up`/`Down`/`Tab`/`Enter`/`Esc` into a [`PAction`].

use kennari_protocol::SkillInfo;

/// Maximum popup rows shown at once (the list scrolls beyond this).
pub const MAX_POPUP: usize = 7;

/// `(name, description, takes_argument)` for every slash command.
pub const COMMANDS: &[(&str, &str, bool)] = &[
    ("/mode", "choose autonomy mode", true),
    ("/model", "show the active model", false),
    ("/usage", "tokens, API calls and context usage", false),
    ("/skills", "list available skills", false),
    ("/skill", "pin a skill for the next turn · --info for details", true),
    ("/plugins", "stdio MCP plugin status", false),
    ("/hardware", "GPU, VRAM and local vision tier", false),
    ("/vision", "choose the local vision model or off", true),
    ("/pc-control", "arm or disarm desktop control", true),
    ("/think", "expand or collapse thinking", false),
    ("/diff", "git diff --stat for the workspace", false),
    ("/stop", "cancel the running turn", false),
    ("/help", "list every command", false),
    ("/quit", "leave Kennari", false),
];

/// One popup row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// What the row shows (`/mode`, or a skill name).
    pub label: String,
    /// The full composer text when the row is accepted.
    pub insert: String,
    pub desc: String,
    /// True when accepting the row can run immediately (no further argument needed).
    pub runnable: bool,
}

/// Rank: prefix matches first, then substring matches (both case-insensitive, stable order).
fn rank<T>(items: Vec<(String, T)>, query: &str) -> Vec<T> {
    let q = query.to_lowercase();
    let mut prefix = Vec::new();
    let mut contains = Vec::new();
    for (name, v) in items {
        let n = name.to_lowercase();
        if n.starts_with(&q) {
            prefix.push(v);
        } else if n.contains(&q) {
            contains.push(v);
        }
    }
    prefix.extend(contains);
    prefix
}

fn arg_items(head: &str, rest: &str) -> Vec<Item> {
    let opts: &[(&str, &str)] = match head {
        "/mode" => &[
            ("autopilot", "run routine work unattended"),
            ("copilot", "pause for external actions"),
            ("mentor", "explain and pause before edits"),
        ],
        "/pc-control" => &[("on", "arm desktop control (Think-Twice per action)"), ("off", "disarm desktop control")],
        "/vision" => &[("off", "disable local vision")],
        _ => &[],
    };
    rank(opts.iter().map(|(n, d)| (n.to_string(), (n, d))).collect(), rest)
        .into_iter()
        .map(|(n, d)| Item {
            label: n.to_string(),
            insert: format!("{} {}", head, n),
            desc: d.to_string(),
            runnable: true,
        })
        .collect()
}

/// Candidates for the current composer text (empty unless it starts with `/`).
pub fn suggestions(input: &str, skills: &[SkillInfo]) -> Vec<Item> {
    if !input.starts_with('/') {
        return Vec::new();
    }
    let Some((head, rest)) = input.split_once(char::is_whitespace) else {
        let query = &input[1..];
        return rank(COMMANDS.iter().map(|c| (c.0[1..].to_string(), c)).collect(), query)
            .into_iter()
            .map(|(name, desc, arg)| Item {
                label: name.to_string(),
                insert: if *arg { format!("{} ", name) } else { name.to_string() },
                desc: desc.to_string(),
                runnable: !*arg,
            })
            .collect();
    };
    let rest = rest.trim_start();
    if rest.contains(char::is_whitespace) {
        return Vec::new();
    }
    if head == "/skill" {
        return rank(skills.iter().map(|s| (s.name.clone(), s)).collect(), rest)
            .into_iter()
            .map(|s| Item {
                label: s.name.clone(),
                insert: format!("/skill {}", s.name),
                desc: crate::ui::truncate_desc(&s.description, 60),
                runnable: true,
            })
            .collect();
    }
    arg_items(head, rest)
}

/// Keys the popup reacts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PKey {
    Up,
    Down,
    Tab,
    Enter,
    Esc,
}

/// What the caller should do after a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PAction {
    /// The popup did not consume the key — handle it normally (e.g. Enter submits the line).
    Pass,
    /// Consumed (selection moved or popup dismissed); just redraw.
    Handled,
    /// Replace the composer text (cursor to end) and keep editing.
    Fill(String),
    /// Submit this line immediately.
    Run(String),
}

/// Selection + dismissal state for the popup.
#[derive(Debug, Default)]
pub struct Palette {
    pub sel: usize,
    last: String,
    dismissed: Option<String>,
}

impl Palette {
    /// Current rows for `input`; resets the selection when the text changed.
    pub fn items(&mut self, input: &str, skills: &[SkillInfo]) -> Vec<Item> {
        if self.last != input {
            self.last = input.to_string();
            self.sel = 0;
            if self.dismissed.as_deref() != Some(input) {
                self.dismissed = None;
            }
        }
        if self.dismissed.as_deref() == Some(input) {
            return Vec::new();
        }
        let items = suggestions(input, skills);
        self.sel = self.sel.min(items.len().saturating_sub(1));
        items
    }

    pub fn handle(&mut self, key: PKey, input: &str, skills: &[SkillInfo]) -> PAction {
        let items = self.items(input, skills);
        if items.is_empty() {
            return PAction::Pass;
        }
        let n = items.len();
        match key {
            PKey::Up => {
                self.sel = (self.sel + n - 1) % n;
                PAction::Handled
            }
            PKey::Down => {
                self.sel = (self.sel + 1) % n;
                PAction::Handled
            }
            PKey::Tab => PAction::Fill(items[self.sel].insert.clone()),
            PKey::Esc => {
                self.dismissed = Some(input.to_string());
                PAction::Handled
            }
            PKey::Enter => {
                let it = &items[self.sel];
                if input.trim() == it.insert.trim() {
                    PAction::Pass // already fully typed: submit as-is
                } else if it.runnable {
                    PAction::Run(it.insert.clone())
                } else {
                    PAction::Fill(it.insert.clone())
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skills() -> Vec<SkillInfo> {
        ["rust-review", "react-ui", "python-patterns"]
            .iter()
            .map(|n| SkillInfo {
                name: n.to_string(),
                description: format!("{} helper", n),
                source: "user".into(),
                enabled: true,
            })
            .collect()
    }

    fn labels(v: &[Item]) -> Vec<&str> {
        v.iter().map(|i| i.label.as_str()).collect()
    }

    #[test]
    fn slash_lists_every_command_and_plain_text_lists_none() {
        assert_eq!(suggestions("/", &[]).len(), COMMANDS.len());
        assert!(suggestions("hello", &[]).is_empty());
        assert!(suggestions("", &[]).is_empty());
        for c in ["/mode", "/model", "/usage", "/skills", "/skill", "/plugins", "/hardware", "/vision", "/pc-control", "/think", "/diff", "/stop", "/help"] {
            assert!(COMMANDS.iter().any(|x| x.0 == c), "missing {}", c);
        }
    }

    #[test]
    fn filtering_ranks_prefix_before_substring() {
        assert_eq!(labels(&suggestions("/sk", &[])), vec!["/skills", "/skill"]);
        assert_eq!(labels(&suggestions("/mod", &[])), vec!["/mode", "/model"]);
        // substring match: `ode` is inside mode/model but is a prefix of neither
        assert_eq!(labels(&suggestions("/ode", &[])), vec!["/mode", "/model"]);
        assert_eq!(labels(&suggestions("/PLUG", &[])), vec!["/plugins"]);
        assert!(suggestions("/zzz", &[]).is_empty());
    }

    #[test]
    fn skill_names_are_completed_after_skill_space() {
        let s = skills();
        assert_eq!(labels(&suggestions("/skill ", &s)), vec!["rust-review", "react-ui", "python-patterns"]);
        assert_eq!(labels(&suggestions("/skill re", &s)), vec!["react-ui", "rust-review"]);
        assert_eq!(suggestions("/skill rust", &s)[0].insert, "/skill rust-review");
        // `/skills` is not a skill picker; a finished skill name + flag offers nothing.
        assert!(suggestions("/skill rust-review --info", &s).is_empty());
        assert_eq!(labels(&suggestions("/mode ", &[])), vec!["autopilot", "copilot", "mentor"]);
        assert_eq!(labels(&suggestions("/mode m", &[])), vec!["mentor"]);
    }

    #[test]
    fn arrow_keys_wrap_and_tab_fills_selection() {
        let mut p = Palette::default();
        assert_eq!(p.handle(PKey::Down, "/sk", &[]), PAction::Handled);
        assert_eq!(p.sel, 1);
        assert_eq!(p.handle(PKey::Down, "/sk", &[]), PAction::Handled);
        assert_eq!(p.sel, 0, "wraps to the top");
        assert_eq!(p.handle(PKey::Up, "/sk", &[]), PAction::Handled);
        assert_eq!(p.sel, 1, "wraps to the bottom");
        // second row is `/skill` (takes an argument) → Tab inserts it plus a trailing space
        assert_eq!(p.handle(PKey::Tab, "/sk", &[]), PAction::Fill("/skill ".into()));
        // No popup for plain text: keys pass through.
        assert_eq!(p.handle(PKey::Down, "hello", &[]), PAction::Pass);
        assert_eq!(p.handle(PKey::Enter, "hello", &[]), PAction::Pass);
    }

    #[test]
    fn enter_runs_runnable_fills_argument_commands_and_submits_complete_text() {
        let mut p = Palette::default();
        assert_eq!(p.handle(PKey::Enter, "/us", &[]), PAction::Run("/usage".into()));
        assert_eq!(p.handle(PKey::Enter, "/mod", &[]), PAction::Fill("/mode ".into()));
        assert_eq!(p.handle(PKey::Enter, "/usage", &[]), PAction::Pass);
        let s = skills();
        assert_eq!(p.handle(PKey::Enter, "/skill py", &s), PAction::Run("/skill python-patterns".into()));
    }

    #[test]
    fn esc_dismisses_until_the_text_changes() {
        let mut p = Palette::default();
        assert!(!p.items("/h", &[]).is_empty());
        assert_eq!(p.handle(PKey::Esc, "/h", &[]), PAction::Handled);
        assert!(p.items("/h", &[]).is_empty(), "dismissed for this exact text");
        assert_eq!(p.handle(PKey::Esc, "/h", &[]), PAction::Pass, "second Esc falls through");
        assert!(!p.items("/he", &[]).is_empty(), "typing re-opens the popup");
    }
}
