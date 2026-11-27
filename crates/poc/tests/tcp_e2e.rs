//! End-to-end: two full shell runtimes over real localhost TCP sockets.
#![allow(clippy::unwrap_used)]

use bluestream_core::engine::LinkView;
use bluestream_core::frame::ReceiptStatus;
use bluestream_core::lifecycle::Status;
use bluestream_core::message::MessageKind;
use bluestream_poc::{device_id_from, run, short_id, Command, Options, Report, Role};
use bluestream_transport::{Endpoint, ListenSpec};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

fn start(device: &str, role: Role) -> (Sender<Command>, Receiver<Report>) {
    let (cmd_tx, cmd_rx) = channel();
    let (rep_tx, rep_rx) = channel();
    let opts = Options {
        device: device_id_from(device),
        name: device.into(),
        peer: None,
        role,
    };
    thread::spawn(move || run(opts, cmd_rx, rep_tx));
    (cmd_tx, rep_rx)
}

/// Wait (up to 10 s) for a report matching `pick`.
fn expect<T>(rx: &Receiver<Report>, what: &str, pick: impl Fn(&Report) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(r) => {
                if let Some(v) = pick(&r) {
                    return v;
                }
            }
            Err(_) => panic!("timed out waiting for {what}"),
        }
    }
}

fn link_up(r: &Report) -> Option<()> {
    matches!(r, Report::Link(LinkView::Up { .. })).then_some(())
}

#[test]
fn request_reply_and_reconnect_over_tcp() {
    let port = 47_900 + (std::process::id() % 90) as u16;
    let (a_cmd, a_rep) = start(
        "laptop-a",
        Role::Listen(ListenSpec::Tcp(format!("127.0.0.1:{port}"))),
    );
    expect(&a_rep, "A listening", |r| {
        matches!(r, Report::Listening(_)).then_some(())
    });
    let (b_cmd, b_rep) = start(
        "laptop-b",
        Role::Dial(Endpoint::Tcp(format!("127.0.0.1:{port}"))),
    );
    expect(&a_rep, "A link up", link_up);
    expect(&b_rep, "B link up", link_up);

    // B -> A request, multi-line + unicode preserved.
    let text = "hello from B\nzweite Zeile — 你好 🚀";
    b_cmd.send(Command::Send(text.into())).unwrap();
    let request_id = expect(&b_rep, "B accepted", |r| match r {
        Report::Accepted(rec) => Some(rec.message.id.clone()),
        _ => None,
    });
    let incoming = expect(&a_rep, "A incoming", |r| match r {
        Report::Incoming(rec) => Some(rec.clone()),
        _ => None,
    });
    assert_eq!(incoming.message.content.as_str(), text);
    assert_eq!(incoming.message.id, request_id);
    expect(&b_rep, "B delivered", |r| {
        matches!(
            r,
            Report::Status {
                status: Status::Delivered,
                ..
            }
        )
        .then_some(())
    });

    // A reads + replies; B sees the read receipt and the correlated reply.
    a_cmd
        .send(Command::Mark {
            id: short_id(&request_id).into(),
            status: ReceiptStatus::Read,
        })
        .unwrap();
    a_cmd
        .send(Command::Reply {
            to: short_id(&request_id).into(),
            text: "reply from A".into(),
        })
        .unwrap();
    expect(&b_rep, "B read receipt", |r| {
        matches!(
            r,
            Report::Status {
                status: Status::Read,
                ..
            }
        )
        .then_some(())
    });
    let reply = expect(&b_rep, "B incoming reply", |r| match r {
        Report::Incoming(rec) => Some(rec.clone()),
        _ => None,
    });
    assert_eq!(
        reply.message.kind,
        MessageKind::Response {
            correlation_id: request_id.clone()
        }
    );
    assert_eq!(
        reply.message.conversation_id,
        incoming.message.conversation_id
    );

    // Drop the link, queue a message while down, and watch it arrive after reconnect.
    b_cmd.send(Command::Drop).unwrap();
    expect(&b_rep, "B link down", |r| {
        matches!(r, Report::Link(LinkView::Down)).then_some(())
    });
    b_cmd
        .send(Command::Send("sent while offline".into()))
        .unwrap();
    let queued = expect(&b_rep, "B queued", |r| match r {
        Report::Accepted(rec) => Some(rec.status),
        _ => None,
    });
    assert_eq!(queued, Status::Queued);
    expect(&b_rep, "B link back up", link_up);
    let late = expect(&a_rep, "A gets buffered message", |r| match r {
        Report::Incoming(rec) => Some(rec.message.content.as_str().to_owned()),
        _ => None,
    });
    assert_eq!(late, "sent while offline");

    a_cmd.send(Command::Quit).unwrap();
    b_cmd.send(Command::Quit).unwrap();
}
