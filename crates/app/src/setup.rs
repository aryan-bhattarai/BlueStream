//! `bluestream setup`: the first-run wizard (terminal, works over SSH too).
//!
//! 1. Which computer is this? main (you use it in the interview: questions,
//!    phone teleprompter) or helper (runs the answering agent).
//! 2. Connection: the helper waits and shows a pairing code; the main
//!    computer finds the helper on the network and checks the code.
//! 3. Agent (helper): AI provider (Claude, Gemini, any OpenAI-compatible
//!    endpoint), API key and model, or an MCP agent such as Claude Code.
//! 4. Profile (helper): the knowledge-base form in a browser, or questions here.
//!
//! Every question can be answered with a flag instead, for scripted installs:
//! `--role main|helper --name N --peer HOST --code CODE --provider P
//!  --base-url URL --api-key K --model M --profile browser|terminal|skip
//!  --voice on|off --voice-provider P --voice-key K --voice-model M --yes`.

use crate::agent;
use crate::client::ApiClient;
use crate::config::{self, Config, ConnectionMode};
use crate::kb::{self, Profile};
use bluestream_transport::{discovery, parse_endpoint};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Main,
    Helper,
}

/// Answers given as flags (`--role helper` …); anything missing is asked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Flags(BTreeMap<String, String>);

/// Pure: parse `--key value` / `--switch` arguments.
pub fn parse_flags(args: &[String]) -> Flags {
    let mut map = BTreeMap::new();
    let mut i = 0;
    while i < args.len() {
        if let Some(k) = args[i].strip_prefix("--") {
            match args.get(i + 1).filter(|v| !v.starts_with("--")) {
                Some(v) => {
                    map.insert(k.to_owned(), v.clone());
                    i += 2;
                }
                None => {
                    map.insert(k.to_owned(), "true".into());
                    i += 1;
                }
            }
        } else {
            i += 1;
        }
    }
    Flags(map)
}

impl Flags {
    fn get(&self, k: &str) -> Option<&str> {
        self.0.get(k).map(String::as_str)
    }
    fn yes(&self) -> bool {
        self.get("yes").is_some()
    }
}

/// Pure: interpret a role answer.
pub fn parse_role(s: &str) -> Option<Role> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "main" | "m" => Some(Role::Main),
        "2" | "helper" | "h" | "agent" => Some(Role::Helper),
        _ => None,
    }
}

/// Pure: pick an item by 1-based number, or the default on empty input.
pub fn pick(answer: &str, count: usize, default: usize) -> Option<usize> {
    match answer.trim() {
        "" => Some(default),
        a => a
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=count).contains(n))
            .map(|n| n - 1),
    }
}

// ---- terminal helpers ----------------------------------------------------------

fn heading(t: &str) {
    println!("\n\x1b[1;36m== {t} ==\x1b[0m");
}

fn ask(prompt: &str, default: &str) -> String {
    if default.is_empty() {
        print!("{prompt}: ");
    } else {
        print!("{prompt} [{default}]: ");
    }
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    match line.trim() {
        "" => default.to_owned(),
        t => t.to_owned(),
    }
}

fn ask_multiline(prompt: &str) -> String {
    println!("{prompt} (finish with an empty line):");
    let stdin = std::io::stdin();
    let lines: Vec<String> = stdin
        .lock()
        .lines()
        .map_while(Result::ok)
        .take_while(|l| !l.trim().is_empty())
        .collect();
    lines.join("\n")
}

fn confirm(prompt: &str, default_yes: bool) -> bool {
    let a = ask(
        &format!("{prompt} ({})", if default_yes { "Y/n" } else { "y/N" }),
        "",
    );
    match a.to_ascii_lowercase().as_str() {
        "" => default_yes,
        a => a.starts_with('y'),
    }
}

/// Read a secret without echoing it (falls back to visible input).
fn ask_secret(prompt: &str) -> String {
    print!("{prompt}: ");
    let _ = std::io::stdout().flush();
    let restore = hide_input();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    restore();
    println!();
    line.trim().to_owned()
}

