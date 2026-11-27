//! The background service: owns the engine state, the link, and history
//! persistence. Everything else (UI, tray, HTTP API, select mode) talks to it
//! through a cloneable [`Service`] handle.
//!
//! Concurrency model: a single engine-loop thread is the only writer of the
//! engine state. After every step it publishes an immutable [`Snapshot`]
//! (`Arc` swap) that readers clone cheaply. Commands that need an answer carry
//! a reply channel.

use bluestream_core::connection::{self, ConnAction, ConnEvent, ConnState};
use bluestream_core::engine::{
    self, Draft, Effect, EngineConfig, FreshIds, Input, LinkView, State,
};
use bluestream_core::frame::{decode_frame, Frame, ReceiptStatus};
use bluestream_core::framing::{self, Decoder};
use bluestream_core::ids::{ConversationId, DeviceId, MessageId, Timestamp};
use bluestream_core::retry::Backoff;
use bluestream_core::store::{self, Direction, Record};
use bluestream_transport::{self as transport, Closer, Endpoint, Link, ListenSpec};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub enum Role {
    Dial(Endpoint),
    Listen(ListenSpec),
}

#[derive(Debug, Clone)]
pub struct ServiceOptions {
    pub device: DeviceId,
    pub name: String,
    pub peer: Option<DeviceId>,
    pub role: Role,
    pub history_path: Option<PathBuf>,
}

/// Immutable view of the service, republished after every change.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub device: DeviceId,
    pub link: LinkView,
    /// Oldest first.
    pub records: Vec<Record>,
    pub unread: usize,
    /// Latest transport-level note ("listening on…", "connect failed: …").
    pub transport_note: String,
    pub role: String,
}

impl Snapshot {
    pub fn is_up(&self) -> bool {
        matches!(self.link, LinkView::Up { .. })
    }
}

type Listener = Box<dyn Fn(&Snapshot, &[Record]) + Send + Sync>;

struct Shared {
    snapshot: RwLock<Arc<Snapshot>>,
    listeners: Mutex<Vec<Listener>>,
    last_agent_call_ms: AtomicU64,
}

#[derive(Clone)]
pub struct Service {
    tx: Sender<Event>,
    shared: Arc<Shared>,
}

type Reply<T> = Sender<Result<T, String>>;

enum Event {
    Core(Input),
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
    Note(String),
    Submit {
        draft: Draft,
        reply: Reply<Record>,
    },
    Mark {
        id: MessageId,
        status: ReceiptStatus,
        reply: Reply<Record>,
    },
    DropLink,
    Shutdown {
        done: Sender<()>,
    },
}

pub fn now() -> Timestamp {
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
    let id = uuid::Uuid::now_v7().to_string();
    let conv = uuid::Uuid::now_v7().to_string();
    FreshIds {
        message_id: MessageId::parse(id).unwrap_or_else(|_| unreachable!("uuid is a valid id")),
        conversation_id: ConversationId::parse(conv)
            .unwrap_or_else(|_| unreachable!("uuid is a valid id")),
    }
}

fn describe_role(role: &Role) -> String {
    match role {
        Role::Dial(Endpoint::Tcp(a)) => format!("connect tcp:{a}"),
        Role::Dial(Endpoint::Rfcomm { address, channel }) => {
            format!(
                "connect rfcomm:{address}{}",
                channel.map(|c| format!("@{c}")).unwrap_or_default()
            )
        }
        Role::Listen(ListenSpec::Tcp(a)) => format!("listen tcp:{a}"),
        Role::Listen(ListenSpec::Rfcomm { channel }) => {
            format!(
                "listen rfcomm{}",
                channel.map(|c| format!(":{c}")).unwrap_or_default()
            )
        }
    }
}

/// Pure: build the published view from engine state.
fn snapshot_of(state: &State, note: &str, role: &str) -> Snapshot {
    let records: Vec<Record> = store::history(&state.store).into_iter().cloned().collect();
    Snapshot {
        device: state.config.device_id.clone(),
        link: engine::link_view(&state.link),
        unread: store::unread(&state.store).len(),
        records,
        transport_note: note.to_owned(),
        role: role.to_owned(),
    }
}

fn load_history(path: &Option<PathBuf>) -> store::Store {
    let records = path
        .as_ref()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|bytes| serde_json::from_slice::<Vec<Record>>(&bytes).ok())
        .unwrap_or_default();
    store::from_records(records)
}

