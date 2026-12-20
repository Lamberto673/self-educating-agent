//! Progressive-disclosure **skills** loader.
//!
//! Scans three roots for `<dir>/SKILL.md`:
//!   1. `<cwd>/.kennari/skills/*` (project — highest priority)
//!   2. `~/.kennari/skills/*`      (user)
//!   3. `~/.hermes/skills/*`       (read-only bridge, if present)
//!
//! Only the compact index (`name: description`) is injected into the system prompt; the full body is
//! loaded on demand through the `load_skill` tool. Frontmatter is YAML between `---` fences with
//! `name`, `description`, and optional `tags`.

use kennari_protocol::SkillInfo;
use serde::Deserialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Where a skill was discovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillSource {
    Project,
    User,
    Bridge,
}

impl SkillSource {
    pub fn as_str(self) -> &'static str {
        match self {
            SkillSource::Project => "project",
            SkillSource::User => "user",
            SkillSource::Bridge => "bridge",
        }
    }
}

/// A fully parsed skill (name/description/tags + markdown body).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub body: String,
    pub source: SkillSource,
}

#[derive(Debug, Default, Deserialize)]
struct Frontmatter {
    name: Option<String>,
    description: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

/// Split `---`-fenced YAML frontmatter from the markdown body. Unterminated/absent → `(None, text)`.
fn split_frontmatter(text: &str) -> (Option<String>, String) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    match lines.next() {
        Some(l) if l.trim() == "---" => {}
        _ => return (None, text.to_string()),
    }
    let mut fm = String::new();
    let mut body = String::new();
    let mut in_fm = true;
    for l in lines {
        if in_fm && l.trim() == "---" {
            in_fm = false;
            continue;
        }
        if in_fm {
            fm.push_str(l);
            fm.push('\n');
        } else {
            body.push_str(l);
            body.push('\n');
        }
    }
    if in_fm {
        (None, text.to_string())
    } else {
        (Some(fm), body)
    }
}

/// Parse a `SKILL.md`: frontmatter (name/description/tags) + body. `fallback_name` is the directory
/// name, used when the frontmatter omits `name`.
pub fn parse_skill_md(text: &str, source: SkillSource, fallback_name: &str) -> Skill {
    let (fm, body) = split_frontmatter(text);
    let meta: Frontmatter = fm
        .as_deref()
        .and_then(|f| serde_yaml::from_str(f).ok())
        .unwrap_or_default();
    let name = meta
        .name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| fallback_name.to_string());
    Skill {
        name,
        description: meta.description.unwrap_or_default().trim().to_string(),
        tags: meta.tags,
        body: body.trim().to_string(),
        source,
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn scan_dir(root: &Path, source: SkillSource) -> Vec<Skill> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else {
        return out;
    };
    for entry in rd.flatten() {
        let dir = entry.path();
        let md = dir.join("SKILL.md");
        if md.is_file() {
            if let Ok(text) = std::fs::read_to_string(&md) {
                let fallback = dir
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                out.push(parse_skill_md(&text, source, &fallback));
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Scan all skill roots for `cwd`, returning de-duplicated skills (project > user > bridge).
pub fn scan(cwd: &Path) -> Vec<Skill> {
    let mut roots: Vec<(PathBuf, SkillSource)> =
        vec![(cwd.join(".kennari").join("skills"), SkillSource::Project)];
    if let Some(home) = home() {
        roots.push((home.join(".kennari").join("skills"), SkillSource::User));
        roots.push((home.join(".hermes").join("skills"), SkillSource::Bridge));
    }
    let mut by_name: Vec<Skill> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (root, source) in roots {
        for skill in scan_dir(&root, source) {
            if seen.insert(skill.name.clone()) {
                by_name.push(skill);
            }
        }
    }
    by_name
}

/// Find a skill by name.
pub fn find<'a>(skills: &'a [Skill], name: &str) -> Option<&'a Skill> {
    skills.iter().find(|s| s.name == name)
}

/// Build the compact index (`name: description`) injected into the system prompt. Disabled skills
/// are omitted. Returns an empty string when there is nothing to advertise.
pub fn index_prompt(skills: &[Skill], disabled: &HashSet<String>) -> String {
    let lines: Vec<String> = skills
        .iter()
        .filter(|s| !disabled.contains(&s.name))
        .map(|s| {
            if s.description.is_empty() {
                format!("- {}", s.name)
            } else {
                format!("- {}: {}", s.name, s.description)
            }
        })
        .collect();
    lines.join("\n")
}

/// Snapshot skills as protocol `SkillInfo` entries with enabled flags.
pub fn infos(skills: &[Skill], disabled: &HashSet<String>) -> Vec<SkillInfo> {
    skills
        .iter()
        .map(|s| SkillInfo {
            name: s.name.clone(),
            description: s.description.clone(),
            source: s.source.as_str().to_string(),
            enabled: !disabled.contains(&s.name),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_and_body() {
        let text = "---\nname: rust\ndescription: Rust idioms and review\ntags:\n  - lang\n  - review\n---\n# Rust\n\nDo the thing.\n";
        let s = parse_skill_md(text, SkillSource::User, "fallback");
        assert_eq!(s.name, "rust");
        assert_eq!(s.description, "Rust idioms and review");
        assert_eq!(s.tags, vec!["lang".to_string(), "review".to_string()]);
        assert!(s.body.starts_with("# Rust"));
        assert!(s.body.contains("Do the thing."));
        assert_eq!(s.source, SkillSource::User);
    }

    #[test]
    fn fallback_name_and_missing_frontmatter() {
        // No frontmatter at all → whole text is the body, dir name is the skill name.
        let s = parse_skill_md("# Just a body\n", SkillSource::Project, "my-skill");
        assert_eq!(s.name, "my-skill");
        assert_eq!(s.description, "");
        assert!(s.body.contains("Just a body"));

        // Unterminated frontmatter → treated as plain body.
        let s = parse_skill_md("---\nname: x\n", SkillSource::User, "d");
        assert_eq!(s.name, "d");
    }

    #[test]
    fn frontmatter_without_name_uses_dir() {
        let s = parse_skill_md("---\ndescription: only desc\n---\nbody", SkillSource::Bridge, "dirname");
        assert_eq!(s.name, "dirname");
        assert_eq!(s.description, "only desc");
    }

    #[test]
    fn index_and_infos_respect_disabled() {
        let a = parse_skill_md("---\nname: a\ndescription: Alpha\n---\nx", SkillSource::User, "a");
        let b = parse_skill_md("---\nname: b\ndescription: Beta\n---\ny", SkillSource::User, "b");
        let skills = vec![a, b];
        let mut disabled = HashSet::new();
        disabled.insert("b".to_string());
        let idx = index_prompt(&skills, &disabled);
        assert!(idx.contains("- a: Alpha"));
        assert!(!idx.contains("Beta"));
        let infos = infos(&skills, &disabled);
        assert_eq!(infos.len(), 2);
        assert!(infos[0].enabled);
        assert!(!infos[1].enabled);
    }

    #[test]
    fn scans_disk_project_and_user() {
        let base = std::env::temp_dir().join(format!("kennari-skills-{}", std::process::id()));
        let proj = base.join("proj").join(".kennari").join("skills").join("proj-skill");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("SKILL.md"), "---\nname: proj-skill\ndescription: P\n---\nbody").unwrap();
        let cwd = base.join("proj");
        let skills = scan(&cwd);
        assert!(find(&skills, "proj-skill").is_some());
        std::fs::remove_dir_all(&base).ok();
    }
}