#[cfg(unix)]
fn hide_input() -> Box<dyn FnOnce()> {
    let ok = std::process::Command::new("stty")
        .arg("-echo")
        .stdin(std::process::Stdio::inherit())
        .status()
        .is_ok_and(|s| s.success());
    Box::new(move || {
        if ok {
            let _ = std::process::Command::new("stty")
                .arg("echo")
                .stdin(std::process::Stdio::inherit())
                .status();
        }
    })
}

#[cfg(windows)]
fn hide_input() -> Box<dyn FnOnce()> {
    use windows_sys::Win32::System::Console::{
        GetConsoleMode, GetStdHandle, SetConsoleMode, ENABLE_ECHO_INPUT, STD_INPUT_HANDLE,
    };
    // SAFETY: plain console-mode calls on our own stdin handle.
    unsafe {
        let h = GetStdHandle(STD_INPUT_HANDLE);
        let mut mode = 0u32;
        if GetConsoleMode(h, &mut mode) == 0 {
            return Box::new(|| {});
        }
        SetConsoleMode(h, mode & !ENABLE_ECHO_INPUT);
        Box::new(move || {
            SetConsoleMode(h, mode);
        })
    }
}

#[cfg(not(any(unix, windows)))]
fn hide_input() -> Box<dyn FnOnce()> {
    Box::new(|| {})
}

fn open_in_browser(url: &str) -> bool {
    #[cfg(windows)]
    let r = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .status();
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(url).status();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open")
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    r.is_ok_and(|s| s.success())
}

fn qr_text(url: &str) -> Option<String> {
    let code = qrcode::QrCode::new(url.as_bytes()).ok()?;
    Some(
        code.render::<qrcode::render::unicode::Dense1x2>()
            .quiet_zone(true)
            .build(),
    )
}

// ---- service control -------------------------------------------------------------

fn api(cfg: &Config, dir: &Path) -> Option<ApiClient> {
    config::read_token(dir).ok().map(|token| ApiClient {
        port: cfg.api_port,
        token,
    })
}

fn service_running(cfg: &Config, dir: &Path) -> bool {
    api(cfg, dir).is_some_and(|a| a.get("/v1/status").is_ok())
}

/// The app binary next to this one (`bluestream-cli` lives beside `bluestream`).
fn app_exe() -> Result<std::path::PathBuf, String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let name = if cfg!(windows) {
        "bluestream.exe"
    } else {
        "bluestream"
    };
    Ok(me.parent().map_or_else(|| me.clone(), |d| d.join(name)))
}

