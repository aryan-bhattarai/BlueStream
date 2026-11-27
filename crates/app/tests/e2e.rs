//! End-to-end: two services over localhost TCP; B is driven through the HTTP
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
    let a = start(
        "laptop-a",
        Role::Listen(ListenSpec::Tcp(format!("127.0.0.1:{link_port}"))),
    );
    std::thread::sleep(Duration::from_millis(200));
    let b = start(
        "laptop-b",
        Role::Dial(Endpoint::Tcp(format!("127.0.0.1:{link_port}"))),
    );
    let token = "test-token".to_owned();
    bluestream::api::serve(api_port, token.clone(), b.clone(), None).unwrap();
    let api = ApiClient {
        port: api_port,
        token,
    };

    eventually("link up", || b.snapshot().is_up().then_some(()));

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
