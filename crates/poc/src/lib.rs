//! Milestone 1 shell: drives `bluestream_core::engine` over a real transport.
//!
//! Threads (all side effects live here):
//! * link manager: dial/accept + reconnect, decided by `core::connection`
//! * per link: a reader (bytes → frames) and a writer (frames → bytes)
//! * ticker (1 s) and one-shot ack timers
//! * the engine loop: the *only* owner of engine state; applies `step` and
//!   interprets the returned effects.

use bluestream_core::connection::{self, ConnAction, ConnEvent, ConnState};
use bluestream_core::engine::{
    self, Draft, DraftKind, Effect, EngineConfig, FreshIds, Input, LinkView, Notice, State,
};
use bluestream_core::frame::{decode_frame, Frame, ReceiptStatus};
use bluestream_core::framing::{self, Decoder};
use bluestream_core::ids::{Content, ConversationId, DeviceId, MessageId, Timestamp};
use bluestream_core::lifecycle::Status;
use bluestream_core::message::Metadata;
use bluestream_core::retry::Backoff;
use bluestream_core::store::{self, Record};
use bluestream_transport::{self as transport, Closer, Endpoint, Link, ListenSpec};
use std::io::{Read, Write};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ---- public interface ----------------------------------------------------

#[derive(Debug, Clone)]
pub enum Role {
    Dial(Endpoint),
    Listen(ListenSpec),
}

#[derive(Debug, Clone)]
pub struct Options {
    pub device: DeviceId,
    pub name: String,
    pub peer: Option<DeviceId>,
    pub role: Role,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Send(String),
    Reply {
        to: String,
        text: String,
    },
    Mark {
        id: String,
        status: ReceiptStatus,
    },
    Inbox,
    History,
    /// Drop the current link (to exercise reconnection).
    Drop,
    Help,
    Quit,
}

/// Everything the runtime tells its host (printed by the CLI, asserted by tests).
#[derive(Debug, Clone)]
pub enum Report {
    Listening(String),
    Transport(String),
    Link(LinkView),
    Accepted(Record),
    Incoming(Record),
    Status {
        message_id: MessageId,
        status: Status,
    },
    Notice(Notice),
    Records(Vec<Record>),
    Error(String),
}

/// Pure: parse one line typed by the user.
pub fn parse_command(line: &str) -> Result<Command, String> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (head, rest) = line.split_once(' ').unwrap_or((line, ""));
    let two = |rest: &str| {
        rest.split_once(' ')
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
    };
    match head {
        "/reply" => two(rest)
            .map(|(to, text)| Command::Reply { to, text })
            .ok_or("usage: /reply <id> <text>".into()),
        "/read" | "/done" if !rest.is_empty() => Ok(Command::Mark {
            id: rest.trim().to_owned(),
            status: if head == "/read" {
                ReceiptStatus::Read
            } else {
                ReceiptStatus::Processed
            },
        }),
        "/inbox" => Ok(Command::Inbox),
        "/history" => Ok(Command::History),
        "/drop" => Ok(Command::Drop),
        "/help" => Ok(Command::Help),
        "/quit" | "/exit" => Ok(Command::Quit),
        h if h.starts_with('/') => Err(format!("unknown command {h}; try /help")),
        _ if line.is_empty() => Err("empty message not sent".into()),
        // Literal "\n" lets the user type multi-line messages on one line.
        _ => Ok(Command::Send(line.replace("\\n", "\n"))),
    }
}

pub const HELP: &str = "type text + Enter to send (\\n = newline) | /reply <id> <text> | /read <id> | /done <id> | /inbox | /history | /drop | /quit";

/// Short, human-typeable form of a message id (the random tail of a UUIDv7).
pub fn short_id(id: &MessageId) -> &str {
    let s = id.as_str();
    &s[s.len().saturating_sub(8)..]
}

/// Pure: resolve a full or short id against the store.
pub fn resolve_id(state: &State, typed: &str) -> Result<MessageId, String> {
    let matches: Vec<MessageId> = store::history(&state.store)
        .iter()
        .map(|r| r.message.id.clone())
        .filter(|id| id.as_str().ends_with(typed))
        .collect();
    match matches.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(format!("no message matches {typed:?}")),
        _ => Err(format!("{typed:?} is ambiguous")),
    }
}

