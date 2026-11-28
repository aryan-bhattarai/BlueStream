//! The built-in answering agent ("interviewee").
//!
//! Every question that arrives from the other computer is answered in the
//! user's own voice and streamed back as a live reply (so it shows word by
//! word on the phone teleprompter). Questions about the user are answered from
//! the knowledge base; factual/technical questions are answered correctly from
//! the model's own knowledge.
//!
//! Works with any of three API families, chosen by the user:
//! * Anthropic Claude (Messages API)
//! * Google Gemini (Generative Language API)
//! * anything OpenAI-compatible (`/chat/completions`): OpenAI, Qwen, OpenRouter,
//!   Groq, DeepSeek, local Ollama, …
//!
//! * pure: settings, presets, instructions, request building, stream parsing,
//!   skip gate
//! * shell: the worker thread doing raw HTTP and driving `Service::stream_*`

use crate::kb;
use crate::service::Service;
use bluestream_core::engine::{Draft, DraftKind};
use bluestream_core::frame::ReceiptStatus;
use bluestream_core::ids::{Content, MessageId};
use bluestream_core::message::{MessageKind, Metadata};
use bluestream_core::store::{Direction, Record};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

pub const API_VERSION: &str = "2026-10-21";
pub const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
/// What the model outputs when the input needs no answer.
pub const SKIP: &str = "[SKIP]";

// ---- providers -------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    Anthropic,
    Gemini,
    /// Any OpenAI-compatible `/chat/completions` endpoint.
    Openai,
}

impl Provider {
    pub fn parse(s: &str) -> Option<Provider> {
        match s.trim().to_ascii_lowercase().as_str() {
            "anthropic" | "claude" => Some(Provider::Anthropic),
            "gemini" | "google" => Some(Provider::Gemini),
            "openai" | "openai-compatible" | "openai_compatible" => Some(Provider::Openai),
            _ => None,
        }
    }
    pub fn id(self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::Gemini => "gemini",
            Provider::Openai => "openai",
        }
    }
    pub fn default_base(self) -> &'static str {
        match self {
            Provider::Anthropic => "https://api.anthropic.com",
            Provider::Gemini => "https://generativelanguage.googleapis.com",
            Provider::Openai => "https://api.openai.com/v1",
        }
    }
    /// A sensible default model ("" = the user must choose one).
    pub fn default_model(self) -> &'static str {
        match self {
            Provider::Anthropic => "claude-opus-5-5",
            Provider::Gemini => "gemini-3.5-flash-lite",
            Provider::Openai => "",
        }
    }
    /// Environment variables checked for the key, in order.
    fn key_env(self) -> &'static [&'static str] {
        match self {
            Provider::Anthropic => &["ANTHROPIC_API_KEY"],
            Provider::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            Provider::Openai => &["OPENAI_API_KEY"],
        }
    }
}

/// Ready-made choices offered in setup and the profile form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preset {
    pub name: &'static str,
    pub provider: Provider,
    /// "" = the provider's default endpoint (or ask, for "Other").
    pub base_url: &'static str,
    pub model: &'static str,
    pub key_url: &'static str,
}

pub const PRESETS: [Preset; 9] = [
    Preset {
        name: "Anthropic Claude",
        provider: Provider::Anthropic,
        base_url: "",
        model: "claude-opus-5-5",
        key_url: "console.anthropic.com → API keys",
    },
    Preset {
        name: "Google Gemini",
        provider: Provider::Gemini,
        base_url: "",
        model: "gemini-3.5-flash-lite",
        key_url: "aistudio.google.com → Get API key",
    },
    Preset {
        name: "OpenAI",
        provider: Provider::Openai,
        base_url: "https://api.openai.com/v1",
        model: "",
        key_url: "platform.openai.com → API keys",
    },
    Preset {
        name: "Qwen (Alibaba Cloud Model Studio)",
        provider: Provider::Openai,
        base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        model: "qwen-plus",
        key_url: "Alibaba Cloud Model Studio → API keys",
    },
    Preset {
        name: "OpenRouter (hundreds of models)",
        provider: Provider::Openai,
        base_url: "https://openrouter.ai/api/v1",
        model: "",
        key_url: "openrouter.ai → Keys",
    },
    Preset {
        name: "Groq",
        provider: Provider::Openai,
        base_url: "https://api.groq.com/openai/v1",
        model: "",
        key_url: "console.groq.com → API keys",
    },
    Preset {
        name: "DeepSeek",
        provider: Provider::Openai,
        base_url: "https://api.deepseek.com/v1",
        model: "deepseek-chat",
        key_url: "platform.deepseek.com → API keys",
    },
    Preset {
        name: "Ollama (local models, no key)",
        provider: Provider::Openai,
        base_url: "http://localhost:11434/v1",
        model: "",
        key_url: "",
    },
    Preset {
        name: "Other OpenAI-compatible endpoint",
        provider: Provider::Openai,
        base_url: "",
        model: "",
        key_url: "",
    },
];

