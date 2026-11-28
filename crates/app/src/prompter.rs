//! Teleprompter: a web page on its own port that shows the conversation —
//! streamed replies appear word by word as they are written — so a phone (or
//! any browser on the local network) can be used as a prompter screen.
//!
//! * pure: [`Feed`] + [`apply`] turn stream pieces / messages into page updates
//! * shell: [`serve`] runs the HTTP server (page + Server-Sent Events stream)
//!
//! Access needs the viewer key (`?k=…`) that the app shows as a link / QR code.

use crate::service::{Service, Snapshot};
use bluestream_core::engine::StreamPiece;
use bluestream_core::message::MessageType;
use bluestream_core::store::{Direction, Record};
use bluestream_transport::secrets_match;
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeSet, VecDeque};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// Seconds between heartbeats on an idle stream (the page reconnects if
/// it hears nothing for a few of these).
pub const HEARTBEAT_SECS: u64 = 10;

/// How many items the page keeps / gets on connect.
pub const FEED_LEN: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    pub id: String,
    /// "in" (from the other computer) or "out" (from this one).
    pub dir: &'static str,
    pub sender: String,
    /// "request" | "response" | "notification" | "system"
    pub kind: &'static str,
    pub reply_to: Option<String>,
    pub text: String,
    /// Still being written (streaming).
    pub live: bool,
    pub ts: u64,
    #[serde(skip)]
    last_seq: u64,
}

/// What a viewer page needs to apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// New or replaced item (show it in full).
    Item(Item),
    /// Text appended to a live item.
    Delta { id: String, text: String },
}

impl Update {
    pub fn to_json(&self) -> String {
        match self {
            Update::Item(item) => json!({"type": "item", "item": item}).to_string(),
            Update::Delta { id, text } => {
                json!({"type": "delta", "id": id, "text": text}).to_string()
            }
        }
    }
}

/// The recent conversation as the prompter shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Feed {
    items: VecDeque<Item>,
    finalized: BTreeSet<String>,
}

fn dir_label(d: Direction) -> &'static str {
    match d {
        Direction::Inbound => "in",
        Direction::Outbound => "out",
    }
}

fn kind_label(t: MessageType) -> &'static str {
    match t {
        MessageType::Request => "request",
        MessageType::Response => "response",
        MessageType::Notification => "notification",
        MessageType::System => "system",
    }
}

/// Pure: the prompter view of a stored message.
pub fn item_from_record(r: &Record) -> Item {
    Item {
        id: r.message.id.to_string(),
        dir: dir_label(r.direction),
        sender: r.message.sender.to_string(),
        kind: kind_label(r.message.kind.message_type()),
        reply_to: r.message.kind.correlation_id().map(|c| c.to_string()),
        text: r.message.content.as_str().to_owned(),
        live: false,
        ts: r.message.timestamp.0,
        last_seq: 0,
    }
}