/// Derive a valid device id from a hostname-like string.
pub fn device_id_from(raw: &str) -> DeviceId {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_.:-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    DeviceId::parse(cleaned)
        .unwrap_or_else(|_| DeviceId::parse("device").unwrap_or_else(|_| unreachable!()))
}

/// Run until `/quit` (or the command channel closes).
pub fn run(opts: Options, commands: Receiver<Command>, report: Sender<Report>) {
    let (events_tx, events_rx) = channel::<ShellEvent>();

    forward(commands, events_tx.clone(), ShellEvent::User);
    spawn_ticker(events_tx.clone());
    {
        let (role, events, report) = (opts.role.clone(), events_tx.clone(), report.clone());
        thread::spawn(move || link_manager(role, events, report));
    }

    let config = EngineConfig {
        paired_peer: opts.peer.clone(),
        ..EngineConfig::new(opts.device.clone(), opts.name.clone())
    };
    engine_loop(engine::init(config), events_rx, events_tx, report);
}

// ---- shell internals -----------------------------------------------------

enum ShellEvent {
    Core(Input),
    User(Command),
    Established {
        gen: u64,
        tx: Sender<Vec<u8>>,
        close: Closer,
    },
    Frame {
        gen: u64,
        frame: Frame,
    },
    Lost {
        gen: u64,
    },
}

struct ActiveLink {
    gen: u64,
    tx: Sender<Vec<u8>>,
    close: Closer,
}

fn now() -> Timestamp {
    Timestamp(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64),
    )
}

fn jitter() -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    f64::from(nanos % 1_000) / 1_000.0
}

fn fresh_ids() -> FreshIds {
    let id = |s: String| {
        MessageId::parse(s).unwrap_or_else(|_| unreachable!("uuid strings are valid ids"))
    };
    let conv = |s: String| {
        ConversationId::parse(s).unwrap_or_else(|_| unreachable!("uuid strings are valid ids"))
    };
    FreshIds {
        message_id: id(uuid::Uuid::now_v7().to_string()),
        conversation_id: conv(uuid::Uuid::now_v7().to_string()),
    }
}

fn forward<T: Send + 'static>(rx: Receiver<T>, tx: Sender<ShellEvent>, wrap: fn(T) -> ShellEvent) {
    thread::spawn(move || {
        for item in rx {
            if tx.send(wrap(item)).is_err() {
                return;
            }
        }
    });
}

fn spawn_ticker(events: Sender<ShellEvent>) {
    thread::spawn(move || loop {
        thread::sleep(Duration::from_secs(1));
        if events
            .send(ShellEvent::Core(Input::Tick { now: now() }))
            .is_err()
        {
            return;
        }
    });
}

fn link_manager(role: Role, events: Sender<ShellEvent>, report: Sender<Report>) {
    let mut listener = match &role {
        Role::Listen(spec) => match transport::listen(spec) {
            Ok(l) => {
                let _ = report.send(Report::Listening(l.description.clone()));
                Some(l)
            }
            Err(e) => {
                let _ = report.send(Report::Error(format!("cannot listen: {e}")));
                return;
            }
        },
        Role::Dial(_) => None,
    };
    let policy = Backoff::RECONNECT;
    let (mut state, mut action) =
        connection::step(ConnState::Idle, ConnEvent::Start, policy, jitter());
    let mut gen = 0u64;
    loop {
        let event = match action {
            ConnAction::Connect => {
                let attempt = match (&role, listener.as_mut()) {
                    (Role::Dial(ep), _) => transport::connect(ep),
                    (Role::Listen(_), Some(l)) => transport::accept(l),
                    (Role::Listen(_), None) => return,
                };
                match attempt {
                    Ok(link) => {
                        gen += 1;
                        let _ = report.send(Report::Transport(format!(
                            "link established with {}",
                            link.peer
                        )));
                        let (s, _) =
                            connection::step(state, ConnEvent::Established, policy, jitter());
                        state = s;
                        let closed = start_link(link, gen, events.clone());
                        let _ = closed.recv(); // blocks for the lifetime of the link
                        let _ = events.send(ShellEvent::Lost { gen });
                        let _ = report.send(Report::Transport("link lost; reconnecting".into()));
                        ConnEvent::Lost
                    }
                    Err(e) => {
                        let _ = report.send(Report::Transport(format!("connect failed: {e}")));
                        ConnEvent::AttemptFailed
                    }
                }
            }
            ConnAction::Wait { ms } => {
                thread::sleep(Duration::from_millis(ms));
                ConnEvent::BackoffElapsed
            }
            ConnAction::GiveUp | ConnAction::Nothing => return,
        };
        (state, action) = connection::step(state, event, policy, jitter());
    }
}

