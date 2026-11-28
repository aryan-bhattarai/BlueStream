//! `bluestream-cli`: talk to the running bluestream app from scripts,
//! terminals and agents.

use bluestream::client::{encode_query, ApiClient};
use bluestream::mcp;
use serde_json::{json, Value};
use std::io::Read;

const USAGE: &str = "\
bluestream-cli — talk to the running bluestream app

USAGE:
  bluestream-cli status
  bluestream-cli send <text>|-          send text (\"-\" reads stdin)
  bluestream-cli reply <message_id> <text>|-
  bluestream-cli inbox [--all]          unread incoming messages (or all)
  bluestream-cli read <message_id>      mark read
  bluestream-cli done <message_id>      mark processed
  bluestream-cli wait [--reply-to ID] [--timeout SECS]
  bluestream-cli stream [--reply-to ID] stream stdin live (shows on the other side's
                                        teleprompter as it arrives), e.g.
                                        some-command | bluestream-cli stream --reply-to ID
  bluestream-cli pair                   this computer's address + pairing code
  bluestream-cli discover               bluestream computers found on the network
  bluestream-cli prompter               teleprompter link to open on a phone
  bluestream-cli setup                  first-run wizard: pairing, agent, your profile
  bluestream-cli profile                open the profile (knowledge base) form
  bluestream-cli agent [on|off]         answering agent status / switch it on or off
  bluestream-cli voice [on|off]         listen to the call: transcribe what's said and send it
  bluestream-cli voice set [--provider gemini|groq|openai|custom] [--key K] [--model M]
                       [--base-url URL] [--language en] [--pause MS] [--vocab \"terms\"]
                       [--device NAME]
  bluestream-cli voice devices          speakers/headphones that can be listened to
  bluestream-cli voice test [SECS]      listen here for SECS (default 20) and print what's
                                        heard, without sending anything
  bluestream-cli mcp                    run as an MCP server on stdio (for AI agents)
  bluestream-cli setup-agent            install the agent skills and add the MCP server to every
                                        agent app found: Claude Code, Antigravity, Gemini CLI,
                                        Codex, Cursor (skills also go to ~/.agents/skills)
  bluestream-cli setup-agent --skills-dir DIR
                                        also write the skills into DIR (any other agent's folder)
  bluestream-cli mcp-config             print the MCP server config JSON (for any other MCP client)
  bluestream-cli skill [interviewee]    print a skill's text
";

fn text_arg(rest: &[String]) -> Result<String, String> {
    match rest {
        [dash] if dash == "-" => {
            let mut s = String::new();
            std::io::stdin()
                .read_to_string(&mut s)
                .map_err(|e| e.to_string())?;
            Ok(s)
        }
        [] => Err("missing text".into()),
        words => Ok(words.join(" ")),
    }
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn line(v: &Value) -> String {
    format!(
        "[{}] {} {} ({}, {}): {}",
        v["message_id"].as_str().unwrap_or("?"),
        if v["direction"] == "in" { "<-" } else { "->" },
        v["sender_id"].as_str().unwrap_or("?"),
        v["message_type"].as_str().unwrap_or("?"),
        v["status"].as_str().unwrap_or("?"),
        v["content"].as_str().unwrap_or("")
    )
}

fn run(args: &[String]) -> Result<(), String> {
    let api = || ApiClient::from_local_install();
    match args.split_first().map(|(c, r)| (c.as_str(), r)) {
        Some(("mcp", _)) => {
            mcp::run_stdio();
            Ok(())
        }
        Some(("setup", rest)) => bluestream::setup::run(rest),
        Some(("profile", _)) => {
            let api = api()?;
            let url = format!("http://127.0.0.1:{}/kb?k={}", api.port, api.token);
            let opened = if cfg!(windows) {
                std::process::Command::new("cmd")
                    .args(["/C", "start", "", &url])
                    .status()
                    .is_ok_and(|s| s.success())
            } else {
                std::process::Command::new(if cfg!(target_os = "macos") {
                    "open"
                } else {
                    "xdg-open"
                })
                .arg(&url)
                .status()
                .is_ok_and(|s| s.success())
            };
            if opened {
                println!("Opened the profile form in your browser.");
            } else {
                println!("Open this link in a browser on this computer:\n  {url}");
            }
            Ok(())
        }
        Some(("agent", rest)) => {
            let api = api()?;
            let v = match rest.first().map(String::as_str) {
                Some("on") => api.post("/v1/agent", &json!({"enabled": true}))?,
                Some("off") => api.post("/v1/agent", &json!({"enabled": false}))?,
                _ => api.get("/v1/agent")?,
            };
            println!(
                "Agent:     {}",
                if v["enabled"].as_bool().unwrap_or(false) {
                    "on"
                } else {
                    "off"
                }
            );
            println!(
                "AI:        {} · {} · model {} (speed: {})",
                v["provider"].as_str().unwrap_or("?"),
                v["base_url"].as_str().unwrap_or("?"),
                v["model"].as_str().unwrap_or("?"),
                v["effort"].as_str().unwrap_or("?")
            );
            println!("API key:   {}", v["key"].as_str().unwrap_or("?"));
            println!("Knowledge: {}", v["knowledge"].as_str().unwrap_or("?"));
            Ok(())
        }
        Some(("voice", rest)) => voice(rest),
        Some(("setup-agent", rest)) => {
            bluestream::agents::setup_all()
                .iter()
                .for_each(|l| println!("{l}"));
            match rest {
                [] => Ok(()),
                [flag, dir] if flag == "--skills-dir" => {
                    for p in bluestream::agents::install_skills_into(std::path::Path::new(dir))? {
                        println!("✓ skill written to {}", p.display());
                    }
                    Ok(())
                }
                _ => Err("usage: bluestream-cli setup-agent [--skills-dir DIR]".into()),
            }
        }
        Some(("mcp-config", _)) => {
            println!(
                "{}",
                bluestream::agents::mcp_json(&bluestream::agents::cli_path())
            );
            Ok(())
        }
        Some(("skill", rest)) => {
            match rest.first().map(String::as_str) {
                None | Some("bluestream") => print!("{}", bluestream::agents::SKILL_MD),
                Some("interviewee" | "bluestream-interviewee") => {
                    print!("{}", bluestream::agents::INTERVIEWEE_SKILL_MD);
                }
                Some(other) => {
                    return Err(format!(
                        "unknown skill: {other} (bluestream or interviewee)"
                    ))
                }
            }
            Ok(())
        }
        Some(("status", _)) => {
            let s = api()?.get("/v1/status")?;
            println!("{}", serde_json::to_string_pretty(&s).unwrap_or_default());
            Ok(())
        }
        Some(("pair", _)) => {
            let s = api()?.get("/v1/status")?;
            println!(
                "This computer: {}",
                s["device_name"].as_str().unwrap_or("?")
            );
            println!(
                "Address:       {}",
                s["link_address"].as_str().unwrap_or("?")
            );
            println!(
                "Pairing code:  {}",
                s["pairing_code"].as_str().unwrap_or("?")
            );
            println!("Mode:          {}", s["role"].as_str().unwrap_or("?"));
            Ok(())
        }
        Some(("discover", _)) => {
            let found = api()?.get("/v1/discovered")?;
            let list = found.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("(nothing found yet — the other computer must be running bluestream on the same network)");
            }
            list.iter().for_each(|d| {
                println!(
                    "{}  {}  ({}){}",
                    d["address"].as_str().unwrap_or("?"),
                    d["name"].as_str().unwrap_or("?"),
                    d["device_id"].as_str().unwrap_or("?"),
                    if d["accepts"].as_bool().unwrap_or(false) {
                        ""
                    } else {
                        "  [not accepting connections]"
                    }
                )
            });
            Ok(())
        }
        Some(("prompter", _)) => {
            let s = api()?.get("/v1/status")?;
            match s["prompter_url"].as_str() {
                Some(u) => println!("{u}"),
                None => {
                    println!("The teleprompter is off (turn it on in Settings or with Ctrl+Alt+T).")
                }
            }
            Ok(())
        }
        Some(("stream", rest)) => {
            let api = api()?;
            let open = api.post(
                "/v1/streams",
                &json!({"reply_to": flag(rest, "--reply-to")}),
            )?;
            let id = open["stream_id"]
                .as_str()
                .ok_or("stream did not start")?
                .to_owned();
            // Forward stdin as it arrives (not line-buffered: tokens show up live).
            let mut stdin = std::io::stdin().lock();
            let mut buf = [0u8; 4096];
            let mut pending: Vec<u8> = Vec::new();
            loop {
                let n = stdin.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                pending.extend_from_slice(&buf[..n]);
                // Only send complete UTF-8; keep a split multi-byte char for next time.
                let valid = match std::str::from_utf8(&pending) {
                    Ok(_) => pending.len(),
                    Err(e) => e.valid_up_to(),
                };
                if valid > 0 {
                    let text = String::from_utf8_lossy(&pending[..valid]).into_owned();
                    api.post(&format!("/v1/streams/{id}/append"), &json!({"text": text}))?;
                    pending.drain(..valid);
                }
            }
            let r = api.post(&format!("/v1/streams/{id}/finish"), &json!({}))?;
            println!("{}", line(&r));
            Ok(())
        }
        Some(("send", rest)) => {
            let r = api()?.post("/v1/messages", &json!({"content": text_arg(rest)?}))?;
            println!("{}", line(&r));
            Ok(())
        }
        Some(("reply", [id, rest @ ..])) => {
            let r = api()?.post(
                &format!("/v1/messages/{id}/reply"),
                &json!({"content": text_arg(rest)?}),
            )?;
            println!("{}", line(&r));
            Ok(())
        }
        Some(("inbox", rest)) => {
            let unread = !rest.iter().any(|a| a == "--all");
            let list = api()?.get(&format!(
                "/v1/messages?{}",
                encode_query(&[("direction", "in".into()), ("unread", unread.to_string())])
            ))?;
            let items = list.as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                println!("(no messages)");
            }
            items.iter().for_each(|m| println!("{}", line(m)));
            Ok(())
        }
        Some((cmd @ ("read" | "done"), [id])) => {
            let action = if cmd == "read" { "read" } else { "processed" };
            let r = api()?.post(&format!("/v1/messages/{id}/{action}"), &json!({}))?;
            println!("{}", line(&r));
            Ok(())
        }
        Some(("wait", rest)) => {
            let timeout = flag(rest, "--timeout")
                .and_then(|t| t.parse::<u64>().ok())
                .unwrap_or(60)
                * 1000;
            let mut q = vec![("timeout_ms", timeout.to_string())];
            q.extend(flag(rest, "--reply-to").map(|r| ("in_reply_to", r)));
            let r = api()?.get(&format!("/v1/wait?{}", encode_query(&q)))?;
            match r["messages"].as_array() {
                Some(ms) if !ms.is_empty() => ms.iter().for_each(|m| println!("{}", line(m))),
                _ => println!("(timed out)"),
            }
            Ok(())
        }
        _ => {
            print!("{USAGE}");
            Ok(())
        }
    }
}

fn print_voice(v: &Value) {
    let s = &v["settings"];
    let st = &v["status"];
    println!(
        "Voice:      {}{}",
        if s["enabled"].as_bool().unwrap_or(false) {
            "on"
        } else {
            "off"
        },
        if s["enabled"].as_bool().unwrap_or(false) && st["listening"].as_bool().unwrap_or(false) {
            format!(" — listening to {}", st["device"].as_str().unwrap_or("?"))
        } else {
            String::new()
        }
    );
    println!(
        "Speech-to-text: {} · {} · model {}",
        s["provider"].as_str().unwrap_or("?"),
        v["base_url"].as_str().unwrap_or("?"),
        s["model"].as_str().unwrap_or("?")
    );
    println!("API key:    {}", v["key"].as_str().unwrap_or("?"));
    println!(
        "Language:   {} · pause that ends a question: {} ms · device: {}",
        match s["language"].as_str() {
            Some("") | None => "auto",
            Some(l) => l,
        },
        s["pause_ms"],
        match s["device"].as_str() {
            Some("") | None => "Windows default",
            Some(d) => d,
        }
    );
    if let Some(e) = st["error"].as_str() {
        println!("Problem:    {e}");
    }
    if st["sent"].as_u64().unwrap_or(0) > 0 {
        println!(
            "Sent:       {} · last: {}",
            st["sent"],
            st["last_text"].as_str().unwrap_or("")
        );
    }
    if !v["supported"].as_bool().unwrap_or(false) {
        println!("(Listening to calls works on Windows for now.)");
    }
}

fn voice(rest: &[String]) -> Result<(), String> {
    let api = ApiClient::from_local_install;
    match rest.first().map(String::as_str) {
        Some("on") => print_voice(&api()?.post("/v1/voice", &json!({"enabled": true}))?),
        Some("off") => print_voice(&api()?.post("/v1/voice", &json!({"enabled": false}))?),
        Some("devices") => {
            let d = api()?.get("/v1/voice/devices")?;
            d["devices"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .for_each(|n| println!("{}", n.as_str().unwrap_or("?")));
        }
        Some("test") => {
            let secs = rest.get(1).and_then(|s| s.parse().ok()).unwrap_or(20);
            bluestream::voice::test(&bluestream::config::config_dir(), secs, |l| println!("{l}"))?;
        }
        Some("set") => {
            let mut patch = serde_json::Map::new();
            let pairs = [
                ("--provider", "provider"),
                ("--key", "api_key"),
                ("--model", "model"),
                ("--base-url", "base_url"),
                ("--language", "language"),
                ("--vocab", "vocabulary"),
                ("--device", "device"),
            ];
            for (f, k) in pairs {
                if let Some(v) = flag(rest, f) {
                    patch.insert(k.into(), json!(v));
                }
            }
            if let Some(ms) = flag(rest, "--pause") {
                patch.insert(
                    "pause_ms".into(),
                    json!(ms
                        .parse::<u64>()
                        .map_err(|_| "--pause takes milliseconds")?),
                );
            }
            print_voice(&api()?.post("/v1/voice", &Value::Object(patch))?);
        }
        _ => print_voice(&api()?.get("/v1/voice")?),
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
