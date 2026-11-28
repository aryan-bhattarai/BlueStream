//! End-to-end: two services over a localhost WebSocket link; B is driven through the HTTP
//! API and the MCP tool layer exactly as an agent would.
#![allow(clippy::unwrap_used)]

use bluestream::client::ApiClient;
use bluestream::mcp;
use bluestream::service::{self, inbound, Role, Service, ServiceOptions};
use bluestream_core::engine::{Draft, DraftKind};
use bluestream_core::ids::{Content, DeviceId};
use bluestream_core::message::Metadata;
use bluestream_transport::{Endpoint, ListenSpec};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

fn start(device: &str, role: Role) -> Service {
    service::start(ServiceOptions {
        device: DeviceId::parse(device).unwrap(),
        name: device.into(),
        peer: None,
        role,
        history_path: None,
    })
}

fn eventually<T>(what: &str, f: impl Fn() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn agent_on_b_talks_to_a_over_api_and_mcp() {
    let base = 48_000 + (std::process::id() % 400) as u16;
    let (link_port, api_port) = (base, base + 500);
    let code = "TEST-CODE".to_owned();
    let a = start(
        "laptop-a",
        Role::Listen {
            spec: ListenSpec {
                bind: "127.0.0.1".into(),
                port: link_port,
            },
            code: code.clone(),
        },
    );
    std::thread::sleep(Duration::from_millis(200));
    // A dialer with the wrong pairing code never gets a link.
    let intruder = start(
        "intruder",
        Role::Dial {
            endpoint: Endpoint {
                host: "127.0.0.1".into(),
                port: link_port,
            },
            code: "WRONG-CODE".into(),
        },
    );
    let b = start(
        "laptop-b",
        Role::Dial {
            endpoint: Endpoint {
                host: "127.0.0.1".into(),
                port: link_port,
            },
            code,
        },
    );
    let token = "test-token".to_owned();
    bluestream::api::serve(api_port, token.clone(), b.clone(), Default::default()).unwrap();
    let api = ApiClient {
        port: api_port,
        token,
    };

    eventually("link up", || b.snapshot().is_up().then_some(()));
    eventually("intruder rejected", || {
        intruder
            .snapshot()
            .transport_note
            .contains("pairing code")
            .then_some(())
    });
    assert!(!intruder.snapshot().is_up());

    // Unauthorised requests are refused.
    let bad = ApiClient {
        port: api_port,
        token: "nope".into(),
    };
    assert!(bad.get("/v1/status").is_err());

    // Agent sends through MCP; A receives it.
    let sent = mcp::call_tool(
        &api,
        "bluestream_send",
        &json!({"content": "question from the agent on B"}),
    )
    .unwrap();
    let id = sent["message_id"].as_str().unwrap().to_owned();
    let got = eventually("A receives", || {
        inbound(&a.snapshot())
            .find(|r| r.message.id.as_str() == id)
            .cloned()
    });
    assert_eq!(got.message.content.as_str(), "question from the agent on B");

    // A replies; the agent's wait_for_message returns that reply.
    let a2 = a.clone();
    let reply_to = got.message.id.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        let draft = Draft {
            kind: DraftKind::Reply { to: reply_to },
            content: Content::parse("answer from A").unwrap(),
            metadata: Metadata::new(),
        };
        a2.submit(draft).unwrap();
    });
    let waited = mcp::call_tool(
        &api,
        "bluestream_wait_for_message",
        &json!({"in_reply_to": id, "timeout_s": 10}),
    )
    .unwrap();
    assert_eq!(waited["timeout"], false);
    let reply = &waited["messages"][0];
    assert_eq!(reply["content"], "answer from A");
    assert_eq!(reply["correlation_id"], id.as_str());

    // Agent marks it processed; A's copy of the original sees the receipt? (B->A receipts are for B's inbound.)
    let rid = reply["message_id"].as_str().unwrap();
    let marked = mcp::call_tool(
        &api,
        "bluestream_mark",
        &json!({"message_id": rid, "status": "processed"}),
    )
    .unwrap();
    assert_eq!(marked["status"], "processed");
    eventually("A sees processed receipt", || {
        a.snapshot()
            .records
            .iter()
            .find(|r| r.message.id.as_str() == rid)
            .filter(|r| bluestream::api::status_label(r.status) == "processed")
            .map(|_| ())
    });

    // Status tool reflects the link.
    let status = mcp::call_tool(&api, "bluestream_status", &json!({})).unwrap();
    assert_eq!(status["link"], "up");
    assert_eq!(status["peer"]["id"], "laptop-a");
}

