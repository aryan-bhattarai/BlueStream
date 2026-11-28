//! Voice: transcribe what the call plays (the interviewer) and send it on.
//!
//! On the main computer, the audio going to your speakers/headphones is read
//! with Windows' *loopback* capture: a read-only copy of the output mix in
//! shared mode. Nothing is added to or taken from the call: no virtual
//! devices, the microphone is never opened, and the call app's audio is
//! untouched. Speech is cut into utterances (voice activity detection), each
//! is transcribed by a speech-to-text API, and the text is sent to the other
//! computer exactly like selected text, so the answering agent and the phone
//! teleprompter work as before. Audio is never stored.
//!
//! * pure: settings, utterance segmentation, WAV encoding,
//!   transcription requests/responses, transcript cleanup
//! * shell: capture thread (WASAPI loopback), worker thread, HTTP

use crate::agent::{self, AgentSettings, Provider};
use crate::config;
use crate::service::Service;
use bluestream_core::engine::{Draft, DraftKind};
use bluestream_core::ids::Content;
use bluestream_core::message::Metadata;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

/// Sample rate everything is converted to (what speech models expect).
pub const RATE: u32 = 16_000;
/// Analysis frame: 20 ms.
pub const FRAME: usize = (RATE as usize) / 50;

// ---- settings --------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceSettings {
    /// Listen to the call and send what is said.
    pub enabled: bool,
    /// `gemini` or `openai` (any OpenAI-compatible `/audio/transcriptions`:
    /// OpenAI, Groq, a local Whisper server…).
    pub provider: Provider,
    /// Endpoint; "" = the provider's default.
    pub base_url: String,
    pub model: String,
    /// Spoken language as an ISO code ("en"); "" = detect automatically.
    pub language: String,
    /// A pause this long (ms) ends a question.
    pub pause_ms: u32,
    /// Names and terms that are likely to come up (company, technologies…):
    /// helps the transcription spell them right.
    pub vocabulary: String,
    /// Output device to listen to ("" = the Windows default, following changes).
    pub device: String,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        VoiceSettings {
            enabled: false,
            provider: Provider::Gemini,
            base_url: String::new(),
            model: "gemini-3.5-flash-lite".into(),
            language: String::new(),
            pause_ms: 1000,
            vocabulary: String::new(),
            device: String::new(),
        }
    }
}

/// Ready-made speech-to-text choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SttPreset {
    pub name: &'static str,
    pub id: &'static str,
    pub provider: Provider,
    pub base_url: &'static str,
    pub model: &'static str,
}

pub const STT_PRESETS: [SttPreset; 4] = [
    SttPreset {
        name: "Google Gemini (same key as the agent)",
        id: "gemini",
        provider: Provider::Gemini,
        base_url: "",
        model: "gemini-3.5-flash-lite",
    },
    SttPreset {
        name: "Groq Whisper large-v3-turbo (very fast)",
        id: "groq",
        provider: Provider::Openai,
        base_url: "https://api.groq.com/openai/v1",
        model: "whisper-large-v3-turbo",
    },
    SttPreset {
        name: "OpenAI",
        id: "openai",
        provider: Provider::Openai,
        base_url: "https://api.openai.com/v1",
        model: "gpt-4o-transcribe",
    },
    SttPreset {
        name: "Other OpenAI-compatible (e.g. a local Whisper server)",
        id: "custom",
        provider: Provider::Openai,
        base_url: "",
        model: "whisper-1",
    },
];

/// Pure: a preset by id or name prefix.
pub fn stt_preset(name: &str) -> Option<SttPreset> {
    let n = name.trim().to_ascii_lowercase();
    STT_PRESETS
        .iter()
        .find(|p| p.id == n || p.name.to_ascii_lowercase().starts_with(&n))
        .copied()
        .filter(|_| !n.is_empty())
}

/// Pure: the agent-style settings used to find the key and endpoint.
pub fn as_agent(v: &VoiceSettings) -> AgentSettings {
    AgentSettings {
        provider: v.provider,
        base_url: v.base_url.clone(),
        model: v.model.clone(),
        ..AgentSettings::default()
    }
}

