//! Knowledge base: everything the answering agent may know about the user.
//!
//! Lives in `<config dir>/knowledge/`:
//! * `profile.json` — the setup form (structured, re-editable)
//! * `profile.md`   — the same, rendered for the agent
//! * `cv.md`        — CV / résumé text (from a pasted text or an uploaded file)
//! * any other `.md` / `.txt` the user drops in (notes, project write-ups…)
//!
//! Rendering and assembly are pure; only `load`/`save_*` touch the disk.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Total knowledge-base text sent to the agent (characters). Larger bases are
/// truncated with a visible note rather than silently.
pub const MAX_KB_CHARS: usize = 400_000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub name: String,
    /// Current or most recent title + company.
    pub current_role: String,
    pub years_experience: String,
    pub location: String,
    /// The role being interviewed for (helps the agent pitch answers).
    pub target_role: String,
    pub skills: String,
    pub work_history: String,
    pub education: String,
    pub projects: String,
    pub achievements: String,
    /// Salary expectations, notice period, availability, visa…
    pub logistics: String,
    /// Personality, interests, how you like to come across.
    pub about_me: String,
    /// Topics to steer away from / things not to claim.
    pub avoid: String,
    /// How you talk: phrases you use, how casual, language mix.
    pub speaking_style: String,
}

pub fn knowledge_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("knowledge")
}

fn section(title: &str, body: &str) -> Option<String> {
    let body = body.trim();
    (!body.is_empty()).then(|| format!("## {title}\n{body}\n"))
}

/// Pure: the profile as Markdown for the agent.
pub fn render_profile(p: &Profile) -> String {
    let name = if p.name.trim().is_empty() {
        "the candidate"
    } else {
        p.name.trim()
    };
    let parts = [
        section("Name", &p.name),
        section("Current / most recent role", &p.current_role),
        section("Years of experience", &p.years_experience),
        section("Location", &p.location),
        section("Role being interviewed for", &p.target_role),
        section("Skills", &p.skills),
        section("Work history", &p.work_history),
        section("Education", &p.education),
        section("Projects", &p.projects),
        section("Achievements", &p.achievements),
        section("Salary, notice period, availability", &p.logistics),
        section("About me", &p.about_me),
        section("How I talk", &p.speaking_style),
        section("Do NOT mention or claim", &p.avoid),
    ];
    let body: Vec<String> = parts.into_iter().flatten().collect();
    format!("# Profile of {name}\n\n{}", body.join("\n"))
}

/// Pure: combine named documents into one knowledge-base text, in a stable
/// order (profile first, then CV, then the rest alphabetically) so prompt
/// caching keeps hitting.
pub fn assemble(mut docs: Vec<(String, String)>) -> String {
    let rank = |n: &str| match n {
        "profile.md" => 0,
        "cv.md" => 1,
        _ => 2,
    };
    docs.sort_by(|a, b| rank(&a.0).cmp(&rank(&b.0)).then_with(|| a.0.cmp(&b.0)));
    let text: String = docs
        .iter()
        .filter(|(_, body)| !body.trim().is_empty())
        .map(|(name, body)| format!("<document name=\"{name}\">\n{}\n</document>\n", body.trim()))
        .collect();
    match text.char_indices().nth(MAX_KB_CHARS) {
        Some((cut, _)) => format!(
            "{}\n[knowledge base truncated: it is larger than {MAX_KB_CHARS} characters]\n",
            &text[..cut]
        ),
        None => text,
    }
}

/// Read every usable document in the knowledge folder.
pub fn load(config_dir: &Path) -> String {
    let dir = knowledge_dir(config_dir);
    let docs = std::fs::read_dir(&dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "md" || x == "txt"))
                .filter_map(|p| {
                    let name = p.file_name()?.to_string_lossy().into_owned();
                    let body = std::fs::read_to_string(&p).ok()?;
                    Some((name, body))
                })
                .collect()
        })
        .unwrap_or_default();
    assemble(docs)
}

pub fn load_profile(config_dir: &Path) -> Profile {
    std::fs::read(knowledge_dir(config_dir).join("profile.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_profile(config_dir: &Path, p: &Profile) -> Result<(), String> {
    let dir = knowledge_dir(config_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let json = serde_json::to_vec_pretty(p).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("profile.json"), json).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("profile.md"), render_profile(p)).map_err(|e| e.to_string())
}

pub fn save_cv_text(config_dir: &Path, text: &str) -> Result<(), String> {
    let dir = knowledge_dir(config_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(
        dir.join("cv.md"),
        format!("# CV / résumé\n\n{}\n", text.trim()),
    )
    .map_err(|e| e.to_string())
}

pub fn cv_text(config_dir: &Path) -> String {
    std::fs::read_to_string(knowledge_dir(config_dir).join("cv.md")).unwrap_or_default()
}

/// Pure: a one-line summary for status displays.
pub fn summary(p: &Profile, kb_chars: usize) -> String {
    match p.name.trim() {
        "" if kb_chars == 0 => "empty — fill in your profile".into(),
        "" => format!("{kb_chars} characters of notes"),
        n => format!("{n} — {kb_chars} characters"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_only_filled_sections() {
        let p = Profile {
            name: "Sam Lee".into(),
            skills: "Rust, SQL".into(),
            avoid: "salary history".into(),
            ..Profile::default()
        };
        let md = render_profile(&p);
        assert!(md.starts_with("# Profile of Sam Lee"));
        assert!(md.contains("## Skills\nRust, SQL"));
        assert!(md.contains("## Do NOT mention or claim\nsalary history"));
        assert!(!md.contains("Education"), "empty sections are left out");
    }

    #[test]
    fn assembles_in_stable_order_and_skips_empty() {
        let kb = assemble(vec![
            ("notes.md".into(), "note".into()),
            ("cv.md".into(), "cv text".into()),
            ("empty.txt".into(), "  ".into()),
            ("profile.md".into(), "profile".into()),
        ]);
        let p = kb.find("profile.md").unwrap();
        let c = kb.find("cv.md").unwrap();
        let n = kb.find("notes.md").unwrap();
        assert!(p < c && c < n);
        assert!(!kb.contains("empty.txt"));
    }

    #[test]
    fn oversized_bases_are_truncated_visibly() {
        let kb = assemble(vec![("big.md".into(), "x".repeat(MAX_KB_CHARS + 10))]);
        assert!(kb.contains("[knowledge base truncated"));
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = std::env::temp_dir().join(format!("bs-kb-{}", std::process::id()));
        let p = Profile {
            name: "Sam".into(),
            work_history: "Acme 2020-2024".into(),
            ..Profile::default()
        };
        save_profile(&dir, &p).unwrap();
        save_cv_text(&dir, "Experienced engineer").unwrap();
        assert_eq!(load_profile(&dir), p);
        let kb = load(&dir);
        assert!(kb.contains("Acme 2020-2024") && kb.contains("Experienced engineer"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
