//! One-click agent setup that works for any install (paths are derived from
//! wherever the app is running, never hard-coded).
//!
//! The skills follow the open Agent Skills format (a folder with a `SKILL.md`), so any agent
//! that reads skills can use them. They go to the shared `~/.agents/skills/` (read by Codex,
//! Gemini CLI, Cursor and others) and to the folders of agents that keep their own
//! (Claude Code, Antigravity). The MCP server is registered with each agent found.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The agent skill ships inside the binary, so installs need no repo checkout.
pub const SKILL_MD: &str = include_str!("../../../skills/bluestream/SKILL.md");
/// Interview-mode skill for MCP agents.
pub const INTERVIEWEE_SKILL_MD: &str =
    include_str!("../../../skills/bluestream-interviewee/SKILL.md");
/// Every skill, by folder name.
pub const SKILLS: [(&str, &str); 2] = [
    ("bluestream", SKILL_MD),
    ("bluestream-interviewee", INTERVIEWEE_SKILL_MD),
];

/// How an agent is told about the MCP server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mcp {
    /// `claude mcp add` (Claude Code keeps its own config).
    ClaudeCli,
    /// A JSON file with an `mcpServers` object (path relative to home).
    Json(&'static str),
    /// Codex's TOML config (path relative to home).
    CodexToml(&'static str),
}

/// An agent we know how to set up. Paths are relative to the home folder.
pub struct Agent {
    pub name: &'static str,
    /// The agent counts as installed if this exists.
    pub marker: &'static str,
    /// Its own skills folder, if it doesn't read the shared `~/.agents/skills`.
    pub skills: Option<&'static str>,
    pub mcp: Mcp,
}

/// The shared skills folder of the Agent Skills standard.
pub const SHARED_SKILLS: &str = ".agents/skills";

pub const AGENTS: &[Agent] = &[
    Agent {
        name: "Claude Code",
        marker: ".claude",
        skills: Some(".claude/skills"),
        mcp: Mcp::ClaudeCli,
    },
    Agent {
        name: "Antigravity",
        marker: ".gemini",
        skills: Some(".gemini/config/skills"),
        mcp: Mcp::Json(".gemini/config/mcp_config.json"),
    },
    Agent {
        name: "Gemini CLI",
        marker: ".gemini/settings.json",
        skills: None,
        mcp: Mcp::Json(".gemini/settings.json"),
    },
    Agent {
        name: "Codex",
        marker: ".codex",
        skills: None,
        mcp: Mcp::CodexToml(".codex/config.toml"),
    },
    Agent {
        name: "Cursor",
        marker: ".cursor",
        skills: None,
        mcp: Mcp::Json(".cursor/mcp.json"),
    },
];

/// Pure: `home` joined with a `/`-separated relative path, using this OS's separator.
pub fn under(home: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .fold(home.to_path_buf(), |p, part| p.join(part))
}

pub fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// Pure: the agents present, judged by `exists`.
pub fn found_agents(home: &Path, exists: impl Fn(&Path) -> bool) -> Vec<&'static Agent> {
    AGENTS
        .iter()
        .filter(|a| exists(&under(home, a.marker)))
        .collect()
}

/// Pure: every skills folder to write, with who reads it. The shared one is always included.
pub fn skill_dirs(home: &Path, found: &[&Agent]) -> Vec<(String, PathBuf)> {
    let shared: Vec<&str> = AGENTS
        .iter()
        .filter(|a| a.skills.is_none())
        .map(|a| a.name)
        .collect();
    let mut dirs = vec![(
        format!("{} and other Agent Skills tools", shared.join(", ")),
        under(home, SHARED_SKILLS),
    )];
    for a in found {
        if let Some(rel) = a.skills {
            dirs.push((a.name.to_owned(), under(home, rel)));
        }
    }
    dirs
}

/// Write every skill into `dir` (`dir/<skill>/SKILL.md`).
pub fn install_skills_into(dir: &Path) -> Result<Vec<PathBuf>, String> {
    SKILLS
        .iter()
        .map(|(name, text)| {
            let path = dir.join(name).join("SKILL.md");
            std::fs::create_dir_all(dir.join(name))
                .and_then(|()| std::fs::write(&path, text))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(path)
        })
        .collect()
}

/// Install the skills for every agent found (and the shared folder).
pub fn install_skills() -> Vec<Result<String, String>> {
    let Some(home) = home() else {
        return vec![Err("could not find your home folder".into())];
    };
    let found = found_agents(&home, Path::exists);
    skill_dirs(&home, &found)
        .into_iter()
        .map(|(who, dir)| {
            install_skills_into(&dir).map(|_| format!("skills for {who}: {}", dir.display()))
        })
        .collect()
}

