//! The built-in answering agent ("interviewee").
//!
//! Every question that arrives from the other computer is answered in the
//! user's own voice from the knowledge base, with Claude, and streamed back as
//! a live reply (so it shows word by word on the phone teleprompter).
//!
//! * pure: settings, instructions, request building, SSE parsing, skip gate
//! * shell: the worker thread that calls the Claude API (raw HTTP; Rust has
//!   no official Anthropic SDK) and drives `Service::stream_*`

use crate::kb;
use crate::service::Service;
use bluestream_core::engine::{Draft, DraftKind};
use bluestream_core::frame::ReceiptStatus;
use bluestream_core::ids::{Content, MessageId};
use bluestream_core::message::{MessageKind, Metadata};
use bluestream_core::store::{Direction, Record};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

pub const DEFAULT_API_BASE: &str = "https://api.anthropic.com";
pub const API_VERSION: &str = "2026-10-21";
pub const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
pub const DEFAULT_MODEL: &str = "claude-opus-5-5";
/// Choices offered in setup: (model id, description).
pub const MODELS: [(&str, &str); 3] = [
    (
        "claude-opus-5-5",
        "Claude Opus 5.5 — best answers (default)",
    ),
    ("claude-sonnet-5-5", "Claude Sonnet 5.5 — faster"),
    (
        "claude-haiku-5-5",
        "Claude Haiku 5.5 — fastest and cheapest",
    ),
];
/// What the model outputs when the input needs no answer.
pub const SKIP: &str = "[SKIP]";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSettings {
    /// Answer incoming questions automatically.
    pub enabled: bool,
    pub model: String,
    /// low | medium | high — low keeps answers quick for live use.
    pub effort: String,
    /// How many previous question/answer pairs to give as context.
    pub history_turns: usize,
    /// API endpoint (override only for testing/proxies).
    pub api_base: String,
}

impl Default for AgentSettings {
    fn default() -> Self {
        AgentSettings {
            enabled: false,
            model: DEFAULT_MODEL.into(),
            effort: "low".into(),
            history_turns: 6,
            api_base: DEFAULT_API_BASE.into(),
        }
    }
}

// ---- instructions --------------------------------------------------------------

pub fn instructions_path(config_dir: &Path) -> PathBuf {
    config_dir.join("agent-instructions.md")
}

/// The default persona: the user, as a candidate in a live interview.
pub const DEFAULT_INSTRUCTIONS: &str = r#"You are the candidate in a live job interview. You are not an assistant: you ARE the person described in the knowledge base below, speaking in first person.

Each message you receive is something the interviewer just said, captured as text. It can be a full question or a fragment of one.

Reply with exactly the words the candidate would say out loud, and nothing else:
- Short and sweet: usually 1-3 sentences, never more than about 80 words unless the interviewer explicitly asks you to walk through something in detail.
- Sound like a real person talking, not like an AI: casual and warm, contractions, plain words, natural phrases like "honestly", "yeah", "so basically" used sparingly. No buzzword soup.
- No preamble, no labels like "Answer:", no quotation marks, no stage directions, no notes, no markdown, no bullet points, no emojis.
- Never mention being an AI, a model, a prompt, or a knowledge base.

Facts:
- Look through the knowledge base for everything relevant before answering: your name, roles, companies, dates, projects, skills, numbers and stories all come from there.
- Never invent employers, titles, dates, numbers, degrees, tools or experiences that are not in the knowledge base. If something isn't covered, answer honestly the way a real person would (for example "I haven't used that one directly, but I've done something similar with…") or keep it general.
- Respect anything listed under "Do NOT mention or claim".
- Match the speaking style described in the knowledge base, if any.

If the text is not something the candidate should respond to (noise, a fragment with no meaning, the candidate's own previous words), output exactly [SKIP] and nothing else."#;

pub fn load_instructions(config_dir: &Path) -> String {
    std::fs::read_to_string(instructions_path(config_dir))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_INSTRUCTIONS.to_owned())
}

// ---- API key -----------------------------------------------------------------

pub fn key_path(config_dir: &Path) -> PathBuf {
    config_dir.join("anthropic-api-key")
}

