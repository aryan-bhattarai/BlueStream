//! The background service: owns the engine state, the link to the other
//! computer, and history persistence. Everything else (UI, tray, HTTP API,
//! teleprompter, select mode) talks to it through a cloneable [`Service`].
//!
//! Concurrency model: a single engine-loop thread is the only writer of the
//! engine state. After every step it publishes an immutable [`Snapshot`]
//! (`Arc` swap) that readers clone cheaply. Commands that need an answer carry
//! a reply channel.

use bluestream_core::connection::{self, ConnAction, ConnEvent, ConnState};
use bluestream_core::engine::{
    self, Draft, Effect, EngineConfig, FreshIds, Input, LinkView, State, StreamPiece,
};
use bluestream_core::frame::{decode_frame, encode_frame, Frame, ReceiptStatus};
use bluestream_core::ids::{Content, ConversationId, DeviceId, MessageId, Timestamp};
use bluestream_core::message::Metadata;
use bluestream_core::retry::Backoff;
use bluestream_core::store::{self, Direction, Record};
use bluestream_transport::{self as transport, Closer, Endpoint, Link, LinkEvent, ListenSpec};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub enum Role {
    Dial { endpoint: Endpoint, code: String },
    Listen { spec: ListenSpec, code: String },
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
    /// Latest transport-level note ("waiting for connection…", "connect failed: …").
    pub transport_note: String,
    pub role: String,
}

impl Snapshot {
    pub fn is_up(&self) -> bool {
        matches!(self.link, LinkView::Up { .. })
    }
}

type Listener = Box<dyn Fn(&Snapshot, &[Record]) + Send + Sync>;
type StreamListener = Box<dyn Fn(&StreamPiece) + Send + Sync>;

