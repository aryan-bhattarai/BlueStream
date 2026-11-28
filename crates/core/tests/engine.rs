#![allow(clippy::unwrap_used)]
//! Engine behaviour tests, including a simulated lossy link between two engines.

use bluestream_core::engine::{
    self, Draft, DraftKind, Effect, EngineConfig, FreshIds, Input, LinkView, Notice, State,
};
use bluestream_core::frame::{decode_frame, encode_frame, Frame, ReceiptStatus};
use bluestream_core::ids::{Content, ConversationId, DeviceId, MessageId, Timestamp};
use bluestream_core::lifecycle::Status;
use bluestream_core::message::{MessageKind, Metadata};
use bluestream_core::store::{self, Direction};
use proptest::prelude::*;

fn dev(s: &str) -> DeviceId {
    DeviceId::parse(s).unwrap()
}
fn mid(s: &str) -> MessageId {
    MessageId::parse(s).unwrap()
}
fn t(ms: u64) -> Timestamp {
    Timestamp(ms)
}
fn engine_for(name: &str) -> State {
    engine::init(EngineConfig::new(dev(name), name))
}
fn request(text: &str) -> Draft {
    Draft {
        kind: DraftKind::Request {
            conversation_id: None,
        },
        content: Content::parse(text).unwrap(),
        metadata: Metadata::new(),
    }
}
fn ids(n: &str) -> FreshIds {
    FreshIds {
        message_id: mid(&format!("m-{n}")),
        conversation_id: ConversationId::parse(format!("c-{n}")).unwrap(),
    }
}
fn submit_ok(
    s: State,
    d: Draft,
    i: FreshIds,
    now: Timestamp,
) -> (State, Vec<Effect>, store::Record) {
    let (s, r) = engine::submit(s, d, i, now);
    let (e, rec) = r.unwrap();
    (s, e, rec)
}
fn mark_ok(
    s: State,
    id: &MessageId,
    st: ReceiptStatus,
    now: Timestamp,
) -> (State, Vec<Effect>, store::Record) {
    let (s, r) = engine::mark(s, id, st, now);
    let (e, rec) = r.unwrap();
    (s, e, rec)
}
fn sent(effects: &[Effect]) -> Vec<Frame> {
    effects
        .iter()
        .filter_map(|e| {
            if let Effect::Send(f) = e {
                Some(f.clone())
            } else {
                None
            }
        })
        .collect()
}
/// Frames cross the "wire" through the real codec.
fn wire(f: &Frame) -> Frame {
    decode_frame(encode_frame(f)).unwrap()
}
fn feed(state: State, frames: &[Frame], now: Timestamp) -> (State, Vec<Effect>) {
    frames.iter().fold((state, vec![]), |(s, mut acc), f| {
        let (s, mut e) = engine::step(
            s,
            Input::Frame {
                frame: wire(f),
                now,
            },
        );
        acc.append(&mut e);
        (s, acc)
    })
}

/// Bring both engines' links up and complete the handshake.
fn connect(a: State, b: State, now: Timestamp) -> (State, State, Vec<Effect>, Vec<Effect>) {
    let (a, ea) = engine::step(a, Input::LinkUp { now });
    let (b, eb) = engine::step(b, Input::LinkUp { now });
    let (b, eb2) = feed(b, &sent(&ea), now);
    let (a, ea2) = feed(a, &sent(&eb), now);
    (a, b, ea2, eb2)
}