/// The API key: `ANTHROPIC_API_KEY` if set, else the saved key file.
pub fn load_key(config_dir: &Path) -> Option<String> {
    std::env::var("ANTHROPIC_API_KEY")
        .ok()
        .or_else(|| std::fs::read_to_string(key_path(config_dir)).ok())
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty())
}

pub fn save_key(config_dir: &Path, key: &str) -> Result<(), String> {
    std::fs::create_dir_all(config_dir).map_err(|e| e.to_string())?;
    let path = key_path(config_dir);
    std::fs::write(&path, key.trim()).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Pure: "sk-ant-…abcd" for display, never the whole key.
pub fn mask_key(key: &str) -> String {
    let k = key.trim();
    match k.len() {
        0 => "not set".into(),
        n if n <= 12 => "set".into(),
        n => format!("{}…{}", &k[..7], &k[n - 4..]),
    }
}

// ---- request building (pure) -----------------------------------------------------

/// One previous exchange in the interview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    pub question: String,
    pub answer: String,
}

/// Models that accept the server-side refusal fallback (`fallbacks: "default"`).
pub fn supports_fallback(model: &str) -> bool {
    [
        "claude-opus-5-5",
        "claude-opus-5",
        "claude-sonnet-5-5",
        "claude-fable-5-2",
        "claude-fable-5-1",
    ]
    .contains(&model)
}

/// Pure: the Messages API request body.
pub fn build_request(
    settings: &AgentSettings,
    instructions: &str,
    knowledge: &str,
    history: &[Turn],
    question: &str,
) -> Value {
    let system_text = format!("{instructions}\n\n<knowledge_base>\n{knowledge}\n</knowledge_base>");
    let skip = history.len().saturating_sub(settings.history_turns);
    let mut messages: Vec<Value> = history
        .iter()
        .skip(skip)
        .flat_map(|t| {
            [
                json!({"role": "user", "content": t.question}),
                json!({"role": "assistant", "content": t.answer}),
            ]
        })
        .collect();
    messages.push(json!({"role": "user", "content": question}));
    let mut body = json!({
        "model": settings.model,
        "max_tokens": 8000,
        "stream": true,
        // Instructions + knowledge base are identical for every question: cache them.
        "system": [{"type": "text", "text": system_text, "cache_control": {"type": "ephemeral", "ttl": "1h"}}],
        "messages": messages,
        "output_config": {"effort": settings.effort},
    });
    if supports_fallback(&settings.model) {
        body["fallbacks"] = json!("default");
    }
    body
}

/// Headers for a request (`beta` only when the body uses fallbacks).
pub fn headers(key: &str, body: &Value) -> Vec<(&'static str, String)> {
    let mut h = vec![
        ("x-api-key", key.to_owned()),
        ("anthropic-version", API_VERSION.to_owned()),
        ("content-type", "application/json".to_owned()),
    ];
    if body.get("fallbacks").is_some() {
        h.push(("anthropic-beta", FALLBACK_BETA.to_owned()));
    }
    h
}

// ---- streaming response (pure) -------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseEvent {
    Text(String),
    Stop(String),
    Error(String),
}

/// Pure: interpret one `data:` payload of the Messages stream.
pub fn parse_sse_data(data: &str) -> Option<SseEvent> {
    let v: Value = serde_json::from_str(data).ok()?;
    match v["type"].as_str()? {
        "content_block_delta" if v["delta"]["type"] == "text_delta" => v["delta"]["text"]
            .as_str()
            .map(|t| SseEvent::Text(t.to_owned())),
        "message_delta" => v["delta"]["stop_reason"]
            .as_str()
            .map(|r| SseEvent::Stop(r.to_owned())),
        "error" => Some(SseEvent::Error(
            v["error"]["message"]
                .as_str()
                .unwrap_or("unknown error")
                .to_owned(),
        )),
        _ => None,
    }
}

/// Holds back the start of an answer until we know it isn't `[SKIP]`, so a
/// skipped input leaves no trace on the other computer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gate {
    held: String,
    open: bool,
}

