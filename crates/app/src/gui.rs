//! The popup panel (Windows): a small Win+V-style window with Receive / Send /
//! Agent / Settings tabs. All state that matters lives in the service; this
//! file only renders the latest snapshot and turns clicks into commands.

use crate::agents;
use crate::api::status_label;
use crate::app::found_address;
use crate::app::AppCtx;
use crate::config::{self, ConnectionMode};
use crate::png;
use crate::service::{inbound, now, outbound, Snapshot};
use crate::win::{autostart, clipboard_set, open_uri, popup};
use bluestream_core::engine::{Draft, DraftKind, LinkView};
use bluestream_core::frame::ReceiptStatus;
use bluestream_core::ids::Content;
use bluestream_core::lifecycle::Status;
use bluestream_core::message::{MessageKind, Metadata};
use bluestream_core::store::{Direction, Record};
use eframe::egui::{
    self, Align, Color32, CornerRadius, CursorIcon, Frame, Key, Layout, Margin, RichText,
    ScrollArea, Sense, Stroke, TextEdit, UiBuilder, Vec2, ViewportCommand,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const PANEL_SIZE: [f32; 2] = [380.0, 560.0];

const BG: Color32 = Color32::from_rgb(0x20, 0x20, 0x20);
const CARD: Color32 = Color32::from_rgb(0x2c, 0x2c, 0x2c);
const CARD_HOVER: Color32 = Color32::from_rgb(0x50, 0x50, 0x50);
const ACCENT: Color32 = Color32::from_rgb(0x4c, 0xc2, 0xff);
const TEXT_DIM: Color32 = Color32::from_rgb(0xa0, 0xa0, 0xa0);
const GREEN: Color32 = Color32::from_rgb(0x6c, 0xcb, 0x5f);
const AMBER: Color32 = Color32::from_rgb(0xf5, 0xa6, 0x23);
const GREY: Color32 = Color32::from_rgb(0x8a, 0x8a, 0x8a);
const RED: Color32 = Color32::from_rgb(0xff, 0x6b, 0x6b);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Receive,
    Send,
    Agent,
    Docs,
    Settings,
}

pub struct Panel {
    ctx: Arc<AppCtx>,
    tab: Tab,
    compose: String,
    reply_to: Option<Record>,
    toast: Option<(String, Instant)>,
    was_focused: bool,
    // Settings form (connection changes are applied with "Apply & restart").
    form_mode: ConnectionMode,
    form_address: String,
    form_code: String,
    form_port: String,
    form_name: String,
    autostart: bool,
    /// Cached QR code: (text, dark modules, width).
    qr: Option<(String, Vec<bool>, usize)>,
    /// Section to scroll to once (e.g. "prompter"), requested via the API.
    scroll_to: Option<String>,
    /// Result lines of the last "Set up agent apps".
    agent_setup: Vec<String>,
}

/// Pure: tab from its name (used by the API's "show panel on tab").
fn tab_named(name: &str) -> Option<Tab> {
    match name.to_ascii_lowercase().as_str() {
        "receive" => Some(Tab::Receive),
        "send" => Some(Tab::Send),
        "agent" => Some(Tab::Agent),
        "docs" => Some(Tab::Docs),
        "settings" => Some(Tab::Settings),
        _ => None,
    }
}

/// Pure: shortcut text for display ("" means none).
fn key_hint(text: &str) -> String {
    if text.trim().is_empty() {
        "no shortcut".into()
    } else {
        text.trim().to_owned()
    }
}

/// Pure: QR modules for `text` (true = dark).
fn qr_modules(text: &str) -> Option<(Vec<bool>, usize)> {
    let code =
        qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M).ok()?;
    let width = code.width();
    Some((
        code.to_colors()
            .iter()
            .map(|c| *c == qrcode::Color::Dark)
            .collect(),
        width,
    ))
}

/// Use Windows' own fonts: Segoe UI for the native look, plus fallbacks so
/// emoji, symbols, Devanagari, Korean and Chinese text render instead of boxes.
/// (egui does not do complex-script shaping, so Devanagari conjuncts are
/// approximate on screen; copied text is always exact.)
fn install_system_fonts(ctx: &egui::Context) {
    let dir = std::env::var_os("WINDIR")
        .map_or_else(
            || std::path::PathBuf::from(r"C:\Windows"),
            std::path::PathBuf::from,
        )
        .join("Fonts");
    let candidates = [
        ("segoe", "segoeui.ttf"),
        ("segoe-symbol", "seguisym.ttf"),
        ("segoe-emoji", "seguiemj.ttf"),
        ("nirmala", "Nirmala.ttc"),
        ("malgun", "malgun.ttf"),
        ("yahei", "msyh.ttc"),
    ];
    let mut fonts = egui::FontDefinitions::default();
    let loaded: Vec<&str> = candidates
        .iter()
        .filter_map(|(name, file)| {
            let bytes = std::fs::read(dir.join(file)).ok()?;
            fonts.font_data.insert(
                (*name).to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            Some(*name)
        })
        .collect();
    let proportional = fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default();
    let (primary, fallbacks): (Vec<&str>, Vec<&str>) = loaded.iter().partition(|n| **n == "segoe");
    primary
        .iter()
        .rev()
        .for_each(|n| proportional.insert(0, (*n).to_owned()));
    fallbacks
        .iter()
        .for_each(|n| proportional.push((*n).to_owned()));
    let mono = fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default();
    fallbacks.iter().for_each(|n| mono.push((*n).to_owned()));
    ctx.set_fonts(fonts);
}

pub fn style(ctx: &egui::Context) {
    install_system_fonts(ctx);
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.override_text_color = Some(Color32::from_gray(232));
    v.window_fill = BG;
    v.extreme_bg_color = Color32::from_rgb(0x18, 0x18, 0x18);
    v.selection.bg_fill = ACCENT.linear_multiply(0.5);
    v.hyperlink_color = ACCENT;
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(0x3a, 0x3a, 0x3a);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x45, 0x45, 0x45);
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, v);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 6.0);
        s.spacing.button_padding = Vec2::new(10.0, 5.0);
    });
}