/// Pure: apply a settings patch from the API / form.
pub fn patch(v: VoiceSettings, p: &Value) -> Result<VoiceSettings, String> {
    let preset = match p.get("provider").and_then(Value::as_str) {
        Some(name) => Some(stt_preset(name).ok_or(format!(
            "unknown speech-to-text provider {name} (use gemini, groq, openai or custom)"
        ))?),
        None => None,
    };
    let provider = preset.map_or(v.provider, |x| x.provider);
    let base_url = match p.get("base_url").and_then(Value::as_str).map(str::trim) {
        Some(b) if b.is_empty() || b.starts_with("http://") || b.starts_with("https://") => {
            b.trim_end_matches('/').to_owned()
        }
        Some(b) => {
            return Err(format!(
                "the endpoint must start with http:// or https:// (got {b})"
            ))
        }
        None => preset.map_or(v.base_url.clone(), |x| x.base_url.to_owned()),
    };
    let model = match p.get("model").and_then(Value::as_str).map(str::trim) {
        Some(m) if !m.is_empty() && m.chars().all(|c| c.is_ascii_graphic()) => m.to_owned(),
        Some(m) if !m.is_empty() => return Err(format!("invalid model name {m:?}")),
        _ => preset.map_or(v.model.clone(), |x| x.model.to_owned()),
    };
    if provider == Provider::Anthropic {
        return Err("Claude has no speech-to-text; use gemini, groq or openai".into());
    }
    let pause_ms = match p.get("pause_ms").and_then(Value::as_u64) {
        Some(ms @ 300..=5000) => ms as u32,
        Some(ms) => return Err(format!("pause_ms must be between 300 and 5000, not {ms}")),
        None => v.pause_ms,
    };
    let text = |k: &str, cur: &str| {
        p.get(k)
            .and_then(Value::as_str)
            .map_or(cur.to_owned(), |s| s.trim().to_owned())
    };
    Ok(VoiceSettings {
        enabled: p
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(v.enabled),
        provider,
        base_url,
        model,
        language: text("language", &v.language),
        pause_ms,
        vocabulary: text("vocabulary", &v.vocabulary),
        device: text("device", &v.device),
    })
}

// ---- audio (pure) ------------------------------------------------------------------

/// Pure: loudness of a frame in dBFS.
pub fn dbfs(frame: &[f32]) -> f32 {
    let ms = frame.iter().map(|s| s * s).sum::<f32>() / frame.len().max(1) as f32;
    10.0 * (ms.max(1e-12)).log10()
}

/// Voice activity detection + utterance cutting, fed 20 ms frames.
#[derive(Debug, Clone, PartialEq)]
pub struct Segmenter {
    pub pause_frames: usize,
    /// Adaptive noise floor (dBFS).
    floor: f32,
    preroll: Vec<f32>,
    current: Vec<f32>,
    in_speech: bool,
    speech_run: usize,
    speech_frames: usize,
    silence_run: usize,
}

/// Shorter than this much speech = a cough or click, not a question.
const MIN_SPEECH_FRAMES: usize = 15; // 300 ms
/// Very long monologues are cut so the transcript isn't delayed forever.
const MAX_FRAMES: usize = 50 * 40; // 40 s
const PREROLL_FRAMES: usize = 15; // 300 ms
/// Never call something speech below this, however quiet the room is.
const ABS_MIN_DB: f32 = -55.0;

impl Segmenter {
    pub fn new(pause_ms: u32) -> Segmenter {
        Segmenter {
            pause_frames: (pause_ms as usize / 20).max(5),
            floor: -60.0,
            preroll: Vec::new(),
            current: Vec::new(),
            in_speech: false,
            speech_run: 0,
            speech_frames: 0,
            silence_run: 0,
        }
    }

    fn is_speech(&self, db: f32) -> bool {
        db > ABS_MIN_DB && db > self.floor + 12.0
    }

    /// Feed one 20 ms frame; returns a finished utterance (16 kHz mono) if one ended.
    pub fn feed(&mut self, frame: &[f32]) -> Option<Vec<f32>> {
        let db = dbfs(frame);
        let speech = self.is_speech(db);
        // The floor follows quiet quickly and loud slowly.
        self.floor = if db < self.floor {
            self.floor * 0.7 + db * 0.3
        } else {
            self.floor * 0.998 + db * 0.002
        };
        if !self.in_speech {
            self.preroll.extend_from_slice(frame);
            let keep = PREROLL_FRAMES * FRAME;
            if self.preroll.len() > keep {
                self.preroll.drain(..self.preroll.len() - keep);
            }
            self.speech_run = if speech { self.speech_run + 1 } else { 0 };
            if self.speech_run >= 3 {
                self.in_speech = true;
                self.current = std::mem::take(&mut self.preroll);
                self.speech_frames = self.speech_run;
                self.silence_run = 0;
            }
            return None;
        }
        self.current.extend_from_slice(frame);
        if speech {
            self.speech_frames += 1;
            self.silence_run = 0;
        } else {
            self.silence_run += 1;
        }
        if self.silence_run >= self.pause_frames || self.current.len() >= MAX_FRAMES * FRAME {
            return self.finish();
        }
        None
    }

    /// Time passed with no audio at all (loopback delivers nothing while the
    /// output is silent): counts as silence.
    pub fn idle(&mut self, frames: usize) -> Option<Vec<f32>> {
        let silent = vec![0.0f32; FRAME];
        (0..frames).find_map(|_| self.feed(&silent))
    }