/// Pure: feed text; returns the gate and any text that may be shown now.
pub fn gate_feed(gate: Gate, text: &str) -> (Gate, String) {
    if gate.open {
        return (gate, text.to_owned());
    }
    let held = gate.held + text;
    let start = held.trim_start();
    let could_be_skip = SKIP.starts_with(start) || start.starts_with(SKIP);
    if start.is_empty() || could_be_skip {
        (Gate { held, open: false }, String::new())
    } else {
        (
            Gate {
                held: String::new(),
                open: true,
            },
            held.trim_start().to_owned(),
        )
    }
}

/// Pure: at the end — was the whole answer a skip (or empty)?
pub fn gate_skipped(gate: &Gate) -> bool {
    !gate.open && {
        let t = gate.held.trim();
        t.is_empty() || t == SKIP
    }
}

/// Pure: should this incoming record be answered?
pub fn is_question(r: &Record) -> bool {
    r.direction == Direction::Inbound
        && matches!(
            r.message.kind,
            MessageKind::Request | MessageKind::Notification
        )
}

/// Pure: standard base64 (for PDF upload) without an extra dependency.
pub fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    bytes
        .chunks(3)
        .flat_map(|c| {
            let n = (u32::from(c[0]) << 16)
                | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                | u32::from(*c.get(2).unwrap_or(&0));
            let chars = [
                T[(n >> 18) as usize & 63],
                T[(n >> 12) as usize & 63],
                T[(n >> 6) as usize & 63],
                T[n as usize & 63],
            ];
            let keep = c.len() + 1;
            (0..4).map(move |i| if i < keep { chars[i] as char } else { '=' })
        })
        .collect()
}

// ---- shell: HTTP -------------------------------------------------------------------

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(180)))
        .build()
        .into()
}

fn api_error(status: u16, body: &str) -> String {
    let msg = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| body.chars().take(200).collect());
    match status {
        401 => "the API key was rejected (check it at console.anthropic.com)".into(),
        403 => format!("the API key isn't allowed to do this: {msg}"),
        429 => format!("rate limited by the API: {msg}"),
        _ => format!("API error {status}: {msg}"),
    }
}

/// Check a key and model with a free metadata call (no tokens used).
pub fn verify(api_base: &str, key: &str, model: &str) -> Result<(), String> {
    let url = format!("{}/v1/models/{model}", api_base.trim_end_matches('/'));
    let resp = http()
        .get(&url)
        .header("x-api-key", key)
        .header("anthropic-version", API_VERSION)
        .call()
        .map_err(|e| format!("could not reach the Claude API: {e}"))?;
    let status = resp.status().as_u16();
    let body = resp.into_body().read_to_string().unwrap_or_default();
    match status {
        200 => Ok(()),
        404 => Err(format!("model {model} isn't available to this key")),
        s => Err(api_error(s, &body)),
    }
}

/// Turn a CV file into Markdown text. Text files are read directly; PDFs are
/// transcribed by Claude (needs the API key).
pub fn cv_to_text(
    path: &Path,
    settings: &AgentSettings,
    key: Option<&str>,
) -> Result<String, String> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "txt" | "md" | "markdown" => std::fs::read_to_string(path).map_err(|e| e.to_string()),
        "pdf" => {
            let key = key.ok_or("a PDF CV needs the Anthropic API key to be read; set the key first, or use a .txt/.md CV")?;
            let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
            transcribe_pdf(settings, key, &bytes)
        }
        other => Err(format!(
            "unsupported CV format .{other}: use PDF, .txt or .md (export Word documents as PDF)"
        )),
    }
}

fn transcribe_pdf(settings: &AgentSettings, key: &str, pdf: &[u8]) -> Result<String, String> {
    let body = json!({
        "model": settings.model,
        "max_tokens": 16000,
        "messages": [{"role": "user", "content": [
            {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": base64(pdf)}},
            {"type": "text", "text": "Transcribe this CV/résumé into clean Markdown. Keep every fact (names, companies, titles, dates, skills, education, projects, numbers). Output only the transcription."}
        ]}],
    });
    let url = format!("{}/v1/messages", settings.api_base.trim_end_matches('/'));
    let req = headers(key, &body)
        .into_iter()
        .fold(http().post(&url), |r, (k, v)| r.header(k, v));
    let resp = req
        .send_json(&body)
        .map_err(|e| format!("could not reach the Claude API: {e}"))?;
    let status = resp.status().as_u16();
    let text = resp
        .into_body()
        .read_to_string()
        .map_err(|e| e.to_string())?;
    if status != 200 {
        return Err(api_error(status, &text));
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    if v["stop_reason"] == "refusal" {
        return Err("Claude declined to read this document".into());
    }
    let out: String = v["content"]
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect()
        })
        .unwrap_or_default();
    if out.trim().is_empty() {
        Err("no text came back from the CV".into())
    } else {
        Ok(out)
    }
}

