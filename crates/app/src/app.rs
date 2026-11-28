//! Process wiring: starts the service, local API, teleprompter and LAN
//! discovery, and (on Windows) the tray, hotkeys, select-mode hook and popup
//! panel, and routes events between them.

use crate::api::{self, Extras};
use crate::config::{self, Config};
use crate::prompter::{self, Hub};
use crate::service::{self, now, Service, ServiceOptions, Snapshot};
use bluestream_core::engine::LinkView;
use bluestream_core::store::Record;
use bluestream_transport::discovery::{self, Beacon};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

/// Computers seen on the network, by device id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub device_id: String,
    pub name: String,
    pub ip: IpAddr,
    /// Link port if it accepts connections, else 0.
    pub port: u16,
    pub last_seen_ms: u64,
}

/// Beacons older than this are considered gone.
pub const FOUND_TTL_MS: u64 = 12_000;

/// Pure: currently visible computers, newest names first, excluding ourselves.
pub fn visible_peers(found: &BTreeMap<String, Found>, self_id: &str, now_ms: u64) -> Vec<Found> {
    let mut v: Vec<Found> = found
        .values()
        .filter(|f| f.device_id != self_id && now_ms.saturating_sub(f.last_seen_ms) <= FOUND_TTL_MS)
        .cloned()
        .collect();
    v.sort_by_key(|a| a.name.to_lowercase());
    v
}

pub fn found_address(f: &Found) -> String {
    format!("{}:{}", f.ip, f.port)
}

/// Everything that runs the same on every OS.
pub struct Common {
    pub service: Service,
    pub hub: Hub,
    pub found: Arc<Mutex<BTreeMap<String, Found>>>,
    prompter_server: OnceLock<Result<(), String>>,
    pub dir: PathBuf,
}

impl Common {
    pub fn peers(&self, self_id: &str) -> Vec<Found> {
        self.found
            .lock()
            .map(|m| visible_peers(&m, self_id, now().0))
            .unwrap_or_default()
    }

    /// Turn the teleprompter on/off (starts its web server the first time).
    pub fn set_prompter(&self, cfg: &Config, enabled: bool) -> Result<(), String> {
        self.hub.enabled.store(enabled, Ordering::Relaxed);
        if enabled {
            self.prompter_server
                .get_or_init(|| {
                    prompter::serve(
                        cfg.prompter_port,
                        cfg.prompter_key.clone(),
                        self.hub.clone(),
                    )
                })
                .clone()
        } else {
            Ok(())
        }
    }

    pub fn prompter_problem(&self) -> Option<String> {
        self.prompter_server.get().and_then(|r| r.clone().err())
    }

    /// Extra fields for `/v1/status` (pairing code, links, discovered computers).
    pub fn info(&self, cfg: &Config) -> Value {
        let ip = discovery::local_ip().map_or_else(|| "this-computer".into(), |ip| ip.to_string());
        let on = self.hub.enabled.load(Ordering::Relaxed);
        let peers: Vec<Value> = self
            .peers(&cfg.device_id)
            .iter()
            .map(|f| json!({"device_id": f.device_id, "name": f.name, "address": found_address(f), "accepts": f.port != 0}))
            .collect();
        json!({
            "device_name": cfg.device_name,
            "pairing_code": cfg.pairing_code,
            "link_address": format!("{ip}:{}", cfg.link_port),
            "prompter_enabled": on,
            "prompter_url": on.then(|| prompter_url(&ip, cfg)),
            "prompter_viewers": self.hub.viewers(),
            "prompter_error": self.prompter_problem(),
            "discovered": peers,
        })
    }
}

/// Pure: the link phones open for the teleprompter.
pub fn prompter_url(ip: &str, cfg: &Config) -> String {
    format!("http://{ip}:{}/?k={}", cfg.prompter_port, cfg.prompter_key)
}

