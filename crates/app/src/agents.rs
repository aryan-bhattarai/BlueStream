//! One-click agent setup that works for any install (paths are derived from
//! wherever the app is running, never hard-coded).

use std::path::PathBuf;
use std::process::Command;

/// The agent skill ships inside the binary, so installs need no repo checkout.
pub const SKILL_MD: &str = include_str!("../../../skills/bluestream/SKILL.md");
/// Interview-mode skill for MCP agents (Claude Code etc.).
pub const INTERVIEWEE_SKILL_MD: &str =
    include_str!("../../../skills/bluestream-interviewee/SKILL.md");

fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// Where Claude Code looks for personal skills.
pub fn skill_install_path() -> Option<PathBuf> {
    home().map(|h| {
        h.join(".claude")
            .join("skills")
            .join("bluestream")
            .join("SKILL.md")
    })
}

pub fn install_skill() -> Result<PathBuf, String> {
    let path = skill_install_path().ok_or("could not find your home folder")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, SKILL_MD).map_err(|e| e.to_string())?;
    Ok(path)
}

pub fn install_interviewee_skill() -> Result<PathBuf, String> {
    let path = home()
        .map(|h| {
            h.join(".claude")
                .join("skills")
                .join("bluestream-interviewee")
                .join("SKILL.md")
        })
        .ok_or("could not find your home folder")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, INTERVIEWEE_SKILL_MD).map_err(|e| e.to_string())?;
    Ok(path)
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
    serde_json::to_string_pretty(&serde_json::json!({
        "mcpServers": { "bluestream": { "command": cli, "args": ["mcp"] } }
    }))
    .unwrap_or_default()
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
        .ok_or("Claude Code (the `claude` command) was not found. Install it, or use the JSON below with your MCP client.")?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    match () {
        _ if output.status.success() => {
            Ok("Added to Claude Code. Restart Claude Code to load it.".into())
        }
        _ if text.to_lowercase().contains("already exists") => {
            Ok("bluestream is already set up in Claude Code.".into())
        }
        _ => Err(format!("claude mcp add failed: {}", text.trim())),
    }
}

/// `bluestream-cli setup-agent`: do both steps, report each.
pub fn setup_all() -> Vec<String> {
    let cli = cli_path();
    vec![
        match install_skill() {
            Ok(p) => format!("✓ skill installed at {}", p.display()),
            Err(e) => format!("✗ skill: {e}"),
        },
        match install_interviewee_skill() {
            Ok(p) => format!("✓ interviewee skill installed at {}", p.display()),
            Err(e) => format!("✗ interviewee skill: {e}"),
        },
        match add_to_claude_code(&cli) {
            Ok(m) => format!("✓ {m}"),
            Err(e) => format!("✗ {e}\n  Manual setup: {}", claude_add_command(&cli)),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_use_the_given_path() {
        let cli = r"D:\Tools\bluestream\bluestream-cli.exe";
        assert_eq!(claude_add_args(cli)[6], cli);
        assert!(claude_add_command(cli).contains(cli));
        let json: serde_json::Value = serde_json::from_str(&mcp_json(cli)).unwrap();
        assert_eq!(json["mcpServers"]["bluestream"]["command"], cli);
        assert!(SKILL_MD.starts_with("---\nname: bluestream"));
    }
}
