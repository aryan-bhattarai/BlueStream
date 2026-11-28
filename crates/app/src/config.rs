//! App configuration: a plain serde value plus pure conversion into service
//! options. Loading/saving files is the only I/O here.

use crate::service::Role;
use bluestream_core::ids::DeviceId;
use bluestream_transport::{parse_endpoint, ListenSpec, DEFAULT_LINK_PORT};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const DEFAULT_API_PORT: u16 = 47800;
pub const DEFAULT_PROMPTER_PORT: u16 = 47802;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionMode {
    /// Connect to the other computer's address.
    Connect,
    /// Wait for the other computer to connect to us.
    Listen,
}

/// Global shortcuts, as text like `"Ctrl+Alt+S"` (empty = disabled).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    pub panel: String,
    pub send_selection: String,
    pub select_mode: String,
    pub auto_copy: String,
    pub notify_incoming: String,
    pub notify_sent: String,
    pub prompter: String,
    pub reconnect: String,
    /// Listen to the call and send what the interviewer says.
    pub voice: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Hotkeys {
            panel: "Ctrl+Alt+B".into(),
            send_selection: "Ctrl+Alt+C".into(),
            select_mode: "Ctrl+Alt+S".into(),
            auto_copy: "Ctrl+Alt+A".into(),
            notify_incoming: "Ctrl+Alt+N".into(),
            notify_sent: "Ctrl+Alt+M".into(),
            prompter: "Ctrl+Alt+T".into(),
            reconnect: "Ctrl+Alt+R".into(),
            voice: "Ctrl+Alt+V".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub device_id: String,
    pub device_name: String,
    pub mode: ConnectionMode,
    /// When connecting: the other computer, `HOST[:PORT]` (e.g. `192.168.1.20`).
    pub address: String,
    /// When listening: the port to accept the other computer on.
    pub link_port: u16,
    /// Shared secret both computers must have (shown as XXXX-XXXX).
    pub pairing_code: String,
    /// Only this device id may connect (empty = anyone with the pairing code).
    pub peer_id: String,
    /// Send whatever the user selects with the mouse.
    pub select_mode: bool,
    /// Put incoming text on the clipboard automatically.
    pub auto_copy_incoming: bool,
    /// Show a desktop notification when text arrives.
    pub notify_incoming: bool,
    /// Show a desktop notification when select mode / the hotkey sends text.
    pub notify_sent: bool,
    /// Local agent API (always 127.0.0.1).
    pub api_port: u16,
    /// Serve the teleprompter page to phones on the local network.
    pub prompter_enabled: bool,
    pub prompter_port: u16,
    /// Secret in the teleprompter URL (`?k=`), so only people you give the link/QR to can watch.
    pub prompter_key: String,
    /// Announce this computer on the local network and list others.
    pub discovery: bool,
    pub hotkeys: Hotkeys,
    /// The built-in answering agent (helper computer).
    pub agent: crate::agent::AgentSettings,
    /// Voice: transcribe the call (main computer).
    pub voice: crate::voice::VoiceSettings,
}

pub fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|h| h.trim().to_owned())
        })
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "device".into())
}

/// Pure: make any string a valid device id.
pub fn sanitize_id(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_.:-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    if s.is_empty() {
        "device".into()
    } else {
        s
    }
}

/// Unambiguous characters (no 0/O, 1/I/L).
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// Pure: an `XXXX-XXXX` pairing code from random bytes.
pub fn pairing_code_from(random: &[u8; 16]) -> String {
    let chars: Vec<char> = random[..8]
        .iter()
        .map(|b| CODE_ALPHABET[*b as usize % CODE_ALPHABET.len()] as char)
        .collect();
    format!(
        "{}-{}",
        chars[..4].iter().collect::<String>(),
        chars[4..].iter().collect::<String>()
    )
}

/// Pure: a URL-safe viewer key from random bytes.
pub fn viewer_key_from(random: &[u8; 16]) -> String {
    random
        .iter()
        .take(10)
        .map(|b| CODE_ALPHABET[*b as usize % CODE_ALPHABET.len()] as char)
        .collect::<String>()
        .to_lowercase()
}