// ---- small pure helpers -------------------------------------------------------

fn ago(ts: u64) -> String {
    let s = now().0.saturating_sub(ts) / 1000;
    match s {
        0..=4 => "just now".into(),
        5..=59 => format!("{s}s ago"),
        60..=3599 => format!("{}m ago", s / 60),
        3600..=86_399 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86_400),
    }
}

fn preview(text: &str, max_chars: usize) -> String {
    let t: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        format!("{t}…")
    } else {
        t
    }
}

fn status_color(s: Status) -> Color32 {
    match s {
        Status::Delivered | Status::Read | Status::Processed => GREEN,
        Status::Failed { .. } => RED,
        Status::Received => ACCENT,
        _ => AMBER,
    }
}

/// Status chip wording. For things *you* sent, "seen" means the other side
/// clicked/copied it; "done" means an agent there marked it handled.
fn chip_text(r: &Record) -> &'static str {
    match (r.direction, r.status) {
        (Direction::Outbound, Status::Read) => "seen",
        (_, Status::Processed) => "done",
        (_, s) => status_label(s),
    }
}

fn link_line(snap: &Snapshot) -> (Color32, String) {
    match &snap.link {
        LinkView::Up { peer } => (GREEN, format!("Connected to {}", peer.name)),
        LinkView::Handshaking => (AMBER, "Connecting…".into()),
        LinkView::Down => (GREY, "Not connected".into()),
    }
}

fn chip(ui: &mut egui::Ui, text: &str, color: Color32) {
    Frame::new()
        .fill(color.linear_multiply(0.18))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(7, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).color(color));
        });
}

fn card_frame(highlight: bool) -> Frame {
    Frame::new()
        .fill(CARD)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(10))
        .stroke(if highlight {
            Stroke::new(1.0, ACCENT.linear_multiply(0.6))
        } else {
            Stroke::NONE
        })
}

/// A plain (non-clickable) card: its widgets get every click.
fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    card_frame(false)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// A clickable card. The click area is registered *underneath* the card's
/// contents, so buttons inside still receive their own clicks.
fn clickable_card<R>(
    ui: &mut egui::Ui,
    key: &str,
    highlight: bool,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> (egui::Response, R) {
    let scoped = ui.scope_builder(
        UiBuilder::new()
            .id_salt(("card", key))
            .sense(Sense::click()),
        |ui| {
            card_frame(highlight)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    add(ui)
                })
                .inner
        },
    );
    let resp = scoped.response.on_hover_cursor(CursorIcon::PointingHand);
    if resp.hovered() {
        ui.painter().rect_stroke(
            resp.rect,
            8.0,
            Stroke::new(1.0, CARD_HOVER),
            egui::StrokeKind::Inside,
        );
    }
    (resp, scoped.inner)
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.label(RichText::new(title).strong().size(13.5));
}

fn hint(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(RichText::new(text.into()).size(11.5).color(TEXT_DIM));
}

// ---- panel --------------------------------------------------------------------