struct Shared {
    snapshot: RwLock<Arc<Snapshot>>,
    listeners: Mutex<Vec<Listener>>,
    stream_listeners: Mutex<Vec<StreamListener>>,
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
        tx: Sender<String>,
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
    StreamOpen {
        reply_to: Option<MessageId>,
        reply: Reply<MessageId>,
    },
    StreamAppend {
        id: MessageId,
        text: String,
        reply: Reply<()>,
    },
    StreamFinish {
        id: MessageId,
        content: Option<Content>,
        metadata: Metadata,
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

fn new_message_id() -> MessageId {
    MessageId::parse(uuid::Uuid::now_v7().to_string())
        .unwrap_or_else(|_| unreachable!("uuid is a valid id"))
}

fn new_conversation_id() -> ConversationId {
    ConversationId::parse(uuid::Uuid::now_v7().to_string())
        .unwrap_or_else(|_| unreachable!("uuid is a valid id"))
}

fn fresh_ids() -> FreshIds {
    FreshIds {
        message_id: new_message_id(),
        conversation_id: new_conversation_id(),
    }
}

/// Pure: one-line description of the role for status displays.
pub fn describe_role(role: &Role) -> String {
    match role {
        Role::Dial { endpoint, .. } => format!("connect to {endpoint}"),
        Role::Listen { spec, .. } => format!("wait for connections on port {}", spec.port),
    }
}

/// Pure: build the published view from engine state.
fn snapshot_of(state: &State, note: &str, role: &str) -> Snapshot {
    Snapshot {
        device: state.config.device_id.clone(),
        link: engine::link_view(&state.link),
        unread: store::unread(&state.store).len(),
        records: store::history(&state.store).into_iter().cloned().collect(),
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
        stream_listeners: Mutex::new(Vec::new()),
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

    /// Called for every live stream piece (incoming and our own outgoing).
    pub fn subscribe_streams(&self, f: impl Fn(&StreamPiece) + Send + Sync + 'static) {
        if let Ok(mut l) = self.shared.stream_listeners.lock() {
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

    /// Start streaming a message (optionally as a reply); returns the stream id.
    pub fn stream_open(&self, reply_to: Option<MessageId>) -> Result<MessageId, String> {
        self.ask(|reply| Event::StreamOpen { reply_to, reply })
    }

    pub fn stream_append(&self, id: MessageId, text: String) -> Result<(), String> {
        self.ask(|reply| Event::StreamAppend { id, text, reply })
    }

    /// Finish a stream: its text (or `content`) is sent as one normal message.
    pub fn stream_finish(
        &self,
        id: MessageId,
        content: Option<Content>,
        metadata: Metadata,
    ) -> Result<Record, String> {
        self.ask(|reply| Event::StreamFinish {
            id,
            content,
            metadata,
            reply,
        })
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
    match role {
        Role::Dial { endpoint, code } => dial_loop(&endpoint, &code, &events),
        Role::Listen { spec, code } => accept_loop(&spec, &code, &events),
    }
}

/// Connecting side: dial, keep the link, and re-dial with backoff when it drops.
fn dial_loop(endpoint: &Endpoint, code: &str, events: &Sender<Event>) {
    let note = |s: String| {
        let _ = events.send(Event::Note(s));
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
            ConnAction::Connect => match transport::connect(endpoint, code) {
                Ok(link) => {
                    gen += 1;
                    note(format!("linked with {}", link.peer));
                    state = connection::step(state, ConnEvent::Established, policy, jitter()).0;
                    pump_link(link, gen, events);
                    let _ = events.send(Event::Lost { gen });
                    note("link lost — reconnecting".into());
                    ConnEvent::Lost
                }
                Err(e) => {
                    note(format!("connect failed: {e}"));
                    ConnEvent::AttemptFailed
                }
            },
            ConnAction::Wait { ms } => {
                thread::sleep(Duration::from_millis(ms));
                ConnEvent::BackoffElapsed
            }
            ConnAction::GiveUp | ConnAction::Nothing => return,
        };
        (state, action) = connection::step(state, event, policy, jitter());
    }
}

/// Waiting side: keep accepting at all times. A new authorised connection
/// replaces the current one (e.g. the other computer woke up or restarted
/// before its old connection timed out); wrong codes are refused at once.
fn accept_loop(spec: &ListenSpec, code: &str, events: &Sender<Event>) {
    let note = |s: String| {
        let _ = events.send(Event::Note(s));
    };
    let mut listener = match transport::listen(spec, code) {
        Ok(l) => l,
        Err(e) => return note(format!("cannot listen on port {}: {e}", spec.port)),
    };
    note(format!(
        "waiting for the other computer on port {}",
        spec.port
    ));
    let mut gen = 0u64;
    loop {
        match transport::accept(&mut listener) {
            Ok(link) => {
                gen += 1;
                note(format!("linked with {}", link.peer));
                let (events, this) = (events.clone(), gen);
                thread::spawn(move || {
                    pump_link(link, this, &events);
                    let _ = events.send(Event::Lost { gen: this });
                });
            }
            Err(e) => {
                note(format!("accept failed: {e}"));
                thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

/// Forward a link's frames to the engine until it closes.
fn pump_link(link: Link, gen: u64, events: &Sender<Event>) {
    let Link { tx, rx, close, .. } = link;
    let _ = events.send(Event::Established {
        gen,
        tx,
        close: close.clone(),
    });
    for event in rx {
        match event {
            LinkEvent::Frame(text) => match decode_frame(&text) {
                Ok(frame) => {
                    let _ = events.send(Event::Frame { gen, frame });
                }
                Err(_) => {
                    // Protocol violation: drop the link (it reconnects).
                    close();
                }
            },
            LinkEvent::Closed(_) => break,
        }
    }
}

struct ActiveLink {
    gen: u64,
    tx: Sender<String>,
    close: Closer,
}

/// Send a command's result to its caller; keep the effects only on success.
fn answer<T>(
    reply: Reply<T>,
    (state, result): engine::Outcome<(Vec<Effect>, T)>,
) -> (State, Vec<Effect>) {
    match result {
        Ok((effects, value)) => {
            let _ = reply.send(Ok(value));
            (state, effects)
        }
        Err(err) => {
            let _ = reply.send(Err(err.to_string()));
            (state, vec![])
        }
    }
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
                note = "connection lost — waiting to reconnect".into();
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
                answer(reply, engine::submit(state, draft, fresh_ids(), now()))
            }
            Event::Mark { id, status, reply } => {
                answer(reply, engine::mark(state, &id, status, now()))
            }
            Event::StreamOpen { reply_to, reply } => {
                let id = new_message_id();
                let (s, r) = engine::stream_open(state, id.clone(), reply_to, now());
                let _ = reply.send(r.map(|()| id).map_err(|e| e.to_string()));
                changed = false;
                (s, vec![])
            }
            Event::StreamAppend { id, text, reply } => {
                let (s, r) = engine::stream_append(state, &id, &text, now());
                changed = false;
                match r {
                    Ok(e) => {
                        let _ = reply.send(Ok(()));
                        (s, e)
                    }
                    Err(err) => {
                        let _ = reply.send(Err(err.to_string()));
                        (s, vec![])
                    }
                }
            }
            Event::StreamFinish {
                id,
                content,
                metadata,
                reply,
            } => answer(
                reply,
                engine::stream_finish(state, &id, content, metadata, new_conversation_id(), now()),
            ),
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
        for e in effects {
            interpret(e, &link, &events_tx, &shared);
        }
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

fn interpret(effect: Effect, link: &Option<ActiveLink>, events: &Sender<Event>, shared: &Shared) {
    match effect {
        Effect::Send(frame) => {
            if let Some(l) = link {
                let _ = l.tx.send(encode_frame(&frame));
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
        Effect::Stream(piece) => {
            if let Ok(listeners) = shared.stream_listeners.lock() {
                listeners.iter().for_each(|f| f(&piece));
            }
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