/// Spawn reader + writer threads for `link`. The returned receiver yields
/// once the link is dead.
fn start_link(link: Link, gen: u64, events: Sender<ShellEvent>) -> Receiver<()> {
    let Link {
        mut reader,
        mut writer,
        close,
        ..
    } = link;
    let (bytes_tx, bytes_rx) = channel::<Vec<u8>>();
    let (closed_tx, closed_rx) = channel::<()>();

    let writer_close = close.clone();
    thread::spawn(move || {
        let failed = bytes_rx.into_iter().any(|bytes| {
            writer
                .write_all(&bytes)
                .and_then(|()| writer.flush())
                .is_err()
        });
        if failed {
            writer_close();
        }
    });

    let _ = events.send(ShellEvent::Established {
        gen,
        tx: bytes_tx,
        close: close.clone(),
    });

    thread::spawn(move || {
        let mut buf = vec![0u8; 16 * 1024];
        let mut decoder = Decoder::default();
        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            match framing::feed(decoder, &buf[..n]) {
                Ok((next, payloads)) => {
                    decoder = next;
                    payloads
                        .iter()
                        .filter_map(|p| decode_frame(p).ok())
                        .for_each(|frame| {
                            let _ = events.send(ShellEvent::Frame { gen, frame });
                        });
                }
                Err(_) => break, // protocol violation: drop the link
            }
        }
        close();
        let _ = closed_tx.send(());
    });
    closed_rx
}

fn engine_loop(
    initial: State,
    events: Receiver<ShellEvent>,
    events_tx: Sender<ShellEvent>,
    report: Sender<Report>,
) {
    let mut state = initial;
    let mut link: Option<ActiveLink> = None;
    let is_current =
        |link: &Option<ActiveLink>, gen: u64| link.as_ref().is_some_and(|l| l.gen == gen);

    for event in events {
        let (next, effects) = match event {
            ShellEvent::Established { gen, tx, close } => {
                if let Some(old) = link.replace(ActiveLink { gen, tx, close }) {
                    (old.close)();
                }
                engine::step(state, Input::LinkUp { now: now() })
            }
            ShellEvent::Lost { gen } if is_current(&link, gen) => {
                link = None;
                engine::step(state, Input::LinkDown { now: now() })
            }
            ShellEvent::Frame { gen, frame } if is_current(&link, gen) => {
                engine::step(state, Input::Frame { frame, now: now() })
            }
            ShellEvent::Lost { .. } | ShellEvent::Frame { .. } => (state, vec![]),
            ShellEvent::Core(input) => engine::step(state, input),
            ShellEvent::User(Command::Quit) => return,
            ShellEvent::User(Command::Drop) => {
                if let Some(l) = &link {
                    (l.close)();
                }
                (state, vec![])
            }
            ShellEvent::User(cmd) => handle_command(state, cmd, &report),
        };
        state = next;
        effects
            .into_iter()
            .for_each(|e| interpret(e, &link, &events_tx, &report));
    }
}

type CommandOutcome = Result<(Vec<Effect>, Option<Report>), String>;