fn save_history(path: &Option<PathBuf>, state: &State) {
    if let Some(p) = path {
        let tmp = p.with_extension("json.tmp");
        let ok = serde_json::to_vec(&store::records(&state.store))
            .ok()
            .and_then(|bytes| std::fs::write(&tmp, bytes).ok())
            .is_some();
        if ok {
            let _ = std::fs::rename(&tmp, p);
        }
    }
}

pub fn start(opts: ServiceOptions) -> Service {
    let config = EngineConfig {
        paired_peer: opts.peer.clone(),
        ..EngineConfig::new(opts.device.clone(), opts.name.clone())
    };
    let state = engine::restore(config, load_history(&opts.history_path));
    let role_text = describe_role(&opts.role);
    let shared = Arc::new(Shared {
        snapshot: RwLock::new(Arc::new(snapshot_of(&state, "starting…", &role_text))),
        listeners: Mutex::new(Vec::new()),
        last_agent_call_ms: AtomicU64::new(0),
    });
    let (tx, rx) = channel::<Event>();

    spawn_ticker(tx.clone());
    {
        let (role, tx) = (opts.role.clone(), tx.clone());
        thread::spawn(move || link_manager(role, tx));
    }
    {
        let (shared, tx, history) = (Arc::clone(&shared), tx.clone(), opts.history_path.clone());
        thread::spawn(move || engine_loop(state, rx, tx, shared, history, role_text));
    }
    Service { tx, shared }
}

impl Service {
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.shared
            .snapshot
            .read()
            .map(|s| Arc::clone(&s))
            .unwrap_or_else(|e| Arc::clone(&e.into_inner()))
    }

    /// Called (on the engine thread) after every change, with any newly arrived messages.
    pub fn subscribe(&self, f: impl Fn(&Snapshot, &[Record]) + Send + Sync + 'static) {
        if let Ok(mut l) = self.shared.listeners.lock() {
            l.push(Box::new(f));
        }
    }

    fn ask<T>(&self, make: impl FnOnce(Reply<T>) -> Event) -> Result<T, String> {
        let (reply, rx) = channel();
        self.tx
            .send(make(reply))
            .map_err(|_| "service stopped".to_owned())?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| "service did not respond".to_owned())?
    }

    pub fn submit(&self, draft: Draft) -> Result<Record, String> {
        self.ask(|reply| Event::Submit { draft, reply })
    }

    pub fn mark(&self, id: MessageId, status: ReceiptStatus) -> Result<Record, String> {
        self.ask(|reply| Event::Mark { id, status, reply })
    }

    pub fn drop_link(&self) {
        let _ = self.tx.send(Event::DropLink);
    }

    /// Flush history and stop the engine loop.
    pub fn shutdown(&self) {
        let (done, rx) = channel();
        if self.tx.send(Event::Shutdown { done }).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(3));
        }
    }

    pub fn note_agent_call(&self) {
        self.shared
            .last_agent_call_ms
            .store(now().0, Ordering::Relaxed);
    }

    pub fn last_agent_call_ms(&self) -> u64 {
        self.shared.last_agent_call_ms.load(Ordering::Relaxed)
    }
}

// ---- threads --------------------------------------------------------------

fn spawn_ticker(tx: Sender<Event>) {
    thread::spawn(move || loop {
        thread::sleep(Duration::from_secs(1));
        if tx.send(Event::Core(Input::Tick { now: now() })).is_err() {
            return;
        }
    });
}

fn link_manager(role: Role, events: Sender<Event>) {
    let note = |s: String| {
        let _ = events.send(Event::Note(s));
    };
    let mut listener = match &role {
        Role::Listen(spec) => match transport::listen(spec) {
            Ok(l) => {
                note(format!("waiting for connection on {}", l.description));
                Some(l)
            }
            Err(e) => {
                note(format!("cannot listen: {e}"));
                return;
            }
        },
        Role::Dial(_) => None,
    };
    let policy = Backoff {
        max_ms: 10_000,
        ..Backoff::RECONNECT
    };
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
                        note(format!("linked with {}", link.peer));
                        state = connection::step(state, ConnEvent::Established, policy, jitter()).0;
                        let closed = start_link(link, gen, events.clone());
                        let _ = closed.recv();
                        let _ = events.send(Event::Lost { gen });
                        note("link lost — reconnecting".into());
                        ConnEvent::Lost
                    }
                    Err(e) => {
                        note(format!("connect failed: {e}"));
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

fn start_link(link: Link, gen: u64, events: Sender<Event>) -> Receiver<()> {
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
        let failed = bytes_rx
            .into_iter()
            .any(|b| writer.write_all(&b).and_then(|()| writer.flush()).is_err());
        if failed {
            writer_close();
        }
    });
    let _ = events.send(Event::Established {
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
                    for frame in payloads.iter().filter_map(|p| decode_frame(p).ok()) {
                        let _ = events.send(Event::Frame { gen, frame });
                    }
                }
                Err(_) => break,
            }
        }
        close();
        let _ = closed_tx.send(());
    });
    closed_rx
}