/// The `bluestream-cli` next to the running executable.
pub fn cli_path() -> String {
    let name = if cfg!(windows) {
        "bluestream-cli.exe"
    } else {
        "bluestream-cli"
    };
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(name)))
        .map_or_else(|| name.to_owned(), |p| p.display().to_string())
}

/// Pure: arguments for `claude mcp add` (user scope, so it works in every project).
pub fn claude_add_args(cli: &str) -> Vec<String> {
    [
        "mcp",
        "add",
        "--scope",
        "user",
        "bluestream",
        "--",
        cli,
        "mcp",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

/// Pure: the same command as a copy-pasteable string.
pub fn claude_add_command(cli: &str) -> String {
    format!("claude mcp add --scope user bluestream -- \"{cli}\" mcp")
}

/// Pure: standard `mcpServers` JSON for any MCP client.
pub fn mcp_json(cli: &str) -> String {
    serde_json::to_string_pretty(&json!({
        "mcpServers": { "bluestream": { "command": cli, "args": ["mcp"] } }
    }))
    .unwrap_or_default()
}

/// Pure: `existing` JSON config with the bluestream server added to `mcpServers`, keeping
/// everything else. `None` when it is already there as-is.
pub fn merge_mcp_json(existing: &str, cli: &str) -> Result<Option<String>, String> {
    let mut root: Value = if existing.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(existing)
            .map_err(|_| "it isn't plain JSON, so it was left alone".to_owned())?
    };
    let entry = json!({ "command": cli, "args": ["mcp"] });
    let obj = root
        .as_object_mut()
        .ok_or("it isn't a JSON object, so it was left alone")?;
    let servers = obj
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("its mcpServers isn't an object, so it was left alone")?;
    if servers.get("bluestream") == Some(&entry) {
        return Ok(None);
    }
    servers.insert("bluestream".into(), entry);
    Ok(Some(
        serde_json::to_string_pretty(&root).unwrap_or_default() + "\n",
    ))
}

/// Pure: a TOML string literal for `s`.
fn toml_str(s: &str) -> String {
    if s.contains('\'') || s.contains('\n') {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        format!("'{s}'") // literal string: backslashes in Windows paths need no escaping
    }
}

/// Pure: Codex's config with a `[mcp_servers.bluestream]` table appended. `None` if it has one.
pub fn merge_codex_toml(existing: &str, cli: &str) -> Option<String> {
    if existing
        .lines()
        .any(|l| l.trim() == "[mcp_servers.bluestream]")
    {
        return None;
    }
    let mut out = existing.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&format!(
        "[mcp_servers.bluestream]\ncommand = {}\nargs = [\"mcp\"]\n",
        toml_str(cli)
    ));
    Some(out)
}

/// Add the server to a config file, keeping a backup of the old one.
fn register_in_file(
    path: &Path,
    merge: impl Fn(&str) -> Result<Option<String>, String>,
) -> Result<String, String> {
    let existing = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.to_string()),
    };
    match merge(&existing)? {
        None => Ok(format!("already set up ({})", path.display())),
        Some(new) => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            if !existing.is_empty() {
                let mut backup = path.as_os_str().to_owned();
                backup.push(".bluestream-backup");
                std::fs::write(PathBuf::from(backup), &existing).map_err(|e| e.to_string())?;
            }
            std::fs::write(path, new).map_err(|e| e.to_string())?;
            Ok(format!("MCP server added to {}", path.display()))
        }
    }
}

fn run_quiet(program: &str, args: &[String]) -> std::io::Result<std::process::Output> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.output()
}

/// Register the MCP server with Claude Code, if the `claude` CLI is installed.
pub fn add_to_claude_code(cli: &str) -> Result<String, String> {
    let args = claude_add_args(cli);
    // npm installs `claude.cmd` on Windows; the native installer ships `claude.exe`.
    let candidates: &[&str] = if cfg!(windows) {
        &["claude", "claude.cmd"]
    } else {
        &["claude"]
    };
    let output = candidates
        .iter()
        .find_map(|p| run_quiet(p, &args).ok())
        .ok_or_else(|| {
            format!(
                "the `claude` command was not found. Run: {}",
                claude_add_command(cli)
            )
        })?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    match () {
        _ if output.status.success() => Ok("MCP server added (restart Claude Code)".into()),
        _ if text.to_lowercase().contains("already exists") => Ok("already set up".into()),
        _ => Err(format!("claude mcp add failed: {}", text.trim())),
    }
}

