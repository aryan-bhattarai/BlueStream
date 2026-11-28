//! Local HTTP API for agents, scripts, the CLI and the MCP bridge.
//!
//! Bound to 127.0.0.1 only; every request needs `Authorization: Bearer <token>`.
//! Request parsing and response shaping are pure functions; only `serve`
//! touches the network.

use crate::service::{Service, Snapshot};
use bluestream_core::engine::{Draft, DraftKind, LinkView};
use bluestream_core::frame::ReceiptStatus;
use bluestream_core::ids::{Content, ConversationId, MessageId};
use bluestream_core::lifecycle::Status;
use bluestream_core::message::{Metadata, WireMessage};
use bluestream_core::store::{Direction, Record};
use serde_json::{json, Value};
use std::io::Read;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// Saves a PNG of the panel to the given path.
pub type ScreenshotHook = Arc<dyn Fn(std::path::PathBuf) -> Result<(), String> + Send + Sync>;

/// Optional capabilities the hosting process adds to the API.
#[derive(Clone, Default)]
pub struct Extras {
    /// Show the panel (optionally on a tab: receive|send|agent|docs|settings).
    pub ui_show: Option<Arc<dyn Fn(Option<String>) + Send + Sync>>,
    /// Save a PNG of the panel to the given path.
    pub ui_screenshot: Option<ScreenshotHook>,
    /// Extra status fields: pairing code, teleprompter link, discovered computers…
    pub info: Option<Arc<dyn Fn() -> Value + Send + Sync>>,
    /// Data folder: enables the knowledge-base and agent routes + the form.
    pub config_dir: Option<std::path::PathBuf>,
}

// ---- pure: views -----------------------------------------------------------

pub fn status_label(s: Status) -> &'static str {
    match s {
        Status::Created => "created",
        Status::Queued => "queued",
        Status::Sent { .. } => "sent",
        Status::Retrying { .. } => "retrying",
        Status::Delivered => "delivered",
        Status::Received => "unread",
        Status::Read => "read",
        Status::Processed => "processed",
        Status::Failed { .. } => "failed",
    }
}

pub fn record_view(r: &Record) -> Value {
    let wire = WireMessage::from(r.message.clone());
    let mut v = serde_json::to_value(wire).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut v {
        map.insert(
            "direction".into(),
            json!(if r.direction == Direction::Inbound {
                "in"
            } else {
                "out"
            }),
        );
        map.insert("status".into(), json!(status_label(r.status)));
    }
    v
}

pub fn status_view(snap: &Snapshot, last_agent_call_ms: u64) -> Value {
    let (link, peer) = match &snap.link {
        LinkView::Up { peer } => ("up", json!({"id": peer.id.as_str(), "name": peer.name})),
        LinkView::Handshaking => ("connecting", Value::Null),
        LinkView::Down => ("down", Value::Null),
    };
    json!({
        "device_id": snap.device.as_str(),
        "link": link,
        "peer": peer,
        "unread": snap.unread,
        "queued": snap.records.iter().filter(|r| matches!(r.status, Status::Queued | Status::Retrying { .. })).count(),
        "transport": snap.transport_note,
        "role": snap.role,
        "last_agent_call_ms": last_agent_call_ms,
    })
}

/// Filters for `GET /v1/messages`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    pub direction: Option<Direction>,
    pub unread_only: bool,
    pub conversation_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub limit: usize,
    pub timeout_ms: u64,
}