fn handle_command(state: State, cmd: Command, report: &Sender<Report>) -> (State, Vec<Effect>) {
    let draft = |kind: DraftKind, text: String| {
        Content::parse(text)
            .map(|content| Draft {
                kind,
                content,
                metadata: Metadata::new(),
            })
            .map_err(|e| e.to_string())
    };
    let submit = |state: State, d: Result<Draft, String>| match d {
        Err(e) => (state, Err(e)),
        Ok(d) => {
            let (s, r) = engine::submit(state, d, fresh_ids(), now());
            (
                s,
                r.map(|(e, rec)| (e, Some(Report::Accepted(rec))))
                    .map_err(|e| e.to_string()),
            )
        }
    };
    let (state, outcome): (State, CommandOutcome) = match cmd {
        Command::Send(text) => submit(
            state,
            draft(
                DraftKind::Request {
                    conversation_id: None,
                },
                text,
            ),
        ),
        Command::Reply { to, text } => {
            let d = resolve_id(&state, &to).and_then(|id| draft(DraftKind::Reply { to: id }, text));
            submit(state, d)
        }
        Command::Mark { id, status } => match resolve_id(&state, &id) {
            Err(e) => (state, Err(e)),
            Ok(id) => {
                let (s, r) = engine::mark(state, &id, status, now());
                (s, r.map(|(e, _)| (e, None)).map_err(|e| e.to_string()))
            }
        },
        Command::Inbox => {
            let records = store::unread(&state.store).into_iter().cloned().collect();
            (state, Ok((vec![], Some(Report::Records(records)))))
        }
        Command::History => {
            let records = store::history(&state.store).into_iter().cloned().collect();
            (state, Ok((vec![], Some(Report::Records(records)))))
        }
        Command::Help => (state, Ok((vec![], Some(Report::Transport(HELP.into()))))),
        Command::Quit | Command::Drop => (state, Ok((vec![], None))),
    };
    let (effects, message) = match outcome {
        Ok((effects, r)) => (effects, r),
        Err(msg) => (vec![], Some(Report::Error(msg))),
    };
    if let Some(r) = message {
        let _ = report.send(r);
    }
    (state, effects)
}

fn interpret(
    effect: Effect,
    link: &Option<ActiveLink>,
    events: &Sender<ShellEvent>,
    report: &Sender<Report>,
) {
    match effect {
        Effect::Send(frame) => {
            if let (Some(l), Ok(bytes)) = (link, bluestream_core::frame_to_bytes(&frame)) {
                let _ = l.tx.send(bytes);
            }
        }
        Effect::CloseLink => {
            if let Some(l) = link {
                (l.close)();
            }
        }
        Effect::ArmAckTimer {
            message_id,
            attempts,
            after_ms,
        } => {
            let events = events.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(after_ms));
                let _ = events.send(ShellEvent::Core(Input::AckTimeout {
                    message_id,
                    attempts,
                    now: now(),
                }));
            });
        }
        Effect::Incoming(record) => {
            let _ = report.send(Report::Incoming(record));
        }
        Effect::StatusChanged { message_id, status } => {
            let _ = report.send(Report::Status { message_id, status });
        }
        Effect::LinkChanged(view) => {
            let _ = report.send(Report::Link(view));
        }
        Effect::Notice(n) => {
            let _ = report.send(Report::Notice(n));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands() {
        assert_eq!(
            parse_command("hello world"),
            Ok(Command::Send("hello world".into()))
        );
        assert_eq!(parse_command("a\\nb\r\n"), Ok(Command::Send("a\nb".into())));
        assert_eq!(
            parse_command("/reply ab12 sure thing"),
            Ok(Command::Reply {
                to: "ab12".into(),
                text: "sure thing".into()
            })
        );
        assert_eq!(
            parse_command("/done ab12"),
            Ok(Command::Mark {
                id: "ab12".into(),
                status: ReceiptStatus::Processed
            })
        );
        assert!(parse_command("/reply ab12").is_err());
        assert!(parse_command("/nope").is_err());
        assert!(parse_command("").is_err());
    }

    #[test]
    fn sanitizes_device_ids() {
        assert_eq!(device_id_from("My Laptop (2)").as_str(), "My-Laptop--2-");
        assert_eq!(device_id_from("").as_str(), "device");
    }
}