    fn finish(&mut self) -> Option<Vec<f32>> {
        self.in_speech = false;
        self.speech_run = 0;
        let audio = std::mem::take(&mut self.current);
        let enough = self.speech_frames >= MIN_SPEECH_FRAMES;
        self.speech_frames = 0;
        self.silence_run = 0;
        // Trim the trailing pause (keep 200 ms).
        let trailing = self.pause_frames.saturating_sub(10) * FRAME;
        let end = audio.len().saturating_sub(trailing).max(1);
        enough.then(|| audio[..end].to_vec())
    }
}

/// Pure: 16-bit PCM WAV, peak-normalised (quiet calls transcribe better).
pub fn wav(samples: &[f32]) -> Vec<u8> {
    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let gain = if peak > 1e-4 {
        (0.9 / peak).min(30.0)
    } else {
        1.0
    };
    let data: Vec<u8> = samples
        .iter()
        .map(|s| ((s * gain).clamp(-1.0, 1.0) * 32767.0) as i16)
        .flat_map(i16::to_le_bytes)
        .collect();
    let mut out = Vec::with_capacity(44 + data.len());
    let len = data.len() as u32;
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&data);
    out
}

// ---- transcription (pure) ------------------------------------------------------------

/// What the transcriber is asked to do (Gemini).
pub fn gemini_prompt(v: &VoiceSettings, previous: &str) -> String {
    let mut p = String::from(
        "Transcribe the speech in this audio exactly, word for word, in the language spoken. It is a person speaking in a job interview or meeting. \
         Output only the transcript as plain text: no labels, no timestamps, no speaker names, no descriptions of sounds, no translation, no corrections of what was said. \
         Use normal punctuation. If there is no intelligible speech, output nothing.",
    );
    if !v.language.is_empty() {
        p.push_str(&format!(" The language is most likely '{}'.", v.language));
    }
    if !v.vocabulary.trim().is_empty() {
        p.push_str(&format!(
            " Words that may come up (spell them like this): {}.",
            v.vocabulary.trim()
        ));
    }
    if !previous.trim().is_empty() {
        p.push_str(&format!(
            " For context only, do not repeat it: the previous thing said was \"{}\".",
            previous.trim()
        ));
    }
    p
}

/// An HTTP request ready to send.
#[derive(Debug, Clone, PartialEq)]
pub struct SttRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Pure: the transcription request for one utterance.
pub fn stt_request(v: &VoiceSettings, key: &str, wav_bytes: &[u8], previous: &str) -> SttRequest {
    let base = agent::base_url(&as_agent(v));
    match v.provider {
        Provider::Gemini => {
            let model = v.model.trim_start_matches("models/");
            let mut config = json!({"temperature": 0, "maxOutputTokens": 2048});
            if agent::gemini_thinking_level(model) {
                config["thinkingConfig"] = json!({"thinkingLevel": "low"});
            }
            let body = json!({
                "contents": [{"role": "user", "parts": [
                    {"inline_data": {"mime_type": "audio/wav", "data": agent::base64(wav_bytes)}},
                    {"text": gemini_prompt(v, previous)}
                ]}],
                "generationConfig": config,
            });
            SttRequest {
                url: format!("{base}/v1beta/models/{model}:generateContent"),
                headers: vec![
                    ("x-goog-api-key".into(), key.into()),
                    ("content-type".into(), "application/json".into()),
                ],
                body: serde_json::to_vec(&body).unwrap_or_default(),
            }
        }
        _ => {
            let boundary = "bluestream-audio-7d1f3c";
            let mut fields: Vec<(&str, String)> = vec![
                ("model", v.model.clone()),
                ("response_format", "json".into()),
                ("temperature", "0".into()),
            ];
            if !v.language.is_empty() {
                fields.push(("language", v.language.clone()));
            }
            let hint = [v.vocabulary.trim(), previous.trim()]
                .iter()
                .filter(|s| !s.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join(". ");
            if !hint.is_empty() {
                fields.push(("prompt", hint.chars().take(800).collect()));
            }
            let mut body = Vec::new();
            for (k, val) in fields {
                body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{val}\r\n").as_bytes());
            }
            body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes());
            body.extend_from_slice(wav_bytes);
            body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
            let mut headers = vec![(
                "content-type".to_owned(),
                format!("multipart/form-data; boundary={boundary}"),
            )];
            if !key.is_empty() {
                headers.push(("authorization".into(), format!("Bearer {key}")));
            }
            SttRequest {
                url: format!("{base}/audio/transcriptions"),
                headers,
                body,
            }
        }
    }
}

/// Pure: the transcript from a provider's response.
pub fn parse_transcript(provider: Provider, v: &Value) -> String {
    match provider {
        Provider::Gemini => v["candidates"][0]["content"]["parts"]
            .as_array()
            .map(|p| {
                p.iter()
                    .filter(|x| x["thought"] != true)
                    .filter_map(|x| x["text"].as_str())
                    .collect::<String>()
            })
            .unwrap_or_default(),
        _ => v["text"].as_str().unwrap_or_default().to_owned(),
    }
}