pub fn parse_query(qs: &str) -> Query {
    qs.split('&').filter_map(|kv| kv.split_once('=')).fold(
        Query {
            limit: 50,
            timeout_ms: 30_000,
            ..Query::default()
        },
        |q, (k, v)| {
            let v = percent_decode(v);
            match k {
                "direction" => Query {
                    direction: match v.as_str() {
                        "in" => Some(Direction::Inbound),
                        "out" => Some(Direction::Outbound),
                        _ => None,
                    },
                    ..q
                },
                "unread" => Query {
                    unread_only: v == "true" || v == "1",
                    ..q
                },
                "conversation_id" => Query {
                    conversation_id: Some(v),
                    ..q
                },
                "in_reply_to" => Query {
                    in_reply_to: Some(v),
                    ..q
                },
                "limit" => Query {
                    limit: v.parse().unwrap_or(q.limit).clamp(1, 1000),
                    ..q
                },
                "timeout_ms" => Query {
                    timeout_ms: v.parse().unwrap_or(q.timeout_ms).min(300_000),
                    ..q
                },
                _ => q,
            }
        },
    )
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let hex = |i: usize| {
        bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok())
    };
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match (bytes[i], hex(i)) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b'+', _) => {
                out.push(b' ');
                i += 1;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn matches(q: &Query, r: &Record) -> bool {
    q.direction.is_none_or(|d| d == r.direction)
        && (!q.unread_only || (r.direction == Direction::Inbound && r.status == Status::Received))
        && q.conversation_id
            .as_deref()
            .is_none_or(|c| r.message.conversation_id.as_str() == c)
        && q.in_reply_to.as_deref().is_none_or(|id| {
            r.message
                .kind
                .correlation_id()
                .is_some_and(|c| c.as_str() == id)
        })
}

/// Newest last, at most `limit`.
pub fn select<'a>(snap: &'a Snapshot, q: &Query) -> Vec<&'a Record> {
    let all: Vec<&Record> = snap.records.iter().filter(|r| matches(q, r)).collect();
    let skip = all.len().saturating_sub(q.limit);
    all.into_iter().skip(skip).collect()
}

/// Pure: JSON body of `POST /v1/messages` → draft.
pub fn parse_send(body: &Value, reply_to: Option<MessageId>) -> Result<Draft, String> {
    let content = body
        .get("content")
        .and_then(Value::as_str)
        .ok_or("missing \"content\" (string)")?;
    let content = Content::parse(content).map_err(|e| e.to_string())?;
    let metadata: Metadata = match body.get("metadata") {
        None | Some(Value::Null) => Metadata::new(),
        Some(m) => serde_json::from_value(m.clone())
            .map_err(|_| "metadata must be an object of strings")?,
    };
    let conversation_id = match body.get("conversation_id").and_then(Value::as_str) {
        Some(c) => Some(ConversationId::parse(c).map_err(|e| format!("conversation_id: {e}"))?),
        None => None,
    };
    let kind = match (
        reply_to,
        body.get("message_type")
            .and_then(Value::as_str)
            .unwrap_or("request"),
    ) {
        (Some(to), _) => DraftKind::Reply { to },
        (None, "request") => DraftKind::Request { conversation_id },
        (None, "notification") => DraftKind::Notification { conversation_id },
        (None, other) => {
            return Err(format!(
                "message_type must be request or notification, not {other:?}"
            ))
        }
    };
    Ok(Draft {
        kind,
        content,
        metadata,
    })
}

// ---- shell: server -----------------------------------------------------------

fn error(status: u16, code: &str, message: impl Into<String>) -> (u16, Value) {
    (
        status,
        json!({"error": {"code": code, "message": message.into()}}),
    )
}