/// Register the MCP server with one agent.
pub fn register_mcp(agent: &Agent, home: &Path, cli: &str) -> Result<String, String> {
    match agent.mcp {
        Mcp::ClaudeCli => add_to_claude_code(cli),
        Mcp::Json(rel) => register_in_file(&under(home, rel), |s| merge_mcp_json(s, cli)),
        Mcp::CodexToml(rel) => {
            register_in_file(&under(home, rel), |s| Ok(merge_codex_toml(s, cli)))
        }
    }
}

/// `bluestream-cli setup-agent`: skills + MCP server for every agent found, one line each.
pub fn setup_all() -> Vec<String> {
    let cli = cli_path();
    let Some(home) = home() else {
        return vec!["✗ could not find your home folder".into()];
    };
    let found = found_agents(&home, Path::exists);
    let mut lines: Vec<String> = install_skills()
        .into_iter()
        .map(|r| match r {
            Ok(m) => format!("✓ {m}"),
            Err(e) => format!("✗ skills: {e}"),
        })
        .collect();
    for a in &found {
        lines.push(match register_mcp(a, &home, &cli) {
            Ok(m) => format!("✓ {}: {m}", a.name),
            Err(e) => format!("✗ {}: {e}", a.name),
        });
    }
    if found.is_empty() {
        lines.push("No agent apps found (Claude Code, Antigravity, Gemini CLI, Codex, Cursor). Install one and run this again, or add the MCP server to yours by hand: bluestream-cli mcp-config".into());
    } else {
        lines.push("Restart your agent app(s) to load the skills and tools.".into());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_use_the_given_path() {
        let cli = r"D:\Tools\bluestream\bluestream-cli.exe";
        assert_eq!(claude_add_args(cli)[6], cli);
        assert!(claude_add_command(cli).contains(cli));
        let json: Value = serde_json::from_str(&mcp_json(cli)).unwrap();
        assert_eq!(json["mcpServers"]["bluestream"]["command"], cli);
        assert!(SKILL_MD.starts_with("---\nname: bluestream"));
        assert!(INTERVIEWEE_SKILL_MD.starts_with("---\nname: bluestream-interviewee"));
    }

    #[test]
    fn skills_go_to_the_shared_folder_and_each_found_agent() {
        let home = Path::new("/h");
        let present = |p: &Path| p == under(home, ".claude") || p == under(home, ".gemini");
        let found = found_agents(home, present);
        let names: Vec<_> = found.iter().map(|a| a.name).collect();
        assert_eq!(names, ["Claude Code", "Antigravity"]);
        let dirs: Vec<_> = skill_dirs(home, &found)
            .into_iter()
            .map(|(_, d)| d)
            .collect();
        assert_eq!(
            dirs,
            [
                under(home, ".agents/skills"),
                under(home, ".claude/skills"),
                under(home, ".gemini/config/skills")
            ]
        );
        // Nothing installed: still the shared folder.
        assert_eq!(skill_dirs(home, &[]).len(), 1);
    }

    #[test]
    fn json_config_keeps_other_servers_and_settings() {
        let cli = r"C:\bs\bluestream-cli.exe";
        let before = r#"{"theme":"dark","mcpServers":{"other":{"command":"x"}}}"#;
        let after: Value =
            serde_json::from_str(&merge_mcp_json(before, cli).unwrap().unwrap()).unwrap();
        assert_eq!(after["theme"], "dark");
        // Keys keep their order, so the user's file reads the same as before.
        let keys: Vec<_> = after.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["theme", "mcpServers"]);
        assert_eq!(after["mcpServers"]["other"]["command"], "x");
        assert_eq!(after["mcpServers"]["bluestream"]["command"], cli);
        assert_eq!(after["mcpServers"]["bluestream"]["args"][0], "mcp");
        // Running it again changes nothing.
        assert_eq!(merge_mcp_json(&after.to_string(), cli).unwrap(), None);
        // A missing/empty file gets a fresh config; something unparsable is left alone.
        assert!(merge_mcp_json("", cli)
            .unwrap()
            .unwrap()
            .contains("bluestream"));
        assert!(merge_mcp_json("{ // comment\n}", cli).is_err());
        assert!(merge_mcp_json("[1]", cli).is_err());
    }

    #[test]
    fn codex_toml_is_appended_once() {
        let cli = r"C:\bs\bluestream-cli.exe";
        let out = merge_codex_toml("model = \"o4\"", cli).unwrap();
        assert_eq!(
            out,
            "model = \"o4\"\n\n[mcp_servers.bluestream]\ncommand = 'C:\\bs\\bluestream-cli.exe'\nargs = [\"mcp\"]\n"
        );
        assert_eq!(merge_codex_toml(&out, cli), None);
        assert!(merge_codex_toml("", "/a/b")
            .unwrap()
            .starts_with("[mcp_servers.bluestream]"));
        assert_eq!(toml_str("/it's"), "\"/it's\"");
    }
}