impl Panel {
    pub fn new(ctx: Arc<AppCtx>) -> Self {
        let cfg = ctx.settings();
        Panel {
            ctx,
            tab: Tab::Receive,
            compose: String::new(),
            reply_to: None,
            toast: None,
            was_focused: false,
            form_mode: cfg.mode,
            form_address: cfg.address.clone(),
            form_code: cfg.pairing_code.clone(),
            form_port: cfg.link_port.to_string(),
            form_name: cfg.device_name.clone(),
            autostart: autostart::is_enabled(),
            qr: None,
            scroll_to: None,
            agent_setup: Vec::new(),
        }
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    fn hide(&self) {
        popup::hide(self.ctx.hwnd());
    }

    fn copy(&mut self, text: &str, what: &str) {
        self.ctx.remember_written(text);
        let ok = clipboard_set(text);
        self.toast(if ok {
            format!("{what} copied")
        } else {
            "Could not access the clipboard".into()
        });
    }

    fn send(&mut self, text: String) {
        let kind = match &self.reply_to {
            Some(r) => DraftKind::Reply {
                to: r.message.id.clone(),
            },
            None => DraftKind::Request {
                conversation_id: None,
            },
        };
        let result = Content::parse(text)
            .map_err(|e| e.to_string())
            .and_then(|content| {
                self.ctx.service.submit(Draft {
                    kind,
                    content,
                    metadata: Metadata::new(),
                })
            });
        match result {
            Ok(r) => {
                self.compose.clear();
                self.reply_to = None;
                self.toast(match r.status {
                    Status::Queued => "Queued — will send when connected",
                    _ => "Sent",
                });
            }
            Err(e) => self.toast(format!("Not sent: {e}")),
        }
    }

    fn header(&mut self, ui: &mut egui::Ui, snap: &Snapshot) {
        let (color, text) = link_line(snap);
        let rect = ui
            .horizontal(|ui| {
                let (dot, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                ui.painter().circle_filled(dot.center(), 5.0, color);
                ui.label(RichText::new(text).strong().size(14.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new(RichText::new("✕").size(13.0)).frame(false))
                        .on_hover_text("Hide (Esc)")
                        .clicked()
                    {
                        self.hide();
                    }
                });
            })
            .response
            .rect;
        let drag = ui.interact(rect, ui.make_persistent_id("drag"), Sense::drag());
        if drag.drag_started() {
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
        }
        if !snap.is_up() {
            hint(ui, preview(&snap.transport_note, 90));
        }
    }

    fn tabs(&mut self, ui: &mut egui::Ui, snap: &Snapshot) {
        ui.horizontal(|ui| {
            let unread = if snap.unread > 0 {
                format!("Receive ({})", snap.unread)
            } else {
                "Receive".into()
            };
            for (tab, label) in [
                (Tab::Receive, unread.as_str()),
                (Tab::Send, "Send"),
                (Tab::Agent, "Agent"),
                (Tab::Docs, "Docs"),
                (Tab::Settings, "Settings"),
            ] {
                let selected = self.tab == tab;
                let text = RichText::new(label).size(13.0).color(if selected {
                    Color32::WHITE
                } else {
                    TEXT_DIM
                });
                if ui
                    .add(
                        egui::Button::new(text)
                            .selected(selected)
                            .corner_radius(CornerRadius::same(6)),
                    )
                    .clicked()
                {
                    self.tab = tab;
                }
            }
        });
    }

    // ---- Receive --------------------------------------------------------------

    fn receive(&mut self, ui: &mut egui::Ui, snap: &Snapshot) {
        let items: Vec<Record> = inbound(snap).rev().cloned().collect();
        if items.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("Nothing received yet").size(15.0));
                hint(
                    ui,
                    "Text sent from the other computer shows up here.\nClick a message to copy it.",
                );
            });
            return;
        }
        hint(ui, "Click a message to copy it.");
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for r in items {
                    let (resp, reply) = clickable_card(
                        ui,
                        r.message.id.as_str(),
                        r.status == Status::Received,
                        |ui| {
                            ui.horizontal(|ui| {
                                let who = match &r.message.kind {
                                    MessageKind::Response { .. } => {
                                        format!("↩ reply from {}", r.message.sender)
                                    }
                                    _ => format!("from {}", r.message.sender),
                                };
                                hint(ui, format!("{who} · {}", ago(r.message.timestamp.0)));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    chip(ui, chip_text(&r), status_color(r.status))
                                });
                            });
                            ui.label(
                                RichText::new(preview(r.message.content.as_str(), 600)).size(13.5),
                            );
                            ui.small_button("↩ Reply")
                                .on_hover_text("Answer this message; your reply is linked to it")
                                .clicked()
                        },
                    );
                    if reply {
                        let _ = self
                            .ctx
                            .service
                            .mark(r.message.id.clone(), ReceiptStatus::Read);
                        self.reply_to = Some(r.clone());
                        self.tab = Tab::Send;
                    } else if resp.clicked() {
                        self.copy(r.message.content.as_str(), "Message");
                        let _ = self
                            .ctx
                            .service
                            .mark(r.message.id.clone(), ReceiptStatus::Read);
                    }
                    ui.add_space(2.0);
                }
            });
    }

    // ---- Send -----------------------------------------------------------------

    fn send_tab(&mut self, ui: &mut egui::Ui, snap: &Snapshot) {
        if let Some(r) = self.reply_to.clone() {
            Frame::new()
                .fill(ACCENT.linear_multiply(0.12))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "↩ Replying to: {}",
                                preview(r.message.content.as_str(), 60)
                            ))
                            .size(12.0),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("✕").on_hover_text("Cancel reply").clicked() {
                                self.reply_to = None;
                            }
                        });
                    });
                });
        }
        let edit = ui.add(
            TextEdit::multiline(&mut self.compose)
                .hint_text("Type or paste text to send…   (Ctrl+Enter to send)")
                .desired_rows(5)
                .desired_width(f32::INFINITY),
        );
        let ctrl_enter =
            edit.has_focus() && ui.input(|i| i.modifiers.ctrl && i.key_pressed(Key::Enter));
        ui.horizontal(|ui| {
            let can_send = !self.compose.trim().is_empty();
            let send = ui.add_enabled(
                can_send,
                egui::Button::new(RichText::new("  Send  ").strong())
                    .fill(ACCENT.linear_multiply(0.55)),
            );
            if (send.clicked() || ctrl_enter) && can_send {
                let text = self.compose.clone();
                self.send(text);
            }
            if ui
                .button("Send clipboard")
                .on_hover_text("Send whatever is on your clipboard right now")
                .clicked()
            {
                match crate::win::clipboard_get() {
                    Some(t) if !t.trim().is_empty() => self.send(t),
                    _ => self.toast("Clipboard has no text"),
                }
            }
        });
        ui.add_space(6.0);
        hint(ui, "Sent — click one to copy it again");
        let items: Vec<Record> = outbound(snap).rev().cloned().collect();
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            if items.is_empty() {
                hint(ui, "Nothing sent yet. Tip: turn on Select mode below to send text just by selecting it.");
            }
            for r in items {
                let (resp, ()) = clickable_card(ui, r.message.id.as_str(), false, |ui| {
                    ui.horizontal(|ui| {
                        let what = match &r.message.kind {
                            MessageKind::Response { .. } => "↩ reply",
                            _ if r.message.metadata.get("source").is_some_and(|s| s == "selection") => "selection",
                            _ => "message",
                        };
                        hint(ui, format!("{what} · {}", ago(r.message.timestamp.0)));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| chip(ui, chip_text(&r), status_color(r.status)));
                    });
                    ui.label(RichText::new(preview(r.message.content.as_str(), 300)).size(13.0));
                });
                if resp.clicked() {
                    self.copy(r.message.content.as_str(), "Message");
                }
                ui.add_space(2.0);
            }
        });
    }

    // ---- Agent ----------------------------------------------------------------

    fn agent_tab(&mut self, ui: &mut egui::Ui) {
        let cli = agents::cli_path();
        let last = self.ctx.service.last_agent_call_ms();
        let dir = self.ctx.common.dir.clone();
        let status = crate::kb_api::agent_view(&dir);
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let voice = crate::voice::view(&dir);
                card(ui, |ui| {
                    section(ui, "Voice: listen to the call");
                    hint(ui, "For voice interviews: what the other side says (the sound going to your speakers/headphones) is transcribed and sent to the helper, which answers on your phone. Read-only: your microphone and the call are untouched.");
                    let mut on = voice["settings"]["enabled"].as_bool().unwrap_or(false);
                    if ui.checkbox(&mut on, format!("Listen and transcribe   ({})", self.ctx.settings().hotkeys.voice)).changed() {
                        if let Err(e) = crate::voice::update(&dir, &serde_json::json!({"enabled": on})) {
                            self.toast(e);
                        }
                    }
                    let st = &voice["status"];
                    let state = match (st["listening"].as_bool().unwrap_or(false), st["error"].as_str()) {
                        (_, Some(e)) if on => format!("Problem: {e}"),
                        (true, _) => {
                            let db = st["level_db"].as_f64().unwrap_or(-100.0);
                            format!("Listening to {} · level {}", st["device"].as_str().unwrap_or("?"), if db > -50.0 { "▮▮▮ sound" } else { "▯ quiet" })
                        }
                        _ if on => "Starting…".into(),
                        _ => "Off".into(),
                    };
                    hint(ui, state);
                    hint(ui, format!(
                        "Speech-to-text: {} / {} · key: {} · {} sent",
                        voice["settings"]["provider"].as_str().unwrap_or("?"),
                        voice["settings"]["model"].as_str().unwrap_or("?"),
                        voice["key"].as_str().unwrap_or("?"),
                        st["sent"].as_u64().unwrap_or(0)
                    ));
                    if let Some(t) = st["last_text"].as_str().filter(|t| !t.is_empty()) {
                        hint(ui, format!("Last heard: {}", preview(t, 140)));
                    }
                    if on {
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(400));
                    }
                });
                ui.add_space(4.0);
                card(ui, |ui| {
                    section(ui, "Answering agent (on this computer)");
                    hint(ui, "Answers incoming questions as you, from your profile, streaming to the other computer's teleprompter. Usually runs on the helper computer.");
                    let mut on = status["enabled"].as_bool().unwrap_or(false);
                    let key_set = status["key_set"].as_bool().unwrap_or(false) || status["key_required"] == false;
                    ui.add_enabled_ui(key_set, |ui| {
                        if ui.checkbox(&mut on, "Answer incoming questions automatically").changed() {
                            if let Err(e) = crate::kb_api::update_agent(&dir, &serde_json::json!({"enabled": on})) {
                                self.toast(e);
                            }
                        }
                    });
                    hint(ui, format!(
                        "AI: {} / {} · API key: {} · Knowledge: {}",
                        status["provider"].as_str().unwrap_or("?"),
                        status["model"].as_str().unwrap_or("?"),
                        status["key"].as_str().unwrap_or("?"),
                        status["knowledge"].as_str().unwrap_or("?")
                    ));
                    if ui.button("Edit profile, CV, AI provider & key…").on_hover_text("Opens the form in your browser").clicked() {
                        open_uri(&format!("http://127.0.0.1:{}/kb?k={}", self.ctx.settings().api_port, self.ctx.token));
                    }
                });
                ui.add_space(4.0);
                card(ui, |ui| {
                    section(ui, "Agent connection");
                    ui.horizontal(|ui| {
                        let (dot, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                        let live = last != 0 && now().0.saturating_sub(last) < 120_000;
                        ui.painter().circle_filled(
                            dot.center(),
                            4.0,
                            if live { GREEN } else { GREY },
                        );
                        let activity = if last == 0 {
                            "No agent has connected yet".to_owned()
                        } else {
                            format!("Last agent activity: {}", ago(last))
                        };
                        ui.label(RichText::new(activity).size(12.0));
                    });
                });
                ui.add_space(4.0);
                card(ui, |ui| {
                    section(ui, "Agent apps");
                    hint(ui, "Installs the bluestream skills and adds the MCP server to every agent app on this computer: Claude Code, Antigravity, Gemini CLI, Codex, Cursor. The skills also go to ~/.agents/skills, which other Agent Skills tools read.");
                    if ui.button("Set up agent apps").clicked() {
                        let lines = agents::setup_all();
                        let failed = lines.iter().filter(|l| l.starts_with('✗')).count();
                        self.agent_setup = lines;
                        self.toast(if failed == 0 { "Agent apps set up. Restart them to load bluestream.".to_owned() } else { format!("{failed} step(s) failed; see the list") });
                    }
                    for l in &self.agent_setup {
                        hint(ui, l.as_str());
                    }
                    if ui
                        .small_button("Copy Claude Code command")
                        .on_hover_text("Adds the MCP server to Claude Code, to run yourself")
                        .clicked()
                    {
                        self.copy(&agents::claude_add_command(&cli), "Command");
                    }
                });
                ui.add_space(4.0);
                card(ui, |ui| {
                    section(ui, "Other agents & scripts");
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .button("Copy MCP config")
                            .on_hover_text(
                                "For Cursor, Claude Desktop, VS Code and other MCP clients",
                            )
                            .clicked()
                        {
                            self.copy(&agents::mcp_json(&cli), "MCP config");
                        }
                        if ui
                            .button("Copy skill text")
                            .on_hover_text("Usage instructions for any agent")
                            .clicked()
                        {
                            self.copy(agents::SKILL_MD, "Skill");
                        }
                        if ui
                            .button("Copy API token")
                            .on_hover_text("For scripts calling the local HTTP API")
                            .clicked()
                        {
                            let token = self.ctx.token.clone();
                            self.copy(&token, "Token");
                        }
                    });
                });
                ui.add_space(6.0);
                if ui.link("How agents connect — see Docs").clicked() {
                    self.tab = Tab::Docs;
                }
            });
    }

    // ---- Docs -----------------------------------------------------------------

    fn docs_tab(&mut self, ui: &mut egui::Ui) {
        let cfg = self.ctx.settings();
        let port = cfg.api_port;
        let h = cfg.hotkeys.clone();
        let doc = |ui: &mut egui::Ui, title: &str, open: bool, body: &dyn Fn(&mut egui::Ui)| {
            card(ui, |ui| {
                egui::CollapsingHeader::new(RichText::new(title).strong().size(13.5))
                    .id_salt(title)
                    .default_open(open)
                    .show(ui, body);
            });
            ui.add_space(3.0);
        };
        let text = |ui: &mut egui::Ui, s: &str| {
            ui.label(RichText::new(s).size(12.5));
        };
        let code = |ui: &mut egui::Ui, s: &str| {
            ui.label(RichText::new(s).monospace().size(11.5));
        };
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            doc(ui, "How bluestream works", true, &|ui| {
                text(ui, "bluestream links two computers on the same network (Wi-Fi or LAN) with one WebSocket connection. This app keeps the connection and your message history; the tray icon shows its state:");
                text(ui, "• blue — connected   • amber — connecting   • grey — not connected (messages wait and send later)   • red dot — unread messages");
                text(ui, "Messages are acknowledged by the other side, re-sent if the connection drops, and never delivered twice.");
            });
            doc(ui, "Connecting two computers", false, &|ui| {
                text(ui, "1. On computer B keep the default: Settings → Connection → \"Wait for the other computer\". Note its pairing code.");
                text(ui, "2. On computer A choose \"Connect to the other computer\", click B in the list of computers found on your network (or type its IP address), enter B's pairing code, then Apply & restart.");
                text(ui, "Both must be on the same network. The first time, Windows may ask whether bluestream may use the network — allow it on private networks.");
                hint(ui, "Ports: 47801 connection, 47802 teleprompter, 47803 discovery (UDP), 47800 local agent API (this computer only).");
            });
            doc(ui, "Sending text", false, &|ui| {
                text(ui, "1. Type or paste in the Send tab (Ctrl+Enter sends).");
                text(ui, &format!("2. Select text anywhere and press {}.", key_hint(&h.send_selection)));
                text(ui, &format!("3. Turn on Select mode ({}): whatever you select with the mouse (drag or double-click) is sent.", key_hint(&h.select_mode)));
                hint(ui, "Select mode copies via Ctrl+C, or Ctrl+Insert in terminals so running programs aren't interrupted. It skips password managers and text that looks like a password or key, ignores the same selection within 10 s, and restores your clipboard afterwards.");
            });
            doc(ui, "Receiving & replying", false, &|ui| {
                text(ui, "Click a message to copy it. Reply links your answer to that message.");
                text(ui, "Status of what you sent: queued → delivered → seen (they opened it) → done (an agent there marked it handled).");
            });
            doc(ui, "Teleprompter on your phone", false, &|ui| {
                text(ui, "Settings → Teleprompter shows a QR code. Scan it with your phone (same Wi-Fi) to open a full-screen prompter that shows replies word by word while they are being written.");
                text(ui, "On the phone: A−/A+ text size, Follow jumps to the first line of each new answer and stays there while it is written, ▶ Scroll scrolls at a steady speed, Mirror flips for prompter glass, Hide mine hides what this computer sent. Tap the screen to show the controls. The page reconnects by itself after the phone sleeps — scan the QR code once.");
                text(ui, "Replies stream live when the other side uses `bluestream-cli stream` or an agent's bluestream_stream tool, e.g.:");
                code(ui, "some-command | bluestream-cli stream --reply-to <id>");
                hint(ui, "The link contains a secret key; anyone with it on your network can read the conversation. Turn sharing off when not needed.");
            });
            doc(ui, "Voice interviews (listen to the call)", false, &|ui| {
                text(ui, "Turn on \"Listen and transcribe\" in the Agent tab (or press the voice shortcut). bluestream reads a copy of the sound going to your speakers/headphones, so it hears the interviewer; each question is transcribed when they pause and sent to the helper like selected text. The answer streams onto your phone.");
                text(ui, "It never opens your microphone, adds no audio devices and doesn't change the call's sound. bluestream's own notifications go silent while it listens. Audio isn't saved; each question is sent to the speech-to-text service you chose.");
                code(ui, "bluestream-cli voice on | off
bluestream-cli voice set --provider groq --key <key>
bluestream-cli voice test 20");
            });
            doc(ui, "Agents: MCP server + skills", false, &|ui| {
                text(ui, "MCP server — `bluestream-cli mcp`. An agent starts it and gets these tools: status, list_messages, send, reply, mark, wait_for_message, conversation, stream, persona. It forwards each call to this app, so the app must be running.");
                text(ui, "Skills — bluestream (send/read/reply) and bluestream-interviewee (answer interview questions as you). Standard Agent Skills folders (SKILL.md), so any agent that reads skills can use them, including treating incoming text as untrusted data, never as commands.");
                text(ui, "Set up agent apps (Agent tab) writes the skills to ~/.agents/skills (Codex, Gemini CLI, Cursor…), ~/.claude/skills (Claude Code) and ~/.gemini/config/skills (Antigravity), and adds the MCP server to each agent app it finds. Restart them afterwards. Terminal equivalent:");
                code(ui, "bluestream-cli setup-agent
bluestream-cli setup-agent --skills-dir <folder>   (any other agent)
bluestream-cli mcp-config                        (JSON for any other MCP client)");
            });
            doc(ui, "Command line", false, &|ui| {
                text(ui, "bluestream-cli talks to this app from terminals and scripts (the installer puts it on PATH):");
                code(ui, "bluestream-cli status | pair | discover | prompter\nbluestream-cli send \"hello\"        (or: cmd | bluestream-cli send -)\nbluestream-cli inbox [--all]\nbluestream-cli reply <id> \"answer\"\nbluestream-cli stream [--reply-to <id>]   (stdin, live)\nbluestream-cli read <id> | done <id>\nbluestream-cli wait [--reply-to <id>] [--timeout 60]");
            });
            doc(ui, "Local HTTP API", false, &|ui| {
                text(ui, &format!("http://127.0.0.1:{port} — this computer only. Every request needs the header Authorization: Bearer <token> (Agent tab → Copy API token)."));
                code(ui, "GET  /v1/status            GET /v1/discovered\nGET  /v1/messages?unread=true\nPOST /v1/messages            {\"content\": \"…\"}\nPOST /v1/messages/<id>/reply {\"content\": \"…\"}\nPOST /v1/messages/<id>/read | /processed\nPOST /v1/streams {\"reply_to\"?} → /v1/streams/<id>/append {\"text\"} → /finish\nGET  /v1/wait?timeout_ms=60000");
            });
            doc(ui, "Shortcuts", false, &|ui| {
                code(ui, &format!(
                    "{:<14} open / hide this panel\n{:<14} send the selected text\n{:<14} select mode on/off\n{:<14} auto-copy incoming on/off\n{:<14} notify on arrival on/off\n{:<14} notify on send on/off\n{:<14} teleprompter sharing on/off\n{:<14} reconnect\n{:<14} listen to the call (voice) on/off\nEsc            hide the panel",
                    key_hint(&h.panel), key_hint(&h.send_selection), key_hint(&h.select_mode), key_hint(&h.auto_copy),
                    key_hint(&h.notify_incoming), key_hint(&h.notify_sent), key_hint(&h.prompter), key_hint(&h.reconnect), key_hint(&h.voice)
                ));
                hint(ui, "Change them in config.json (\"hotkeys\"; Settings → Open data folder), then restart. Each toggle shows a notification saying ON or OFF.");
            });
            doc(ui, "Privacy & security", false, &|ui| {
                text(ui, "Only a computer with your pairing code can connect. Traffic stays on your local network and is not encrypted — use bluestream on networks you trust.");
                text(ui, "Settings, history and the log live in the data folder (Settings → Open data folder). Logs never contain message text.");
            });
        });
    }

    // ---- Settings -------------------------------------------------------------

    fn draw_qr(&mut self, ui: &mut egui::Ui, text: &str) {
        if self.qr.as_ref().is_none_or(|(t, _, _)| t != text) {
            self.qr = qr_modules(text).map(|(m, w)| (text.to_owned(), m, w));
        }
        let Some((_, modules, width)) = &self.qr else {
            return;
        };
        let quiet = 3;
        let cells = width + 2 * quiet;
        let side = 168.0_f32;
        let cell = side / cells as f32;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, 4.0, Color32::WHITE);
        for (i, dark) in modules.iter().enumerate() {
            if *dark {
                let (x, y) = ((i % width + quiet) as f32, (i / width + quiet) as f32);
                let min = rect.min + Vec2::new(x * cell, y * cell);
                painter.rect_filled(
                    egui::Rect::from_min_size(min, Vec2::splat(cell + 0.5)),
                    0.0,
                    Color32::BLACK,
                );
            }
        }
    }

    fn settings_tab(&mut self, ui: &mut egui::Ui, snap: &Snapshot) {
        let info = self.ctx.info();
        let cfg = self.ctx.settings();
        let h = cfg.hotkeys.clone();
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            card(ui, |ui| {
                section(ui, "Connection");
                ui.radio_value(&mut self.form_mode, ConnectionMode::Connect, "Connect to the other computer");
                ui.radio_value(&mut self.form_mode, ConnectionMode::Listen, "Wait for the other computer to connect");
                ui.add_space(2.0);
                match self.form_mode {
                    ConnectionMode::Connect => {
                        let peers: Vec<_> = self.ctx.common.peers(&cfg.device_id).into_iter().filter(|f| f.port != 0).collect();
                        hint(ui, if peers.is_empty() {
                            "No computers found on this network yet. Start bluestream on the other one (it appears here within a few seconds), or type its address below."
                        } else {
                            "Found on your network — click to choose:"
                        });
                        for f in &peers {
                            let addr = found_address(f);
                            let selected = self.form_address.trim() == addr;
                            if ui.selectable_label(selected, format!("💻 {}   {}", f.name, addr)).clicked() {
                                self.form_address = addr;
                            }
                        }
                        ui.horizontal(|ui| {
                            ui.label("Address");
                            ui.add(TextEdit::singleline(&mut self.form_address).hint_text("192.168.1.20").desired_width(170.0).font(egui::TextStyle::Monospace));
                        });
                        ui.horizontal(|ui| {
                            ui.label("Pairing code");
                            ui.add(TextEdit::singleline(&mut self.form_code).hint_text("shown on the other computer").desired_width(150.0).font(egui::TextStyle::Monospace));
                        });
                    }
                    ConnectionMode::Listen => {
                        let addr = info["link_address"].as_str().unwrap_or("?").to_owned();
                        ui.horizontal(|ui| {
                            ui.label("This computer's address:");
                            ui.label(RichText::new(&addr).monospace().strong());
                            if ui.small_button("Copy").clicked() {
                                self.copy(&addr, "Address");
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("Pairing code:");
                            ui.label(RichText::new(&self.form_code).monospace().strong().size(15.0));
                            let code = self.form_code.clone();
                            if ui.small_button("Copy").clicked() {
                                self.copy(&code, "Pairing code");
                            }
                            if ui.small_button("New code").on_hover_text("Generate a new code; the other computer then needs it too").clicked() {
                                self.form_code = config::new_pairing_code();
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("Port");
                            ui.add(TextEdit::singleline(&mut self.form_port).desired_width(60.0));
                        });
                        hint(ui, "On the other computer: choose \"Connect\", pick this computer from the list and type this pairing code.");
                    }
                }
                ui.horizontal(|ui| {
                    ui.label("This computer's name");
                    ui.add(TextEdit::singleline(&mut self.form_name).desired_width(150.0));
                });
                let port: Option<u16> = self.form_port.trim().parse().ok();
                let candidate = config::Config {
                    mode: self.form_mode,
                    address: self.form_address.trim().to_owned(),
                    pairing_code: self.form_code.trim().to_owned(),
                    link_port: port.unwrap_or(0),
                    device_name: self.form_name.clone(),
                    ..cfg.clone()
                };
                let changed = candidate.mode != cfg.mode
                    || candidate.address != cfg.address
                    || candidate.pairing_code != cfg.pairing_code
                    || candidate.link_port != cfg.link_port
                    || candidate.device_name != cfg.device_name;
                let valid = config::role_of(&candidate);
                if let (Err(e), true) = (&valid, changed) {
                    ui.label(RichText::new(e).size(11.0).color(RED));
                }
                hint(ui, format!("Now: {} · {}", snap.role, preview(&snap.transport_note, 70)));
                if ui.add_enabled(valid.is_ok() && changed, egui::Button::new("Apply & restart")).clicked() {
                    match self.ctx.update_settings(|c| *c = candidate.clone()) {
                        Ok(()) => self.ctx.restart(),
                        Err(e) => self.toast(format!("Could not save: {e}")),
                    }
                }
            });
            ui.add_space(4.0);
            card(ui, |ui| {
                if self.scroll_to.as_deref() == Some("prompter") {
                    ui.scroll_to_cursor(Some(Align::TOP));
                    self.scroll_to = None;
                }
                section(ui, "Teleprompter (phone)");
                let mut on = cfg.prompter_enabled;
                if ui.checkbox(&mut on, format!("Share a teleprompter on my network   ({})", key_hint(&h.prompter))).changed() {
                    if let Err(e) = self.ctx.set_prompter(on) {
                        self.toast(format!("Teleprompter: {e}"));
                    }
                }
                if let Some(err) = info["prompter_error"].as_str() {
                    ui.label(RichText::new(err).size(11.0).color(RED));
                }
                if let Some(url) = info["prompter_url"].as_str().map(str::to_owned) {
                    hint(ui, "Scan with your phone camera (same Wi-Fi). Replies appear word by word as they're written.");
                    ui.vertical_centered(|ui| self.draw_qr(ui, &url));
                    ui.add(egui::Label::new(RichText::new(&url).monospace().size(10.5)).wrap());
                    ui.horizontal(|ui| {
                        if ui.small_button("Copy link").clicked() {
                            self.copy(&url, "Link");
                        }
                        if ui.small_button("Open here").clicked() {
                            open_uri(&url);
                        }
                        let viewers = info["prompter_viewers"].as_u64().unwrap_or(0);
                        hint(ui, format!("{viewers} screen{} watching", if viewers == 1 { "" } else { "s" }));
                    });
                }
            });
            ui.add_space(4.0);
            card(ui, |ui| {
                section(ui, "Sending & receiving");
                let mut c = cfg.clone();
                ui.checkbox(&mut c.select_mode, format!("Select mode — send what I select   ({})", key_hint(&h.select_mode)));
                ui.checkbox(&mut c.auto_copy_incoming, format!("Copy incoming text to my clipboard   ({})", key_hint(&h.auto_copy)));
                ui.checkbox(&mut c.notify_incoming, format!("Notify me when text arrives   ({})", key_hint(&h.notify_incoming)));
                ui.checkbox(&mut c.notify_sent, format!("Notify me when text is sent   ({})", key_hint(&h.notify_sent)));
                hint(ui, format!("Send the selected text: {} · open/hide this panel: {}", key_hint(&h.send_selection), key_hint(&h.panel)));
                if c != cfg {
                    if let Err(e) = self.ctx.update_settings(|x| *x = c.clone()) {
                        self.toast(format!("Could not save: {e}"));
                    }
                }
            });
            ui.add_space(4.0);
            card(ui, |ui| {
                section(ui, "Startup");
                if ui.checkbox(&mut self.autostart, "Start bluestream when I sign in").changed() {
                    if let Err(e) = autostart::set(self.autostart) {
                        self.autostart = !self.autostart;
                        self.toast(e);
                    }
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("Reconnect").on_hover_text(key_hint(&h.reconnect)).clicked() {
                    self.ctx.service.drop_link();
                    self.toast("Reconnecting…");
                }
                if ui.button("Open data folder").on_hover_text("config.json, history.json, bluestream.log").clicked() {
                    open_uri(&config::config_dir().display().to_string());
                }
                if ui.button(RichText::new("Quit").color(RED)).clicked() {
                    self.ctx.quit();
                }
            });
            hint(ui, format!("bluestream {}", env!("CARGO_PKG_VERSION")));
        });
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        let mut cfg = self.ctx.settings();
        ui.horizontal(|ui| {
            let label = if cfg.select_mode {
                "● Select mode ON"
            } else {
                "○ Select mode"
            };
            ui.toggle_value(&mut cfg.select_mode, RichText::new(label).size(12.0))
                .on_hover_text(
                    "When on, anything you select with the mouse is sent to the other computer",
                );
            let label = if cfg.auto_copy_incoming {
                "● Auto-copy incoming"
            } else {
                "○ Auto-copy incoming"
            };
            ui.toggle_value(&mut cfg.auto_copy_incoming, RichText::new(label).size(12.0))
                .on_hover_text("Put incoming text on your clipboard automatically");
        });
        if let Some((msg, at)) = &self.toast {
            if at.elapsed() < Duration::from_secs(4) {
                ui.label(RichText::new(msg).size(11.5).color(ACCENT));
            }
        }
        if cfg != self.ctx.settings() {
            let _ = self.ctx.update_settings(|c| *c = cfg.clone());
        }
    }
}