fn start_common(dir: &Path, cfg: &Config) -> (Common, Option<String>) {
    let (role, problem) = match config::role_of(cfg) {
        Ok(r) => (r, None),
        Err(e) => {
            let fallback = Config {
                mode: config::ConnectionMode::Listen,
                pairing_code: config::new_pairing_code(),
                ..cfg.clone()
            };
            (
                config::role_of(&fallback)
                    .unwrap_or_else(|_| unreachable!("default listen role is valid")),
                Some(format!(
                    "Connection setting is invalid ({e}); waiting for a connection instead."
                )),
            )
        }
    };
    let service = service::start(ServiceOptions {
        device: config::device_of(cfg),
        name: cfg.device_name.clone(),
        peer: config::peer_of(cfg).ok().flatten(),
        role,
        history_path: Some(config::history_path(dir)),
    });
    let hub = Hub::default();
    hub.attach(&service);
    let found = Arc::new(Mutex::new(BTreeMap::new()));
    if cfg.discovery {
        let accepts = cfg.mode == config::ConnectionMode::Listen;
        let beacon = Beacon::new(
            &cfg.device_id,
            &cfg.device_name,
            if accepts { cfg.link_port } else { 0 },
        );
        discovery::start_announcer(move || beacon.clone());
        let sink = Arc::clone(&found);
        let _ = discovery::start_listener(move |b: Beacon, ip| {
            if let Ok(mut m) = sink.lock() {
                let f = Found {
                    device_id: b.device_id.clone(),
                    name: b.name,
                    ip,
                    port: b.port,
                    last_seen_ms: now().0,
                };
                m.insert(b.device_id, f);
            }
        });
    }
    // The answering agent: settings are re-read from disk for each question,
    // so changes from setup, the profile form or the panel apply immediately.
    {
        let cfg_dir = dir.to_path_buf();
        let settings: crate::agent::SettingsFn = Arc::new(move || config::load(&cfg_dir).agent);
        crate::agent::start(service.clone(), dir.to_path_buf(), settings);
    }
    // Voice: listens to the call while enabled (also re-read from disk).
    crate::voice::start(service.clone(), dir.to_path_buf());
    let common = Common {
        service,
        hub,
        found,
        prompter_server: OnceLock::new(),
        dir: dir.to_path_buf(),
    };
    let prompter_problem = common.set_prompter(cfg, cfg.prompter_enabled).err();
    (common, problem.or(prompter_problem))
}

/// Bind the API, retrying briefly (a restarting instance may still hold the port).
fn start_api(port: u16, token: String, service: Service, extras: Extras) {
    thread::spawn(move || {
        for attempt in 0..20 {
            match api::serve(port, token.clone(), service.clone(), extras.clone()) {
                Ok(()) => return,
                Err(e) if attempt == 19 => eprintln!("agent API unavailable: {e}"),
                Err(_) => thread::sleep(Duration::from_millis(500)),
            }
        }
    });
}

fn describe_link(snap: &Snapshot) -> String {
    match &snap.link {
        LinkView::Up { peer } => format!("connected to {} ({})", peer.name, peer.id),
        LinkView::Handshaking => "handshaking".into(),
        LinkView::Down => format!("not connected — {}", snap.transport_note),
    }
}

// ---- headless (Linux/macOS, or --headless) ----------------------------------------