/// Pure: compare codes the way people type them ("abcd efgh" == "ABCD-EFGH").
pub fn normalize_code(code: &str) -> String {
    code.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn random16() -> [u8; 16] {
    *uuid::Uuid::new_v4().as_bytes()
}

pub fn new_pairing_code() -> String {
    pairing_code_from(&random16())
}

pub fn new_viewer_key() -> String {
    viewer_key_from(&random16())
}

impl Default for Config {
    fn default() -> Self {
        let host = hostname();
        Config {
            device_id: sanitize_id(&host.to_lowercase()),
            device_name: host,
            mode: ConnectionMode::Listen,
            address: String::new(),
            link_port: DEFAULT_LINK_PORT,
            pairing_code: new_pairing_code(),
            peer_id: String::new(),
            select_mode: false,
            auto_copy_incoming: false,
            notify_incoming: true,
            notify_sent: true,
            api_port: DEFAULT_API_PORT,
            prompter_enabled: true,
            prompter_port: DEFAULT_PROMPTER_PORT,
            prompter_key: new_viewer_key(),
            discovery: true,
            hotkeys: Hotkeys::default(),
            agent: crate::agent::AgentSettings::default(),
            voice: crate::voice::VoiceSettings::default(),
        }
    }
}

/// Pure: validate the config and derive the transport role.
pub fn role_of(cfg: &Config) -> Result<Role, String> {
    let code = normalize_code(&cfg.pairing_code);
    if code.len() < 6 {
        return Err("the pairing code must have at least 6 letters or digits".into());
    }
    match cfg.mode {
        ConnectionMode::Connect if cfg.address.trim().is_empty() => {
            Err("enter the other computer's address".into())
        }
        ConnectionMode::Connect => {
            parse_endpoint(&cfg.address).map(|endpoint| Role::Dial { endpoint, code })
        }
        ConnectionMode::Listen if cfg.link_port == 0 => Err("invalid port".into()),
        ConnectionMode::Listen => Ok(Role::Listen {
            spec: ListenSpec {
                bind: "0.0.0.0".into(),
                port: cfg.link_port,
            },
            code,
        }),
    }
}

pub fn device_of(cfg: &Config) -> DeviceId {
    DeviceId::parse(sanitize_id(&cfg.device_id))
        .unwrap_or_else(|_| unreachable!("sanitized ids are valid"))
}

pub fn peer_of(cfg: &Config) -> Result<Option<DeviceId>, String> {
    match cfg.peer_id.trim() {
        "" => Ok(None),
        p => DeviceId::parse(p)
            .map(Some)
            .map_err(|e| format!("peer id: {e}")),
    }
}

// ---- hotkeys -----------------------------------------------------------------

/// A parsed shortcut: modifiers + one key (A-Z, 0-9, F1-F12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub key: HotkeyKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyKey {
    Char(char),
    F(u8),
}

/// Pure: parse `"Ctrl+Alt+S"`. Empty means "disabled" (`Ok(None)`).
pub fn parse_hotkey(text: &str) -> Result<Option<Hotkey>, String> {
    let parts: Vec<String> = text
        .split('+')
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    let Some((key, mods)) = parts.split_last() else {
        return Ok(None);
    };
    let has = |m: &[&str]| mods.iter().any(|x| m.contains(&x.as_str()));
    if let Some(bad) = mods
        .iter()
        .find(|m| !["ctrl", "control", "alt", "shift", "win", "super", "cmd"].contains(&m.as_str()))
    {
        return Err(format!("unknown modifier {bad:?} in {text:?}"));
    }
    let key = match key.as_str() {
        k if k.len() == 1 && k.chars().all(|c| c.is_ascii_alphanumeric()) => {
            HotkeyKey::Char(k.chars().next().unwrap_or('?').to_ascii_uppercase())
        }
        k if k.starts_with('f') && k[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) => {
            HotkeyKey::F(k[1..].parse().unwrap_or(1))
        }
        k => {
            return Err(format!(
                "unsupported key {k:?} in {text:?} (use A-Z, 0-9 or F1-F12)"
            ))
        }
    };
    let hk = Hotkey {
        ctrl: has(&["ctrl", "control"]),
        alt: has(&["alt"]),
        shift: has(&["shift"]),
        win: has(&["win", "super", "cmd"]),
        key,
    };
    if !(hk.ctrl || hk.alt || hk.win) && matches!(key, HotkeyKey::Char(_)) {
        return Err(format!(
            "{text:?} needs Ctrl, Alt or Win, or it would fire while typing"
        ));
    }
    Ok(Some(hk))
}

// ---- files ---------------------------------------------------------------

pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("bluestream")
}

pub fn config_path(dir: &Path) -> PathBuf {
    dir.join("config.json")
}
pub fn history_path(dir: &Path) -> PathBuf {
    dir.join("history.json")
}
pub fn token_path(dir: &Path) -> PathBuf {
    dir.join("api-token")
}