/// Restart the background app so it picks up the new settings.
fn restart_service(cfg: &Config, dir: &Path) -> Result<(), String> {
    let exe = app_exe()?;
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/IM", "bluestream.exe", "/F"])
            .output();
        std::thread::sleep(Duration::from_millis(800));
        std::process::Command::new(&exe)
            .arg("--background")
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    {
        let systemd = std::process::Command::new("systemctl")
            .args(["--user", "restart", "bluestream.service"])
            .status()
            .is_ok_and(|s| s.success());
        if !systemd {
            let _ = std::process::Command::new("pkill")
                .args(["-x", "bluestream"])
                .status();
            std::thread::sleep(Duration::from_millis(800));
            let log = std::fs::File::create(dir.join("service.log")).map_err(|e| e.to_string())?;
            std::process::Command::new(&exe)
                .arg("--headless")
                .stdout(log.try_clone().map_err(|e| e.to_string())?)
                .stderr(log)
                .stdin(std::process::Stdio::null())
                .spawn()
                .map_err(|e| e.to_string())?;
        }
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if service_running(cfg, dir) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err("bluestream did not come back after the restart".into())
}

/// Helpers that accept connections: via the running app, else by listening.
fn find_helpers(cfg: &Config, dir: &Path, secs: u64) -> Vec<(String, String)> {
    let from_api = |a: &ApiClient| -> Vec<(String, String)> {
        a.get("/v1/discovered")
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter(|d| d["accepts"].as_bool().unwrap_or(false))
            .map(|d| {
                (
                    d["name"].as_str().unwrap_or("?").to_owned(),
                    d["address"].as_str().unwrap_or("").to_owned(),
                )
            })
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(secs);
    if let Some(a) = api(cfg, dir).filter(|a| a.get("/v1/status").is_ok()) {
        while Instant::now() < deadline {
            let found = from_api(&a);
            if !found.is_empty() {
                return found;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        return vec![];
    }
    let found = std::sync::Arc::new(std::sync::Mutex::new(BTreeMap::new()));
    let sink = std::sync::Arc::clone(&found);
    let me = cfg.device_id.clone();
    let _ = discovery::start_listener(move |b, ip| {
        if b.port != 0 && b.device_id != me {
            if let Ok(mut m) = sink.lock() {
                m.insert(b.device_id, (b.name, format!("{ip}:{}", b.port)));
            }
        }
    });
    std::thread::sleep(Duration::from_secs(secs));
    let m = found
        .lock()
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default();
    m
}

// ---- the wizard --------------------------------------------------------------------

pub fn run(args: &[String]) -> Result<(), String> {
    let flags = parse_flags(args);
    let dir = config::config_dir();
    let mut cfg = config::load(&dir);
    config::load_or_create_token(&dir)?;

    println!(
        "\x1b[1mbluestream setup\x1b[0m — data folder: {}",
        dir.display()
    );

    heading("1/4  This computer");
    let role = match flags.get("role").and_then(parse_role) {
        Some(r) => r,
        None => {
            println!("Which computer is this?");
            println!("  1) Main computer — you use it during the interview: questions are sent from here,");
            println!("     answers appear on its phone teleprompter");
            println!("  2) Helper computer — runs the AI agent that answers as you");
            loop {
                if let Some(r) = parse_role(&ask("Choose 1 or 2", "")) {
                    break r;
                }
            }
        }
    };
    let name = flags.get("name").map(str::to_owned).unwrap_or_else(|| {
        if flags.yes() {
            cfg.device_name.clone()
        } else {
            ask("Name for this computer", &cfg.device_name)
        }
    });
    cfg.device_name = name.clone();
    cfg.device_id = config::sanitize_id(&name.to_lowercase());

    match role {
        Role::Helper => setup_helper(&flags, &dir, cfg),
        Role::Main => setup_main(&flags, &dir, cfg),
    }
}

fn setup_helper(flags: &Flags, dir: &Path, mut cfg: Config) -> Result<(), String> {
    heading("2/4  Connection");
    cfg.mode = ConnectionMode::Listen;
    cfg.address.clear();
    if let Some(code) = flags.get("code") {
        cfg.pairing_code = code.to_owned();
    }
    cfg.prompter_enabled = flags
        .get("prompter")
        .map_or(cfg.prompter_enabled, |v| v == "on");
    let ip = discovery::local_ip().map_or_else(|| "this computer's IP".into(), |ip| ip.to_string());
    println!("This computer waits for the main computer to connect.");
    println!("  Address:      \x1b[1m{ip}:{}\x1b[0m", cfg.link_port);
    println!(
        "  Pairing code: \x1b[1m{}\x1b[0m   (type it on the main computer)",
        cfg.pairing_code
    );

    heading("3/4  The answering agent");
    let choice = match flags.get("agent") {
        Some("api") | Some("1") => 0,
        Some("mcp") | Some("2") => 1,
        Some("skip") | Some("3") => 2,
        _ if flags.get("api-key").is_some() || flags.get("provider").is_some() || flags.yes() => 0,
        _ => {
            println!("How should questions be answered on this computer?");
            println!("  1) Built-in agent with an AI API key — Claude, Gemini, OpenAI, Qwen, OpenRouter, Groq, DeepSeek, Ollama… (recommended)");
            println!("  2) Your own agent app: Claude Code, Antigravity, Gemini CLI, Codex, Cursor… (no API key here; you run the agent)");
            println!("  3) Skip for now");
            loop {
                if let Some(i) = pick(&ask("Choose", "1"), 3, 0) {
                    break i;
                }
            }
        }
    };
    let mut key: Option<String> = agent::load_key(dir, &cfg.agent);
    match choice {
        0 => {
            choose_backend(flags, &mut cfg.agent)?;
            key = agent::load_key(dir, &cfg.agent);
            let env_key = std::env::var("BLUESTREAM_API_KEY").ok();
            let new_key = match flags.get("api-key").map(str::to_owned) {
                Some(k) => Some(k),
                None if !agent::key_required(&cfg.agent) && key.is_none() => {
                    println!("This endpoint runs locally — no API key needed.");
                    None
                }
                None => match (&key, env_key) {
                    (Some(k), _)
                        if flags.yes()
                            || confirm(
                                &format!("Keep the saved API key ({})?", agent::mask_key(k)),
                                true,
                            ) =>
                    {
                        None
                    }
                    (_, Some(env))
                        if flags.yes()
                            || confirm("Use BLUESTREAM_API_KEY from your environment?", true) =>
                    {
                        Some(env)
                    }
                    _ if flags.yes() => None,
                    _ => {
                        let hint = agent::PRESETS
                            .iter()
                            .find(|p| {
                                p.provider == cfg.agent.provider
                                    && (p.base_url.is_empty()
                                        || agent::base_url(&cfg.agent) == p.base_url)
                            })
                            .map(|p| p.key_url)
                            .filter(|u| !u.is_empty())
                            .map(|u| format!(" ({u})"))
                            .unwrap_or_default();
                        println!("Paste your API key{hint}. It is not shown while you type.");
                        Some(ask_secret("API key"))
                    }
                },
            };
            if let Some(k) = new_key.filter(|k| !k.is_empty()) {
                if cfg.agent.model.is_empty() {
                    pick_model(flags, &mut cfg.agent, &k)?;
                }
                print!("Checking the key with {}… ", cfg.agent.model);
                let _ = std::io::stdout().flush();
                agent::verify(&cfg.agent, &k)?;
                println!("\x1b[32mOK\x1b[0m");
                agent::save_key(dir, &cfg.agent, &k)?;
                key = Some(k);
            } else if cfg.agent.model.is_empty() {
                pick_model(flags, &mut cfg.agent, key.as_deref().unwrap_or(""))?;
            }
            let usable = key.is_some() || !agent::key_required(&cfg.agent);
            cfg.agent.enabled = usable && !cfg.agent.model.is_empty();
            if !usable {
                println!("No API key yet — the agent stays off. Add one later with `bluestream-cli setup` or `bluestream-cli profile`.");
            }
        }
        1 => {
            cfg.agent.enabled = false;
            crate::agents::setup_all()
                .iter()
                .for_each(|l| println!("  {l}"));
            println!("  Then, in your agent, ask it to use the bluestream-interviewee skill (Claude Code: claude \"/bluestream-interviewee\").");
        }
        _ => cfg.agent.enabled = false,
    }
    config::save(dir, &cfg)?;

    heading("4/4  Your profile (the agent's knowledge base)");
    let how = match flags.get("profile") {
        Some("browser") => 0,
        Some("terminal") => 1,
        Some("skip") => 2,
        _ if flags.yes() => 2,
        _ => {
            println!(
                "The agent answers only from what you tell it here: name, experience, work, CV…"
            );
            println!(
                "  1) Fill in a form in your browser (recommended on this computer's desktop)"
            );
            println!("  2) Answer questions here in the terminal (works over SSH)");
            println!("  3) Skip for now");
            loop {
                if let Some(i) = pick(&ask("Choose", "1"), 3, 0) {
                    break i;
                }
            }
        }
    };
    println!("Restarting bluestream with the new settings…");
    restart_service(&cfg, dir)?;
    match how {
        0 => {
            let token = config::read_token(dir)?;
            let url = format!("http://127.0.0.1:{}/kb?k={token}", cfg.api_port);
            if open_in_browser(&url) {
                println!("The form is open in your browser. Fill it in, click Save, then come back here.");
            } else {
                println!("Open this link in a browser on this computer:\n  {url}");
            }
            let _ = ask("Press Enter when you've saved the form", "");
        }
        1 => terminal_profile(dir, &cfg, key.as_deref())?,
        _ => {}
    }
    let profile = kb::load_profile(dir);
    let chars = kb::load(dir).chars().count();
    heading("Done");
    println!(
        "  This computer: {} (helper) — waiting at {ip}:{} with pairing code {}",
        cfg.device_name,
        cfg.link_port,
        cfg.pairing_code,
        ip = discovery::local_ip().map_or_else(|| "?".into(), |i| i.to_string())
    );
    println!(
        "  Agent:         {}",
        if config::load(dir).agent.enabled {
            format!("on ({})", cfg.agent.model)
        } else {
            "off".into()
        }
    );
    println!("  Knowledge:     {}", kb::summary(&profile, chars));
    println!(
        "  Edit later:    bluestream-cli profile   (opens the form)   ·   bluestream-cli setup"
    );
    println!("\nNext: run the installer on the main computer and choose \"Main computer\".");
    Ok(())
}

/// Provider, endpoint and (preset or flag) model — from flags or a menu.
fn choose_backend(flags: &Flags, s: &mut agent::AgentSettings) -> Result<(), String> {
    use agent::{Provider, PRESETS};
    let preset = match flags.get("provider") {
        Some(p) => agent::preset_for(p).ok_or(format!("unknown provider {p}: use anthropic, gemini, openai, qwen, openrouter, groq, deepseek, ollama, or openai with --base-url"))?,
        None if flags.yes() => *PRESETS
            .iter()
            .find(|x| x.provider == s.provider)
            .expect("preset"),
        None => {
            println!("Which AI should answer for you?");
            PRESETS
                .iter()
                .enumerate()
                .for_each(|(i, p)| println!("  {}) {}", i + 1, p.name));
            let current = PRESETS
                .iter()
                .position(|p| {
                    p.provider == s.provider
                        && (p.base_url.is_empty() || p.base_url == agent::base_url(s))
                })
                .unwrap_or(0);
            loop {
                if let Some(i) = pick(
                    &ask("Provider", &(current + 1).to_string()),
                    PRESETS.len(),
                    current,
                ) {
                    break PRESETS[i];
                }
            }
        }
    };
    let same = s.provider == preset.provider
        && (preset.base_url.is_empty() || preset.base_url == agent::base_url(s));
    s.provider = preset.provider;
    s.base_url = match flags.get("base-url") {
        Some(b) => b.trim_end_matches('/').to_owned(),
        None if preset.provider == Provider::Openai && preset.base_url.is_empty() => {
            let cur = if same {
                s.base_url.clone()
            } else {
                String::new()
            };
            let b = ask(
                "Endpoint URL (OpenAI-compatible, ending in /v1 usually)",
                &cur,
            );
            if !(b.starts_with("http://") || b.starts_with("https://")) {
                return Err("the endpoint must start with http:// or https://".into());
            }
            b.trim_end_matches('/').to_owned()
        }
        None => preset.base_url.to_owned(),
    };
    s.model = match flags.get("model") {
        Some(m) => m.to_owned(),
        None if same
            && !s.model.is_empty()
            && (flags.yes() || confirm(&format!("Keep the model {}?", s.model), true)) =>
        {
            s.model.clone()
        }
        None if flags.yes() || !preset.model.is_empty() => preset.model.to_owned(),
        None => String::new(),
    };
    if !preset.model.is_empty()
        && flags.get("model").is_none()
        && !flags.yes()
        && s.model == preset.model
    {
        let m = ask(
            "Model (Enter for the suggested one, or type any model id)",
            &s.model,
        );
        s.model = m;
    }
    Ok(())
}

/// Ask for a model, offering the list the key can use.
fn pick_model(flags: &Flags, s: &mut agent::AgentSettings, key: &str) -> Result<(), String> {
    if let Some(m) = flags.get("model") {
        s.model = m.to_owned();
        return Ok(());
    }
    if flags.yes() {
        return Err("choose a model with --model".into());
    }
    let models = agent::list_models(s, key).unwrap_or_default();
    if models.is_empty() {
        s.model = ask("Model id (as your provider names it)", "");
    } else {
        let shown: Vec<&String> = models.iter().take(40).collect();
        println!(
            "Models available to you{}:",
            if models.len() > shown.len() {
                format!(" (first {} of {})", shown.len(), models.len())
            } else {
                String::new()
            }
        );
        shown
            .iter()
            .enumerate()
            .for_each(|(i, m)| println!("  {:>2}) {m}", i + 1));
        let a = ask("Number or model id", "1");
        s.model = match pick(&a, shown.len(), 0) {
            Some(i) => shown[i].clone(),
            None => a,
        };
    }
    if s.model.trim().is_empty() {
        return Err("no model chosen".into());
    }
    Ok(())
}

fn terminal_profile(dir: &Path, cfg: &Config, key: Option<&str>) -> Result<(), String> {
    let p = kb::load_profile(dir);
    println!("Press Enter to keep the value in [brackets].");
    let line = |label: &str, cur: &str| ask(label, cur);
    let multi = |label: &str, cur: &str| {
        if !cur.is_empty()
            && confirm(
                &format!("{label}: keep what's saved ({} characters)?", cur.len()),
                true,
            )
        {
            cur.to_owned()
        } else {
            ask_multiline(label)
        }
    };
    let profile = Profile {
        name: line("Full name", &p.name),
        current_role: line(
            "Current / most recent role (title at company)",
            &p.current_role,
        ),
        years_experience: line("Years of experience", &p.years_experience),
        location: line("Location", &p.location),
        target_role: line("Role you're interviewing for", &p.target_role),
        skills: multi("Skills", &p.skills),
        work_history: multi(
            "Work history (company, title, dates, what you did)",
            &p.work_history,
        ),
        education: multi("Education", &p.education),
        projects: multi("Projects", &p.projects),
        achievements: multi("Achievements & stories", &p.achievements),
        logistics: multi(
            "Salary expectations, notice period, availability",
            &p.logistics,
        ),
        about_me: multi(
            "About you (interests, strengths, how you come across)",
            &p.about_me,
        ),
        speaking_style: multi("How you talk", &p.speaking_style),
        avoid: multi("Things the agent must NOT mention or claim", &p.avoid),
    };
    kb::save_profile(dir, &profile)?;
    let cv = ask("Path to your CV (PDF, .txt or .md; empty to skip)", "");
    if !cv.is_empty() {
        let path = Path::new(cv.trim_matches('"'));
        print!("Reading your CV… ");
        let _ = std::io::stdout().flush();
        match agent::cv_to_text(path, &cfg.agent, key) {
            Ok(text) => {
                kb::save_cv_text(dir, &text)?;
                println!("\x1b[32mOK\x1b[0m ({} characters)", text.chars().count());
            }
            Err(e) => println!("\x1b[31m{e}\x1b[0m"),
        }
    }
    Ok(())
}

/// Voice interviews: speech-to-text for what the call plays.
fn setup_voice(flags: &Flags, dir: &Path, cfg: &mut Config) -> Result<(), String> {
    use crate::voice::{self, STT_PRESETS};
    let wanted = match flags.get("voice") {
        Some(v) => v != "off",
        None if flags.get("voice-key").is_some() => true,
        None if flags.yes() => false,
        None => {
            println!("\nVoice interviews: bluestream can listen to the call (what plays on your speakers/headphones),");
            println!("transcribe what the interviewer says and send it to the helper — no selecting needed.");
            println!(
                "It only reads a copy of the sound: your microphone and the call are not touched."
            );
            confirm("Set up voice transcription?", true)
        }
    };
    if !wanted {
        cfg.voice.enabled = false;
        return Ok(());
    }
    if !cfg!(windows) {
        println!("Listening to calls works on Windows for now; skipping.");
        return Ok(());
    }
    let preset = match flags.get("voice-provider") {
        Some(p) => voice::stt_preset(p).ok_or(format!(
            "unknown --voice-provider {p}: use gemini, groq, openai or custom"
        ))?,
        None if flags.yes() => STT_PRESETS[0],
        None => {
            println!("Speech-to-text service:");
            STT_PRESETS
                .iter()
                .enumerate()
                .for_each(|(i, p)| println!("  {}) {}", i + 1, p.name));
            loop {
                if let Some(i) = pick(&ask("Choose", "1"), STT_PRESETS.len(), 0) {
                    break STT_PRESETS[i];
                }
            }
        }
    };
    let mut patch = serde_json::json!({"provider": preset.id, "enabled": true});
    if let Some(m) = flags.get("voice-model") {
        patch["model"] = m.into();
    }
    if let Some(b) = flags.get("voice-base-url") {
        patch["base_url"] = b.into();
    } else if preset.id == "custom" && !flags.yes() {
        patch["base_url"] = ask(
            "Endpoint URL (OpenAI-compatible, e.g. http://localhost:8000/v1)",
            "",
        )
        .into();
    }
    if let Some(l) = flags.get("voice-language") {
        patch["language"] = l.into();
    }
    let probe = voice::patch(cfg.voice.clone(), &patch)?;
    let saved = agent::load_key(dir, &voice::as_agent(&probe));
    let key = match flags.get("voice-key") {
        Some(k) => Some(k.to_owned()),
        None => match &saved {
            Some(k)
                if flags.yes()
                    || confirm(
                        &format!(
                            "Use the saved key for this service ({})?",
                            agent::mask_key(k)
                        ),
                        true,
                    ) =>
            {
                None
            }
            _ if flags.yes() => None,
            _ if !agent::key_required(&voice::as_agent(&probe)) => None,
            _ => {
                println!(
                    "Paste the API key for {} (not shown while you type).",
                    preset.name
                );
                Some(ask_secret("API key")).filter(|k| !k.is_empty())
            }
        },
    };
    if let Some(k) = key {
        patch["api_key"] = k.into();
    }
    if !flags.yes() && flags.get("voice-vocab").is_none() {
        let v = ask(
            "Names/terms likely to come up, comma-separated (company, tech…), or Enter to skip",
            &cfg.voice.vocabulary,
        );
        patch["vocabulary"] = v.into();
    } else if let Some(v) = flags.get("voice-vocab") {
        patch["vocabulary"] = v.into();
    }
    // Saves the key and settings (and refuses to enable without a key).
    match voice::update(dir, &patch) {
        Ok(_) => {
            cfg.voice = config::load(dir).voice;
            println!(
                "Voice is on. Toggle it any time with {}.",
                cfg.hotkeys.voice
            );
        }
        Err(e) => {
            println!("\x1b[33mVoice not enabled: {e}\x1b[0m");
            cfg.voice.enabled = false;
        }
    }
    Ok(())
}

fn setup_main(flags: &Flags, dir: &Path, mut cfg: Config) -> Result<(), String> {
    heading("2/4  Connect to the helper computer");
    cfg.agent.enabled = false;
    let address = match flags.get("peer") {
        Some(p) => p.to_owned(),
        None => {
            println!("Looking for the helper computer on your network… (make sure it's set up and on the same Wi-Fi)");
            let helpers = find_helpers(&cfg, dir, 8);
            helpers
                .iter()
                .enumerate()
                .for_each(|(i, (n, a))| println!("  {}) {n}   {a}", i + 1));
            println!("  {}) Type an address", helpers.len() + 1);
            loop {
                match pick(&ask("Choose", "1"), helpers.len() + 1, 0) {
                    Some(i) if i < helpers.len() => break helpers[i].1.clone(),
                    Some(_) => break ask("Helper's address (IP or hostname)", ""),
                    None => {}
                }
            }
        }
    };
    let endpoint = parse_endpoint(&address)?;
    let code = match flags.get("code") {
        Some(c) => c.to_owned(),
        None => ask("Pairing code shown on the helper", ""),
    };
    print!("Checking the pairing code with {endpoint}… ");
    let _ = std::io::stdout().flush();
    match bluestream_transport::connect(&endpoint, &config::normalize_code(&code)) {
        Ok(link) => {
            (link.close)();
            println!("\x1b[32mOK\x1b[0m");
        }
        Err(e) => {
            println!("\x1b[31mfailed\x1b[0m");
            return Err(format!("could not connect to the helper: {e}"));
        }
    }
    cfg.mode = ConnectionMode::Connect;
    cfg.address = endpoint.to_string();
    cfg.pairing_code = code;

    heading("3/4  Phone teleprompter");
    cfg.prompter_enabled = flags.get("prompter") != Some("off");
    let select = flags
        .get("select-mode")
        .map(|v| v == "on")
        .unwrap_or_else(|| {
            !flags.yes()
                && confirm(
                    "Turn on select mode (anything you select is sent to the helper)?",
                    false,
                )
        });
    cfg.select_mode = select;
    setup_voice(flags, dir, &mut cfg)?;
    config::save(dir, &cfg)?;
    println!("Restarting bluestream with the new settings…");
    restart_service(&cfg, dir)?;
    let status = api(&cfg, dir)
        .and_then(|a| a.get("/v1/status").ok())
        .unwrap_or(Value::Null);
    if let Some(url) = status["prompter_url"].as_str() {
        println!("Scan this with your phone camera (same Wi-Fi) — you only need to do it once:");
        if let Some(qr) = qr_text(url) {
            println!("{qr}");
        }
        println!("  {url}");
    }

    heading("4/4  Shortcuts");
    let h = &cfg.hotkeys;
    for (k, what) in [
        (
            &h.send_selection,
            "send the selected text (the interviewer's question)",
        ),
        (&h.select_mode, "select mode on/off"),
        (&h.panel, "open the bluestream panel"),
        (&h.prompter, "teleprompter sharing on/off"),
        (&h.voice, "listen to the call (voice interviews) on/off"),
    ] {
        println!("  {k:<14} {what}");
    }
    heading("Done");
    let link = status["link"].as_str().unwrap_or("?");
    println!(
        "  Connected to the helper: {}",
        if link == "up" {
            "\x1b[32myes\x1b[0m"
        } else {
            link
        }
    );
    println!(
        "  Try it: select a question anywhere and press {} — the answer streams onto your phone.",
        h.send_selection
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_and_choices() {
        let args: Vec<String> = ["--role", "helper", "--yes", "--code", "ABCD-EFGH"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let f = parse_flags(&args);
        assert_eq!(f.get("role"), Some("helper"));
        assert_eq!(f.get("code"), Some("ABCD-EFGH"));
        assert!(f.yes());
        assert_eq!(parse_role("2"), Some(Role::Helper));
        assert_eq!(parse_role("Main"), Some(Role::Main));
        assert_eq!(parse_role("x"), None);
        assert_eq!(pick("", 3, 0), Some(0));
        assert_eq!(pick("3", 3, 0), Some(2));
        assert_eq!(pick("4", 3, 0), None);
        assert!(qr_text("http://192.168.1.5:47802/?k=abc").is_some());
    }
}