/// Pure: apply command-line flags to a config.
pub fn apply_flags(cfg: Config, args: &[String]) -> Result<Config, String> {
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let mode = match value("--mode").as_deref() {
        None => cfg.mode,
        Some("connect") => config::ConnectionMode::Connect,
        Some("listen") => config::ConnectionMode::Listen,
        Some(other) => return Err(format!("--mode must be connect or listen, not {other}")),
    };
    let port = |name: &str, current: u16| -> Result<u16, String> {
        value(name).map_or(Ok(current), |p| {
            p.parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or(format!("{name}: invalid port {p:?}"))
        })
    };
    let prompter = match value("--prompter").as_deref() {
        None => cfg.prompter_enabled,
        Some("on") => true,
        Some("off") => false,
        Some(other) => return Err(format!("--prompter must be on or off, not {other}")),
    };
    Ok(Config {
        mode,
        address: value("--address").unwrap_or(cfg.address.clone()),
        link_port: port("--port", cfg.link_port)?,
        pairing_code: value("--code").unwrap_or(cfg.pairing_code.clone()),
        device_name: value("--name").unwrap_or(cfg.device_name.clone()),
        device_id: value("--device-id")
            .map(|d| config::sanitize_id(&d))
            .unwrap_or(cfg.device_id.clone()),
        api_port: port("--api-port", cfg.api_port)?,
        prompter_port: port("--prompter-port", cfg.prompter_port)?,
        prompter_enabled: prompter,
        ..cfg
    })
}

pub fn run_headless(args: &[String]) {
    let dir = config::config_dir();
    let cfg = match apply_flags(config::load(&dir), args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    };
    if let Err(e) = config::role_of(&cfg) {
        eprintln!("error: invalid connection setting: {e}");
        std::process::exit(2);
    }
    let _ = config::save(&dir, &cfg);
    let token = config::load_or_create_token(&dir).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(1)
    });
    let (common, problem) = start_common(&dir, &cfg);
    let common = Arc::new(common);
    let info_cfg = cfg.clone();
    let extras = Extras {
        info: Some({
            let common = Arc::clone(&common);
            Arc::new(move || common.info(&info_cfg))
        }),
        config_dir: Some(dir.clone()),
        ..Extras::default()
    };
    start_api(cfg.api_port, token, common.service.clone(), extras);

    let info = common.info(&cfg);
    println!(
        "bluestream {} (headless) — {} [{}]",
        env!("CARGO_PKG_VERSION"),
        cfg.device_name,
        cfg.device_id
    );
    match cfg.mode {
        config::ConnectionMode::Listen => {
            println!(
                "  waiting for the other computer at {}",
                info["link_address"].as_str().unwrap_or("?")
            );
            println!("  pairing code: {}", cfg.pairing_code);
        }
        config::ConnectionMode::Connect => println!("  connecting to {}", cfg.address),
    }
    if let Some(u) = info["prompter_url"].as_str() {
        println!("  teleprompter (open on a phone): {u}");
    }
    if let Some(p) = problem {
        println!("  warning: {p}");
    }
    let last = Mutex::new(String::new());
    common.service.subscribe(move |snap, incoming| {
        let line = describe_link(snap);
        if let Ok(mut l) = last.lock() {
            if *l != line {
                println!("* {line}");
                *l = line;
            }
        }
        // Log metadata only: message content never goes into log files.
        incoming.iter().for_each(|r: &Record| {
            println!(
                ">>> message {} from {} ({} chars) — read it with bluestream-cli inbox",
                r.message.id,
                r.message.sender,
                r.message.content.as_str().chars().count()
            )
        });
    });
    loop {
        thread::park();
    }
}

// ---- Windows desktop app ------------------------------------------------------------

#[cfg(windows)]
pub use desktop::*;

#[cfg(windows)]
mod desktop {
    use super::*;
    use crate::client::ApiClient;
    use crate::gui::{self, Panel, PANEL_SIZE};
    use crate::icon::{render, IconState, IconStatus};
    use crate::win::select::{self, Captured};
    use crate::win::tray::{self, Tray, TrayEvent, TrayView};
    use crate::win::{clipboard_set, open_uri, popup, RawHwnd};
    use bluestream_core::capture::{decide_capture, CaptureContext, CaptureDecision};
    use bluestream_core::engine::{Draft, DraftKind};
    use bluestream_core::ids::Content;
    use bluestream_core::message::Metadata;
    use eframe::egui;
    use std::sync::mpsc::Sender;

    /// A screenshot the API asked for, handled on the UI thread.
    pub struct ShotRequest {
        pub path: PathBuf,
        pub done: Sender<Result<(), String>>,
    }