fn pieces(effects: &[Effect]) -> Vec<engine::StreamPiece> {
    effects
        .iter()
        .filter_map(|e| {
            if let Effect::Stream(p) = e {
                Some(p.clone())
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn streamed_reply_is_shown_live_then_delivered_as_one_message() {
    let (a, b, _, _) = connect(engine_for("a"), engine_for("b"), t(1));
    // A asks; B receives.
    let (_a, ea, _) = submit_ok(a, request("question?"), ids("q"), t(2));
    let (b, _) = feed(b, &sent(&ea), t(3));
    let (a, _) = (_a, ());

    // B streams the answer in pieces.
    let sid = mid("s-1");
    let (b, r) = engine::stream_open(b, sid.clone(), Some(mid("m-q")), t(4));
    r.unwrap();
    let (b, r) = engine::stream_append(b, &sid, "Hello, ", t(5));
    let e1 = r.unwrap();
    let (b, r) = engine::stream_append(b, &sid, "world.", t(6));
    let e2 = r.unwrap();
    assert_eq!(
        pieces(&e1)[0].direction,
        Direction::Outbound,
        "own teleprompter sees it too"
    );

    // A sees each piece live, in order, attributed to B.
    let (a, ea1) = feed(a, &sent(&e1), t(5));
    let (a, ea2) = feed(a, &sent(&e2), t(6));
    let live: Vec<_> = pieces(&ea1).into_iter().chain(pieces(&ea2)).collect();
    assert_eq!(
        live.iter().map(|p| p.text.as_str()).collect::<String>(),
        "Hello, world."
    );
    assert!(live.iter().all(|p| p.sender == dev("b")
        && p.direction == Direction::Inbound
        && p.reply_to == Some(mid("m-q"))));
    assert_eq!(live.iter().map(|p| p.seq).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(store::len(&a.store), 1, "live pieces are not stored");

    // Finishing sends the whole text as one reliable reply with the stream's id.
    let (b, r) = engine::stream_finish(
        b,
        &sid,
        None,
        Metadata::new(),
        ConversationId::parse("c-x").unwrap(),
        t(7),
    );
    let (ef, rec) = r.unwrap();
    assert_eq!(rec.message.id, sid);
    assert_eq!(
        rec.message.kind,
        MessageKind::Response {
            correlation_id: mid("m-q")
        }
    );
    assert!(b.streams.is_empty());
    let (a, ea3) = feed(a, &sent(&ef), t(8));
    assert!(ea3.iter().any(
        |e| matches!(e, Effect::Incoming(r) if r.message.content.as_str() == "Hello, world.")
    ));
    assert_eq!(store::len(&a.store), 2);
}

#[test]
fn stream_errors_are_values() {
    let a = engine_for("a");
    let (a, r) = engine::stream_append(a, &mid("nope"), "x", t(1));
    assert!(matches!(r, Err(engine::EngineError::UnknownStream(_))));
    let (a, r) = engine::stream_open(a, mid("s"), Some(mid("missing")), t(1));
    assert!(matches!(r, Err(engine::EngineError::UnknownMessage(_))));
    let (a, r) = engine::stream_open(a, mid("s"), None, t(1));
    r.unwrap();
    let (a, r) = engine::stream_open(a, mid("s"), None, t(1));
    assert!(matches!(r, Err(engine::EngineError::StreamExists(_))));
    let (a, r) = engine::stream_finish(
        a,
        &mid("s"),
        None,
        Metadata::new(),
        ConversationId::parse("c").unwrap(),
        t(2),
    );
    assert!(matches!(r, Err(engine::EngineError::EmptyStream)));
    assert!(
        a.streams.contains_key(&mid("s")),
        "a failed finish keeps the stream open"
    );
    // Offline: appending still shows locally but sends nothing.
    let (a, r) = engine::stream_append(a, &mid("s"), "hi", t(3));
    assert!(sent(&r.unwrap()).is_empty());
    // Idle streams expire on tick.
    let (a, _) = engine::step(
        a,
        Input::Tick {
            now: t(3 + engine::STREAM_IDLE_MS + 1),
        },
    );
    assert!(a.streams.is_empty());
}

#[test]
fn handshake_brings_link_up() {
    let (a, b, ea, _) = connect(engine_for("a"), engine_for("b"), t(1));
    assert!(ea.contains(&Effect::LinkChanged(LinkView::Up {
        peer: engine::Peer {
            id: dev("b"),
            name: "b".into()
        }
    })));
    assert_eq!(a.last_peer.unwrap().id, dev("b"));
    assert_eq!(b.last_peer.unwrap().id, dev("a"));
}

#[test]
fn request_reply_roundtrip_with_receipts() {
    let (a, b, _, _) = connect(engine_for("a"), engine_for("b"), t(1));

    let (a, ea, rec) = submit_ok(a, request("ping?"), ids("1"), t(10));
    assert_eq!(rec.status, Status::Sent { attempts: 1 });

    // B receives, stores as unread, acks.
    let (b, eb) = feed(b, &sent(&ea), t(11));
    assert!(matches!(
        &eb[..],
        [Effect::Send(Frame::Ack { .. }), Effect::Incoming(_)]
    ));
    assert_eq!(store::unread(&b.store).len(), 1);

    // A gets the ack -> Delivered.
    let (a, _) = feed(a, &sent(&eb), t(12));
    assert_eq!(
        store::get(&a.store, &mid("m-1")).unwrap().status,
        Status::Delivered
    );

    // B's agent marks it read and replies.
    let (b, eb, _) = mark_ok(b, &mid("m-1"), ReceiptStatus::Read, t(13));
    let (b, eb2, reply) = submit_ok(
        b,
        Draft {
            kind: DraftKind::Reply { to: mid("m-1") },
            content: Content::parse("pong!").unwrap(),
            metadata: Metadata::new(),
        },
        ids("2"),
        t(14),
    );
    assert_eq!(
        reply.message.kind,
        MessageKind::Response {
            correlation_id: mid("m-1")
        }
    );
    assert_eq!(
        reply.message.conversation_id.as_str(),
        "c-1",
        "reply joins the original conversation"
    );

    let (a, ea) = feed(a, &[sent(&eb), sent(&eb2)].concat(), t(15));
    assert_eq!(
        store::get(&a.store, &mid("m-1")).unwrap().status,
        Status::Read
    );
    assert!(ea
        .iter()
        .any(|e| matches!(e, Effect::Incoming(r) if r.message.content.as_str() == "pong!")));
    assert_eq!(store::replies_to(&a.store, &mid("m-1")).len(), 1);
    let _ = b;
}

#[test]
fn queues_while_offline_and_flushes_in_order_on_connect() {
    let a = engine_for("a");
    let (a, e1, r1) = submit_ok(a, request("first"), ids("1"), t(1));
    let (a, _, _) = submit_ok(a, request("second"), ids("2"), t(2));
    assert!(e1.is_empty(), "nothing is sent while the link is down");
    assert_eq!(r1.status, Status::Queued);

    let (_, _, ea, _) = connect(a, engine_for("b"), t(3));
    let contents: Vec<_> = sent(&ea)
        .into_iter()
        .filter_map(|f| {
            if let Frame::Data { message } = f {
                Some(message.content.as_str().to_owned())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(contents, ["first", "second"]);
}

#[test]
fn duplicate_data_is_acked_but_processed_once() {
    let (a, b, _, _) = connect(engine_for("a"), engine_for("b"), t(1));
    let (_, ea, _) = submit_ok(a, request("x"), ids("1"), t(2));
    let frames = sent(&ea);
    let (b, first) = feed(b, &frames, t(3));
    let (b, second) = feed(b, &frames, t(4));
    assert!(first.iter().any(|e| matches!(e, Effect::Incoming(_))));
    assert!(!second.iter().any(|e| matches!(e, Effect::Incoming(_))));
    assert!(matches!(second[0], Effect::Send(Frame::Ack { .. })));
    assert_eq!(store::len(&b.store), 1);
}

#[test]
fn ack_timeout_retransmits_then_gives_up() {
    let (a, _, _, _) = connect(engine_for("a"), engine_for("b"), t(1));
    let (a, _, _) = submit_ok(a, request("x"), ids("1"), t(2));
    let max = a.config.ack_policy.max_attempts.unwrap();
    let a = (1..=max).fold(a, |a, attempts| {
        let (a, e) = engine::step(
            a,
            Input::AckTimeout {
                message_id: mid("m-1"),
                attempts,
                now: t(100 + attempts as u64),
            },
        );
        if attempts < max {
            assert!(
                sent(&e).iter().any(|f| matches!(f, Frame::Data { .. })),
                "attempt {attempts} retransmits"
            );
        }
        a
    });
    assert!(matches!(
        store::get(&a.store, &mid("m-1")).unwrap().status,
        Status::Failed { .. }
    ));
}

#[test]
fn stale_ack_timer_is_ignored() {
    let (a, _, _, _) = connect(engine_for("a"), engine_for("b"), t(1));
    let (a, _, _) = submit_ok(a, request("x"), ids("1"), t(2));
    let (a, _) = feed(
        a,
        &[Frame::Ack {
            message_id: mid("m-1"),
        }],
        t(3),
    );
    let (_, e) = engine::step(
        a,
        Input::AckTimeout {
            message_id: mid("m-1"),
            attempts: 1,
            now: t(4),
        },
    );
    assert!(e.is_empty());
}

#[test]
fn link_loss_requeues_in_flight() {
    let (a, _, _, _) = connect(engine_for("a"), engine_for("b"), t(1));
    let (a, _, _) = submit_ok(a, request("x"), ids("1"), t(2));
    let (a, _) = engine::step(a, Input::LinkDown { now: t(3) });
    assert_eq!(
        store::get(&a.store, &mid("m-1")).unwrap().status,
        Status::Retrying { attempts: 1 }
    );
    let (a, _, ea, _) = connect(a, engine_for("b"), t(4));
    assert!(sent(&ea).iter().any(|f| matches!(f, Frame::Data { .. })));
    assert_eq!(
        store::get(&a.store, &mid("m-1")).unwrap().status,
        Status::Sent { attempts: 2 }
    );
}

#[test]
fn restore_requeues_in_flight_and_continues_sequence() {
    let (a, _, _, _) = connect(engine_for("a"), engine_for("b"), t(1));
    let (a, _, _) = submit_ok(a, request("x"), ids("1"), t(2));
    assert_eq!(
        store::get(&a.store, &mid("m-1")).unwrap().status,
        Status::Sent { attempts: 1 }
    );
    // Persist + reload.
    let saved = store::records(&a.store);
    let json = serde_json::to_string(&saved).unwrap();
    let loaded: Vec<store::Record> = serde_json::from_str(&json).unwrap();
    let a = engine::restore(a.config.clone(), store::from_records(loaded));
    assert_eq!(
        store::get(&a.store, &mid("m-1")).unwrap().status,
        Status::Retrying { attempts: 1 }
    );
    let (_, _, r) = submit_ok(a, request("y"), ids("2"), t(3));
    assert_eq!(r.message.seq, 2, "sequence numbers continue after restart");
}

#[test]
fn rejects_spoofed_sender_and_self_connection() {
    // B is connected to A; a Data frame claiming to come from "mallory" is dropped.
    let (_, b, _, _) = connect(engine_for("a"), engine_for("b"), t(1));
    let (mallory, _, _, _) = connect(engine_for("mallory"), engine_for("zed"), t(1));
    let (_, forged, _) = submit_ok(mallory, request("spoof"), ids("9"), t(2));
    let (b, eb) = feed(b, &sent(&forged), t(3));
    assert!(eb
        .iter()
        .any(|e| matches!(e, Effect::Notice(Notice::SenderMismatch { .. }))));
    assert_eq!(store::len(&b.store), 0);

    // A device refuses a handshake from its own id (e.g. a loopback link).
    let (a, _) = engine::step(engine_for("a"), Input::LinkUp { now: t(1) });
    let (_, e) = feed(
        a,
        &[Frame::Hello {
            protocol: 1,
            device_id: dev("a"),
            name: "me".into(),
        }],
        t(2),
    );
    assert!(e.contains(&Effect::Notice(Notice::SelfConnection)));
    assert!(e.contains(&Effect::CloseLink));
}

#[test]
fn silent_link_is_closed_and_pings_are_sent() {
    let (a, _, _, _) = connect(engine_for("a"), engine_for("b"), t(0));
    let (a, e) = engine::step(a, Input::Tick { now: t(6_000) });
    assert!(matches!(sent(&e)[..], [Frame::Ping { .. }]));
    let (_, e) = engine::step(a, Input::Tick { now: t(20_000) });
    assert!(e.contains(&Effect::CloseLink));
}

#[test]
fn cannot_reply_to_own_message_or_unknown() {
    let a = engine_for("a");
    let (a, _, _) = submit_ok(a, request("x"), ids("1"), t(1));
    let reply = |to: &str| Draft {
        kind: DraftKind::Reply { to: mid(to) },
        content: Content::parse("r").unwrap(),
        metadata: Metadata::new(),
    };
    let (a, r) = engine::submit(a, reply("m-1"), ids("2"), t(2));
    assert!(matches!(r, Err(engine::EngineError::NotInbound(_))));
    let (a, r) = engine::submit(a, reply("nope"), ids("3"), t(3));
    assert!(matches!(r, Err(engine::EngineError::UnknownMessage(_))));
    assert_eq!(
        store::len(&a.store),
        1,
        "failed commands leave state untouched"
    );
}

// ---- simulation: two engines over a lossy, duplicating link ---------------

#[derive(Debug, Clone)]
enum Fault {
    Deliver,
    Drop,
    Duplicate,
}

fn arb_fault() -> impl Strategy<Value = Fault> {
    prop_oneof![6 => Just(Fault::Deliver), 2 => Just(Fault::Drop), 1 => Just(Fault::Duplicate)]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    /// However frames are dropped or duplicated, once the link heals every
    /// message from A is delivered to B exactly once and A sees it Delivered.
    #[test]
    fn lossy_link_delivers_exactly_once(n in 1usize..6, faults in prop::collection::vec(arb_fault(), 1..60)) {
        let (mut a, mut b, _, _) = connect(engine_for("a"), engine_for("b"), t(0));
        let mut to_b: Vec<Frame> = vec![];
        let mut faults = faults.into_iter().cycle();
        let mut now = 1u64;
        for i in 0..n {
            let (a2, e, _) = submit_ok(a, request(&format!("msg {i}")), ids(&i.to_string()), t(now));
            a = a2;
            to_b.extend(sent(&e));
        }
        let mut incoming = 0usize;
        // Lossy phase, then a clean phase so the system can converge.
        for round in 0..40 {
            let lossy = round < 8; // fewer lossy rounds than max_attempts
            let mut to_a = vec![];
            for f in std::mem::take(&mut to_b) {
                let copies = match (lossy, faults.next().unwrap()) {
                    (false, _) | (true, Fault::Deliver) => 1,
                    (true, Fault::Drop) => 0,
                    (true, Fault::Duplicate) => 2,
                };
                for _ in 0..copies {
                    let (b2, e) = feed(b, std::slice::from_ref(&f), t(now));
                    b = b2;
                    incoming += e.iter().filter(|e| matches!(e, Effect::Incoming(_))).count();
                    to_a.extend(sent(&e));
                }
            }
            for f in to_a {
                if lossy && matches!(faults.next().unwrap(), Fault::Drop) { continue; }
                a = feed(a, &[f], t(now)).0;
            }
            // Fire every pending ack timer (time jumps forward).
            now += 1_000;
            let pending: Vec<(MessageId, u32)> = store::in_flight(&a.store)
                .iter()
                .filter_map(|r| if let Status::Sent { attempts } = r.status { Some((r.message.id.clone(), attempts)) } else { None })
                .collect();
            for (id, attempts) in pending {
                let (a2, e) = engine::step(a, Input::AckTimeout { message_id: id, attempts, now: t(now) });
                a = a2;
                to_b.extend(sent(&e));
            }
        }
        prop_assert_eq!(incoming, n);
        prop_assert_eq!(store::filter(&b.store, |r| r.direction == Direction::Inbound).len(), n);
        for r in store::filter(&a.store, |r| r.direction == Direction::Outbound) {
            prop_assert_eq!(r.status, Status::Delivered);
        }
    }
}
