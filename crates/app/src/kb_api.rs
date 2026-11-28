//! Local API routes for the knowledge base and the answering agent, plus the
//! browser form used during setup (`/kb?k=<api token>`, localhost only).

use crate::agent::{self, AgentSettings, PRESETS};
use crate::config;
use crate::kb::{self, Profile};
use serde_json::{json, Value};
use std::path::Path;

fn err(status: u16, msg: impl Into<String>) -> (u16, Value) {
    (
        status,
        json!({"error": {"code": "rejected", "message": msg.into()}}),
    )
}

/// Agent status for UIs (never returns the key itself).
pub fn agent_view(dir: &Path) -> Value {
    let cfg = config::load(dir);
    let s = &cfg.agent;
    let key = agent::load_key(dir, s);
    let profile = kb::load_profile(dir);
    let kb_chars = kb::load(dir).chars().count();
    json!({
        "enabled": s.enabled,
        "provider": s.provider.id(),
        "base_url": agent::base_url(s),
        "model": s.model,
        "effort": s.effort,
        "key_required": agent::key_required(s),
        "key_set": key.is_some(),
        "key": agent::mask_key(key.as_deref().unwrap_or("")),
        "knowledge": kb::summary(&profile, kb_chars),
        "knowledge_chars": kb_chars,
        "presets": PRESETS.iter().map(|p| json!({
            "name": p.name, "provider": p.provider.id(),
            "base_url": if p.base_url.is_empty() && p.name.starts_with("Other") { String::new() } else if p.base_url.is_empty() { p.provider.default_base().to_owned() } else { p.base_url.to_owned() },
            "model": p.model, "key_url": p.key_url,
        })).collect::<Vec<_>>(),
    })
}

/// Pure: apply a settings patch (`enabled`, `provider`, `base_url`, `model`, `effort`).
pub fn patch_settings(s: AgentSettings, patch: &Value) -> Result<AgentSettings, String> {
    // "provider" may also be a preset name (qwen, groq, ollama…), which implies its endpoint.
    let preset = match patch.get("provider").and_then(Value::as_str) {
        Some(p) => Some(agent::preset_for(p).ok_or(format!("unknown provider {p} (use anthropic, gemini, openai, qwen, openrouter, groq, deepseek or ollama)"))?),
        None => None,
    };
    let provider = preset.map_or(s.provider, |p| p.provider);
    let base_url = match patch.get("base_url").and_then(Value::as_str) {
        Some(b)
            if b.trim().is_empty()
                || b.trim().starts_with("http://")
                || b.trim().starts_with("https://") =>
        {
            b.trim().trim_end_matches('/').to_owned()
        }
        Some(b) => {
            return Err(format!(
                "the endpoint must start with http:// or https:// (got {b})"
            ))
        }
        None => match preset {
            Some(p) if !p.base_url.is_empty() => p.base_url.to_owned(),
            Some(_) if provider != s.provider => String::new(),
            _ => s.base_url.clone(),
        },
    };
    let base_url = if base_url == provider.default_base() {
        String::new()
    } else {
        base_url
    };
    let model = match patch.get("model").and_then(Value::as_str).map(str::trim) {
        Some(m) if !m.is_empty() && m.chars().all(|c| c.is_ascii_graphic()) => m.to_owned(),
        Some("") | None if provider != s.provider || base_url != s.base_url => preset
            .map_or(provider.default_model(), |p| p.model)
            .to_owned(),
        Some("") | None => s.model.clone(),
        Some(m) => return Err(format!("invalid model name {m:?}")),
    };
    let effort = match patch.get("effort").and_then(Value::as_str) {
        Some(e @ ("low" | "medium" | "high")) => e.to_owned(),
        Some(e) => return Err(format!("speed must be low, medium or high, not {e}")),
        None => s.effort.clone(),
    };
    let enabled = patch
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(s.enabled);
    Ok(AgentSettings {
        enabled,
        provider,
        base_url,
        model,
        effort,
        ..s
    })
}