    pub struct AppCtx {
        pub common: Arc<Common>,
        pub service: Service,
        pub token: String,
        settings: Mutex<Config>,
        hwnd: OnceLock<RawHwnd>,
        egui: OnceLock<egui::Context>,
        tray: OnceLock<Tray>,
        last_written: Mutex<Option<String>>,
        last_sent: Mutex<Option<(String, u64)>>,
        /// Tab the API asked the panel to show next frame.
        pub requested_tab: Mutex<Option<String>>,
        pub shot: Mutex<Option<ShotRequest>>,
    }

    impl AppCtx {
        pub fn settings(&self) -> Config {
            self.settings.lock().map(|c| c.clone()).unwrap_or_default()
        }

        pub fn update_settings(&self, f: impl FnOnce(&mut Config)) -> Result<(), String> {
            let cfg = {
                let mut guard = self.settings.lock().map_err(|_| "settings lock poisoned")?;
                f(&mut guard);
                // Agent settings are edited on disk (form/API/setup): keep them.
                let disk = config::load(&self.common.dir);
                guard.agent = disk.agent;
                guard.voice = disk.voice;
                guard.clone()
            };
            self.refresh_tray(&self.service.snapshot());
            config::save(&self.common.dir, &cfg)
        }

        pub fn hwnd(&self) -> RawHwnd {
            self.hwnd.get().copied().unwrap_or(0)
        }

        /// Remember text we put on the clipboard so select mode won't echo it back.
        pub fn remember_written(&self, text: &str) {
            if let Ok(mut w) = self.last_written.lock() {
                *w = Some(text.to_owned());
            }
        }

        pub fn show(&self) {
            popup::show_near_cursor(self.hwnd());
            self.repaint();
        }

        pub fn repaint(&self) {
            if let Some(c) = self.egui.get() {
                c.request_repaint();
            }
        }

        pub fn toast(&self, title: &str, body: &str) {
            if let Some(t) = self.tray.get() {
                t.notify(title, body);
            }
        }

        pub fn info(&self) -> Value {
            self.common.info(&self.settings())
        }

        pub fn set_prompter(&self, on: bool) -> Result<(), String> {
            let cfg = self.settings();
            self.common.set_prompter(&cfg, on)?;
            self.update_settings(|c| c.prompter_enabled = on)
        }

        pub fn open_prompter(&self) {
            match self.info()["prompter_url"].as_str() {
                Some(u) => open_uri(u),
                None => self.toast(
                    "Teleprompter is off",
                    "Turn it on in Settings or press the teleprompter shortcut.",
                ),
            }
        }

        fn refresh_tray(&self, snap: &Snapshot) {
            let cfg = self.settings();
            let status = match snap.link {
                LinkView::Up { .. } => IconStatus::Connected,
                LinkView::Handshaking => IconStatus::Connecting,
                LinkView::Down => IconStatus::Disconnected,
            };
            let mut tooltip = format!("bluestream — {}", describe_link(snap));
            if snap.unread > 0 {
                tooltip.push_str(&format!(" — {} unread", snap.unread));
            }
            if cfg.select_mode {
                tooltip.push_str(" — select mode ON");
            }
            if let Some(t) = self.tray.get() {
                t.update(TrayView {
                    icon: IconState {
                        status,
                        unread: snap.unread > 0,
                    },
                    tooltip: tooltip.chars().take(127).collect(),
                    select_mode: cfg.select_mode,
                    auto_copy: cfg.auto_copy_incoming,
                    notify_incoming: cfg.notify_incoming,
                    notify_sent: cfg.notify_sent,
                    prompter: cfg.prompter_enabled,
                    voice: config::load(&self.common.dir).voice.enabled,
                });
            }
        }

        /// Turn listening to the call on/off.
        pub fn set_voice(&self, on: bool) -> Result<(), String> {
            crate::voice::update(&self.common.dir, &json!({"enabled": on}))?;
            self.update_settings(|_| {})
        }