pub enum Input<'a> {
    Piece(&'a StreamPiece, u64),
    Message(&'a Record),
}

fn trimmed(mut items: VecDeque<Item>) -> VecDeque<Item> {
    while items.len() > FEED_LEN {
        items.pop_front();
    }
    items
}

/// Pure: apply one input. Returns the new feed and the update to broadcast
/// (`None` when nothing visible changed, e.g. a duplicate chunk).
pub fn apply(feed: Feed, input: Input<'_>) -> (Feed, Option<Update>) {
    let Feed {
        mut items,
        mut finalized,
    } = feed;
    let update = match input {
        Input::Piece(p, now_ms) => {
            let id = p.stream_id.to_string();
            match items.iter_mut().find(|i| i.id == id) {
                _ if finalized.contains(&id) => None, // final text already shown
                Some(item) if p.seq <= item.last_seq => None,
                Some(item) => {
                    item.text.push_str(&p.text);
                    item.last_seq = p.seq;
                    Some(Update::Delta {
                        id,
                        text: p.text.clone(),
                    })
                }
                None => {
                    let item = Item {
                        id,
                        dir: dir_label(p.direction),
                        sender: p.sender.to_string(),
                        kind: if p.reply_to.is_some() {
                            "response"
                        } else {
                            "request"
                        },
                        reply_to: p.reply_to.as_ref().map(|r| r.to_string()),
                        text: p.text.clone(),
                        live: true,
                        ts: now_ms,
                        last_seq: p.seq,
                    };
                    items.push_back(item.clone());
                    Some(Update::Item(item))
                }
            }
        }
        Input::Message(r) => {
            let item = item_from_record(r);
            if finalized.contains(&item.id) {
                None
            } else {
                finalized.insert(item.id.clone());
                match items.iter_mut().find(|i| i.id == item.id) {
                    Some(existing) => *existing = item.clone(),
                    None => items.push_back(item.clone()),
                }
                Some(Update::Item(item))
            }
        }
    };
    // Keep the "already final" set bounded along with the feed.
    if finalized.len() > FEED_LEN * 50 {
        let keep: BTreeSet<String> = items.iter().map(|i| i.id.clone()).collect();
        finalized.retain(|id| keep.contains(id));
    }
    (
        Feed {
            items: trimmed(items),
            finalized,
        },
        update,
    )
}

pub fn snapshot_json(feed: &Feed) -> String {
    json!({"type": "snapshot", "items": feed.items}).to_string()
}

// ---- shell -------------------------------------------------------------------

/// Shared feed + connected viewers.
#[derive(Clone, Default)]
pub struct Hub {
    inner: Arc<Mutex<(Feed, Vec<Sender<String>>)>>,
    pub enabled: Arc<AtomicBool>,
}

impl Hub {
    fn push(&self, input: Input<'_>) {
        if let Ok(mut guard) = self.inner.lock() {
            let (feed, subs) = &mut *guard;
            let (next, update) = apply(std::mem::take(feed), input);
            *feed = next;
            if let Some(u) = update {
                let text = u.to_json();
                subs.retain(|s| s.send(text.clone()).is_ok());
            }
        }
    }

    fn subscribe(&self) -> Option<(String, std::sync::mpsc::Receiver<String>)> {
        let (tx, rx) = channel();
        let mut guard = self.inner.lock().ok()?;
        let snapshot = snapshot_json(&guard.0);
        guard.1.push(tx);
        Some((snapshot, rx))
    }

    pub fn viewers(&self) -> usize {
        self.inner.lock().map(|g| g.1.len()).unwrap_or(0)
    }

    /// Feed the hub from the service: stored messages + live stream pieces.
    pub fn attach(&self, service: &Service) {
        let recent = |snap: &Snapshot| -> Vec<Record> {
            let skip = snap.records.len().saturating_sub(FEED_LEN);
            snap.records.iter().skip(skip).cloned().collect()
        };
        recent(&service.snapshot())
            .iter()
            .for_each(|r| self.push(Input::Message(r)));
        let hub = self.clone();
        service.subscribe(move |snap, _| {
            recent(snap)
                .iter()
                .for_each(|r| hub.push(Input::Message(r)))
        });
        let hub = self.clone();
        service
            .subscribe_streams(move |piece| hub.push(Input::Piece(piece, crate::service::now().0)));
    }
}

/// Pure: value of a query parameter.
pub fn query_param<'a>(url: &'a str, name: &str) -> Option<&'a str> {
    url.split_once('?')?.1.split('&').find_map(|kv| {
        kv.split_once('=')
            .filter(|(k, _)| *k == name)
            .map(|(_, v)| v)
    })
}

fn respond_html(req: tiny_http::Request, status: u16, body: String) {
    let resp = tiny_http::Response::from_string(body).with_status_code(status);
    let resp = match tiny_http::Header::from_bytes("Content-Type", "text/html; charset=utf-8") {
        Ok(h) => resp.with_header(h),
        Err(()) => resp,
    };
    let _ = req.respond(resp);
}