pub fn load(dir: &Path) -> Config {
    std::fs::read(config_path(dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save(dir: &Path, cfg: &Config) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec_pretty(cfg).map_err(|e| e.to_string())?;
    let path = config_path(dir);
    std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    restrict_to_user(&path); // contains the pairing code
    Ok(())
}

/// Read the API token, creating a random one on first run.
pub fn load_or_create_token(dir: &Path) -> Result<String, String> {
    let path = token_path(dir);
    match std::fs::read_to_string(&path) {
        Ok(t) if !t.trim().is_empty() => Ok(t.trim().to_owned()),
        _ => {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            let token = format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            );
            std::fs::write(&path, &token).map_err(|e| e.to_string())?;
            restrict_to_user(&path);
            Ok(token)
        }
    }
}

#[cfg(unix)]
fn restrict_to_user(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}
#[cfg(not(unix))]
fn restrict_to_user(_: &Path) {
    // %APPDATA% is already private to the user on Windows.
}

pub fn read_token(dir: &Path) -> Result<String, String> {
    std::fs::read_to_string(token_path(dir))
        .map(|t| t.trim().to_owned())
        .map_err(|_| "bluestream is not set up on this computer (no API token). Start the bluestream app first.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_from_config() {
        let mut c = Config {
            mode: ConnectionMode::Connect,
            address: "192.168.1.20".into(),
            ..Config::default()
        };
        assert!(
            matches!(role_of(&c), Ok(Role::Dial { endpoint, .. }) if endpoint.port == DEFAULT_LINK_PORT)
        );
        c.address = "bad host!".into();
        assert!(role_of(&c).is_err());
        c.address = String::new();
        assert!(role_of(&c).is_err());
        c.mode = ConnectionMode::Listen;
        assert!(matches!(role_of(&c), Ok(Role::Listen { .. })));
        c.pairing_code = "ab".into();
        assert!(role_of(&c).is_err(), "codes that are too short are refused");
    }

    #[test]
    fn missing_fields_take_defaults() {
        let c: Config = serde_json::from_str(r#"{"select_mode":true}"#).unwrap();
        assert!(c.select_mode);
        assert_eq!(c.api_port, DEFAULT_API_PORT);
        assert_eq!(c.link_port, DEFAULT_LINK_PORT);
        assert_eq!(c.mode, ConnectionMode::Listen);
        assert_eq!(normalize_code(&c.pairing_code).len(), 8);
        assert_eq!(c.hotkeys.select_mode, "Ctrl+Alt+S");
    }

    #[test]
    fn codes() {
        let r = [7u8; 16];
        let code = pairing_code_from(&r);
        assert_eq!(code.len(), 9);
        assert_eq!(normalize_code("abcd efgh"), normalize_code("ABCD-EFGH"));
        assert!(viewer_key_from(&r)
            .chars()
            .all(|c| c.is_ascii_alphanumeric()));
        assert!(!code.contains(['0', 'O', '1', 'I', 'L']));
    }

    #[test]
    fn hotkey_parsing() {
        let hk = parse_hotkey("Ctrl+Alt+S").unwrap().unwrap();
        assert!(hk.ctrl && hk.alt && !hk.shift && hk.key == HotkeyKey::Char('S'));
        assert_eq!(
            parse_hotkey("ctrl + shift + f9").unwrap().unwrap().key,
            HotkeyKey::F(9)
        );
        assert_eq!(parse_hotkey("").unwrap(), None);
        assert!(parse_hotkey("Shift+S").is_err(), "would fire while typing");
        assert!(parse_hotkey("Hyper+S").is_err());
        assert!(parse_hotkey("Ctrl+Space").is_err());
        Hotkeys::default().select_mode.split('+').count();
        let d = Hotkeys::default();
        for t in [
            &d.panel,
            &d.send_selection,
            &d.select_mode,
            &d.auto_copy,
            &d.notify_incoming,
            &d.notify_sent,
            &d.prompter,
            &d.reconnect,
        ] {
            assert!(parse_hotkey(t).unwrap().is_some(), "{t}");
        }
    }

    #[test]
    fn sanitizes() {
        assert_eq!(sanitize_id("My PC!"), "My-PC-");
        assert_eq!(sanitize_id(""), "device");
        assert!(peer_of(&Config {
            peer_id: "bad id".into(),
            ..Config::default()
        })
        .is_err());
    }
}