        fn on_incoming(&self, records: &[Record]) {
            let cfg = self.settings();
            for r in records {
                let text = r.message.content.as_str();
                if cfg.auto_copy_incoming {
                    self.remember_written(text);
                    clipboard_set(text);
                }
                if cfg.notify_incoming {
                    let body: String = text.chars().take(200).collect();
                    let from = self.service.snapshot().link.clone();
                    let who = match from {
                        LinkView::Up { peer } => peer.name,
                        _ => r.message.sender.to_string(),
                    };
                    let title = if cfg.auto_copy_incoming {
                        format!("From {who} (copied)")
                    } else {
                        format!("From {who}")
                    };
                    self.toast(&title, &body);
                }
            }
        }

        /// Flip one setting from a hotkey / tray menu and say what happened.
        fn toggle(&self, name: &str, f: impl FnOnce(&mut Config) -> bool) {
            let mut state = false;
            let _ = self.update_settings(|c| state = f(c));
            self.toast(
                &format!("{name}: {}", if state { "ON" } else { "OFF" }),
                "bluestream",
            );
            self.repaint();
        }

        pub fn handle(self: &Arc<Self>, event: TrayEvent) {
            match event {
                TrayEvent::TogglePopup => {
                    popup::toggle(self.hwnd());
                    self.repaint();
                }
                TrayEvent::ShowPopup => self.show(),
                TrayEvent::ToggleSelectMode => self.toggle("Select mode", |c| {
                    c.select_mode = !c.select_mode;
                    c.select_mode
                }),
                TrayEvent::ToggleAutoCopy => self.toggle("Auto-copy incoming", |c| {
                    c.auto_copy_incoming = !c.auto_copy_incoming;
                    c.auto_copy_incoming
                }),
                TrayEvent::ToggleNotifyIncoming => self.toggle("Notify on arrival", |c| {
                    c.notify_incoming = !c.notify_incoming;
                    c.notify_incoming
                }),
                TrayEvent::ToggleNotifySent => self.toggle("Notify on send", |c| {
                    c.notify_sent = !c.notify_sent;
                    c.notify_sent
                }),
                TrayEvent::TogglePrompter => {
                    let on = !self.settings().prompter_enabled;
                    match self.set_prompter(on) {
                        Ok(()) => self.toast(
                            &format!("Teleprompter: {}", if on { "ON" } else { "OFF" }),
                            "bluestream",
                        ),
                        Err(e) => self.toast("Teleprompter could not start", &e),
                    }
                    self.repaint();
                }
                TrayEvent::OpenPrompter => self.open_prompter(),
                TrayEvent::ToggleVoice => {
                    let on = !config::load(&self.common.dir).voice.enabled;
                    match self.set_voice(on) {
                        Ok(()) => self.toast(
                            &format!("Listening to the call: {}", if on { "ON" } else { "OFF" }),
                            if on {
                                "What the other side says is transcribed and sent."
                            } else {
                                "bluestream"
                            },
                        ),
                        Err(e) => self.toast("Voice could not start", &e),
                    }
                    self.repaint();
                }
                TrayEvent::Reconnect => {
                    self.service.drop_link();
                    self.toast("Reconnecting…", "bluestream");
                }
                TrayEvent::SendSelection => {
                    let ctx = Arc::clone(self);
                    thread::spawn(move || ctx.capture_and_send(true));
                }
                TrayEvent::Quit => self.quit(),
            }
        }

