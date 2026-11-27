//! Process wiring: starts the service, the API, and (on Windows) the tray,
//! select-mode hook and popup panel, and routes events between them.

use crate::api::{self, UiHook};
use crate::config::{self, Config};
use crate::service::{self, Service, ServiceOptions, Snapshot};
use bluestream_core::engine::LinkView;
use bluestream_core::store::Record;
use std::thread;
use std::time::Duration;

fn start_service(dir: &std::path::Path, cfg: &Config) -> (Service, Option<String>) {
    let (role, problem) = match config::role_of(cfg) {
        Ok(r) => (r, None),
        Err(e) => (
            config::role_of(&Config {
                mode: config::ConnectionMode::Listen,
                address: "rfcomm".into(),
                ..cfg.clone()
            })
            .unwrap_or_else(|_| unreachable!("default listen spec is valid")),
            Some(format!(
                "Connection setting is invalid ({e}); waiting for a connection instead."
            )),
        ),
    };
    let service = service::start(ServiceOptions {
        device: config::device_of(cfg),
        name: cfg.device_name.clone(),
        peer: config::peer_of(cfg).ok().flatten(),
        role,
        history_path: Some(config::history_path(dir)),
    });
    (service, problem)
}

/// Bind the API, retrying briefly (a restarting instance may still hold the port).
fn start_api(port: u16, token: String, service: Service, ui: Option<UiHook>) {
    thread::spawn(move || {
        for attempt in 0..20 {
            match api::serve(port, token.clone(), service.clone(), ui.clone()) {
                Ok(()) => return,
                Err(e) if attempt == 19 => eprintln!("agent API unavailable: {e}"),
                Err(_) => thread::sleep(Duration::from_millis(500)),
            }
        }
    });
}

fn describe_link(snap: &Snapshot) -> String {
    match &snap.link {
        LinkView::Up { peer } => format!("connected to {} ({})", peer.id, peer.name),
        LinkView::Handshaking => "handshaking".into(),
        LinkView::Down => format!("not connected — {}", snap.transport_note),
    }
}

// ---- headless (Linux, or --headless) --------------------------------------------