/// Pure: tidy a transcript; `None` = nothing worth sending (empty, a sound
/// description, or a well-known speech-model hallucination on near-silence).
pub fn clean(raw: &str) -> Option<String> {
    let t = raw.trim().trim_matches('"').trim();
    let t = t
        .strip_prefix("Transcript:")
        .or_else(|| t.strip_prefix("Transcription:"))
        .unwrap_or(t)
        .trim();
    let squashed: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = squashed.to_ascii_lowercase();
    let bare = lower.trim_matches(|c: char| !c.is_alphanumeric());
    let noise = [
        "",
        "you",
        "thank you",
        "thanks",
        "thank you for watching",
        "thanks for watching",
        "bye",
        "silence",
        "no speech",
        "inaudible",
        "music",
        "applause",
        "laughter",
        "no intelligible speech",
        "subtitles by the amara.org community",
    ];
    let described = (squashed.starts_with('[') && squashed.ends_with(']'))
        || (squashed.starts_with('(') && squashed.ends_with(')'));
    (!noise.contains(&bare) && !described && bare.chars().any(char::is_alphanumeric))
        .then_some(squashed)
}

// ---- shell: status -------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Status {
    pub listening: bool,
    pub device: String,
    pub error: Option<String>,
    pub sent: u64,
    pub last_text: String,
    pub last_ms: u64,
    /// Input level of the last frame (dBFS), for a meter.
    pub level_db: f32,
}

fn status() -> &'static Mutex<Status> {
    static S: OnceLock<Mutex<Status>> = OnceLock::new();
    S.get_or_init(|| {
        Mutex::new(Status {
            level_db: -100.0,
            ..Status::default()
        })
    })
}

pub fn current_status() -> Status {
    status().lock().map(|s| s.clone()).unwrap_or_default()
}

fn set_status(f: impl FnOnce(&mut Status)) {
    if let Ok(mut s) = status().lock() {
        f(&mut s);
    }
}

/// Voice settings + live status, for the API / UIs (no key).
pub fn view(dir: &Path) -> Value {
    let v = config::load(dir).voice;
    let key = agent::load_key(dir, &as_agent(&v));
    json!({
        "settings": v,
        "base_url": agent::base_url(&as_agent(&v)),
        "key_set": key.is_some(),
        "key": agent::mask_key(key.as_deref().unwrap_or("")),
        "supported": cfg!(windows),
        "status": current_status(),
        "presets": STT_PRESETS.iter().map(|p| json!({"id": p.id, "name": p.name, "model": p.model})).collect::<Vec<_>>(),
    })
}

/// Save new voice settings (and a key, saved per provider like the agent's).
pub fn update(dir: &Path, p: &Value) -> Result<Value, String> {
    let cfg = config::load(dir);
    let v = patch(cfg.voice.clone(), p)?;
    if let Some(key) = p
        .get("api_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|k| !k.is_empty())
    {
        agent::save_key(dir, &as_agent(&v), key)?;
    }
    if v.enabled
        && agent::load_key(dir, &as_agent(&v)).is_none()
        && agent::key_required(&as_agent(&v))
    {
        return Err(format!(
            "no API key for {} speech-to-text yet: add one with --voice-key or the api_key field",
            v.provider.id()
        ));
    }
    config::save(dir, &config::Config { voice: v, ..cfg })?;
    Ok(view(dir))
}

/// Routes under `/v1/voice`.
pub fn handle(dir: &Path, method: &str, segments: &[&str], body: &[u8]) -> Option<(u16, Value)> {
    let parsed = || {
        serde_json::from_slice::<Value>(if body.is_empty() { b"{}" } else { body })
            .map_err(|e| e.to_string())
    };
    let r = match (method, segments) {
        ("GET", ["v1", "voice"]) => Ok(view(dir)),
        ("POST", ["v1", "voice"]) => parsed().and_then(|b| update(dir, &b)),
        ("GET", ["v1", "voice", "devices"]) => devices().map(|d| json!({"devices": d})),
        _ => return None,
    };
    Some(r.map_or_else(
        |e| (400, json!({"error": {"code": "rejected", "message": e}})),
        |v| (200, v),
    ))
}

// ---- shell: transcription --------------------------------------------------------------

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into()
}

/// Transcribe one utterance (retries overloads twice).
pub fn transcribe(
    v: &VoiceSettings,
    key: &str,
    audio: &[f32],
    previous: &str,
) -> Result<Option<String>, String> {
    let req = stt_request(v, key, &wav(audio), previous);
    let mut last = String::new();
    for attempt in 0..3u64 {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(800 * attempt));
        }
        let r = req
            .headers
            .iter()
            .fold(http().post(&req.url), |r, (k, val)| {
                r.header(k.as_str(), val.as_str())
            });
        match r.send(&req.body[..]) {
            Err(e) => last = format!("could not reach the speech-to-text API: {e}"),
            Ok(resp) => {
                let status = resp.status().as_u16();
                let text = resp.into_body().read_to_string().unwrap_or_default();
                if status == 200 {
                    let v2: Value = serde_json::from_str(&text)
                        .map_err(|e| format!("unexpected response: {e}"))?;
                    return Ok(clean(&parse_transcript(v.provider, &v2)));
                }
                let msg = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|j| j["error"]["message"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| text.chars().take(200).collect());
                last = format!("speech-to-text error {status}: {msg}");
                if !agent::retryable(status) {
                    return Err(last);
                }
            }
        }
    }
    Err(last)
}