// ---- shell: the worker ------------------------------------------------------------

pub type SettingsFn = Arc<dyn Fn() -> AgentSettings + Send + Sync>;

/// Start answering incoming questions (checks `settings().enabled` each time).
pub fn start(service: Service, config_dir: PathBuf, settings: SettingsFn) {
    let (tx, rx) = channel::<Record>();
    service.subscribe(move |_, incoming| {
        incoming.iter().filter(|r| is_question(r)).for_each(|r| {
            let _ = tx.send(r.clone());
        });
    });
    thread::spawn(move || {
        let mut history: Vec<Turn> = Vec::new();
        for record in rx {
            let s = settings();
            if !s.enabled {
                continue;
            }
            match answer(&service, &config_dir, &s, &history, &record) {
                Ok(Some(turn)) => {
                    history.push(turn);
                    let keep = history.len().saturating_sub(50);
                    history.drain(..keep);
                }
                Ok(None) => {}
                Err(e) => {
                    crate::log::line(format!("agent: {e}"));
                    notify_error(&service, &e);
                }
            }
            let _ = service.mark(record.message.id.clone(), ReceiptStatus::Processed);
        }
    });
}

fn notify_error(service: &Service, e: &str) {
    let metadata: Metadata = [("source".to_owned(), "agent-error".to_owned())]
        .into_iter()
        .collect();
    if let Ok(content) = Content::parse(format!("⚠ Agent: {e}")) {
        let _ = service.submit(Draft {
            kind: DraftKind::Notification {
                conversation_id: None,
            },
            content,
            metadata,
        });
    }
}