fn apply_flags(cfg: Config, args: &[String]) -> Result<Config, String> {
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
    Ok(Config {
        mode,
        address: value("--address").unwrap_or(cfg.address.clone()),
        device_name: value("--name").unwrap_or(cfg.device_name.clone()),
        device_id: value("--device-id")
            .map(|d| config::sanitize_id(&d))
            .unwrap_or(cfg.device_id.clone()),
        api_port: value("--api-port")
            .and_then(|p| p.parse().ok())
            .unwrap_or(cfg.api_port),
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
    let (service, _) = start_service(&dir, &cfg);
    start_api(cfg.api_port, token, service.clone(), None);
    println!(
        "bluestream {} (headless) — device {} — config {}",
        env!("CARGO_PKG_VERSION"),
        cfg.device_id,
        dir.display()
    );
    let last = std::sync::Mutex::new(String::new());
    service.subscribe(move |snap, incoming| {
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
    use crate::service::now;
    use crate::win::select::{self, Captured};
    use crate::win::tray::{self, Tray, TrayEvent, TrayView};
    use crate::win::{clipboard_set, popup, RawHwnd};
    use bluestream_core::capture::{decide_capture, CaptureContext, CaptureDecision};
    use bluestream_core::engine::{Draft, DraftKind};
    use bluestream_core::ids::Content;
    use bluestream_core::message::Metadata;
    use eframe::egui;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::{Mutex, OnceLock};

    pub struct AppCtx {
        pub service: Service,
        pub token: String,
        settings: Mutex<Config>,
        dir: PathBuf,
        hwnd: OnceLock<RawHwnd>,
        egui: OnceLock<egui::Context>,
        tray: OnceLock<Tray>,
        last_written: Mutex<Option<String>>,
        last_sent: Mutex<Option<(String, u64)>>,
    }

    impl AppCtx {
        pub fn settings(&self) -> Config {
            self.settings.lock().map(|c| c.clone()).unwrap_or_default()
        }

        pub fn update_settings(&self, f: impl FnOnce(&mut Config)) -> Result<(), String> {
            let cfg = {
                let mut guard = self.settings.lock().map_err(|_| "settings lock poisoned")?;
                f(&mut guard);
                guard.clone()
            };
            self.refresh_tray(&self.service.snapshot());
            config::save(&self.dir, &cfg)
        }

        pub fn hwnd(&self) -> RawHwnd {
            self.hwnd.get().copied().unwrap_or(0)
        }

        pub fn cli_path(&self) -> String {
            crate::agents::cli_path()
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

        fn repaint(&self) {
            if let Some(c) = self.egui.get() {
                c.request_repaint();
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
                });
            }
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
                    let title = if cfg.auto_copy_incoming {
                        format!("From {} (copied)", r.message.sender)
                    } else {
                        format!("From {}", r.message.sender)
                    };
                    if let Some(t) = self.tray.get() {
                        t.notify(&title, &body);
                    }
                }
            }
        }

        /// Copy the current selection and send it. `explicit` = user pressed the hotkey.
        pub fn capture_and_send(&self, explicit: bool) {
            let toast = |title: &str, body: &str| {
                if let Some(t) = self.tray.get() {
                    t.notify(title, body);
                }
            };
            // Problems are only worth a popup when the user explicitly asked
            // (hotkey); in select mode, ordinary clicks shouldn't nag.
            let notify = |title: &str, body: &str| {
                if explicit {
                    toast(title, body);
                }
            };
            let notify_sent = |body: &str| {
                if self.settings().notify_sent {
                    let via = if explicit {
                        "Sent (Ctrl+Alt+C)"
                    } else {
                        "Sent (select mode)"
                    };
                    toast(via, body);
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
                        "Select some text first, then press Ctrl+Alt+C.",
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

        let (service, problem) = start_service(&dir, &cfg);
        let ctx = Arc::new(AppCtx {
            service: service.clone(),
            token: token.clone(),
            settings: Mutex::new(cfg.clone()),
            dir,
            hwnd: OnceLock::new(),
            egui: OnceLock::new(),
            tray: OnceLock::new(),
            last_written: Mutex::new(None),
            last_sent: Mutex::new(None),
        });

        let show: UiHook = {
            let ctx = Arc::clone(&ctx);
            Arc::new(move || ctx.show())
        };
        start_api(cfg.api_port, token, service.clone(), Some(show));

        // Tray + hotkeys.
        let (tray_tx, tray_rx) = std::sync::mpsc::channel::<TrayEvent>();
        let initial = TrayView {
            icon: IconState {
                status: IconStatus::Disconnected,
                unread: false,
            },
            tooltip: "bluestream — starting".into(),
            select_mode: cfg.select_mode,
            auto_copy: cfg.auto_copy_incoming,
        };
        let _ = ctx.tray.set(tray::start(initial, tray_tx));
        {
            let ctx = Arc::clone(&ctx);
            thread::spawn(move || {
                for event in tray_rx {
                    match event {
                        TrayEvent::TogglePopup => {
                            popup::toggle(ctx.hwnd());
                            ctx.repaint();
                        }
                        TrayEvent::ShowPopup => ctx.show(),
                        TrayEvent::ToggleSelectMode => {
                            let _ = ctx.update_settings(|c| c.select_mode = !c.select_mode);
                            ctx.repaint();
                        }
                        TrayEvent::ToggleAutoCopy => {
                            let _ = ctx
                                .update_settings(|c| c.auto_copy_incoming = !c.auto_copy_incoming);
                            ctx.repaint();
                        }
                        TrayEvent::SendSelection => {
                            let ctx = Arc::clone(&ctx);
                            thread::spawn(move || ctx.capture_and_send(true));
                        }
                        TrayEvent::Quit => ctx.quit(),
                    }
                }
            });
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
        if let (Some(p), Some(t)) = (problem, ctx.tray.get()) {
            t.notify("bluestream settings", &p);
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
            if let Some(t) = ctx.tray.get() {
                t.notify(
                    "bluestream",
                    &format!("Window could not start: {e}. The service keeps running in the tray."),
                );
            }
            loop {
                thread::park();
            }
        }
        ctx.quit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_override_config() {
        let args: Vec<String> = [
            "--mode",
            "listen",
            "--address",
            "rfcomm:22",
            "--name",
            "Ubuntu",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let cfg = apply_flags(Config::default(), &args).unwrap();
        assert_eq!(cfg.mode, config::ConnectionMode::Listen);
        assert_eq!(cfg.address, "rfcomm:22");
        assert_eq!(cfg.device_name, "Ubuntu");
        assert!(apply_flags(Config::default(), &["--mode".into(), "sideways".into()]).is_err());
    }
}