        /// Copy the current selection and send it. `explicit` = user pressed the hotkey.
        pub fn capture_and_send(&self, explicit: bool) {
            // Problems are only worth a popup when the user explicitly asked
            // (hotkey); in select mode, ordinary clicks shouldn't nag.
            let notify = |title: &str, body: &str| {
                if explicit {
                    self.toast(title, body);
                }
            };
            let notify_sent = |body: &str| {
                if self.settings().notify_sent {
                    self.toast(
                        if explicit {
                            "Sent (shortcut)"
                        } else {
                            "Sent (select mode)"
                        },
                        body,
                    );
                }
            };
            let captured = select::capture_selection();
            crate::log::line(format!(
                "capture (explicit={explicit}): {}",
                match &captured {
                    Captured::Text(t) => format!("{} chars", t.chars().count()),
                    other => format!("{other:?}"),
                }
            ));
            let text = match captured {
                Captured::Text(t) => t,
                Captured::Nothing => {
                    return notify(
                        "Nothing selected",
                        "Select some text first, then press the send shortcut.",
                    )
                }
                Captured::Skipped(why) => return notify("Not sent", &format!("Skipped: {why}.")),
            };
            let ctx = CaptureContext {
                last_sent: self.last_sent.lock().ok().and_then(|l| l.clone()),
                last_written_by_us: self.last_written.lock().ok().and_then(|l| l.clone()),
                now_ms: now().0,
            };
            // An explicit hotkey press overrides duplicate suppression.
            let ctx = if explicit {
                CaptureContext {
                    last_sent: None,
                    ..ctx
                }
            } else {
                ctx
            };
            let decision = decide_capture(&text, &ctx);
            if let CaptureDecision::Skip(reason) = &decision {
                crate::log::line(format!("capture skipped: {reason:?}"));
            }
            match decision {
                CaptureDecision::Send(text) => {
                    let metadata: Metadata = [("source".to_owned(), "selection".to_owned())]
                        .into_iter()
                        .collect();
                    let sent = Content::parse(text.clone())
                        .map_err(|e| e.to_string())
                        .and_then(|content| {
                            self.service.submit(Draft {
                                kind: DraftKind::Request {
                                    conversation_id: None,
                                },
                                content,
                                metadata,
                            })
                        });
                    match sent {
                        Ok(_) => {
                            if let Ok(mut l) = self.last_sent.lock() {
                                *l = Some((text.clone(), now().0));
                            }
                            notify_sent(&text.chars().take(120).collect::<String>());
                        }
                        Err(e) => notify("Not sent", &e),
                    }
                }
                CaptureDecision::Skip(reason) => {
                    notify("Not sent", &format!("Skipped ({reason:?})."))
                }
            }
            self.repaint();
        }

        pub fn quit(&self) -> ! {
            self.service.shutdown();
            tray::remove();
            std::process::exit(0)
        }