/// Read Server-Sent Events from the teleprompter until `done` says stop.
fn sse_until(
    port: u16,
    key: &str,
    done: impl Fn(&[serde_json::Value]) -> bool,
) -> Vec<serde_json::Value> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(stream, "GET /events?k={key} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut events = vec![];
    for line in BufReader::new(stream).lines() {
        let line = line.unwrap();
        if let Some(data) = line.strip_prefix("data: ") {
            events.push(serde_json::from_str(data).unwrap());
            if done(&events) {
                break;
            }
        }
    }
    events
}

#[test]
fn streamed_reply_reaches_the_teleprompter_live() {
    let base = 45_000 + (std::process::id() % 400) as u16;
    let (link_port, prompter_port) = (base, base + 500);
    let code = "ABCD-EFGH".to_owned();
    let a = start(
        "asker",
        Role::Listen {
            spec: ListenSpec {
                bind: "127.0.0.1".into(),
                port: link_port,
            },
            code: code.clone(),
        },
    );
    std::thread::sleep(Duration::from_millis(200));
    let b = start(
        "answerer",
        Role::Dial {
            endpoint: Endpoint {
                host: "127.0.0.1".into(),
                port: link_port,
            },
            code,
        },
    );
    eventually("link up", || {
        (a.snapshot().is_up() && b.snapshot().is_up()).then_some(())
    });

    // A's teleprompter.
    let hub = bluestream::prompter::Hub::default();
    hub.enabled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    hub.attach(&a);
    bluestream::prompter::serve(prompter_port, "viewer-key".into(), hub.clone()).unwrap();

    // Wrong key is refused.
    let mut s = TcpStream::connect(("127.0.0.1", prompter_port)).unwrap();
    write!(s, "GET /events?k=nope HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut first = String::new();
    BufReader::new(s).read_line(&mut first).unwrap();
    assert!(first.contains("403"), "{first}");

    // A asks, B streams the answer in three pieces, then finishes.
    let q = a
        .submit(Draft {
            kind: DraftKind::Request {
                conversation_id: None,
            },
            content: Content::parse("question").unwrap(),
            metadata: Metadata::new(),
        })
        .unwrap();
    eventually("B has the question", || {
        inbound(&b.snapshot())
            .find(|r| r.message.id == q.message.id)
            .map(|_| ())
    });
    let viewer = std::thread::spawn(move || {
        sse_until(prompter_port, "viewer-key", |evs| {
            evs.iter().any(|e| {
                e["type"] == "item" && e["item"]["live"] == false && e["item"]["kind"] == "response"
            })
        })
    });
    eventually("viewer connected", || (hub.viewers() > 0).then_some(()));
    let sid = b.stream_open(Some(q.message.id.clone())).unwrap();
    for piece in ["Once ", "upon ", "a time."] {
        b.stream_append(sid.clone(), piece.into()).unwrap();
        std::thread::sleep(Duration::from_millis(100));
    }
    let fin = b.stream_finish(sid.clone(), None, Metadata::new()).unwrap();
    assert_eq!(fin.message.content.as_str(), "Once upon a time.");

    let events = viewer.join().unwrap();
    assert_eq!(events[0]["type"], "snapshot");
    let live: String = events
        .iter()
        .filter_map(|e| match e["type"].as_str() {
            Some("item") if e["item"]["live"] == true => {
                e["item"]["text"].as_str().map(str::to_owned)
            }
            Some("delta") => e["text"].as_str().map(str::to_owned),
            _ => None,
        })
        .collect();
    assert_eq!(live, "Once upon a time.", "pieces arrived live, in order");
    let last = events.last().unwrap();
    assert_eq!(last["item"]["id"], sid.as_str());
    assert_eq!(last["item"]["text"], "Once upon a time.");
    // And A stored exactly one reply message.
    eventually("A stored the reply", || {
        inbound(&a.snapshot())
            .find(|r| r.message.id == sid)
            .map(|_| ())
    });
}
