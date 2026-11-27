//! App configuration: a plain serde value plus pure conversion into service
//! options. Loading/saving files is the only I/O here.

use crate::service::Role;
use bluestream_core::ids::DeviceId;
use bluestream_transport::{parse_endpoint, parse_listen};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const DEFAULT_API_PORT: u16 = 47800;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionMode {
    /// Dial the other computer.
    Connect,
    /// Wait for the other computer to dial us.
    Listen,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub device_id: String,
    pub device_name: String,
    pub mode: ConnectionMode,
    /// `rfcomm:AA:BB:CC:DD:EE:FF[@CH]` / `tcp:HOST[:PORT]` when connecting;
    /// `rfcomm[:CH]` / `tcp[:PORT]` when listening.
    pub address: String,
    /// Only this device id may connect (empty = anyone who is paired).
    pub peer_id: String,
    /// Send whatever the user selects with the mouse.
    pub select_mode: bool,
    /// Put incoming text on the clipboard automatically.
    pub auto_copy_incoming: bool,
    /// Show a desktop notification when text arrives.
    pub notify_incoming: bool,
    /// Show a desktop notification when select mode / the hotkey sends text.
    pub notify_sent: bool,
    pub api_port: u16,
}

pub fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "device".into())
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

impl Default for Config {
    fn default() -> Self {
        let host = hostname();
        Config {
            device_id: sanitize_id(&host.to_lowercase()),
            device_name: host,
            mode: ConnectionMode::Listen,
            address: "rfcomm".into(),
            peer_id: String::new(),
            select_mode: false,
            auto_copy_incoming: false,
            notify_incoming: true,
            notify_sent: true,
            api_port: DEFAULT_API_PORT,
        }
    }
}

/// Pure: validate the config and derive the transport role + ids.
pub fn role_of(cfg: &Config) -> Result<Role, String> {
    match cfg.mode {
        ConnectionMode::Connect => parse_endpoint(cfg.address.trim()).map(Role::Dial),
        ConnectionMode::Listen => parse_listen(cfg.address.trim()).map(Role::Listen),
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
    std::fs::write(config_path(dir), bytes).map_err(|e| e.to_string())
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
            address: "rfcomm:00:11:22:33:44:55@22".into(),
            ..Config::default()
        };
        assert!(matches!(role_of(&c), Ok(Role::Dial(_))));
        c.address = "nonsense".into();
        assert!(role_of(&c).is_err());
        c.mode = ConnectionMode::Listen;
        c.address = "tcp:47801".into();
        assert!(matches!(role_of(&c), Ok(Role::Listen(_))));
    }

    #[test]
    fn missing_fields_take_defaults() {
        let c: Config = serde_json::from_str(r#"{"select_mode":true}"#).unwrap();
        assert!(c.select_mode);
        assert_eq!(c.api_port, DEFAULT_API_PORT);
        assert_eq!(c.mode, ConnectionMode::Listen);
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