fn stream_events(req: tiny_http::Request, hub: Hub) {
    let Some((snapshot, rx)) = hub.subscribe() else {
        return;
    };
    let mut w = req.into_writer();
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-cache\r\nConnection: close\r\nX-Accel-Buffering: no\r\n\r\n";
    let send = |w: &mut Box<dyn Write + Send>, data: &str| -> bool {
        w.write_all(format!("data: {data}\n\n").as_bytes())
            .and_then(|()| w.flush())
            .is_ok()
    };
    // `retry:` tells the browser to reconnect after 2 s if the stream drops.
    if w.write_all(head.as_bytes()).is_err()
        || w.write_all(b"retry: 2000\n\n").is_err()
        || !send(&mut w, &snapshot)
    {
        return;
    }
    loop {
        if !hub.enabled.load(Ordering::Relaxed) {
            let _ = send(&mut w, &json!({"type": "off"}).to_string());
            return;
        }
        let ok = match rx.recv_timeout(Duration::from_secs(HEARTBEAT_SECS)) {
            Ok(event) => send(&mut w, &event),
            // A real event (not a comment), so the page can tell the stream is
            // alive and reconnect when heartbeats stop.
            Err(RecvTimeoutError::Timeout) => send(&mut w, r#"{"type":"ping"}"#),
            Err(RecvTimeoutError::Disconnected) => false,
        };
        if !ok {
            return; // viewer went away
        }
    }
}

const FORBIDDEN: &str = "<!doctype html><meta name=viewport content='width=device-width'><body style='font:18px system-ui;background:#111;color:#ddd;padding:2em'><h2>bluestream teleprompter</h2><p>This link needs its key. Open it from the QR code or link in the bluestream app (Settings → Teleprompter).</p>";
const OFF: &str = "<!doctype html><meta name=viewport content='width=device-width'><body style='font:18px system-ui;background:#111;color:#ddd;padding:2em'><h2>Teleprompter is off</h2><p>Turn it on in bluestream (Settings → Teleprompter, or Ctrl+Alt+T).</p>";

/// Serve the teleprompter on `0.0.0.0:port` (runs in background threads).
pub fn serve(port: u16, key: String, hub: Hub) -> Result<(), String> {
    let server = tiny_http::Server::http(("0.0.0.0", port))
        .map_err(|e| format!("teleprompter port {port}: {e}"))?;
    thread::spawn(move || {
        for req in server.incoming_requests() {
            let (hub, key) = (hub.clone(), key.clone());
            thread::spawn(move || {
                let url = req.url().to_owned();
                let path = url.split('?').next().unwrap_or("/");
                let authorized = query_param(&url, "k").is_some_and(|k| secrets_match(k, &key));
                match (path, authorized, hub.enabled.load(Ordering::Relaxed)) {
                    (_, false, _) => respond_html(req, 403, FORBIDDEN.into()),
                    (_, true, false) => respond_html(req, 503, OFF.into()),
                    ("/", true, true) => respond_html(req, 200, PAGE.into()),
                    ("/events", true, true) => stream_events(req, hub),
                    _ => respond_html(req, 404, "not found".into()),
                }
            });
        }
    });
    Ok(())
}

/// The prompter page (vanilla HTML/JS, works on any phone browser).
pub const PAGE: &str = r##"<!doctype html>
<html lang="en"><head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<meta name="apple-mobile-web-app-capable" content="yes">
<meta name="mobile-web-app-capable" content="yes">
<meta name="theme-color" content="#000">
<title>bluestream teleprompter</title>
<style>
  :root { --size: 34px; }
  * { box-sizing: border-box; }
  html, body { margin: 0; background: #000; color: #f2f2f2; height: 100%; }
  body { font-family: system-ui, -apple-system, "Segoe UI", Roboto, sans-serif; }
  #scroller { position: fixed; inset: 0; overflow-y: auto; padding: 18vh 6vw 60vh; scroll-behavior: auto; }
  body.mirror #scroller { transform: scaleX(-1); }
  .item { margin: 0 0 1.4em; white-space: pre-wrap; overflow-wrap: anywhere; }
  .meta { font-size: 13px; color: #8a8a8a; letter-spacing: .04em; text-transform: uppercase; margin-bottom: .3em; }
  .text { font-size: var(--size); line-height: 1.35; font-weight: 500; }
  .item.out .text { font-size: calc(var(--size) * .55); color: #9aa4ad; font-weight: 400; }
  .item .text.code { font-family: ui-monospace, "Cascadia Mono", Consolas, Menlo, monospace; font-size: calc(var(--size) * .62); line-height: 1.3; font-weight: 400; white-space: pre; overflow-x: auto; }
  .item.live .text::after { content: "▍"; color: #4cc2ff; animation: blink 1s steps(1) infinite; }
  @keyframes blink { 50% { opacity: 0; } }
  body.hide-mine .item.out { display: none; }
  #empty { color: #777; font-size: 20px; text-align: center; margin-top: 20vh; }
  #bar { position: fixed; left: 0; right: 0; bottom: 0; display: flex; flex-wrap: wrap; gap: 8px; justify-content: center;
         padding: 10px 10px calc(10px + env(safe-area-inset-bottom)); background: rgba(20,20,20,.92);
         transition: transform .25s; z-index: 5; }
  body.hide-bar #bar { transform: translateY(110%); }
  #bar button { background: #2c2c2c; color: #eee; border: 0; border-radius: 10px; padding: 10px 14px; font-size: 15px; }
  #bar button.on { background: #1e88e5; }
  #dot { position: fixed; top: 10px; right: 12px; width: 10px; height: 10px; border-radius: 50%; background: #757575; z-index: 6; }
  #dot.up { background: #6ccb5f; }
  #net { position: fixed; top: 6px; right: 28px; font-size: 12px; color: #999; z-index: 6; }
  #speed { color: #bbb; font-size: 14px; align-self: center; min-width: 3.5em; text-align: center; }
</style>
</head>
<body class="hide-mine">
<div id="dot" title="connection"></div><div id="net"></div>
<div id="scroller"><div id="feed"></div><div id="empty">Waiting for text…<br><small>Text sent to this computer appears here as it is written.</small></div></div>
<div id="bar">
  <button id="smaller">A−</button><button id="bigger">A+</button>
  <button id="follow" class="on">Follow</button>
  <button id="play">▶ Scroll</button><button id="slower">−</button><span id="speed"></span><button id="faster">+</button>
  <button id="mine" class="on">Hide mine</button>
  <button id="mirror">Mirror</button>
  <button id="clear">Clear</button>
  <button id="full">⛶</button>
</div>
<script>
(() => {
  const key = new URLSearchParams(location.search).get("k") || "";
  const $ = (id) => document.getElementById(id);
  const feed = $("feed"), scroller = $("scroller"), empty = $("empty");
  const store = (k, v) => { try { v === undefined ? 0 : localStorage.setItem("bs." + k, JSON.stringify(v)); return JSON.parse(localStorage.getItem("bs." + k)); } catch { return null; } };
  const state = {
    size: store("size") || 34, follow: store("follow") ?? true, mine: store("hideMine") ?? true,
    mirror: store("mirror") ?? false, speed: store("speed") || 40, playing: false,
  };
  const items = new Map();

  function apply() {
    document.documentElement.style.setProperty("--size", state.size + "px");
    document.body.classList.toggle("mirror", state.mirror);
    document.body.classList.toggle("hide-mine", state.mine);
    $("follow").classList.toggle("on", state.follow);
    $("mine").classList.toggle("on", state.mine);
    $("mirror").classList.toggle("on", state.mirror);
    $("play").classList.toggle("on", state.playing);
    $("play").textContent = state.playing ? "❚❚ Scroll" : "▶ Scroll";
    $("speed").textContent = state.speed + " px/s";
    ["size", "follow", "mirror", "speed"].forEach((k) => store(k, state[k]));
    store("hideMine", state.mine);
  }

  function label(it) {
    const who = it.dir === "in" ? "from " + it.sender : "sent";
    const what = it.kind === "response" ? "reply" : it.kind;
    const when = new Date(it.ts).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    return `${what} · ${who} · ${when}${it.live ? " · live" : ""}`;
  }

  // Code answers (coding problems) are shown in a monospace font, without markdown fences.
  function show(el, text) {
    const t = text.replace(/^\s*```[a-zA-Z0-9]*\n?/, "").replace(/\n?```\s*$/, "");
    const node = el.querySelector(".text");
    node.textContent = t;
    node.classList.toggle("code", /^\s*(class |def |import |from |n\s*=|for |if |#)/.test(t) || /\n {4}\S/.test(t));
  }

  function render(it) {
    let el = items.get(it.id);
    if (!el) {
      el = document.createElement("div");
      el.innerHTML = '<div class="meta"></div><div class="text"></div>';
      feed.appendChild(el);
      items.set(it.id, el);
    }
    el.className = "item " + it.kind + " " + it.dir + (it.live ? " live" : "");
    el.dataset.live = it.live ? "1" : "";
    el._it = it;
    el.querySelector(".meta").textContent = label(it);
    show(el, it.text);
    while (items.size > 40) { const [id, first] = items.entries().next().value; first.remove(); items.delete(id); }
    empty.style.display = items.size ? "none" : "block";
  }

  // Follow: when something new arrives, put the START of it at the top of the screen and
  // stay there while the answer is written, so it reads from its first word. (A reply whose
  // question is shown anchors on the question, so both stay in view.)
  let anchored = null, setTop = -1;
  function anchor() {
    const shown = [...feed.children].filter((e) => e.offsetHeight > 0);
    let el = shown[shown.length - 1];
    const q = el && el._it.reply_to && items.get(el._it.reply_to);
    if (q && q.offsetHeight > 0) el = q;
    return el || null;
  }
  function followNow(force) {
    if (!state.follow || state.playing) return;
    const el = anchor();
    if (!el) return;
    const want = Math.max(0, el.offsetTop - 12);
    if (el !== anchored || force) anchored = el;
    // Same item: only finish the jump (a short new reply can't reach the top until it grows),
    // and never if you've scrolled yourself since.
    else if (Math.abs(scroller.scrollTop - setTop) > 2 || scroller.scrollTop >= want - 2) return;
    scroller.scrollTop = want;
    setTop = scroller.scrollTop;
  }

  function onEvent(msg) {
    if (msg.type === "snapshot") { feed.innerHTML = ""; items.clear(); anchored = null; msg.items.forEach(render); }
    else if (msg.type === "ping") return;
    else if (msg.type === "item") render(msg.item);
    else if (msg.type === "delta") {
      const el = items.get(msg.id);
      if (el) { el._it.text += msg.text; show(el, el._it.text); }
    } else if (msg.type === "off") { status("teleprompter turned off"); }
    empty.style.display = items.size ? "none" : "block";
    followNow();
  }

  // ---- connection: stays up for as long as the page is open ----------------
  // Phones drop background connections (screen off, app switch) and browsers
  // sometimes stop retrying, so we watch the stream ourselves: the server sends
  // a heartbeat every 10 s; if nothing arrives for 25 s, or the page becomes
  // visible again, or the stream errors, we reconnect. Every (re)connect starts
  // with a full snapshot, so nothing is missed while disconnected.
  let es = null, lastEvent = 0, retryTimer = null, attempts = 0;
  function status(text) { $("net").textContent = text || ""; $("dot").className = text ? "" : "up"; }
  function connect() {
    clearTimeout(retryTimer);
    if (es) es.close();
    status(attempts ? "reconnecting…" : "connecting…");
    es = new EventSource("/events?k=" + encodeURIComponent(key) + "&t=" + Date.now());
    es.onopen = () => { attempts = 0; lastEvent = Date.now(); status(""); };
    es.onmessage = (e) => {
      lastEvent = Date.now();
      if (attempts) { attempts = 0; }
      status("");
      try { onEvent(JSON.parse(e.data)); } catch {}
    };
    es.onerror = () => {
      status("reconnecting…");
      if (es.readyState === EventSource.CLOSED) retry();   // browser gave up: we don't
    };
  }
  function retry() {
    clearTimeout(retryTimer);
    attempts++;
    retryTimer = setTimeout(connect, Math.min(1000 * attempts, 5000));
  }
  setInterval(() => { if (Date.now() - lastEvent > 25000) retry(); }, 5000);
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible" && Date.now() - lastEvent > 12000) connect();
  });
  window.addEventListener("online", connect);
  window.addEventListener("pageshow", (e) => { if (e.persisted) connect(); });

  // Steady scrolling for reading at your own pace.
  let last = 0;
  function tick(t) {
    if (state.playing && last) scroller.scrollTop += state.speed * (t - last) / 1000;
    last = t;
    requestAnimationFrame(tick);
  }
  requestAnimationFrame(tick);

  // Controls hide after a while; tap anywhere to bring them back.
  let hideTimer;
  function showBar() { document.body.classList.remove("hide-bar"); clearTimeout(hideTimer); hideTimer = setTimeout(() => document.body.classList.add("hide-bar"), 4000); }
  scroller.addEventListener("click", showBar);
  scroller.addEventListener("touchstart", showBar, { passive: true });
  scroller.addEventListener("wheel", () => { if (state.follow) { state.follow = false; apply(); } }, { passive: true });

  $("smaller").onclick = () => { state.size = Math.max(14, state.size - 4); apply(); showBar(); };
  $("bigger").onclick = () => { state.size = Math.min(120, state.size + 4); apply(); showBar(); };
  $("follow").onclick = () => { state.follow = !state.follow; apply(); followNow(true); showBar(); };
  $("play").onclick = () => { state.playing = !state.playing; apply(); showBar(); };
  $("slower").onclick = () => { state.speed = Math.max(5, state.speed - 5); apply(); showBar(); };
  $("faster").onclick = () => { state.speed = Math.min(400, state.speed + 5); apply(); showBar(); };
  $("mine").onclick = () => { state.mine = !state.mine; apply(); followNow(true); showBar(); };
  $("mirror").onclick = () => { state.mirror = !state.mirror; apply(); showBar(); };
  $("clear").onclick = () => { feed.innerHTML = ""; items.clear(); empty.style.display = "block"; showBar(); };
  $("full").onclick = () => { (document.fullscreenElement ? document.exitFullscreen() : document.documentElement.requestFullscreen?.())?.catch?.(() => {}); };

  // Keep the phone screen on while reading.
  async function wake() { try { await navigator.wakeLock?.request("screen"); } catch {} }
  document.addEventListener("visibilitychange", () => { if (document.visibilityState === "visible") wake(); });
  wake();

  apply(); showBar(); connect();
})();
</script>
</body></html>
"##;

#[cfg(test)]
mod tests {
    use super::*;
    use bluestream_core::ids::{
        Content, ConversationId, DeviceId, MessageId, Recipient, Timestamp,
    };
    use bluestream_core::lifecycle::Status;
    use bluestream_core::message::{Message, MessageKind, Metadata};

    fn piece(id: &str, seq: u64, text: &str) -> StreamPiece {
        StreamPiece {
            stream_id: MessageId::parse(id).unwrap(),
            direction: Direction::Inbound,
            sender: DeviceId::parse("laptop-b").unwrap(),
            reply_to: Some(MessageId::parse("q1").unwrap()),
            seq,
            text: text.into(),
        }
    }

    fn record(id: &str, text: &str) -> Record {
        Record {
            message: Message {
                id: MessageId::parse(id).unwrap(),
                conversation_id: ConversationId::parse("c").unwrap(),
                sender: DeviceId::parse("laptop-b").unwrap(),
                recipient: Recipient::AnyPeer,
                kind: MessageKind::Response {
                    correlation_id: MessageId::parse("q1").unwrap(),
                },
                content: Content::parse(text).unwrap(),
                timestamp: Timestamp(5),
                seq: 1,
                metadata: Metadata::new(),
            },
            direction: Direction::Inbound,
            status: Status::Received,
            updated_at: Timestamp(5),
        }
    }

    #[test]
    fn live_pieces_then_final_message() {
        let (f, u1) = apply(Feed::default(), Input::Piece(&piece("s1", 1, "Hel"), 1));
        assert!(
            matches!(u1, Some(Update::Item(ref i)) if i.live && i.text == "Hel" && i.kind == "response")
        );
        let (f, u2) = apply(f, Input::Piece(&piece("s1", 2, "lo"), 2));
        assert_eq!(
            u2,
            Some(Update::Delta {
                id: "s1".into(),
                text: "lo".into()
            })
        );
        let (f, dup) = apply(f, Input::Piece(&piece("s1", 2, "lo"), 3));
        assert_eq!(dup, None, "duplicate chunk ignored");
        let (f, fin) = apply(f, Input::Message(&record("s1", "Hello")));
        assert!(matches!(fin, Some(Update::Item(ref i)) if !i.live && i.text == "Hello"));
        assert_eq!(f.items.len(), 1, "final replaces the live item");
        let (f, late) = apply(f, Input::Piece(&piece("s1", 3, "!"), 4));
        assert_eq!(late, None, "late chunks after the final are ignored");
        let (_, again) = apply(f, Input::Message(&record("s1", "Hello")));
        assert_eq!(again, None, "re-published messages don't re-render");
    }

    #[test]
    fn feed_is_bounded_and_json_is_well_formed() {
        let f = (0..FEED_LEN + 10).fold(Feed::default(), |f, i| {
            apply(f, Input::Message(&record(&format!("m{i}"), "x"))).0
        });
        assert_eq!(f.items.len(), FEED_LEN);
        let v: serde_json::Value = serde_json::from_str(&snapshot_json(&f)).unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), FEED_LEN);
        assert_eq!(v["items"][0]["dir"], "in");
    }

    #[test]
    fn query_params() {
        assert_eq!(query_param("/events?k=abc&x=1", "k"), Some("abc"));
        assert_eq!(query_param("/events?x=1", "k"), None);
        assert_eq!(query_param("/", "k"), None);
    }
}