        pub fn restart(&self) -> ! {
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).arg("--restarted").spawn();
            }
            self.quit()
        }
    }

    /// Pure: which hotkeys to register, with problems for invalid ones.
    pub fn hotkey_bindings(cfg: &Config) -> (Vec<(TrayEvent, config::Hotkey)>, Vec<String>) {
        let h = &cfg.hotkeys;
        let wanted = [
            (TrayEvent::TogglePopup, &h.panel),
            (TrayEvent::SendSelection, &h.send_selection),
            (TrayEvent::ToggleSelectMode, &h.select_mode),
            (TrayEvent::ToggleAutoCopy, &h.auto_copy),
            (TrayEvent::ToggleNotifyIncoming, &h.notify_incoming),
            (TrayEvent::ToggleNotifySent, &h.notify_sent),
            (TrayEvent::TogglePrompter, &h.prompter),
            (TrayEvent::Reconnect, &h.reconnect),
            (TrayEvent::ToggleVoice, &h.voice),
        ];
        wanted
            .iter()
            .fold((vec![], vec![]), |(mut ok, mut bad), (ev, text)| {
                match config::parse_hotkey(text) {
                    Ok(Some(hk)) => ok.push((*ev, hk)),
                    Ok(None) => {}
                    Err(e) => bad.push(e),
                }
                (ok, bad)
            })
    }

    pub fn run_gui(args: &[String]) {
        let restarted = args.iter().any(|a| a == "--restarted");
        let background = args.iter().any(|a| a == "--background");
        let dir = config::config_dir();
        let cfg = config::load(&dir);
        let _ = config::save(&dir, &cfg);
        let Ok(token) = config::load_or_create_token(&dir) else {
            return;
        };

        // Single instance: if one is already running, just open its panel.
        if !restarted {
            let other = ApiClient {
                port: cfg.api_port,
                token: token.clone(),
            };
            // Any HTTP answer at all means another instance owns the port.
            if other
                .request("POST", "/v1/ui/show", Some(&serde_json::json!({})))
                .is_ok()
            {
                return;
            }
        }

        let (common, problem) = start_common(&dir, &cfg);
        let common = Arc::new(common);
        let service = common.service.clone();
        let ctx = Arc::new(AppCtx {
            common: Arc::clone(&common),
            service: service.clone(),
            token: token.clone(),
            settings: Mutex::new(cfg.clone()),
            hwnd: OnceLock::new(),
            egui: OnceLock::new(),
            tray: OnceLock::new(),
            last_written: Mutex::new(None),
            last_sent: Mutex::new(None),
            requested_tab: Mutex::new(None),
            shot: Mutex::new(None),
        });

        let extras = Extras {
            ui_show: Some({
                let ctx = Arc::clone(&ctx);
                Arc::new(move |tab: Option<String>| {
                    if let Ok(mut t) = ctx.requested_tab.lock() {
                        *t = tab;
                    }
                    ctx.show();
                })
            }),
            ui_screenshot: Some({
                let ctx = Arc::clone(&ctx);
                Arc::new(move |path: PathBuf| {
                    let (done, rx) = std::sync::mpsc::channel();
                    if let Ok(mut s) = ctx.shot.lock() {
                        *s = Some(ShotRequest { path, done });
                    }
                    ctx.repaint();
                    rx.recv_timeout(Duration::from_secs(5))
                        .map_err(|_| "panel did not render (is it visible?)".to_owned())?
                })
            }),
            info: Some({
                let ctx = Arc::clone(&ctx);
                Arc::new(move || ctx.info())
            }),
            config_dir: Some(common.dir.clone()),
        };
        start_api(cfg.api_port, token, service.clone(), extras);

        // Tray + global hotkeys.
        let (bindings, bad_hotkeys) = hotkey_bindings(&cfg);
        let (tray_tx, tray_rx) = std::sync::mpsc::channel::<TrayEvent>();
        let initial = TrayView {
            icon: IconState {
                status: IconStatus::Disconnected,
                unread: false,
            },
            tooltip: "bluestream — starting".into(),
            select_mode: cfg.select_mode,
            auto_copy: cfg.auto_copy_incoming,
            notify_incoming: cfg.notify_incoming,
            notify_sent: cfg.notify_sent,
            prompter: cfg.prompter_enabled,
            voice: cfg.voice.enabled,
        };
        let _ = ctx.tray.set(tray::start(initial, bindings, tray_tx));
        {
            let ctx = Arc::clone(&ctx);
            thread::spawn(move || tray_rx.into_iter().for_each(|e| ctx.handle(e)));
        }

        // Select mode: every drag/double-click selection is captured and sent.
        {
            let ctx = Arc::clone(&ctx);
            select::start_hook(move || {
                if ctx.settings().select_mode {
                    ctx.capture_and_send(false);
                }
            });
        }

        // Service → tray / notifications / repaint.
        {
            let ctx2 = Arc::clone(&ctx);
            service.subscribe(move |snap, incoming| {
                ctx2.refresh_tray(snap);
                ctx2.on_incoming(incoming);
                ctx2.repaint();
            });
        }
        ctx.refresh_tray(&service.snapshot());
        if let Some(p) = problem {
            ctx.toast("bluestream settings", &p);
        }
        if !bad_hotkeys.is_empty() {
            ctx.toast("Some shortcuts were ignored", &bad_hotkeys.join("; "));
        }

        let icon = egui::IconData {
            rgba: render(
                IconState {
                    status: IconStatus::Connected,
                    unread: false,
                },
                64,
            ),
            width: 64,
            height: 64,
        };
        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title("bluestream")
                .with_inner_size(PANEL_SIZE)
                .with_resizable(false)
                .with_decorations(false)
                .with_window_level(egui::WindowLevel::AlwaysOnTop)
                .with_taskbar(false)
                .with_visible(false)
                .with_icon(Arc::new(icon)),
            ..Default::default()
        };
        let app_ctx = Arc::clone(&ctx);
        let result = eframe::run_native(
            "bluestream",
            options,
            Box::new(move |cc| {
                gui::style(&cc.egui_ctx);
                let _ = app_ctx.egui.set(cc.egui_ctx.clone());
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(h) = cc.window_handle() {
                    if let RawWindowHandle::Win32(w) = h.as_raw() {
                        let raw = w.hwnd.get();
                        let _ = app_ctx.hwnd.set(raw);
                        popup::round_corners(raw);
                    }
                }
                if !background {
                    let ctx = Arc::clone(&app_ctx);
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(400));
                        ctx.show();
                    });
                }
                Ok(Box::new(Panel::new(Arc::clone(&app_ctx))))
            }),
        );
        if let Err(e) = result {
            ctx.toast(
                "bluestream",
                &format!("Window could not start: {e}. The service keeps running in the tray."),
            );
            loop {
                thread::park();
            }
        }
        ctx.quit();
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn default_hotkeys_all_bind() {
            let (ok, bad) = hotkey_bindings(&Config::default());
            assert_eq!(ok.len(), 9);
            assert!(bad.is_empty());
            let mut cfg = Config::default();
            cfg.hotkeys.prompter = String::new();
            cfg.hotkeys.reconnect = "Shift+R".into();
            let (ok, bad) = hotkey_bindings(&cfg);
            assert_eq!(
                (ok.len(), bad.len()),
                (7, 1),
                "empty = disabled, invalid = reported"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn flags_override_config() {
        let args: Vec<String> = [
            "--mode",
            "connect",
            "--address",
            "192.168.1.20",
            "--code",
            "ABCD-EFGH",
            "--name",
            "Fedora",
            "--prompter",
            "off",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let cfg = apply_flags(Config::default(), &args).unwrap();
        assert_eq!(cfg.mode, config::ConnectionMode::Connect);
        assert_eq!(cfg.address, "192.168.1.20");
        assert_eq!(cfg.pairing_code, "ABCD-EFGH");
        assert_eq!(cfg.device_name, "Fedora");
        assert!(!cfg.prompter_enabled);
        assert!(apply_flags(Config::default(), &["--mode".into(), "sideways".into()]).is_err());
        assert!(apply_flags(Config::default(), &["--port".into(), "0".into()]).is_err());
    }

    #[test]
    fn peers_expire_and_exclude_self() {
        let f = |id: &str, seen: u64| Found {
            device_id: id.into(),
            name: id.to_uppercase(),
            ip: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5)),
            port: 47801,
            last_seen_ms: seen,
        };
        let map: BTreeMap<String, Found> = [f("me", 100), f("b", 100), f("old", 1)]
            .into_iter()
            .map(|x| (x.device_id.clone(), x))
            .collect();
        let v = visible_peers(&map, "me", 100 + FOUND_TTL_MS);
        assert_eq!(
            v.iter().map(|x| x.device_id.as_str()).collect::<Vec<_>>(),
            ["b"]
        );
        assert_eq!(found_address(&v[0]), "192.168.1.5:47801");
    }

    #[test]
    fn prompter_link() {
        let cfg = Config {
            prompter_port: 47802,
            prompter_key: "abc".into(),
            ..Config::default()
        };
        assert_eq!(
            prompter_url("192.168.1.9", &cfg),
            "http://192.168.1.9:47802/?k=abc"
        );
    }
}