struct ActiveLink {
    gen: u64,
    tx: Sender<Vec<u8>>,
    close: Closer,
}

fn engine_loop(
    initial: State,
    events: Receiver<Event>,
    events_tx: Sender<Event>,
    shared: Arc<Shared>,
    history: Option<PathBuf>,
    role: String,
) {
    let mut state = initial;
    let mut link: Option<ActiveLink> = None;
    let mut note = String::from("starting…");
    let mut dirty = false;
    let current = |link: &Option<ActiveLink>, gen: u64| link.as_ref().is_some_and(|l| l.gen == gen);

    for event in events {
        let mut changed = true;
        let (next, effects) = match event {
            Event::Established { gen, tx, close } => {
                if let Some(old) = link.replace(ActiveLink { gen, tx, close }) {
                    (old.close)();
                }
                engine::step(state, Input::LinkUp { now: now() })
            }
            Event::Lost { gen } if current(&link, gen) => {
                link = None;
                engine::step(state, Input::LinkDown { now: now() })
            }
            Event::Frame { gen, frame } if current(&link, gen) => {
                engine::step(state, Input::Frame { frame, now: now() })
            }
            Event::Lost { .. } | Event::Frame { .. } => (state, vec![]),
            Event::Core(input @ Input::Tick { .. }) => {
                if dirty {
                    save_history(&history, &state);
                    dirty = false;
                }
                let (s, e) = engine::step(state, input);
                changed = !e.is_empty();
                (s, e)
            }
            Event::Core(input) => engine::step(state, input),
            Event::Note(n) => {
                note = n;
                (state, vec![])
            }
            Event::Submit { draft, reply } => {
                let (s, r) = engine::submit(state, draft, fresh_ids(), now());
                let (effects, result) = match r {
                    Ok((e, rec)) => (e, Ok(rec)),
                    Err(err) => (vec![], Err(err.to_string())),
                };
                let _ = reply.send(result);
                (s, effects)
            }
            Event::Mark { id, status, reply } => {
                let (s, r) = engine::mark(state, &id, status, now());
                let (effects, result) = match r {
                    Ok((e, rec)) => (e, Ok(rec)),
                    Err(err) => (vec![], Err(err.to_string())),
                };
                let _ = reply.send(result);
                (s, effects)
            }
            Event::DropLink => {
                if let Some(l) = &link {
                    (l.close)();
                }
                (state, vec![])
            }
            Event::Shutdown { done } => {
                save_history(&history, &state);
                let _ = done.send(());
                return;
            }
        };
        state = next;
        let incoming: Vec<Record> = effects
            .iter()
            .filter_map(|e| {
                if let Effect::Incoming(r) = e {
                    Some(r.clone())
                } else {
                    None
                }
            })
            .collect();
        dirty |= effects
            .iter()
            .any(|e| matches!(e, Effect::Incoming(_) | Effect::StatusChanged { .. }));
        effects
            .into_iter()
            .for_each(|e| interpret(e, &link, &events_tx));
        if changed {
            publish(&shared, snapshot_of(&state, &note, &role), &incoming);
        }
    }
}

fn publish(shared: &Shared, snap: Snapshot, incoming: &[Record]) {
    if let Ok(mut s) = shared.snapshot.write() {
        *s = Arc::new(snap.clone());
    }
    if let Ok(listeners) = shared.listeners.lock() {
        listeners.iter().for_each(|f| f(&snap, incoming));
    }
}

fn interpret(effect: Effect, link: &Option<ActiveLink>, events: &Sender<Event>) {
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
                let _ = events.send(Event::Core(Input::AckTimeout {
                    message_id,
                    attempts,
                    now: now(),
                }));
            });
        }
        // Surfaced through the snapshot + subscribers instead.
        Effect::Incoming(_)
        | Effect::StatusChanged { .. }
        | Effect::LinkChanged(_)
        | Effect::Notice(_) => {}
    }
}

// ---- pure helpers shared by UI / API ----------------------------------------

pub fn inbound(snap: &Snapshot) -> impl DoubleEndedIterator<Item = &Record> {
    snap.records
        .iter()
        .filter(|r| r.direction == Direction::Inbound)
}

pub fn outbound(snap: &Snapshot) -> impl DoubleEndedIterator<Item = &Record> {
    snap.records
        .iter()
        .filter(|r| r.direction == Direction::Outbound)
}