fn handle(
    service: &Service,
    extras: &Extras,
    method: &str,
    path: &str,
    qs: &str,
    raw: &[u8],
) -> (u16, Value) {
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    if let Some(dir) = &extras.config_dir {
        if let Some(answer) = crate::kb_api::handle(dir, method, &segments, qs, raw) {
            return answer;
        }
        if let Some(answer) = crate::voice::handle(dir, method, &segments, raw) {
            return answer;
        }
    }
    let body_text = String::from_utf8_lossy(raw);
    let body: &str = &body_text;
    let parse_body =
        || serde_json::from_str::<Value>(if body.trim().is_empty() { "{}" } else { body });
    let msg_id =
        |s: &str| MessageId::parse(s).map_err(|e| error(400, "validation_failed", e.to_string()));
    let snap = service.snapshot();
    match (method, segments.as_slice()) {
        ("GET", ["v1", "status"]) => {
            let mut v = status_view(&snap, service.last_agent_call_ms());
            if let (Some(info), Value::Object(map)) = (&extras.info, &mut v) {
                if let Value::Object(more) = info() {
                    map.extend(more);
                }
            }
            (200, v)
        }
        ("GET", ["v1", "discovered"]) => {
            let found = extras
                .info
                .as_ref()
                .map(|f| f()["discovered"].clone())
                .unwrap_or(Value::Array(vec![]));
            (200, found)
        }
        // Streaming: open, append (shown live on the other side), finish (sent as one message).
        ("POST", ["v1", "streams"]) => {
            let reply_to = match parse_body()
                .ok()
                .and_then(|b| b.get("reply_to").and_then(Value::as_str).map(str::to_owned))
            {
                Some(r) => match msg_id(&r) {
                    Ok(id) => Some(id),
                    Err(e) => return e,
                },
                None => None,
            };
            service.stream_open(reply_to).map_or_else(
                |e| error(400, "rejected", e),
                |id| (201, json!({"stream_id": id.as_str()})),
            )
        }
        ("POST", ["v1", "streams", id, "append"]) => match (msg_id(id), parse_body()) {
            (Err(e), _) => e,
            (_, Err(e)) => error(400, "validation_failed", e.to_string()),
            (Ok(id), Ok(b)) => match b.get("text").and_then(Value::as_str) {
                None => error(400, "validation_failed", "missing \"text\" (string)"),
                Some(t) => service.stream_append(id, t.to_owned()).map_or_else(
                    |e| error(400, "rejected", e),
                    |()| (200, json!({"ok": true})),
                ),
            },
        },
        ("POST", ["v1", "streams", id, "finish"]) => match (msg_id(id), parse_body()) {
            (Err(e), _) => e,
            (_, Err(e)) => error(400, "validation_failed", e.to_string()),
            (Ok(id), Ok(b)) => {
                let content = match b.get("content").and_then(Value::as_str).map(Content::parse) {
                    None => None,
                    Some(Ok(c)) => Some(c),
                    Some(Err(e)) => return error(400, "validation_failed", e.to_string()),
                };
                let metadata: Metadata = match b.get("metadata") {
                    None | Some(Value::Null) => Metadata::new(),
                    Some(m) => match serde_json::from_value(m.clone()) {
                        Ok(m) => m,
                        Err(_) => {
                            return error(
                                400,
                                "validation_failed",
                                "metadata must be an object of strings",
                            )
                        }
                    },
                };
                service
                    .stream_finish(id, content, metadata)
                    .map_or_else(|e| error(400, "rejected", e), |r| (201, record_view(&r)))
            }
        },
        ("GET", ["v1", "messages"]) => {
            let q = parse_query(qs);
            (
                200,
                Value::Array(select(&snap, &q).into_iter().map(record_view).collect()),
            )
        }
        ("GET", ["v1", "messages", id]) => {
            match snap.records.iter().find(|r| r.message.id.as_str() == *id) {
                Some(r) => (200, record_view(r)),
                None => error(404, "not_found", format!("no message {id}")),
            }
        }
        ("POST", ["v1", "messages"]) => match parse_body()
            .map_err(|e| e.to_string())
            .and_then(|b| parse_send(&b, None))
        {
            Ok(d) => service
                .submit(d)
                .map_or_else(|e| error(400, "rejected", e), |r| (201, record_view(&r))),
            Err(e) => error(400, "validation_failed", e),
        },
        ("POST", ["v1", "messages", id, "reply"]) => match msg_id(id) {
            Err(e) => e,
            Ok(to) => match parse_body()
                .map_err(|e| e.to_string())
                .and_then(|b| parse_send(&b, Some(to)))
            {
                Ok(d) => service
                    .submit(d)
                    .map_or_else(|e| error(400, "rejected", e), |r| (201, record_view(&r))),
                Err(e) => error(400, "validation_failed", e),
            },
        },
        ("POST", ["v1", "messages", id, action @ ("read" | "processed")]) => match msg_id(id) {
            Err(e) => e,
            Ok(id) => {
                let status = if *action == "read" {
                    ReceiptStatus::Read
                } else {
                    ReceiptStatus::Processed
                };
                service
                    .mark(id, status)
                    .map_or_else(|e| error(400, "rejected", e), |r| (200, record_view(&r)))
            }
        },
        // Long-poll until an unread incoming message (matching the filters) exists.
        ("GET", ["v1", "wait"]) => {
            let q = Query {
                direction: Some(Direction::Inbound),
                unread_only: true,
                ..parse_query(qs)
            };
            let deadline = Instant::now() + Duration::from_millis(q.timeout_ms);
            loop {
                let snap = service.snapshot();
                let found: Vec<Value> = select(&snap, &q).into_iter().map(record_view).collect();
                if !found.is_empty() {
                    return (200, json!({"timeout": false, "messages": found}));
                }
                if Instant::now() >= deadline {
                    return (200, json!({"timeout": true, "messages": []}));
                }
                thread::sleep(Duration::from_millis(150));
            }
        }
        ("POST", ["v1", "ui", "show"]) => match &extras.ui_show {
            Some(show) => {
                show(crate::prompter::query_param(&format!("?{qs}"), "tab").map(str::to_owned));
                (200, json!({"ok": true}))
            }
            None => error(404, "not_found", "no UI in this process"),
        },
        ("POST", ["v1", "ui", "screenshot"]) => match (
            &extras.ui_screenshot,
            parse_body()
                .ok()
                .and_then(|b| b["path"].as_str().map(std::path::PathBuf::from)),
        ) {
            (None, _) => error(404, "not_found", "no UI in this process"),
            (_, None) => error(400, "validation_failed", "missing \"path\""),
            (Some(shot), Some(path)) => {
                shot(path).map_or_else(|e| error(500, "failed", e), |()| (200, json!({"ok": true})))
            }
        },
        _ => error(404, "not_found", format!("{method} {path}")),
    }
}