// ---- shell: capture ------------------------------------------------------------------

/// Output devices that can be listened to.
#[cfg(windows)]
pub fn devices() -> Result<Vec<String>, String> {
    let _ = wasapi::initialize_mta();
    let list =
        wasapi::DeviceCollection::new(&wasapi::Direction::Render).map_err(|e| e.to_string())?;
    Ok((&list)
        .into_iter()
        .filter_map(Result::ok)
        .filter_map(|d| d.get_friendlyname().ok())
        .collect())
}

#[cfg(not(windows))]
pub fn devices() -> Result<Vec<String>, String> {
    Err("listening to calls is available on Windows for now".into())
}

/// Pure: mix several streams sample by sample (the shorter ones count as silence).
pub fn mix(streams: &[Vec<f32>]) -> Vec<f32> {
    match streams {
        [] => Vec::new(),
        [one] => one.clone(),
        _ => {
            let n = streams.iter().map(Vec::len).max().unwrap_or(0);
            (0..n)
                .map(|i| {
                    streams
                        .iter()
                        .filter_map(|s| s.get(i))
                        .sum::<f32>()
                        .clamp(-1.0, 1.0)
                })
                .collect()
        }
    }
}

/// Mono 16 kHz audio chunks from output devices (loopback), until `stop` is set.
/// Returns the name of what it's listening to.
///
/// With no device chosen it follows Windows' default output, and also its default output for
/// calls when that is a different device: some Bluetooth earbuds switch to a separate
/// "Headset (Hands-Free)" output while a call uses their microphone.
#[cfg(windows)]
pub fn capture(
    device: &str,
    tx: Sender<Vec<f32>>,
    stop: Arc<AtomicBool>,
) -> Result<String, String> {
    use std::collections::VecDeque;
    use wasapi::{Device, DeviceCollection, Direction, Role, SampleType, StreamMode, WaveFormat};
    struct Tap {
        name: String,
        client: wasapi::AudioClient,
        capture: wasapi::AudioCaptureClient,
        bytes: VecDeque<u8>,
    }
    let (ready_tx, ready_rx) = channel::<Result<String, String>>();
    let wanted = device.to_owned();
    thread::spawn(move || {
        let _ = wasapi::initialize_mta();
        // The devices to listen to.
        let targets = |name: &str| -> Vec<Device> {
            if name.is_empty() {
                let mut out: Vec<Device> = Vec::new();
                for role in [Role::Console, Role::Communications] {
                    if let Ok(d) = wasapi::get_default_device_for_role(&Direction::Render, &role) {
                        let id = d.get_id().unwrap_or_default();
                        if !out.iter().any(|o| o.get_id().unwrap_or_default() == id) {
                            out.push(d);
                        }
                    }
                }
                out
            } else {
                DeviceCollection::new(&Direction::Render)
                    .ok()
                    .and_then(|list| {
                        (&list)
                            .into_iter()
                            .filter_map(Result::ok)
                            .find(|d| d.get_friendlyname().is_ok_and(|n| n == name))
                    })
                    .into_iter()
                    .collect()
            }
        };
        let ids = |devs: &[Device]| -> Vec<String> {
            devs.iter()
                .map(|d| d.get_id().unwrap_or_default())
                .collect()
        };
        let open = |dev: &Device| -> Result<Tap, String> {
            let name = dev.get_friendlyname().unwrap_or_else(|_| "speakers".into());
            let mut client = dev.get_iaudioclient().map_err(|e| e.to_string())?;
            // Ask Windows for 16 kHz mono float: its own high-quality resampler does the work.
            let format = WaveFormat::new(32, 32, &SampleType::Float, RATE as usize, 1, None);
            let mode = StreamMode::PollingShared {
                autoconvert: true,
                buffer_duration_hns: 2_000_000,
            };
            // A capture stream on a render device = shared-mode loopback (read-only).
            client
                .initialize_client(&format, &Direction::Capture, &mode)
                .map_err(|e| e.to_string())?;
            let capture = client.get_audiocaptureclient().map_err(|e| e.to_string())?;
            client.start_stream().map_err(|e| e.to_string())?;
            Ok(Tap {
                name,
                client,
                capture,
                bytes: VecDeque::new(),
            })
        };
        let devices = targets(&wanted);
        let started = ids(&devices);
        let mut taps: Vec<Tap> = Vec::new();
        let mut first_err = None;
        for d in &devices {
            match open(d) {
                Ok(t) => taps.push(t),
                Err(e) => {
                    crate::log::line(format!("voice: can't listen to an output: {e}"));
                    first_err.get_or_insert(e);
                }
            }
        }
        if taps.is_empty() {
            let _ = ready_tx.send(Err(first_err.unwrap_or_else(|| {
                if wanted.is_empty() {
                    "no speakers/headphones found".to_owned()
                } else {
                    format!("output device {wanted:?} not found")
                }
            })));
            return;
        }
        let names: Vec<&str> = taps.iter().map(|t| t.name.as_str()).collect();
        let _ = ready_tx.send(Ok(names.join(" + ")));
        let follow_default = wanted.is_empty();
        let mut checked = Instant::now();
        'outer: while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(20));
            let mut chunks: Vec<Vec<f32>> = Vec::with_capacity(taps.len());
            for tap in &mut taps {
                loop {
                    match tap.capture.get_next_packet_size() {
                        Ok(Some(0)) | Ok(None) => break,
                        Ok(Some(_)) => {}
                        Err(e) => {
                            crate::log::line(format!("voice: capture error on {}: {e}", tap.name));
                            break 'outer; // restart on whatever is current
                        }
                    }
                    let before = tap.bytes.len();
                    match tap.capture.read_from_device_to_deque(&mut tap.bytes) {
                        Ok(info) if info.flags.silent => {
                            // The buffer's contents are undefined when flagged silent.
                            let n = tap.bytes.len() - before;
                            tap.bytes.truncate(before);
                            tap.bytes.extend(std::iter::repeat_n(0u8, n));
                        }
                        Ok(_) => {}
                        Err(e) => {
                            crate::log::line(format!("voice: capture error on {}: {e}", tap.name));
                            break 'outer;
                        }
                    }
                }
                let whole = tap.bytes.len() / 4 * 4;
                let raw: Vec<u8> = tap.bytes.drain(..whole).collect();
                chunks.push(
                    raw.chunks_exact(4)
                        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                        .collect(),
                );
            }
            let mixed = mix(&chunks);
            if !mixed.is_empty() && tx.send(mixed).is_err() {
                break;
            }
            // Headphones plugged in / default changed: stop so we restart on the new ones.
            if follow_default && checked.elapsed() > Duration::from_secs(3) {
                checked = Instant::now();
                if ids(&targets("")) != started {
                    break;
                }
            }
        }
        for tap in &taps {
            let _ = tap.client.stop_stream();
        }
    });
    ready_rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "the audio device did not start".to_owned())?
}