/// Save new agent settings (and an API key, verified first).
pub fn update_agent(dir: &Path, patch: &Value) -> Result<Value, String> {
    let cfg = config::load(dir);
    let settings = patch_settings(cfg.agent.clone(), patch)?;
    let new_key = patch
        .get("api_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|k| !k.is_empty());
    let changed_backend = settings.provider != cfg.agent.provider
        || settings.base_url != cfg.agent.base_url
        || settings.model != cfg.agent.model;
    match (new_key, changed_backend) {
        (Some(key), _) => {
            agent::verify(&settings, key)?;
            agent::save_key(dir, &settings, key)?;
        }
        // Switching provider/model with an already-saved key: check it still works.
        (None, true) => {
            if let Some(key) = agent::load_key(dir, &settings) {
                agent::verify(&settings, &key)?;
            }
        }
        (None, false) => {}
    }
    config::save(
        dir,
        &config::Config {
            agent: settings,
            ..cfg
        },
    )?;
    Ok(agent_view(dir))
}

/// Models a key can use: `{provider, base_url?, api_key?}`; falls back to the saved key.
pub fn models_for(dir: &Path, req: &Value) -> Result<Vec<String>, String> {
    let cfg = config::load(dir);
    let probe = AgentSettings {
        model: "x".into(),
        ..patch_settings(cfg.agent, req)?
    };
    let key = req
        .get("api_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
        .or_else(|| agent::load_key(dir, &probe));
    match (key, agent::key_required(&probe)) {
        (None, true) => Err("enter the API key first".into()),
        (key, _) => agent::list_models(&probe, key.as_deref().unwrap_or("")),
    }
}

/// Routes under `/v1/kb` and `/v1/agent`. `None` = not ours.
pub fn handle(
    dir: &Path,
    method: &str,
    segments: &[&str],
    qs: &str,
    body: &[u8],
) -> Option<(u16, Value)> {
    let json_body = || {
        serde_json::from_slice::<Value>(if body.is_empty() { b"{}" } else { body })
            .map_err(|e| e.to_string())
    };
    let result = match (method, segments) {
        ("GET", ["v1", "kb"]) => Ok((
            200,
            json!({
                "profile": kb::load_profile(dir),
                "cv": kb::cv_text(dir),
                "folder": kb::knowledge_dir(dir).display().to_string(),
            }),
        )),
        ("POST", ["v1", "kb"]) => json_body().and_then(|b| {
            if let Some(p) = b.get("profile") {
                let profile: Profile =
                    serde_json::from_value(p.clone()).map_err(|e| format!("profile: {e}"))?;
                kb::save_profile(dir, &profile)?;
            }
            if let Some(cv) = b.get("cv").and_then(Value::as_str) {
                kb::save_cv_text(dir, cv)?;
            }
            Ok((200, agent_view(dir)))
        }),
        // Raw file upload: POST /v1/kb/cv?name=resume.pdf
        ("POST", ["v1", "kb", "cv"]) => {
            let query = format!("?{qs}");
            let name = crate::prompter::query_param(&query, "name").unwrap_or("cv.txt");
            let ext = name
                .rsplit('.')
                .next()
                .unwrap_or("txt")
                .to_ascii_lowercase();
            let tmp = kb::knowledge_dir(dir).join(format!("upload.{ext}.tmp"));
            let text = std::fs::create_dir_all(kb::knowledge_dir(dir))
                .and_then(|()| std::fs::write(&tmp, body))
                .map_err(|e| e.to_string())
                .and_then(|()| {
                    let renamed = tmp.with_extension("");
                    std::fs::rename(&tmp, &renamed).map_err(|e| e.to_string())?;
                    let cfg = config::load(dir);
                    let out = agent::cv_to_text(
                        &renamed,
                        &cfg.agent,
                        agent::load_key(dir, &cfg.agent).as_deref(),
                    );
                    let _ = std::fs::remove_file(&renamed);
                    out
                });
            text.and_then(|t| {
                kb::save_cv_text(dir, &t).map(|()| (200, json!({"cv": kb::cv_text(dir)})))
            })
        }
        // Everything an external (MCP) agent needs to answer in persona.
        ("GET", ["v1", "kb", "context"]) => Ok((
            200,
            json!({
                "instructions": agent::load_instructions(dir),
                "knowledge_base": kb::load(dir),
            }),
        )),
        ("GET", ["v1", "agent"]) => Ok((200, agent_view(dir))),
        ("POST", ["v1", "agent"]) => json_body()
            .and_then(|b| update_agent(dir, &b))
            .map(|v| (200, v)),
        ("POST", ["v1", "agent", "models"]) => json_body()
            .and_then(|b| models_for(dir, &b))
            .map(|m| (200, json!({"models": m}))),
        _ => return None,
    };
    Some(result.unwrap_or_else(|e| err(400, e)))
}

/// The knowledge-base form (setup + later edits). Talks to the API above.
pub const FORM: &str = r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>bluestream — your profile</title>
<style>
  body { font: 15px/1.45 system-ui, -apple-system, "Segoe UI", sans-serif; background: #1b1b1b; color: #eee; margin: 0; }
  main { max-width: 760px; margin: 0 auto; padding: 28px 20px 80px; }
  h1 { font-size: 24px; margin: 0 0 4px; } h2 { font-size: 17px; margin: 28px 0 8px; color: #4cc2ff; }
  p.hint, .hint { color: #a0a0a0; font-size: 13px; margin: 2px 0 10px; }
  label { display: block; font-weight: 600; margin: 14px 0 4px; }
  input, textarea, select { width: 100%; box-sizing: border-box; background: #262626; color: #eee; border: 1px solid #3a3a3a; border-radius: 8px; padding: 9px 10px; font: inherit; }
  textarea { min-height: 88px; resize: vertical; } textarea.tall { min-height: 220px; }
  .row { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; } @media (max-width: 600px) { .row { grid-template-columns: 1fr; } }
  button { background: #1e88e5; color: #fff; border: 0; border-radius: 8px; padding: 10px 18px; font: inherit; font-weight: 600; cursor: pointer; }
  button.secondary { background: #333; }
  .card { background: #232323; border: 1px solid #2f2f2f; border-radius: 12px; padding: 4px 18px 18px; margin-top: 18px; }
  #bar { position: fixed; left: 0; right: 0; bottom: 0; background: #151515ee; padding: 12px; text-align: center; border-top: 1px solid #2a2a2a; }
  #msg { margin-left: 12px; color: #6ccb5f; } #msg.bad { color: #ff6b6b; }
  .inline { display: flex; gap: 10px; align-items: center; } .inline input { flex: 1; }
</style></head>
<body><main>
<h1>Your profile</h1>
<p class="hint">The answering agent speaks as you, using only what you write here and in your CV. Be specific — names, dates, numbers, stories. Everything stays on this computer except what is sent to Claude to answer a question.</p>

<div class="card">
<h2>The AI that answers for you</h2>
<label for="preset">Provider</label>
<select id="preset"></select>
<p class="hint" id="keyhint"></p>
<div id="baserow"><label for="base_url">Endpoint (OpenAI-compatible)</label><input id="base_url" placeholder="https://…/v1"></div>
<label for="api_key">API key</label>
<div class="inline"><input id="api_key" type="password" placeholder="leave empty to keep the saved one" autocomplete="off"><span id="keystate" class="hint"></span></div>
<label for="model">Model</label>
<div class="inline"><input id="model" list="modellist" placeholder="model id, e.g. gemini-3.5-flash-lite"><button class="secondary" id="loadmodels" type="button">List models</button></div>
<datalist id="modellist"></datalist>
<p class="hint">Any model your provider offers. "List models" shows the ones your key can use. Fast models suit live interviews.</p>
<label for="effort">Answer speed</label><select id="effort"><option value="low">Fastest (recommended live)</option><option value="medium">Balanced</option><option value="high">Most careful</option></select>
<label class="inline" style="font-weight:400"><input id="enabled" type="checkbox" style="width:auto"> Answer incoming questions automatically</label>
</div>

<div class="card">
<h2>About you</h2>
<div class="row">
  <div><label for="name">Full name</label><input id="name"></div>
  <div><label for="location">Location</label><input id="location"></div>
  <div><label for="current_role">Current / most recent role</label><input id="current_role" placeholder="e.g. Backend Engineer at Acme"></div>
  <div><label for="years_experience">Years of experience</label><input id="years_experience" placeholder="e.g. 4 years"></div>
</div>
<label for="target_role">Role you're interviewing for</label><input id="target_role" placeholder="e.g. Senior Software Engineer at Contoso">
<label for="skills">Skills</label><textarea id="skills" placeholder="Languages, frameworks, tools, soft skills…"></textarea>
<label for="work_history">Work history</label><textarea id="work_history" class="tall" placeholder="Company — title — dates — what you did and achieved, one job per paragraph"></textarea>
<label for="education">Education</label><textarea id="education"></textarea>
<label for="projects">Projects</label><textarea id="projects" placeholder="What you built, your part, the result"></textarea>
<label for="achievements">Achievements & stories</label><textarea id="achievements" placeholder="Wins, hard problems, conflicts handled, failures and what you learned (useful for behavioural questions)"></textarea>
<label for="logistics">Salary, notice period, availability, visa</label><textarea id="logistics"></textarea>
<label for="about_me">About me</label><textarea id="about_me" placeholder="Interests, why this field, strengths and weaknesses, how you want to come across"></textarea>
<label for="speaking_style">How you talk</label><textarea id="speaking_style" placeholder="e.g. casual, short sentences, mixes in some Nepali words, says 'basically' a lot"></textarea>
<label for="avoid">Do NOT mention or claim</label><textarea id="avoid" placeholder="Things the agent must never say"></textarea>
</div>

<div class="card">
<h2>CV / résumé</h2>
<p class="hint">Upload a PDF, .txt or .md (PDFs are read by Claude or Gemini, so set the API key first), or paste the text.</p>
<div class="inline"><input id="cvfile" type="file" accept=".pdf,.txt,.md"><button class="secondary" id="upload" type="button">Upload</button></div>
<label for="cv">CV text</label><textarea id="cv" class="tall"></textarea>
</div>
</main>
<div id="bar"><button id="save" type="button">Save profile</button><span id="msg"></span></div>
<script>
const key = new URLSearchParams(location.search).get("k") || "";
const H = { "Authorization": "Bearer " + key };
const $ = (id) => document.getElementById(id);
const fields = ["name","current_role","years_experience","location","target_role","skills","work_history","education","projects","achievements","logistics","about_me","speaking_style","avoid"];
const say = (t, bad) => { $("msg").textContent = t; $("msg").className = bad ? "bad" : ""; };
async function api(method, path, body, raw) {
  const r = await fetch(path, { method, headers: raw ? H : { ...H, "Content-Type": "application/json" }, body: raw ? body : body && JSON.stringify(body) });
  const j = await r.json();
  if (!r.ok) throw new Error(j.error?.message || ("HTTP " + r.status));
  return j;
}
let presets = [];
function presetIndexFor(a) {
  const exact = presets.findIndex(p => p.provider === a.provider && p.base_url && p.base_url.replace(/\/$/, "") === a.base_url);
  if (exact >= 0) return exact;
  return a.provider === "openai" ? presets.findIndex(p => p.name.startsWith("Other")) : presets.findIndex(p => p.provider === a.provider);
}
function onPreset(fill) {
  const p = presets[$("preset").value];
  $("baserow").style.display = p.provider === "openai" ? "" : "none";
  if (fill) { $("base_url").value = p.base_url; if (p.model) $("model").value = p.model; else $("model").value = ""; }
  $("keyhint").textContent = p.key_url ? "Get a key: " + p.key_url : (p.name.startsWith("Ollama") ? "Runs on this computer — no key needed (install Ollama and pull a model first)." : "");
}
function showAgent(a) {
  presets = a.presets;
  $("preset").innerHTML = presets.map((p, i) => `<option value="${i}">${p.name}</option>`).join("");
  $("preset").value = Math.max(0, presetIndexFor(a));
  onPreset(false);
  $("base_url").value = a.base_url; $("model").value = a.model; $("effort").value = a.effort; $("enabled").checked = a.enabled;
  $("keystate").textContent = a.key_set ? "saved: " + a.key : (a.key_required ? "no key yet" : "not needed");
}
$("preset").onchange = () => onPreset(true);
function agentPatch() {
  const p = presets[$("preset").value];
  const patch = { provider: p.provider, base_url: p.provider === "openai" ? $("base_url").value.trim() : "", model: $("model").value.trim(), effort: $("effort").value, enabled: $("enabled").checked };
  if ($("api_key").value.trim()) patch.api_key = $("api_key").value.trim();
  return patch;
}
$("loadmodels").onclick = async () => {
  say("Asking the provider which models your key can use…");
  try {
    const r = await api("POST", "/v1/agent/models", agentPatch());
    $("modellist").innerHTML = r.models.map(m => `<option value="${m}">`).join("");
    say(r.models.length + " models available — click the Model box to pick one");
    $("model").focus();
  } catch (e) { say(e.message, true); }
};
async function load() {
  const [kb, a] = await Promise.all([api("GET", "/v1/kb"), api("GET", "/v1/agent")]);
  fields.forEach(f => $(f).value = kb.profile[f] || "");
  $("cv").value = (kb.cv || "").replace(/^# CV \/ résumé\s*/, "");
  showAgent(a);
}
$("save").onclick = async () => {
  say("Saving…");
  try {
    const profile = Object.fromEntries(fields.map(f => [f, $(f).value]));
    await api("POST", "/v1/kb", { profile, cv: $("cv").value });
    const patch = agentPatch();
    if (patch.api_key || patch.model) say("Checking the provider and model…");
    showAgent(await api("POST", "/v1/agent", patch));
    $("api_key").value = "";
    say("Saved ✓  You can close this page.");
  } catch (e) { say(e.message, true); }
};
$("upload").onclick = async () => {
  const f = $("cvfile").files[0]; if (!f) return say("Choose a file first", true);
  say(f.name.toLowerCase().endsWith(".pdf") ? "Reading your CV with Claude…" : "Uploading…");
  try { const r = await api("POST", "/v1/kb/cv?name=" + encodeURIComponent(f.name), await f.arrayBuffer(), true); $("cv").value = r.cv.replace(/^# CV \/ résumé\s*/, ""); say("CV loaded ✓ — review it, then Save"); }
  catch (e) { say(e.message, true); }
};
load().catch(e => say("Could not load: " + e.message, true));
</script>
</body></html>
"##;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Provider;

    #[test]
    fn settings_patch_validates() {
        let s = AgentSettings::default();
        let p = patch_settings(
            s.clone(),
            &json!({"enabled": true, "provider": "gemini", "effort": "medium"}),
        )
        .unwrap();
        assert!(p.enabled && p.provider == Provider::Gemini && p.effort == "medium");
        assert_eq!(
            p.model,
            Provider::Gemini.default_model(),
            "switching provider picks its default model"
        );
        let q = patch_settings(s.clone(), &json!({"provider": "openai", "base_url": "https://openrouter.ai/api/v1/", "model": "qwen/qwen3-235b"})).unwrap();
        assert_eq!(
            (q.base_url.as_str(), q.model.as_str()),
            ("https://openrouter.ai/api/v1", "qwen/qwen3-235b")
        );
        let d = patch_settings(
            s.clone(),
            &json!({"provider": "gemini", "base_url": "https://generativelanguage.googleapis.com"}),
        )
        .unwrap();
        assert_eq!(d.base_url, "", "the default endpoint is stored as default");
        let qw = patch_settings(s.clone(), &json!({"provider": "qwen"})).unwrap();
        assert_eq!(
            (qw.provider, qw.base_url.as_str(), qw.model.as_str()),
            (
                Provider::Openai,
                "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
                "qwen-plus"
            )
        );
        assert!(patch_settings(s.clone(), &json!({"provider": "mystery"})).is_err());
        assert!(patch_settings(s.clone(), &json!({"base_url": "ftp://x"})).is_err());
        assert!(patch_settings(s.clone(), &json!({"model": "bad model"})).is_err());
        assert!(patch_settings(s.clone(), &json!({"effort": "max"})).is_err());
        assert_eq!(patch_settings(s.clone(), &json!({})).unwrap(), s);
    }

    #[test]
    fn kb_routes_round_trip() {
        let dir = std::env::temp_dir().join(format!("bs-kbapi-{}", std::process::id()));
        let body = serde_json::to_vec(
            &json!({"profile": {"name": "Sam Lee", "skills": "Rust"}, "cv": "Engineer at Acme"}),
        )
        .unwrap();
        let (s, _) = handle(&dir, "POST", &["v1", "kb"], "", &body).unwrap();
        assert_eq!(s, 200);
        let (_, v) = handle(&dir, "GET", &["v1", "kb"], "", b"").unwrap();
        assert_eq!(v["profile"]["name"], "Sam Lee");
        assert!(v["cv"].as_str().unwrap().contains("Engineer at Acme"));
        let (s, v) = handle(
            &dir,
            "POST",
            &["v1", "kb", "cv"],
            "name=cv.md",
            b"# Me\nBuilt things",
        )
        .unwrap();
        assert_eq!(s, 200, "{v}");
        let (s, _) = handle(&dir, "POST", &["v1", "kb", "cv"], "name=cv.docx", b"x").unwrap();
        assert_eq!(s, 400, "unsupported formats are refused");
        let (_, a) = handle(&dir, "GET", &["v1", "agent"], "", b"").unwrap();
        assert!(a["knowledge"].as_str().unwrap().starts_with("Sam Lee"));
        assert_eq!(a["presets"].as_array().unwrap().len(), PRESETS.len());
        assert!(handle(&dir, "GET", &["v1", "status"], "", b"").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
