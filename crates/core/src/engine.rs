//! The engine composes protocol, lifecycle, store and retry policy into one
//! pure step function:
//!
//! * `step(state, input) -> (state, effects)` for things that *happen*
//!   (link events, received frames, timers). Infallible: bad input becomes a
//!   `Notice` effect, never a panic.
//! * `submit` / `mark` for commands that can be *refused*; they return `Result`.
//!
//! The shell supplies time and fresh ids, and interprets the returned effects.

use crate::frame::{Frame, ReceiptStatus, MAX_CHUNK_BYTES, MAX_NAME_LEN, PROTOCOL_VERSION};
use crate::ids::{
    Content, ConversationId, DeviceId, MessageId, Recipient, Timestamp, MAX_CONTENT_BYTES,
};
use crate::lifecycle::{self, Event, FailureReason, Status};
use crate::message::{validate_metadata, Message, MessageError, MessageKind, Metadata};
use crate::retry::{delay_for, Backoff};
use crate::store::{self, Direction, Record, Retention, Store, StoreError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineConfig {
    pub device_id: DeviceId,
    pub device_name: String,
    /// If set, only this peer may complete a handshake.
    pub paired_peer: Option<DeviceId>,
    pub ack_policy: Backoff,
    /// Give up on unsent outbound messages older than this.
    pub outbound_ttl_ms: Option<u64>,
    pub ping_interval_ms: u64,
    /// Close a link that has been silent this long (and an unfinished handshake).
    pub liveness_timeout_ms: u64,
    pub retention: Retention,
}

impl EngineConfig {
    pub fn new(device_id: DeviceId, device_name: impl Into<String>) -> Self {
        EngineConfig {
            device_id,
            device_name: device_name.into().chars().take(MAX_NAME_LEN).collect(),
            paired_peer: None,
            ack_policy: Backoff {
                max_attempts: Some(10),
                ..Backoff::ACK
            },
            outbound_ttl_ms: Some(24 * 3600 * 1000),
            ping_interval_ms: 5_000,
            liveness_timeout_ms: 15_000,
            retention: Retention::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub id: DeviceId,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Down,
    Handshaking {
        since: Timestamp,
    },
    Up {
        peer: Peer,
        last_rx: Timestamp,
        last_ping: Timestamp,
    },
}

/// What the outside world is told about the link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "link", rename_all = "snake_case")]
pub enum LinkView {
    Down,
    Handshaking,
    Up { peer: Peer },
}

pub fn link_view(link: &Link) -> LinkView {
    match link {
        Link::Down => LinkView::Down,
        Link::Handshaking { .. } => LinkView::Handshaking,
        Link::Up { peer, .. } => LinkView::Up { peer: peer.clone() },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub config: EngineConfig,
    pub link: Link,
    pub store: Store,
    pub last_peer: Option<Peer>,
    /// Outgoing streams being written (live text not yet sent as a message).
    pub streams: BTreeMap<MessageId, OpenStream>,
    next_seq: u64,
    ping_nonce: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenStream {
    pub reply_to: Option<MessageId>,
    pub text: String,
    pub next_seq: u64,
    pub last_activity: Timestamp,
}

/// Open streams idle longer than this are discarded.
pub const STREAM_IDLE_MS: u64 = 30 * 60 * 1000;

/// A live piece of streamed text (incoming from the peer, or our own outgoing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamPiece {
    pub stream_id: MessageId,
    pub direction: Direction,
    pub sender: DeviceId,
    pub reply_to: Option<MessageId>,
    pub seq: u64,
    pub text: String,
}

pub fn init(config: EngineConfig) -> State {
    restore(config, Store::default())
}

/// Rebuild engine state around a previously persisted store. Messages that
/// were in flight when the app stopped are re-queued for retransmission.
pub fn restore(config: EngineConfig, store: Store) -> State {
    let next_seq = store::last_seq(&store, &config.device_id) + 1;
    let in_flight: Vec<MessageId> = store::in_flight(&store)
        .iter()
        .map(|r| r.message.id.clone())
        .collect();
    let store = in_flight.iter().fold(store, |s, id| {
        let updated_at = store::get(&s, id).map_or(Timestamp(0), |r| r.updated_at);
        store::apply(s, id, Event::LinkLost, updated_at).0
    });
    State {
        config,
        link: Link::Down,
        store,
        last_peer: None,
        streams: BTreeMap::new(),
        next_seq,
        ping_nonce: 0,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    LinkUp {
        now: Timestamp,
    },
    LinkDown {
        now: Timestamp,
    },
    Frame {
        frame: Frame,
        now: Timestamp,
    },
    AckTimeout {
        message_id: MessageId,
        attempts: u32,
        now: Timestamp,
    },
    Tick {
        now: Timestamp,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "notice", rename_all = "snake_case")]
pub enum Notice {
    ProtocolMismatch {
        theirs: u16,
    },
    UnpairedPeer {
        device_id: DeviceId,
    },
    SelfConnection,
    FrameBeforeHello,
    Misaddressed {
        message_id: MessageId,
    },
    SenderMismatch {
        message_id: MessageId,
    },
    Duplicate {
        message_id: MessageId,
    },
    UnknownAck {
        message_id: MessageId,
    },
    LivenessTimeout,
    GaveUp {
        message_id: MessageId,
        reason: FailureReason,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Write this frame to the current link.
    Send(Frame),
    /// Close the current link (the link manager will reconnect).
    CloseLink,
    /// A new message arrived; surface it to the app/agents/clipboard policy.
    Incoming(Record),
    StatusChanged {
        message_id: MessageId,
        status: Status,
    },
    /// Call back with `Input::AckTimeout { message_id, attempts }` after `after_ms`.
    ArmAckTimer {
        message_id: MessageId,
        attempts: u32,
        after_ms: u64,
    },
    LinkChanged(LinkView),
    Notice(Notice),
    /// Live streamed text to show (teleprompter); not stored.
    Stream(StreamPiece),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftKind {
    Request {
        conversation_id: Option<ConversationId>,
    },
    Notification {
        conversation_id: Option<ConversationId>,
    },
    Reply {
        to: MessageId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub kind: DraftKind,
    pub content: Content,
    pub metadata: Metadata,
}

/// Identifiers minted by the shell for a submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreshIds {
    pub message_id: MessageId,
    pub conversation_id: ConversationId,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EngineError {
    #[error("message {0} not found")]
    UnknownMessage(MessageId),
    #[error("can only reply to / mark incoming messages; {0} is outgoing")]
    NotInbound(MessageId),
    #[error(transparent)]
    Message(#[from] MessageError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("stream {0} is not open")]
    UnknownStream(MessageId),
    #[error("stream {0} is already open or used")]
    StreamExists(MessageId),
    #[error("stream text is too large")]
    StreamTooLarge,
    #[error("stream is empty")]
    EmptyStream,
}

type Step = (State, Vec<Effect>);

// Ack timers wait (almost) the full backoff delay: no jitter needed for acks.
const NO_JITTER: f64 = 0.999_999;

// ---- events --------------------------------------------------------------

pub fn step(state: State, input: Input) -> Step {
    match input {
        Input::LinkUp { now } => on_link_up(state, now),
        Input::LinkDown { now } => on_link_down(state, now),
        Input::Frame { frame, now } => on_frame(state, frame, now),
        Input::AckTimeout {
            message_id,
            attempts,
            now,
        } => on_ack_timeout(state, &message_id, attempts, now),
        Input::Tick { now } => on_tick(state, now),
    }
}

fn on_link_up(state: State, now: Timestamp) -> Step {
    let hello = Frame::Hello {
        protocol: PROTOCOL_VERSION,
        device_id: state.config.device_id.clone(),
        name: state.config.device_name.clone(),
    };
    let state = State {
        link: Link::Handshaking { since: now },
        ..state
    };
    (
        state,
        vec![
            Effect::LinkChanged(LinkView::Handshaking),
            Effect::Send(hello),
        ],
    )
}

fn on_link_down(state: State, now: Timestamp) -> Step {
    let in_flight: Vec<MessageId> = store::in_flight(&state.store)
        .iter()
        .map(|r| r.message.id.clone())
        .collect();
    let state = State {
        link: Link::Down,
        ..state
    };
    let (state, effects) = apply_each(state, &in_flight, Event::LinkLost, now);
    (state, prepend(Effect::LinkChanged(LinkView::Down), effects))
}

fn on_frame(state: State, frame: Frame, now: Timestamp) -> Step {
    match (&state.link, frame) {
        (Link::Down, _) => (state, vec![]),
        (
            _,
            Frame::Hello {
                protocol,
                device_id,
                name,
            },
        ) => on_hello(
            state,
            protocol,
            Peer {
                id: device_id,
                name,
            },
            now,
        ),
        (Link::Handshaking { .. }, _) => (state, vec![Effect::Notice(Notice::FrameBeforeHello)]),
        (
            Link::Up {
                peer, last_ping, ..
            },
            frame,
        ) => {
            let link = Link::Up {
                peer: peer.clone(),
                last_rx: now,
                last_ping: *last_ping,
            };
            on_peer_frame(State { link, ..state }, frame, now)
        }
    }
}

fn on_hello(state: State, protocol: u16, peer: Peer, now: Timestamp) -> Step {
    let reject = |state: State, notice: Notice| {
        (
            state,
            vec![
                Effect::Notice(notice),
                Effect::Send(Frame::Bye),
                Effect::CloseLink,
            ],
        )
    };
    match () {
        _ if protocol != PROTOCOL_VERSION => {
            reject(state, Notice::ProtocolMismatch { theirs: protocol })
        }
        _ if peer.id == state.config.device_id => reject(state, Notice::SelfConnection),
        _ if state
            .config
            .paired_peer
            .as_ref()
            .is_some_and(|p| p != &peer.id) =>
        {
            reject(state, Notice::UnpairedPeer { device_id: peer.id })
        }
        _ => {
            let link = Link::Up {
                peer: peer.clone(),
                last_rx: now,
                last_ping: now,
            };
            let state = State {
                link,
                last_peer: Some(peer.clone()),
                ..state
            };
            let (state, effects) = flush_outbox(state, now);
            (
                state,
                prepend(Effect::LinkChanged(LinkView::Up { peer }), effects),
            )
        }
    }
}

fn on_peer_frame(state: State, frame: Frame, now: Timestamp) -> Step {
    match frame {
        Frame::Hello { .. } => (state, vec![]), // handled in on_frame
        Frame::Data { message } => on_data(state, message, now),
        Frame::Ack { message_id } => on_remote_status(state, message_id, Event::Acked, now),
        Frame::Receipt { message_id, status } => {
            on_remote_status(state, message_id, receipt_event(status), now)
        }
        Frame::Ping { nonce } => (state, vec![Effect::Send(Frame::Pong { nonce })]),
        Frame::Pong { .. } => (state, vec![]),
        Frame::Chunk {
            stream_id,
            reply_to,
            seq,
            text,
        } => {
            let sender = match &state.link {
                Link::Up { peer, .. } => peer.id.clone(),
                _ => return (state, vec![]),
            };
            let piece = StreamPiece {
                stream_id,
                direction: Direction::Inbound,
                sender,
                reply_to,
                seq,
                text,
            };
            (state, vec![Effect::Stream(piece)])
        }
        Frame::Bye => (state, vec![Effect::CloseLink]),
    }
}

fn on_data(state: State, message: Message, now: Timestamp) -> Step {
    let peer_id = match &state.link {
        Link::Up { peer, .. } => peer.id.clone(),
        _ => return (state, vec![]),
    };
    let id = message.id.clone();
    let ack = Effect::Send(Frame::Ack {
        message_id: id.clone(),
    });
    match () {
        _ if message.sender != peer_id => (
            state,
            vec![Effect::Notice(Notice::SenderMismatch { message_id: id })],
        ),
        _ if !message.recipient.accepts(&state.config.device_id) => (
            state,
            vec![Effect::Notice(Notice::Misaddressed { message_id: id })],
        ),
        // Duplicate (e.g. retransmit after a lost ack): re-ack, don't reprocess.
        _ if store::is_known(&state.store, &id) => (
            state,
            vec![ack, Effect::Notice(Notice::Duplicate { message_id: id })],
        ),
        _ => {
            let record = Record {
                message,
                direction: Direction::Inbound,
                status: Status::Received,
                updated_at: now,
            };
            let (store, inserted) = store::insert(state.store, record.clone());
            let effects = match inserted {
                Ok(()) => vec![ack, Effect::Incoming(record)],
                Err(_) => vec![ack],
            };
            (State { store, ..state }, effects)
        }
    }
}

fn receipt_event(status: ReceiptStatus) -> Event {
    match status {
        ReceiptStatus::Read => Event::MarkRead,
        ReceiptStatus::Processed => Event::MarkProcessed,
    }
}

fn on_remote_status(state: State, id: MessageId, event: Event, now: Timestamp) -> Step {
    let is_ours = store::get(&state.store, &id).is_some_and(|r| r.direction == Direction::Outbound);
    if !is_ours {
        return (
            state,
            vec![Effect::Notice(Notice::UnknownAck { message_id: id })],
        );
    }
    apply_each(state, &[id], event, now)
}

fn on_ack_timeout(state: State, id: &MessageId, attempts: u32, now: Timestamp) -> Step {
    let current = store::get(&state.store, id).map(|r| r.status);
    // Stale timer (acked meanwhile, or superseded by a later attempt): ignore.
    if current != Some(Status::Sent { attempts }) {
        return (state, vec![]);
    }
    let (state, effects) = apply_each(state, std::slice::from_ref(id), Event::AckTimedOut, now);
    let (state, more) = match (
        delay_for(state.config.ack_policy, attempts + 1, NO_JITTER),
        &state.link,
    ) {
        (None, _) => give_up(state, id, FailureReason::MaxAttempts, now),
        (Some(_), Link::Up { .. }) => transmit(state, id, now),
        (Some(_), _) => (state, vec![]), // resent on reconnect
    };
    (state, concat(effects, more))
}

fn on_tick(state: State, now: Timestamp) -> Step {
    let streams = state
        .streams
        .into_iter()
        .filter(|(_, s)| now.since(s.last_activity) <= STREAM_IDLE_MS)
        .collect();
    let state = State { streams, ..state };
    let cfg = state.config.clone();
    let (state, link_effects) = match &state.link {
        Link::Up { last_rx, .. } if now.since(*last_rx) > cfg.liveness_timeout_ms => (
            state,
            vec![Effect::Notice(Notice::LivenessTimeout), Effect::CloseLink],
        ),
        Link::Handshaking { since } if now.since(*since) > cfg.liveness_timeout_ms => (
            state,
            vec![Effect::Notice(Notice::LivenessTimeout), Effect::CloseLink],
        ),
        Link::Up {
            peer,
            last_rx,
            last_ping,
        } if now.since(*last_ping) >= cfg.ping_interval_ms => {
            let nonce = state.ping_nonce + 1;
            let link = Link::Up {
                peer: peer.clone(),
                last_rx: *last_rx,
                last_ping: now,
            };
            (
                State {
                    link,
                    ping_nonce: nonce,
                    ..state
                },
                vec![Effect::Send(Frame::Ping { nonce })],
            )
        }
        _ => (state, vec![]),
    };
    let expired: Vec<MessageId> = cfg
        .outbound_ttl_ms
        .map(|ttl| {
            store::outbox(&state.store)
                .into_iter()
                .filter(|r| now.since(r.message.timestamp) > ttl)
                .map(|r| r.message.id.clone())
                .collect()
        })
        .unwrap_or_default();
    let (state, expiry_effects) = expired.iter().fold((state, vec![]), |(s, acc), id| {
        let (s, e) = give_up(s, id, FailureReason::Expired, now);
        (s, concat(acc, e))
    });
    let state = State {
        store: store::prune(state.store, cfg.retention, now),
        ..state
    };
    (state, concat(link_effects, expiry_effects))
}

// ---- commands ------------------------------------------------------------

/// Result of a command: the state always comes back, plus the outcome.
pub type Outcome<T> = (State, Result<T, EngineError>);

/// Accept a new outgoing message. On success returns the effects and the
/// stored record (status `queued`, or `sent` if the link is up).
pub fn submit(
    state: State,
    draft: Draft,
    ids: FreshIds,
    now: Timestamp,
) -> Outcome<(Vec<Effect>, Record)> {
    match prepare_message(&state, draft, ids, now) {
        Err(e) => (state, Err(e)),
        Ok(message) => commit_message(state, message, now),
    }
}

/// All fallible checks, on borrowed state.
fn prepare_message(
    state: &State,
    draft: Draft,
    ids: FreshIds,
    now: Timestamp,
) -> Result<Message, EngineError> {
    if store::is_known(&state.store, &ids.message_id) {
        return Err(StoreError::Duplicate(ids.message_id).into());
    }
    let (kind, conversation_id) = resolve_kind(&state.store, draft.kind, ids.conversation_id)?;
    Ok(Message {
        id: ids.message_id,
        conversation_id,
        sender: state.config.device_id.clone(),
        recipient: state
            .last_peer
            .as_ref()
            .map_or(Recipient::AnyPeer, |p| Recipient::Device(p.id.clone())),
        kind,
        content: draft.content,
        timestamp: now,
        seq: state.next_seq,
        metadata: validate_metadata(draft.metadata)?,
    })
}

fn commit_message(
    state: State,
    message: Message,
    now: Timestamp,
) -> Outcome<(Vec<Effect>, Record)> {
    let id = message.id.clone();
    let record = Record {
        message,
        direction: Direction::Outbound,
        status: Status::Created,
        updated_at: now,
    };
    let (store, inserted) = store::insert(state.store, record);
    let (store, enqueued) = store::apply(store, &id, Event::Enqueue, now);
    let state = State {
        store,
        next_seq: state.next_seq + 1,
        ..state
    };
    let (state, effects) = match state.link {
        Link::Up { .. } => transmit(state, &id, now),
        _ => (state, vec![]),
    };
    let result = inserted
        .and(enqueued)
        .map_err(EngineError::from)
        .and_then(|_| {
            store::get(&state.store, &id)
                .cloned()
                .ok_or(EngineError::UnknownMessage(id))
        })
        .map(|record| (effects, record));
    (state, result)
}

fn resolve_kind(
    store: &Store,
    kind: DraftKind,
    fresh: ConversationId,
) -> Result<(MessageKind, ConversationId), EngineError> {
    match kind {
        DraftKind::Request { conversation_id } => {
            Ok((MessageKind::Request, conversation_id.unwrap_or(fresh)))
        }
        DraftKind::Notification { conversation_id } => {
            Ok((MessageKind::Notification, conversation_id.unwrap_or(fresh)))
        }
        DraftKind::Reply { to } => {
            let original =
                store::get(store, &to).ok_or_else(|| EngineError::UnknownMessage(to.clone()))?;
            match original.direction {
                Direction::Inbound => Ok((
                    MessageKind::Response {
                        correlation_id: to.clone(),
                    },
                    original.message.conversation_id.clone(),
                )),
                Direction::Outbound => Err(EngineError::NotInbound(to)),
            }
        }
    }
}

/// Mark an incoming message read/processed locally, and tell the peer.
pub fn mark(
    state: State,
    id: &MessageId,
    status: ReceiptStatus,
    now: Timestamp,
) -> Outcome<(Vec<Effect>, Record)> {
    let check = match store::get(&state.store, id) {
        None => Err(EngineError::UnknownMessage(id.clone())),
        Some(r) if r.direction != Direction::Inbound => Err(EngineError::NotInbound(id.clone())),
        Some(r) => Ok(r.status),
    };
    let before = match check {
        Err(e) => return (state, Err(e)),
        Ok(before) => before,
    };
    let (store, applied) = store::apply(state.store, id, receipt_event(status), now);
    let state = State { store, ..state };
    let effects = |new_status: Status| match (&state.link, before != new_status) {
        (_, false) => vec![],
        (Link::Up { .. }, true) => vec![
            Effect::StatusChanged {
                message_id: id.clone(),
                status: new_status,
            },
            Effect::Send(Frame::Receipt {
                message_id: id.clone(),
                status,
            }),
        ],
        (_, true) => vec![Effect::StatusChanged {
            message_id: id.clone(),
            status: new_status,
        }],
    };
    let result = applied.map_err(EngineError::from).and_then(|st| {
        store::get(&state.store, id)
            .cloned()
            .map(|r| (effects(st), r))
            .ok_or(EngineError::UnknownMessage(id.clone()))
    });
    (state, result)
}

// ---- streams -------------------------------------------------------------
//
// A stream is a message delivered while it is being written: `stream_append`
// sends best-effort `Chunk` frames for live display, and `stream_finish` sends
// the accumulated text as an ordinary (reliable, acked) message whose id is the
// stream id, so viewers can replace the live text with the final one.

/// Start a stream. `reply_to` must be an incoming message, as for replies.
pub fn stream_open(
    state: State,
    stream_id: MessageId,
    reply_to: Option<MessageId>,
    now: Timestamp,
) -> Outcome<()> {
    let check =
        if state.streams.contains_key(&stream_id) || store::is_known(&state.store, &stream_id) {
            Err(EngineError::StreamExists(stream_id.clone()))
        } else {
            match &reply_to {
                Some(to) => match store::get(&state.store, to) {
                    None => Err(EngineError::UnknownMessage(to.clone())),
                    Some(r) if r.direction != Direction::Inbound => {
                        Err(EngineError::NotInbound(to.clone()))
                    }
                    Some(_) => Ok(()),
                },
                None => Ok(()),
            }
        };
    match check {
        Err(e) => (state, Err(e)),
        Ok(()) => {
            let mut streams = state.streams;
            streams.insert(
                stream_id,
                OpenStream {
                    reply_to,
                    text: String::new(),
                    next_seq: 1,
                    last_activity: now,
                },
            );
            (State { streams, ..state }, Ok(()))
        }
    }
}

/// Add text to an open stream: shown locally and, if connected, live on the peer.
pub fn stream_append(
    state: State,
    stream_id: &MessageId,
    text: &str,
    now: Timestamp,
) -> Outcome<Vec<Effect>> {
    let Some(open) = state.streams.get(stream_id).cloned() else {
        return (state, Err(EngineError::UnknownStream(stream_id.clone())));
    };
    if text.len() > MAX_CHUNK_BYTES || open.text.len() + text.len() > MAX_CONTENT_BYTES {
        return (state, Err(EngineError::StreamTooLarge));
    }
    let seq = open.next_seq;
    let piece = StreamPiece {
        stream_id: stream_id.clone(),
        direction: Direction::Outbound,
        sender: state.config.device_id.clone(),
        reply_to: open.reply_to.clone(),
        seq,
        text: text.to_owned(),
    };
    let chunk = Frame::Chunk {
        stream_id: stream_id.clone(),
        reply_to: open.reply_to.clone(),
        seq,
        text: text.to_owned(),
    };
    let effects = match state.link {
        Link::Up { .. } => vec![Effect::Stream(piece), Effect::Send(chunk)],
        _ => vec![Effect::Stream(piece)],
    };
    let updated = OpenStream {
        text: open.text + text,
        next_seq: seq + 1,
        last_activity: now,
        ..open
    };
    let mut streams = state.streams;
    streams.insert(stream_id.clone(), updated);
    (State { streams, ..state }, Ok(effects))
}

/// Close a stream and send its text (or `replace_with`) as a normal message.
pub fn stream_finish(
    state: State,
    stream_id: &MessageId,
    replace_with: Option<Content>,
    metadata: Metadata,
    conversation_id: ConversationId,
    now: Timestamp,
) -> Outcome<(Vec<Effect>, Record)> {
    let Some(open) = state.streams.get(stream_id).cloned() else {
        return (state, Err(EngineError::UnknownStream(stream_id.clone())));
    };
    let content = match replace_with {
        Some(c) => Ok(c),
        None => Content::parse(open.text.clone()).map_err(|e| EngineError::Message(e.into())),
    };
    let content = match content {
        Ok(c) if c.as_str().trim().is_empty() => Err(EngineError::EmptyStream),
        other => other,
    };
    let content = match content {
        Ok(c) => c,
        Err(e) => return (state, Err(e)),
    };
    let kind = match open.reply_to.clone() {
        Some(to) => DraftKind::Reply { to },
        None => DraftKind::Request {
            conversation_id: None,
        },
    };
    let mut streams = state.streams;
    streams.remove(stream_id);
    let ids = FreshIds {
        message_id: stream_id.clone(),
        conversation_id,
    };
    let (state, result) = submit(
        State { streams, ..state },
        Draft {
            kind,
            content,
            metadata,
        },
        ids,
        now,
    );
    match result {
        Ok(ok) => (state, Ok(ok)),
        Err(e) => {
            // Keep the stream open so the caller can retry.
            let mut streams = state.streams;
            streams.insert(stream_id.clone(), open);
            (State { streams, ..state }, Err(e))
        }
    }
}

// ---- helpers -------------------------------------------------------------

fn flush_outbox(state: State, now: Timestamp) -> Step {
    let ids: Vec<MessageId> = store::outbox(&state.store)
        .iter()
        .map(|r| r.message.id.clone())
        .collect();
    ids.iter().fold((state, vec![]), |(s, acc), id| {
        let (s, e) = transmit(s, id, now);
        (s, concat(acc, e))
    })
}

fn transmit(state: State, id: &MessageId, now: Timestamp) -> Step {
    let (store, applied) = store::apply(state.store, id, Event::Transmit, now);
    match applied {
        Ok(status @ Status::Sent { attempts }) => {
            let frame = store::get(&store, id).map(|r| Frame::Data {
                message: r.message.clone(),
            });
            let after_ms = delay_for(state.config.ack_policy, attempts, NO_JITTER)
                .unwrap_or(state.config.ack_policy.max_ms);
            let effects = frame
                .into_iter()
                .map(Effect::Send)
                .chain([
                    Effect::StatusChanged {
                        message_id: id.clone(),
                        status,
                    },
                    Effect::ArmAckTimer {
                        message_id: id.clone(),
                        attempts,
                        after_ms,
                    },
                ])
                .collect();
            (State { store, ..state }, effects)
        }
        _ => (State { store, ..state }, vec![]),
    }
}

fn give_up(state: State, id: &MessageId, reason: FailureReason, now: Timestamp) -> Step {
    let (state, effects) = apply_each(state, std::slice::from_ref(id), Event::GiveUp(reason), now);
    (
        state,
        concat(
            effects,
            vec![Effect::Notice(Notice::GaveUp {
                message_id: id.clone(),
                reason,
            })],
        ),
    )
}

/// Apply one lifecycle event to several records, emitting StatusChanged for
/// each record whose status actually changed. Invalid transitions are skipped.
fn apply_each(state: State, ids: &[MessageId], event: Event, now: Timestamp) -> Step {
    ids.iter()
        .fold((state, vec![]), |(state, mut effects), id| {
            let before = store::get(&state.store, id).map(|r| r.status);
            let (store, applied) = store::apply(state.store, id, event, now);
            match applied {
                Ok(status) if before != Some(status) => {
                    effects.push(Effect::StatusChanged {
                        message_id: id.clone(),
                        status,
                    });
                }
                _ => {} // no-op or invalid transition: skip
            }
            (State { store, ..state }, effects)
        })
}

fn prepend(first: Effect, rest: Vec<Effect>) -> Vec<Effect> {
    std::iter::once(first).chain(rest).collect()
}

fn concat(a: Vec<Effect>, b: Vec<Effect>) -> Vec<Effect> {
    a.into_iter().chain(b).collect()
}

/// Convenience for shells: is the record for `id` in a terminal state?
pub fn is_settled(state: &State, id: &MessageId) -> bool {
    store::get(&state.store, id)
        .is_some_and(|r| lifecycle::is_terminal(r.status) || r.status == Status::Delivered)
}