/// Serve the API on 127.0.0.1:`port` (blocks; run in a thread).
pub fn serve(port: u16, token: String, service: Service, extras: Extras) -> Result<(), String> {
    let server = Arc::new(
        tiny_http::Server::http(("127.0.0.1", port))
            .map_err(|e| format!("API port {port}: {e}"))?,
    );
    let expected = format!("Bearer {token}");
    // Long-polls (wait) hold a thread each, so keep a generous pool.
    for _ in 0..16 {
        let (server, service, extras, expected) = (
            Arc::clone(&server),
            service.clone(),
            extras.clone(),
            expected.clone(),
        );
        thread::spawn(move || {
            for mut req in server.incoming_requests() {
                let authorized = req
                    .headers()
                    .iter()
                    .any(|h| h.field.equiv("Authorization") && h.value.as_str() == expected);
                let url = req.url().to_owned();
                let (path, qs) = url.split_once('?').unwrap_or((&url, ""));
                // The profile form opens in a browser, so its key is in the link.
                if path == "/kb" && extras.config_dir.is_some() {
                    let token = expected.trim_start_matches("Bearer ");
                    let ok = crate::prompter::query_param(&url, "k")
                        .is_some_and(|k| bluestream_transport::secrets_match(k, token));
                    let (status, page) = if ok {
                        (200, crate::kb_api::FORM)
                    } else {
                        (403, "Open this page from bluestream (it needs its key).")
                    };
                    let resp = tiny_http::Response::from_string(page).with_status_code(status);
                    let resp = match tiny_http::Header::from_bytes(
                        "Content-Type",
                        "text/html; charset=utf-8",
                    ) {
                        Ok(h) => resp.with_header(h),
                        Err(()) => resp,
                    };
                    let _ = req.respond(resp);
                    continue;
                }
                let (status, body) = if authorized {
                    service.note_agent_call();
                    let mut body = Vec::new();
                    // Large enough for a PDF CV upload.
                    let _ = req
                        .as_reader()
                        .take(32 * 1024 * 1024)
                        .read_to_end(&mut body);
                    handle(&service, &extras, req.method().as_str(), path, qs, &body)
                } else {
                    error(401, "unauthorized", "missing or wrong bearer token")
                };
                let resp =
                    tiny_http::Response::from_string(body.to_string()).with_status_code(status);
                let resp = match tiny_http::Header::from_bytes("Content-Type", "application/json") {
                    Ok(h) => resp.with_header(h),
                    Err(()) => resp,
                };
                let _ = req.respond(resp);
            }
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_parsing() {
        let q = parse_query("direction=in&unread=true&limit=5&conversation_id=c%2D1");
        assert_eq!(q.direction, Some(Direction::Inbound));
        assert!(q.unread_only);
        assert_eq!(q.limit, 5);
        assert_eq!(q.conversation_id.as_deref(), Some("c-1"));
        assert_eq!(parse_query("").limit, 50);
    }

    #[test]
    fn send_body_parsing() {
        let d = parse_send(
            &json!({"content": "hi", "message_type": "notification"}),
            None,
        )
        .unwrap();
        assert!(matches!(d.kind, DraftKind::Notification { .. }));
        assert!(parse_send(&json!({}), None).is_err());
        assert!(parse_send(&json!({"content": "x", "message_type": "system"}), None).is_err());
        let to = MessageId::parse("m1").unwrap();
        assert!(matches!(
            parse_send(&json!({"content": "x"}), Some(to)).unwrap().kind,
            DraftKind::Reply { .. }
        ));
    }
}