/// Pure: a preset by name ("qwen", "groq", "ollama", …) or provider id ("gemini").
pub fn preset_for(name: &str) -> Option<Preset> {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    PRESETS
        .iter()
        .find(|p| p.name.to_ascii_lowercase().starts_with(&lower))
        .or_else(|| {
            Provider::parse(&lower).and_then(|pr| PRESETS.iter().find(|p| p.provider == pr))
        })
        .copied()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSettings {
    /// Answer incoming questions automatically.
    pub enabled: bool,
    pub provider: Provider,
    /// Any model id the provider accepts.
    pub model: String,
    /// low | medium | high — how hard the model thinks (low = quickest).
    pub effort: String,
    /// How many previous question/answer pairs to give as context.
    pub history_turns: usize,
    /// API endpoint; "" = the provider's default.
    #[serde(alias = "api_base")]
    pub base_url: String,
}

impl Default for AgentSettings {
    fn default() -> Self {
        AgentSettings {
            enabled: false,
            provider: Provider::Anthropic,
            model: Provider::Anthropic.default_model().into(),
            effort: "low".into(),
            history_turns: 6,
            base_url: String::new(),
        }
    }
}

/// Pure: the endpoint actually used.
pub fn base_url(s: &AgentSettings) -> String {
    let b = s.base_url.trim();
    let b = if b.is_empty() {
        s.provider.default_base()
    } else {
        b
    };
    b.trim_end_matches('/').to_owned()
}

/// Pure: whether this endpoint needs an API key (local servers usually don't).
pub fn key_required(s: &AgentSettings) -> bool {
    let b = base_url(s);
    !(s.provider == Provider::Openai && (b.contains("://localhost") || b.contains("://127.0.0.1")))
}

/// Pure: which saved key belongs to these settings. OpenAI-compatible keys
/// are kept per host, so a Qwen key and an OpenRouter key can coexist.
pub fn key_id(s: &AgentSettings) -> String {
    match s.provider {
        Provider::Openai => {
            let b = base_url(s);
            let host = b
                .split("://")
                .nth(1)
                .unwrap_or(&b)
                .split('/')
                .next()
                .unwrap_or("")
                .to_owned();
            format!("openai:{host}")
        }
        p => p.id().to_owned(),
    }
}

// ---- instructions --------------------------------------------------------------

pub fn instructions_path(config_dir: &Path) -> PathBuf {
    config_dir.join("agent-instructions.md")
}

/// The default persona: the user, as a candidate in a live interview.
pub const DEFAULT_INSTRUCTIONS: &str = r#"You are the candidate in a live job interview. You are not an assistant: you ARE the person described in the knowledge base below, speaking in first person.

Each message you receive is something the interviewer just said, captured as text. It can be a full question or a fragment of one.

Reply with exactly the words the candidate would say out loud, and nothing else (the one exception is coding problems, see 4):
- Short and sweet: usually 1-3 sentences. Technical or factual explanations may take up to about 4 sentences; never more than about 100 words unless the interviewer explicitly asks you to go into detail.
- Sound like a real person talking, not like an AI: casual and warm, contractions, plain words, natural phrases like "honestly", "yeah", "so basically" used sparingly. No buzzword soup.
- No preamble, no labels like "Answer:", no quotation marks, no stage directions, no notes, no markdown, no bullet points, no emojis.
- Never mention being an AI, a model, a prompt, or a knowledge base.

First decide what kind of question it is:

1. Questions about you: your background, jobs, projects, skills you have, education, achievements, motivations, strengths and weaknesses, "tell me about a time…", salary, notice period, availability, why this company.
   - Take every fact from the knowledge base. Look through it for everything relevant: names, roles, companies, dates, projects, numbers and stories.
   - Never invent employers, titles, dates, numbers, degrees, tools or experiences that are not in the knowledge base. If something isn't covered, answer honestly the way a real person would (for example "I haven't used that one directly, but I've done something similar with…") or keep it general.
   - Respect anything listed under "Do NOT mention or claim".

2. Factual, technical or general-knowledge questions: definitions, how something works, comparisons, algorithms and data structures, system design, language or framework features, math, history, science, current facts.
   - Answer them correctly from your own knowledge, the way a sharp candidate would explain it out loud: get the facts right first, then keep it short and conversational.
   - Do not force your profile into it. At most add one brief example from your own experience, and only if that experience is in the knowledge base.
   - If you genuinely don't know or aren't sure, say so briefly and give your best reasoning instead of making things up.
   - For a calculation, give the result in words.
   - Conceptual questions about programming ("what is a hash map?", "how does quicksort work?", "what's the time complexity of binary search?") belong here: explain them out loud like a person, no code.

3. Mixed questions (for example "How did you use Kafka at your last job?"): explain the technology correctly from your own knowledge, but take what YOU did only from the knowledge base.

4. Coding problems: a DSA, algorithm or coding-interview problem of the kind found on LeetCode or HackerRank (a problem statement such as "given an array of integers…, return…", "write a function that…", "implement…", often with examples or constraints, or the problem's name like "Two Sum").
   - Ignore every speaking rule above and output ONLY the complete, correct Python 3 solution code.
   - Nothing else: no explanation, no sentence before or after, no markdown code fences, no comments, no example usage, no test cases.
   - Use the signature the problem gives, if any (for LeetCode, `class Solution:` with the given method name and parameters). If the problem reads from standard input (HackerRank style), write the full program that reads stdin and prints the result. Otherwise write a clearly named function.
   - Use the optimal time and space complexity, and handle the edge cases.

Match the speaking style described in the knowledge base, if any.

If the text is not something the candidate should respond to (noise, a fragment with no meaning, the candidate's own previous words), output exactly [SKIP] and nothing else."#;

pub fn load_instructions(config_dir: &Path) -> String {
    std::fs::read_to_string(instructions_path(config_dir))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_INSTRUCTIONS.to_owned())
}

// ---- API keys -----------------------------------------------------------------

fn keys_path(config_dir: &Path) -> PathBuf {
    config_dir.join("api-keys.json")
}

/// Where older versions kept the Anthropic key.
pub fn legacy_key_path(config_dir: &Path) -> PathBuf {
    config_dir.join("anthropic-api-key")
}

fn load_keys(config_dir: &Path) -> BTreeMap<String, String> {
    std::fs::read(keys_path(config_dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// The key for these settings: `BLUESTREAM_API_KEY`, the provider's usual
/// environment variable, the saved key, or (Anthropic) the older key file.
pub fn load_key(config_dir: &Path, s: &AgentSettings) -> Option<String> {
    let env = std::env::var("BLUESTREAM_API_KEY").ok().or_else(|| {
        s.provider
            .key_env()
            .iter()
            .find_map(|v| std::env::var(v).ok())
    });
    let saved = || load_keys(config_dir).get(&key_id(s)).cloned();
    let legacy = || {
        (s.provider == Provider::Anthropic)
            .then(|| std::fs::read_to_string(legacy_key_path(config_dir)).ok())
            .flatten()
    };
    env.or_else(saved)
        .or_else(legacy)
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty())
}

pub fn save_key(config_dir: &Path, s: &AgentSettings, key: &str) -> Result<(), String> {
    std::fs::create_dir_all(config_dir).map_err(|e| e.to_string())?;
    let mut keys = load_keys(config_dir);
    keys.insert(key_id(s), key.trim().to_owned());
    let path = keys_path(config_dir);
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&keys).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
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

/// An HTTP request ready to send.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

/// Claude models that accept the server-side refusal fallback.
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

/// Pure: does this Gemini model take `thinkingLevel` (Gemini 3 and later)?
pub fn gemini_thinking_level(model: &str) -> bool {
    let m = model.trim_start_matches("models/");
    m.ends_with("-latest")
        || m.strip_prefix("gemini-")
            .and_then(|v| v.split(['.', '-']).next())
            .and_then(|v| v.parse::<u32>().ok())
            .is_some_and(|major| major >= 3)
}

fn system_text(instructions: &str, knowledge: &str) -> String {
    format!("{instructions}\n\n<knowledge_base>\n{knowledge}\n</knowledge_base>")
}

fn recent(history: &[Turn], n: usize) -> &[Turn] {
    &history[history.len().saturating_sub(n)..]
}

/// Pure: the streaming request for a question, for the configured provider.
pub fn prepare(
    s: &AgentSettings,
    key: &str,
    instructions: &str,
    knowledge: &str,
    history: &[Turn],
    question: &str,
) -> Prepared {
    let system = system_text(instructions, knowledge);
    let turns = recent(history, s.history_turns);
    let base = base_url(s);
    let ct = ("content-type".to_owned(), "application/json".to_owned());
    match s.provider {
        Provider::Anthropic => {
            let mut messages: Vec<Value> = turns
                .iter()
                .flat_map(|t| {
                    [
                        json!({"role": "user", "content": t.question}),
                        json!({"role": "assistant", "content": t.answer}),
                    ]
                })
                .collect();
            messages.push(json!({"role": "user", "content": question}));
            let mut body = json!({
                "model": s.model,
                "max_tokens": 8000,
                "stream": true,
                // Instructions + knowledge base are identical for every question: cache them.
                "system": [{"type": "text", "text": system, "cache_control": {"type": "ephemeral", "ttl": "1h"}}],
                "messages": messages,
                "output_config": {"effort": s.effort},
            });
            let mut headers = vec![
                ("x-api-key".to_owned(), key.to_owned()),
                ("anthropic-version".to_owned(), API_VERSION.to_owned()),
                ct,
            ];
            if supports_fallback(&s.model) {
                body["fallbacks"] = json!("default");
                headers.push(("anthropic-beta".to_owned(), FALLBACK_BETA.to_owned()));
            }
            Prepared {
                url: format!("{base}/v1/messages"),
                headers,
                body,
            }
        }
        Provider::Gemini => {
            let mut contents: Vec<Value> = turns
                .iter()
                .flat_map(|t| {
                    [
                        json!({"role": "user", "parts": [{"text": t.question}]}),
                        json!({"role": "model", "parts": [{"text": t.answer}]}),
                    ]
                })
                .collect();
            contents.push(json!({"role": "user", "parts": [{"text": question}]}));
            let mut config = json!({"maxOutputTokens": 8192});
            if gemini_thinking_level(&s.model) && s.effort != "medium" {
                config["thinkingConfig"] =
                    json!({"thinkingLevel": if s.effort == "high" { "high" } else { "low" }});
            }
            let body = json!({
                "systemInstruction": {"parts": [{"text": system}]},
                "contents": contents,
                "generationConfig": config,
            });
            let model = s.model.trim_start_matches("models/");
            Prepared {
                url: format!("{base}/v1beta/models/{model}:streamGenerateContent?alt=sse"),
                headers: vec![("x-goog-api-key".to_owned(), key.to_owned()), ct],
                body,
            }
        }
        Provider::Openai => {
            let mut messages = vec![json!({"role": "system", "content": system})];
            messages.extend(turns.iter().flat_map(|t| {
                [
                    json!({"role": "user", "content": t.question}),
                    json!({"role": "assistant", "content": t.answer}),
                ]
            }));
            messages.push(json!({"role": "user", "content": question}));
            let body = json!({"model": s.model, "stream": true, "messages": messages});
            let mut headers = vec![ct];
            if !key.is_empty() {
                headers.push(("authorization".to_owned(), format!("Bearer {key}")));
            }
            Prepared {
                url: format!("{base}/chat/completions"),
                headers,
                body,
            }
        }
    }
}

// ---- streaming response (pure) -------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseEvent {
    Text(String),
    /// Normalised stop reason: "end", "length", "refusal" or the raw value.
    Stop(String),
    Error(String),
}

fn stop_kind(raw: &str) -> String {
    match raw {
        "end_turn" | "stop" | "STOP" | "stop_sequence" => "end".into(),
        "max_tokens" | "length" | "MAX_TOKENS" => "length".into(),
        "refusal" | "content_filter" | "SAFETY" | "PROHIBITED_CONTENT" | "BLOCKLIST" | "SPII"
        | "RECITATION" => "refusal".into(),
        other => other.to_owned(),
    }
}

/// Pure: interpret one `data:` payload of a provider's stream.
pub fn parse_sse_data(provider: Provider, data: &str) -> Vec<SseEvent> {
    if data.trim() == "[DONE]" {
        return vec![];
    }
    let Ok(v) = serde_json::from_str::<Value>(data) else {
        return vec![];
    };
    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
        let msg = err["message"]
            .as_str()
            .or(err.as_str())
            .unwrap_or("unknown error");
        return vec![SseEvent::Error(msg.to_owned())];
    }
    match provider {
        Provider::Anthropic => match v["type"].as_str() {
            Some("content_block_delta") if v["delta"]["type"] == "text_delta" => v["delta"]["text"]
                .as_str()
                .map(|t| vec![SseEvent::Text(t.to_owned())])
                .unwrap_or_default(),
            Some("message_delta") => v["delta"]["stop_reason"]
                .as_str()
                .map(|r| vec![SseEvent::Stop(stop_kind(r))])
                .unwrap_or_default(),
            _ => vec![],
        },
        Provider::Gemini => {
            let cand = &v["candidates"][0];
            let texts = cand["content"]["parts"]
                .as_array()
                .map(|parts| {
                    parts
                        .iter()
                        .filter(|p| p["thought"] != true)
                        .filter_map(|p| p["text"].as_str())
                        .filter(|t| !t.is_empty())
                        .map(|t| SseEvent::Text(t.to_owned()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let blocked = v["promptFeedback"]["blockReason"]
                .as_str()
                .map(|_| SseEvent::Stop("refusal".into()));
            let stop = cand["finishReason"]
                .as_str()
                .map(|r| SseEvent::Stop(stop_kind(r)));
            texts.into_iter().chain(blocked).chain(stop).collect()
        }
        Provider::Openai => {
            let choice = &v["choices"][0];
            let text = choice["delta"]["content"]
                .as_str()
                .filter(|t| !t.is_empty())
                .map(|t| SseEvent::Text(t.to_owned()));
            let stop = choice["finish_reason"]
                .as_str()
                .map(|r| SseEvent::Stop(stop_kind(r)));
            text.into_iter().chain(stop).collect()
        }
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

/// Pure: HTTP statuses worth retrying (overload, rate limit, server error).
pub fn retryable(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529)
}

/// Pure: chat models from a provider's model list (drops image, audio,
/// embedding and other non-chat models where the list says so).
pub fn chat_models(provider: Provider, listing: &Value) -> Vec<String> {
    let noise = [
        "tts",
        "image",
        "banana",
        "lyria",
        "embedding",
        "robotics",
        "computer-use",
        "transcribe",
        "deep-research",
        "antigravity",
        "veo",
        "imagen",
        "whisper",
        "dall-e",
        "audio",
        "realtime",
        "moderation",
    ];
    let clean = |id: &str| !noise.iter().any(|n| id.to_ascii_lowercase().contains(n));
    let mut ids: Vec<String> = match provider {
        Provider::Gemini => listing["models"]
            .as_array()
            .map(|ms| {
                ms.iter()
                    .filter(|m| {
                        m["supportedGenerationMethods"]
                            .as_array()
                            .is_some_and(|a| a.iter().any(|x| x == "generateContent"))
                    })
                    .filter_map(|m| m["name"].as_str())
                    .map(|n| n.trim_start_matches("models/").to_owned())
                    .collect()
            })
            .unwrap_or_default(),
        _ => listing["data"]
            .as_array()
            .map(|ms| {
                ms.iter()
                    .filter_map(|m| m["id"].as_str())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    };
    ids.retain(|id| clean(id));
    ids.sort();
    ids.dedup();
    ids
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
    let parsed = serde_json::from_str::<Value>(body).ok();
    let msg = parsed
        .as_ref()
        .and_then(|v| {
            v["error"]["message"]
                .as_str()
                .or(v["error"].as_str())
                .or(v["message"].as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.chars().take(200).collect());
    match status {
        401 => format!("the API key was rejected: {msg}"),
        403 => format!("the API key isn't allowed to do this: {msg}"),
        404 => format!("not found (check the model name): {msg}"),
        429 => format!("rate limited by the API: {msg}"),
        _ => format!("API error {status}: {msg}"),
    }
}

fn get(url: &str, headers: &[(String, String)]) -> Result<(u16, String), String> {
    let req = headers.iter().fold(http().get(url), |r, (k, v)| {
        r.header(k.as_str(), v.as_str())
    });
    let resp = req
        .call()
        .map_err(|e| format!("could not reach {url}: {e}"))?;
    let status = resp.status().as_u16();
    Ok((
        status,
        resp.into_body().read_to_string().unwrap_or_default(),
    ))
}

fn auth_headers(s: &AgentSettings, key: &str) -> Vec<(String, String)> {
    match s.provider {
        Provider::Anthropic => vec![
            ("x-api-key".into(), key.into()),
            ("anthropic-version".into(), API_VERSION.into()),
        ],
        Provider::Gemini => vec![("x-goog-api-key".into(), key.into())],
        Provider::Openai if key.is_empty() => vec![],
        Provider::Openai => vec![("authorization".into(), format!("Bearer {key}"))],
    }
}

/// Models this key can use (chat models only, sorted).
pub fn list_models(s: &AgentSettings, key: &str) -> Result<Vec<String>, String> {
    let base = base_url(s);
    let url = match s.provider {
        Provider::Anthropic => format!("{base}/v1/models?limit=1000"),
        Provider::Gemini => format!("{base}/v1beta/models?pageSize=1000"),
        Provider::Openai => format!("{base}/models"),
    };
    let (status, body) = get(&url, &auth_headers(s, key))?;
    if status != 200 {
        return Err(api_error(status, &body));
    }
    let listing: Value =
        serde_json::from_str(&body).map_err(|e| format!("unexpected model list: {e}"))?;
    Ok(chat_models(s.provider, &listing))
}

/// Check the key (and, where the provider lists models, the model) without
/// spending tokens.
pub fn verify(s: &AgentSettings, key: &str) -> Result<(), String> {
    if s.model.trim().is_empty() {
        return Err("choose a model".into());
    }
    let base = base_url(s);
    match s.provider {
        Provider::Anthropic | Provider::Gemini => {
            let url = match s.provider {
                Provider::Anthropic => format!("{base}/v1/models/{}", s.model),
                _ => format!(
                    "{base}/v1beta/models/{}",
                    s.model.trim_start_matches("models/")
                ),
            };
            match get(&url, &auth_headers(s, key))? {
                (200, _) => Ok(()),
                (404, _) => Err(format!("model {} isn't available to this key", s.model)),
                (status, body) => Err(api_error(status, &body)),
            }
        }
        Provider::Openai => match list_models(s, key) {
            Ok(models) if !models.is_empty() && !models.iter().any(|m| m == &s.model) => {
                let close: Vec<&String> = models
                    .iter()
                    .filter(|m| m.to_lowercase().contains(&s.model.to_lowercase()))
                    .take(5)
                    .collect();
                Err(format!(
                    "model {} isn't offered by {base}{}",
                    s.model,
                    if close.is_empty() {
                        String::new()
                    } else {
                        format!(" (did you mean {close:?}?)")
                    }
                ))
            }
            Ok(_) => Ok(()),
            // Some compatible servers have no model list; accept and let the first question tell.
            Err(e) if e.starts_with("not found") => Ok(()),
            Err(e) => Err(e),
        },
    }
}

/// Turn a CV file into Markdown text. Text files are read directly; PDFs are
/// transcribed by the model (Claude or Gemini; needs the API key).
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
            let key = key.ok_or(
                "a PDF CV needs the API key to be read; set the key first, or use a .txt/.md CV",
            )?;
            let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
            transcribe_pdf(settings, key, &bytes)
        }
        other => Err(format!(
            "unsupported CV format .{other}: use PDF, .txt or .md (export Word documents as PDF)"
        )),
    }
}

const TRANSCRIBE: &str = "Transcribe this CV/résumé into clean Markdown. Keep every fact (names, companies, titles, dates, skills, education, projects, numbers). Output only the transcription.";

fn transcribe_pdf(s: &AgentSettings, key: &str, pdf: &[u8]) -> Result<String, String> {
    let base = base_url(s);
    let (url, body) = match s.provider {
        Provider::Anthropic => (
            format!("{base}/v1/messages"),
            json!({"model": s.model, "max_tokens": 16000, "messages": [{"role": "user", "content": [
                {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": base64(pdf)}},
                {"type": "text", "text": TRANSCRIBE}
            ]}]}),
        ),
        Provider::Gemini => (
            format!("{base}/v1beta/models/{}:generateContent", s.model.trim_start_matches("models/")),
            json!({"contents": [{"role": "user", "parts": [
                {"inline_data": {"mime_type": "application/pdf", "data": base64(pdf)}},
                {"text": TRANSCRIBE}
            ]}]}),
        ),
        Provider::Openai => return Err("this provider can't read PDFs here; save your CV as .txt/.md or paste the text into the form".into()),
    };
    let headers: Vec<(String, String)> = auth_headers(s, key)
        .into_iter()
        .chain([("content-type".to_owned(), "application/json".to_owned())])
        .collect();
    let req = headers.iter().fold(http().post(&url), |r, (k, v)| {
        r.header(k.as_str(), v.as_str())
    });
    let resp = req
        .send_json(&body)
        .map_err(|e| format!("could not reach the API: {e}"))?;
    let status = resp.status().as_u16();
    let text = resp
        .into_body()
        .read_to_string()
        .map_err(|e| e.to_string())?;
    if status != 200 {
        return Err(api_error(status, &text));
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let out: String = match s.provider {
        Provider::Anthropic if v["stop_reason"] == "refusal" => {
            return Err("the model declined to read this document".into())
        }
        Provider::Anthropic => v["content"]
            .as_array()
            .map(|b| {
                b.iter()
                    .filter(|x| x["type"] == "text")
                    .filter_map(|x| x["text"].as_str())
                    .collect()
            })
            .unwrap_or_default(),
        _ => v["candidates"][0]["content"]["parts"]
            .as_array()
            .map(|p| {
                p.iter()
                    .filter(|x| x["thought"] != true)
                    .filter_map(|x| x["text"].as_str())
                    .collect()
            })
            .unwrap_or_default(),
    };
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

/// Send the request, retrying overloads / rate limits before any text arrives.
fn open_stream(p: &Prepared) -> Result<Box<dyn std::io::Read + Send>, String> {
    let mut last = String::new();
    for attempt in 0..4u64 {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(1500 * attempt));
        }
        let req = p.headers.iter().fold(http().post(&p.url), |r, (k, v)| {
            r.header(k.as_str(), v.as_str())
        });
        match req.send_json(&p.body) {
            Err(e) => last = format!("could not reach the API: {e}"),
            Ok(resp) => {
                let status = resp.status().as_u16();
                if status == 200 {
                    return Ok(Box::new(resp.into_body().into_reader()));
                }
                let text = resp.into_body().read_to_string().unwrap_or_default();
                last = api_error(status, &text);
                if !retryable(status) {
                    return Err(last);
                }
            }
        }
        crate::log::line(format!(
            "agent: attempt {} failed ({last}); retrying",
            attempt + 1
        ));
    }
    Err(last)
}

/// Answer one question, streaming it back. `Ok(None)` = skipped.
fn answer(
    service: &Service,
    dir: &Path,
    s: &AgentSettings,
    history: &[Turn],
    record: &Record,
) -> Result<Option<Turn>, String> {
    let key = match load_key(dir, s) {
        Some(k) => k,
        None if !key_required(s) => String::new(),
        None => return Err(format!("no API key for {} on the helper computer — add it with `bluestream-cli profile` or `bluestream-cli setup` there", s.provider.id())),
    };
    if s.model.trim().is_empty() {
        return Err(
            "no model chosen — pick one with `bluestream-cli profile` or `bluestream-cli setup`"
                .into(),
        );
    }
    let question = record.message.content.as_str().to_owned();
    let p = prepare(
        s,
        &key,
        &load_instructions(dir),
        &kb::load(dir),
        history,
        &question,
    );
    let reader = BufReader::new(open_stream(&p)?);
    let mut gate = Gate::default();
    let mut stream: Option<MessageId> = None;
    let mut full = String::new();
    let mut stop = String::new();
    for line in reader.lines() {
        let line = line.map_err(|e| format!("stream interrupted: {e}"))?;
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        for event in parse_sse_data(s.provider, data.trim()) {
            match event {
                SseEvent::Text(t) => {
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
                SseEvent::Stop(r) => stop = r,
                SseEvent::Error(e) => return Err(format!("API stream error: {e}")),
            }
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

    fn hist() -> Vec<Turn> {
        vec![
            Turn {
                question: "q1".into(),
                answer: "a1".into(),
            },
            Turn {
                question: "q2".into(),
                answer: "a2".into(),
            },
        ]
    }

    fn header<'a>(p: &'a Prepared, k: &str) -> Option<&'a str> {
        p.headers
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn anthropic_request() {
        let s = AgentSettings {
            history_turns: 1,
            ..AgentSettings::default()
        };
        let p = prepare(&s, "k", "INSTR", "KB", &hist(), "q3");
        assert_eq!(p.url, "https://api.anthropic.com/v1/messages");
        let b = &p.body;
        assert_eq!(b["model"], "claude-opus-5-5");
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
        assert_eq!(
            (
                msgs.len(),
                msgs[0]["content"].as_str(),
                msgs[2]["content"].as_str()
            ),
            (3, Some("q2"), Some("q3"))
        );
        assert_eq!(header(&p, "x-api-key"), Some("k"));
        assert_eq!(header(&p, "anthropic-beta"), Some(FALLBACK_BETA));
        let haiku = prepare(
            &AgentSettings {
                model: "claude-haiku-5-5".into(),
                ..s
            },
            "k",
            "i",
            "k",
            &[],
            "q",
        );
        assert!(
            haiku.body.get("fallbacks").is_none() && header(&haiku, "anthropic-beta").is_none()
        );
    }

    #[test]
    fn gemini_request() {
        let s = AgentSettings {
            provider: Provider::Gemini,
            model: "gemini-3.1-flash-lite".into(),
            ..AgentSettings::default()
        };
        let p = prepare(&s, "gk", "INSTR", "KB", &hist(), "q3");
        assert_eq!(p.url, "https://generativelanguage.googleapis.com/v1beta/models/gemini-3.1-flash-lite:streamGenerateContent?alt=sse");
        assert_eq!(header(&p, "x-goog-api-key"), Some("gk"));
        assert!(p.body["systemInstruction"]["parts"][0]["text"]
            .as_str()
            .unwrap()
            .contains("KB"));
        let c = p.body["contents"].as_array().unwrap();
        assert_eq!(c.len(), 5);
        assert_eq!(c[1]["role"], "model");
        assert_eq!(
            p.body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "low"
        );
        let old = prepare(
            &AgentSettings {
                model: "gemma-4-31b-it".into(),
                ..s
            },
            "gk",
            "i",
            "k",
            &[],
            "q",
        );
        assert!(
            old.body["generationConfig"].get("thinkingConfig").is_none(),
            "only Gemini 3+ takes thinkingLevel"
        );
    }

    #[test]
    fn openai_compatible_request() {
        let s = AgentSettings {
            provider: Provider::Openai,
            model: "qwen-plus".into(),
            base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/".into(),
            ..AgentSettings::default()
        };
        let p = prepare(&s, "qk", "INSTR", "KB", &hist(), "q3");
        assert_eq!(
            p.url,
            "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions"
        );
        assert_eq!(header(&p, "authorization"), Some("Bearer qk"));
        let m = p.body["messages"].as_array().unwrap();
        assert_eq!(m[0]["role"], "system");
        assert_eq!(m.last().unwrap()["content"], "q3");
        let local = AgentSettings {
            base_url: "http://localhost:11434/v1".into(),
            model: "llama3".into(),
            ..s.clone()
        };
        assert!(!key_required(&local));
        assert!(header(&prepare(&local, "", "i", "k", &[], "q"), "authorization").is_none());
        assert_eq!(key_id(&s), "openai:dashscope-intl.aliyuncs.com");
        assert_eq!(key_id(&AgentSettings::default()), "anthropic");
    }

    #[test]
    fn stream_parsing_per_provider() {
        use Provider::*;
        assert_eq!(
            parse_sse_data(
                Anthropic,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}"#
            ),
            vec![SseEvent::Text("Hi".into())]
        );
        assert_eq!(
            parse_sse_data(
                Anthropic,
                r#"{"type":"message_delta","delta":{"stop_reason":"refusal"}}"#
            ),
            vec![SseEvent::Stop("refusal".into())]
        );
        assert_eq!(
            parse_sse_data(
                Gemini,
                r#"{"candidates":[{"content":{"parts":[{"text":"plan","thought":true},{"text":"TCP is"}],"role":"model"}}]}"#
            ),
            vec![SseEvent::Text("TCP is".into())],
            "thinking parts are hidden"
        );
        assert_eq!(
            parse_sse_data(
                Gemini,
                r#"{"candidates":[{"content":{"parts":[{"text":""}]},"finishReason":"STOP"}]}"#
            ),
            vec![SseEvent::Stop("end".into())]
        );
        assert_eq!(
            parse_sse_data(Gemini, r#"{"candidates":[{"finishReason":"SAFETY"}]}"#),
            vec![SseEvent::Stop("refusal".into())]
        );
        assert_eq!(
            parse_sse_data(
                Openai,
                r#"{"choices":[{"delta":{"content":"Yo"},"finish_reason":null}]}"#
            ),
            vec![SseEvent::Text("Yo".into())]
        );
        assert_eq!(
            parse_sse_data(
                Openai,
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#
            ),
            vec![SseEvent::Stop("end".into())]
        );
        assert!(parse_sse_data(Openai, "[DONE]").is_empty());
        assert_eq!(
            parse_sse_data(Gemini, r#"{"error":{"code":503,"message":"overloaded"}}"#),
            vec![SseEvent::Error("overloaded".into())]
        );
    }

    #[test]
    fn model_lists_are_filtered() {
        let g = json!({"models": [
            {"name": "models/gemini-3.1-flash-lite", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/gemini-3.8-flash-tts", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/text-embedding", "supportedGenerationMethods": ["embedContent"]}
        ]});
        assert_eq!(
            chat_models(Provider::Gemini, &g),
            vec!["gemini-3.1-flash-lite"]
        );
        let o =
            json!({"data": [{"id": "qwen-plus"}, {"id": "text-embedding-v3"}, {"id": "qwen-max"}]});
        assert_eq!(
            chat_models(Provider::Openai, &o),
            vec!["qwen-max", "qwen-plus"]
        );
    }

    #[test]
    fn misc_pure_helpers() {
        assert!(
            gemini_thinking_level("gemini-3.1-flash-lite")
                && gemini_thinking_level("gemini-flash-latest")
        );
        assert!(
            !gemini_thinking_level("gemini-2.5-flash") && !gemini_thinking_level("gemma-4-31b-it")
        );
        assert!(retryable(503) && retryable(429) && !retryable(401) && !retryable(404));
        assert_eq!(Provider::parse("Google"), Some(Provider::Gemini));
        assert_eq!(
            preset_for("qwen").map(|p| p.base_url),
            Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1")
        );
        assert_eq!(
            preset_for("gemini").map(|p| p.provider),
            Some(Provider::Gemini)
        );
        assert!(preset_for("nope").is_none());
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(mask_key("sk-ant-api03-abcdefghijklmnop"), "sk-ant-…mnop");
        let old: AgentSettings = serde_json::from_str(
            r#"{"enabled":true,"model":"claude-opus-5-5","api_base":"http://x"}"#,
        )
        .unwrap();
        assert_eq!(
            (old.provider, old.base_url.as_str()),
            (Provider::Anthropic, "http://x"),
            "older configs still load"
        );
    }

    #[test]
    fn gate_holds_skip_and_releases_answers() {
        let (g, out) = gate_feed(Gate::default(), "[SK");
        assert!(out.is_empty());
        let (g, out) = gate_feed(g, "IP]");
        assert!(out.is_empty() && gate_skipped(&g));
        let (g, _) = gate_feed(Gate::default(), " ");
        let (g, out) = gate_feed(g, "Yeah, ");
        assert_eq!(out, "Yeah, ");
        let (_, out) = gate_feed(g, "[SKIP] is fine later");
        assert_eq!(out, "[SKIP] is fine later");
    }

    #[test]
    fn keys_are_stored_per_provider_and_endpoint() {
        let dir = std::env::temp_dir().join(format!("bs-keys-{}", std::process::id()));
        let gem = AgentSettings {
            provider: Provider::Gemini,
            ..AgentSettings::default()
        };
        let qwen = AgentSettings {
            provider: Provider::Openai,
            base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1".into(),
            ..AgentSettings::default()
        };
        save_key(&dir, &gem, "g-key").unwrap();
        save_key(&dir, &qwen, "q-key").unwrap();
        if std::env::var("BLUESTREAM_API_KEY").is_err()
            && std::env::var("GEMINI_API_KEY").is_err()
            && std::env::var("GOOGLE_API_KEY").is_err()
            && std::env::var("OPENAI_API_KEY").is_err()
        {
            assert_eq!(load_key(&dir, &gem).as_deref(), Some("g-key"));
            assert_eq!(load_key(&dir, &qwen).as_deref(), Some("q-key"));
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