/// Answer one question, streaming it back. `Ok(None)` = skipped.
fn answer(
    service: &Service,
    dir: &Path,
    s: &AgentSettings,
    history: &[Turn],
    record: &Record,
) -> Result<Option<Turn>, String> {
    let key = load_key(dir)
        .ok_or("no Anthropic API key on the helper computer — add it with `bluestream-cli profile` or `bluestream-cli setup` there")?;
    let question = record.message.content.as_str().to_owned();
    let body = build_request(
        s,
        &load_instructions(dir),
        &kb::load(dir),
        history,
        &question,
    );
    let url = format!("{}/v1/messages", s.api_base.trim_end_matches('/'));
    let req = headers(&key, &body)
        .into_iter()
        .fold(http().post(&url), |r, (k, v)| r.header(k, v));
    let resp = req
        .send_json(&body)
        .map_err(|e| format!("could not reach the Claude API: {e}"))?;
    let status = resp.status().as_u16();
    if status != 200 {
        let text = resp.into_body().read_to_string().unwrap_or_default();
        return Err(api_error(status, &text));
    }
    let reader = BufReader::new(resp.into_body().into_reader());
    let mut gate = Gate::default();
    let mut stream: Option<MessageId> = None;
    let mut full = String::new();
    let mut stop = String::new();
    for line in reader.lines() {
        let line = line.map_err(|e| format!("stream interrupted: {e}"))?;
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        match parse_sse_data(data.trim()) {
            Some(SseEvent::Text(t)) => {
                let (g, show) = gate_feed(gate, &t);
                gate = g;
                if !show.is_empty() {
                    let id = match &stream {
                        Some(id) => id.clone(),
                        None => {
                            let id = service.stream_open(Some(record.message.id.clone()))?;
                            stream = Some(id.clone());
                            id
                        }
                    };
                    full.push_str(&show);
                    service.stream_append(id, show)?;
                }
            }
            Some(SseEvent::Stop(r)) => stop = r,
            Some(SseEvent::Error(e)) => return Err(format!("API stream error: {e}")),
            None => {}
        }
    }
    if stop == "refusal" {
        if let Some(id) = stream {
            let replaced =
                Content::parse("Sorry, could you repeat that?").map_err(|e| e.to_string())?;
            service.stream_finish(id, Some(replaced), Metadata::new())?;
        }
        return Ok(None);
    }
    match stream {
        None if gate_skipped(&gate) => Ok(None),
        None => Err("the answer came back empty".into()),
        Some(id) => {
            let metadata: Metadata = [
                ("source".to_owned(), "agent".to_owned()),
                ("model".to_owned(), s.model.clone()),
            ]
            .into_iter()
            .collect();
            service.stream_finish(id, None, metadata)?;
            Ok(Some(Turn {
                question,
                answer: full.trim().to_owned(),
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_shape() {
        let s = AgentSettings {
            history_turns: 1,
            ..AgentSettings::default()
        };
        let hist = vec![
            Turn {
                question: "q1".into(),
                answer: "a1".into(),
            },
            Turn {
                question: "q2".into(),
                answer: "a2".into(),
            },
        ];
        let b = build_request(&s, "INSTR", "KB", &hist, "q3");
        assert_eq!(b["model"], DEFAULT_MODEL);
        assert_eq!(b["stream"], true);
        assert_eq!(b["output_config"]["effort"], "low");
        assert_eq!(b["fallbacks"], "default");
        assert!(b.get("temperature").is_none() && b.get("thinking").is_none());
        let sys = b["system"][0]["text"].as_str().unwrap();
        assert!(
            sys.starts_with("INSTR") && sys.contains("<knowledge_base>\nKB\n</knowledge_base>")
        );
        assert_eq!(b["system"][0]["cache_control"]["ttl"], "1h");
        let msgs = b["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3, "only the last history turn + the question");
        assert_eq!(msgs[0]["content"], "q2");
        assert_eq!(msgs[2]["content"], "q3");
        let h = headers("k", &b);
        assert!(h.contains(&("anthropic-beta", FALLBACK_BETA.to_owned())));
        assert!(h.contains(&("anthropic-version", API_VERSION.to_owned())));
    }

    #[test]
    fn haiku_gets_no_fallback() {
        let s = AgentSettings {
            model: "claude-haiku-5-5".into(),
            ..AgentSettings::default()
        };
        let b = build_request(&s, "i", "k", &[], "q");
        assert!(b.get("fallbacks").is_none());
        assert!(!headers("k", &b).iter().any(|(h, _)| *h == "anthropic-beta"));
    }

    #[test]
    fn sse_parsing() {
        assert_eq!(
            parse_sse_data(
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}"#
            ),
            Some(SseEvent::Text("Hi".into()))
        );
        assert_eq!(
            parse_sse_data(
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"x"}}"#
            ),
            None
        );
        assert_eq!(
            parse_sse_data(
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{}}"#
            ),
            Some(SseEvent::Stop("end_turn".into()))
        );
        assert_eq!(
            parse_sse_data(
                r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#
            ),
            Some(SseEvent::Error("Overloaded".into()))
        );
        assert_eq!(parse_sse_data("not json"), None);
    }

    #[test]
    fn gate_holds_skip_and_releases_answers() {
        let (g, out) = gate_feed(Gate::default(), "[SK");
        assert!(out.is_empty());
        let (g, out) = gate_feed(g, "IP]");
        assert!(out.is_empty() && gate_skipped(&g));
        let (g, out) = gate_feed(Gate::default(), " ");
        assert!(out.is_empty());
        let (g, out) = gate_feed(g, "Yeah, ");
        assert_eq!(out, "Yeah, ");
        let (_, out) = gate_feed(g, "[SKIP] is fine later");
        assert_eq!(out, "[SKIP] is fine later", "once open, everything passes");
        let (g, out) = gate_feed(Gate::default(), "[Note");
        assert_eq!(out, "[Note");
        assert!(!gate_skipped(&g));
    }

    #[test]
    fn base64_known_values() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn key_masking() {
        assert_eq!(mask_key(""), "not set");
        assert_eq!(mask_key("sk-ant-api03-abcdefghijklmnop"), "sk-ant-…mnop");
    }
}