#[cfg(not(windows))]
pub fn capture(
    _device: &str,
    _tx: Sender<Vec<f32>>,
    _stop: Arc<AtomicBool>,
) -> Result<String, String> {
    Err("listening to calls is available on Windows for now".into())
}

/// Cut a stream of 16 kHz chunks into utterances. Calls `on_utterance` for
/// each; returns when the channel closes.
pub fn segment(rx: &Receiver<Vec<f32>>, pause_ms: u32, mut on_utterance: impl FnMut(Vec<f32>)) {
    let mut seg = Segmenter::new(pause_ms);
    let mut buf: Vec<f32> = Vec::new();
    let mut last_audio = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => {
                last_audio = Instant::now();
                buf.extend_from_slice(&chunk);
                let whole = buf.len() / FRAME * FRAME;
                let frames: Vec<f32> = buf.drain(..whole).collect();
                for f in frames.chunks(FRAME) {
                    set_status(|s| s.level_db = dbfs(f));
                    if let Some(u) = seg.feed(f) {
                        on_utterance(u);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                // No packets = the output is silent.
                let idle_ms = last_audio.elapsed().as_millis() as usize;
                if idle_ms >= 100 {
                    set_status(|s| s.level_db = -100.0);
                    if let Some(u) = seg.idle(idle_ms / 20) {
                        on_utterance(u);
                    }
                    last_audio = Instant::now();
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

// ---- shell: the worker ---------------------------------------------------------------

fn send(service: &Service, text: &str) -> Result<(), String> {
    let metadata: Metadata = [("source".to_owned(), "voice".to_owned())]
        .into_iter()
        .collect();
    let content = Content::parse(text.to_owned()).map_err(|e| e.to_string())?;
    service
        .submit(Draft {
            kind: DraftKind::Request {
                conversation_id: None,
            },
            content,
            metadata,
        })
        .map(|_| ())
}

/// Listen while `voice.enabled` is on (re-read from disk), sending each
/// transcribed utterance to the other computer.
pub fn start(service: Service, dir: PathBuf) {
    thread::spawn(move || loop {
        let v = config::load(&dir).voice;
        if !v.enabled {
            set_status(|s| {
                s.listening = false;
                s.error = None;
            });
            thread::sleep(Duration::from_millis(700));
            continue;
        }
        if let Err(e) = run_session(&service, &dir, &v) {
            crate::log::line(format!("voice: {e}"));
            set_status(|s| {
                s.listening = false;
                s.error = Some(e);
            });
            thread::sleep(Duration::from_secs(3));
        }
    });
}

/// One listening session; returns when voice is switched off, settings change
/// or the device goes away.
fn run_session(service: &Service, dir: &Path, v: &VoiceSettings) -> Result<(), String> {
    let key = agent::load_key(dir, &as_agent(v));
    if key.is_none() && agent::key_required(&as_agent(v)) {
        return Err(format!("no API key for {} speech-to-text — run `bluestream-cli setup` or `bluestream-cli voice --key …`", v.provider.id()));
    }
    let key = key.unwrap_or_default();
    let (tx, rx) = channel::<Vec<f32>>();
    let stop = Arc::new(AtomicBool::new(false));
    let device = capture(&v.device, tx, Arc::clone(&stop))?;
    set_status(|s| {
        s.listening = true;
        s.device = device.clone();
        s.error = None;
    });
    crate::log::line(format!("voice: listening to {device}"));
    // Settings watcher: stop when switched off or changed.
    {
        let dir = dir.to_path_buf();
        let stop = Arc::clone(&stop);
        let started = v.clone();
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(500));
                if config::load(&dir).voice != started {
                    stop.store(true, Ordering::Relaxed);
                }
            }
        });
    }
    // Transcribe on another thread so listening never pauses.
    let (utt_tx, utt_rx) = channel::<Vec<f32>>();
    let worker = {
        let service = service.clone();
        let v = v.clone();
        thread::spawn(move || {
            let mut previous = String::new();
            for audio in utt_rx {
                let secs = audio.len() as f32 / RATE as f32;
                match transcribe(&v, &key, &audio, &previous) {
                    Ok(Some(text)) => {
                        crate::log::line(format!(
                            "voice: {secs:.1}s of speech → {} chars",
                            text.len()
                        ));
                        match send(&service, &text) {
                            Ok(()) => set_status(|s| {
                                s.sent += 1;
                                s.last_text = text.clone();
                                s.last_ms = crate::service::now().0;
                                s.error = None;
                            }),
                            Err(e) => set_status(|s| s.error = Some(e)),
                        }
                        previous = text;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        crate::log::line(format!("voice: {e}"));
                        set_status(|s| s.error = Some(e));
                    }
                }
            }
        })
    };
    segment(&rx, v.pause_ms, |u| {
        let _ = utt_tx.send(u);
    });
    drop(utt_tx);
    let _ = worker.join();
    stop.store(true, Ordering::Relaxed);
    set_status(|s| s.listening = false);
    Ok(())
}

/// `bluestream-cli voice test`: listen here for `secs` and print transcripts
/// (nothing is sent).
pub fn test(dir: &Path, secs: u64, mut out: impl FnMut(String)) -> Result<(), String> {
    let v = config::load(dir).voice;
    let key = agent::load_key(dir, &as_agent(&v)).unwrap_or_default();
    if key.is_empty() && agent::key_required(&as_agent(&v)) {
        return Err(format!(
            "no API key for {} speech-to-text yet",
            v.provider.id()
        ));
    }
    let (tx, rx) = channel::<Vec<f32>>();
    let stop = Arc::new(AtomicBool::new(false));
    let device = capture(&v.device, tx, Arc::clone(&stop))?;
    out(format!(
        "Listening to {device} for {secs} s (play something with speech)…"
    ));
    {
        let stop = Arc::clone(&stop);
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(secs));
            stop.store(true, Ordering::Relaxed);
        });
    }
    let mut previous = String::new();
    segment(&rx, v.pause_ms, |audio| {
        let t0 = Instant::now();
        match transcribe(&v, &key, &audio, &previous) {
            Ok(Some(t)) => {
                out(format!(
                    "[{:.1}s speech, transcribed in {} ms] {t}",
                    audio.len() as f32 / RATE as f32,
                    t0.elapsed().as_millis()
                ));
                previous = t;
            }
            Ok(None) => out("(no speech)".into()),
            Err(e) => out(format!("error: {e}")),
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixing_two_outputs() {
        // One output: passed through untouched.
        assert_eq!(mix(&[vec![0.1, -0.2]]), vec![0.1, -0.2]);
        // Two: summed; the shorter one counts as silence; never past full scale.
        assert_eq!(
            mix(&[vec![0.5, 0.25, 0.9], vec![0.25, 0.5]]),
            vec![0.75, 0.75, 0.9]
        );
        assert_eq!(mix(&[vec![0.8], vec![0.7]]), vec![1.0]);
        assert_eq!(mix(&[vec![], vec![0.3]]), vec![0.3]);
        assert!(mix(&[]).is_empty());
    }

    fn tone(ms: usize, amp: f32) -> Vec<f32> {
        (0..ms * 16).map(|i| amp * (i as f32 * 0.3).sin()).collect()
    }

    fn run(seg: &mut Segmenter, audio: &[f32]) -> Vec<Vec<f32>> {
        audio
            .chunks(FRAME)
            .filter(|c| c.len() == FRAME)
            .filter_map(|f| seg.feed(f))
            .collect()
    }

    #[test]
    fn segmenter_cuts_on_pauses_and_ignores_clicks() {
        let mut seg = Segmenter::new(600);
        let quiet = tone(1000, 0.0005);
        let speech = tone(1500, 0.3);
        let click = tone(120, 0.5);
        let audio: Vec<f32> = [
            quiet.clone(),
            speech.clone(),
            tone(800, 0.0005),
            click,
            tone(800, 0.0005),
            speech,
            tone(800, 0.0005),
        ]
        .concat();
        let utts = run(&mut seg, &audio);
        assert_eq!(utts.len(), 2, "two utterances; the click is dropped");
        let secs = utts[0].len() as f32 / RATE as f32;
        assert!(
            (1.5..2.2).contains(&secs),
            "keeps pre-roll + speech, trims the pause: {secs}"
        );
    }

    #[test]
    fn silence_without_packets_ends_an_utterance() {
        let mut seg = Segmenter::new(600);
        assert!(run(&mut seg, &tone(1000, 0.3)).is_empty());
        assert!(
            seg.idle(40).is_some(),
            "loopback sends nothing while silent"
        );
    }

    #[test]
    fn short_pause_inside_a_question_does_not_split_it() {
        let mut seg = Segmenter::new(1000);
        let audio: Vec<f32> = [
            tone(1200, 0.3),
            tone(500, 0.0),
            tone(1200, 0.3),
            tone(1200, 0.0),
        ]
        .concat();
        assert_eq!(run(&mut seg, &audio).len(), 1);
    }

    #[test]
    fn wav_header_is_valid() {
        let w = wav(&[0.0, 0.5, -0.5]);
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes([w[24], w[25], w[26], w[27]]), 16_000);
        assert_eq!(w.len(), 44 + 6);
    }

    #[test]
    fn requests_per_provider() {
        let g = VoiceSettings {
            vocabulary: "Kubernetes, Northwind".into(),
            ..VoiceSettings::default()
        };
        let r = stt_request(&g, "gk", b"RIFF", "Tell me about yourself.");
        assert!(r
            .url
            .ends_with("/v1beta/models/gemini-3.5-flash-lite:generateContent"));
        let body: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(
            body["contents"][0]["parts"][0]["inline_data"]["mime_type"],
            "audio/wav"
        );
        let prompt = body["contents"][0]["parts"][1]["text"].as_str().unwrap();
        assert!(
            prompt.contains("Kubernetes, Northwind") && prompt.contains("Tell me about yourself.")
        );
        let w = VoiceSettings {
            provider: Provider::Openai,
            base_url: "https://api.groq.com/openai/v1".into(),
            model: "whisper-large-v3-turbo".into(),
            language: "en".into(),
            ..VoiceSettings::default()
        };
        let r = stt_request(&w, "k", b"RIFFDATA", "");
        assert_eq!(r.url, "https://api.groq.com/openai/v1/audio/transcriptions");
        let body = String::from_utf8_lossy(&r.body);
        assert!(
            body.contains("name=\"model\"\r\n\r\nwhisper-large-v3-turbo")
                && body.contains("name=\"language\"\r\n\r\nen")
                && body.contains("RIFFDATA")
        );
        assert!(r
            .headers
            .iter()
            .any(|(k, v)| k == "authorization" && v == "Bearer k"));
    }

    #[test]
    fn transcripts_are_parsed_and_cleaned() {
        let g = json!({"candidates": [{"content": {"parts": [{"text": "thinking", "thought": true}, {"text": " What is a  closure?\n"}]}}]});
        assert_eq!(
            clean(&parse_transcript(Provider::Gemini, &g)).as_deref(),
            Some("What is a closure?")
        );
        assert_eq!(
            clean(&parse_transcript(
                Provider::Openai,
                &json!({"text": "Thank you."})
            )),
            None
        );
        assert_eq!(clean("[music]"), None);
        assert_eq!(clean("  "), None);
        assert_eq!(
            clean("Transcript: Why this company?").as_deref(),
            Some("Why this company?")
        );
    }

    #[test]
    fn settings_patch() {
        let v = patch(
            VoiceSettings::default(),
            &json!({"provider": "groq", "enabled": true, "pause_ms": 1200}),
        )
        .unwrap();
        assert_eq!(
            (
                v.provider,
                v.base_url.as_str(),
                v.model.as_str(),
                v.pause_ms,
                v.enabled
            ),
            (
                Provider::Openai,
                "https://api.groq.com/openai/v1",
                "whisper-large-v3-turbo",
                1200,
                true
            )
        );
        assert!(patch(VoiceSettings::default(), &json!({"pause_ms": 50})).is_err());
        assert!(patch(VoiceSettings::default(), &json!({"provider": "anthropic"})).is_err());
        assert_eq!(
            patch(VoiceSettings::default(), &json!({})).unwrap(),
            VoiceSettings::default()
        );
    }
}