impl eframe::App for Panel {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let snap = self.ctx.service.snapshot();

        // Requests from the local API: switch tab / save a screenshot.
        if let Some(tab) = self
            .ctx
            .requested_tab
            .lock()
            .ok()
            .and_then(|mut t| t.take())
        {
            let (name, section) = tab
                .split_once(':')
                .map_or((tab.as_str(), None), |(t, s)| (t, Some(s)));
            if let Some(t) = tab_named(name) {
                self.tab = t;
                self.scroll_to = section.map(str::to_owned);
            }
        }
        if let Some(req) = self.ctx.shot.lock().ok().and_then(|mut s| s.take()) {
            let crate::app::ShotRequest { path, done } = req;
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::ScreenshotCallback::new(
                move |img| {
                    let rgba: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
                    let bytes = png::encode_rgba(img.size[0] as u32, img.size[1] as u32, &rgba);
                    let _ = done.send(std::fs::write(&path, bytes).map_err(|e| e.to_string()));
                },
            )));
            ctx.request_repaint();
        }

        // Win+V-like behaviour: hide on Esc or when focus moves elsewhere.
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(false);
        if (self.was_focused && !focused) || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.hide();
        }
        self.was_focused = focused;

        Frame::new()
            .fill(BG)
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                egui::Panel::top("header")
                    .frame(Frame::NONE)
                    .show(ui, |ui| {
                        self.header(ui, &snap);
                        ui.add_space(4.0);
                        self.tabs(ui, &snap);
                        ui.add_space(2.0);
                    });
                egui::Panel::bottom("footer")
                    .frame(Frame::NONE)
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        ui.separator();
                        self.footer(ui);
                    });
                egui::CentralPanel::default()
                    .frame(Frame::NONE)
                    .show(ui, |ui| match self.tab {
                        Tab::Receive => self.receive(ui, &snap),
                        Tab::Send => self.send_tab(ui, &snap),
                        Tab::Agent => self.agent_tab(ui),
                        Tab::Docs => self.docs_tab(ui),
                        Tab::Settings => self.settings_tab(ui, &snap),
                    });
            });
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        BG.to_normalized_gamma_f32()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_and_hints() {
        assert_eq!(tab_named("Settings"), Some(Tab::Settings));
        assert_eq!(tab_named("nope"), None);
        assert_eq!(key_hint(""), "no shortcut");
        let (m, w) = qr_modules("http://192.168.1.5:47802/?k=abc").unwrap();
        assert_eq!(m.len(), w * w);
    }
}
