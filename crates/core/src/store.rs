//! The message buffer: an immutable value holding every known message with its
//! direction and lifecycle status. All updates return a new `Store`.

use crate::ids::{ConversationId, DeviceId, MessageId, Timestamp};
use crate::lifecycle::{self, Event, InvalidTransition, Status};
use crate::message::Message;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use thiserror::Error;

/// How many ids of pruned messages to remember for duplicate detection.
pub const TOMBSTONE_CAP: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    #[serde(rename = "in")]
    Inbound,
    #[serde(rename = "out")]
    Outbound,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub message: Message,
    pub direction: Direction,
    pub status: Status,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Store {
    records: BTreeMap<MessageId, Record>,
    tombstones: VecDeque<MessageId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StoreError {
    #[error("message {0} already exists")]
    Duplicate(MessageId),
    #[error("message {0} not found")]
    NotFound(MessageId),
    #[error(transparent)]
    Transition(#[from] InvalidTransition),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retention {
    pub max_records: usize,
    /// Settled records older than this are dropped. `None` keeps them forever.
    pub max_age_ms: Option<u64>,
}

impl Default for Retention {
    fn default() -> Self {
        Retention {
            max_records: 1_000,
            max_age_ms: Some(7 * 24 * 3600 * 1000),
        }
    }
}

// ---- queries -------------------------------------------------------------

pub fn get<'a>(store: &'a Store, id: &MessageId) -> Option<&'a Record> {
    store.records.get(id)
}

/// Seen before, either live or pruned.
pub fn is_known(store: &Store, id: &MessageId) -> bool {
    store.records.contains_key(id) || store.tombstones.contains(id)
}

fn chronological(a: &&Record, b: &&Record) -> std::cmp::Ordering {
    let key = |r: &Record| (r.message.timestamp, r.message.sender.clone(), r.message.seq);
    key(a).cmp(&key(b))
}

/// All records, oldest first.
pub fn history(store: &Store) -> Vec<&Record> {
    let mut v: Vec<&Record> = store.records.values().collect();
    v.sort_by(chronological);
    v
}

pub fn filter(store: &Store, pred: impl Fn(&Record) -> bool) -> Vec<&Record> {
    history(store).into_iter().filter(|r| pred(r)).collect()
}

pub fn unread(store: &Store) -> Vec<&Record> {
    filter(store, |r| {
        r.direction == Direction::Inbound && r.status == Status::Received
    })
}

pub fn conversation<'a>(store: &'a Store, id: &ConversationId) -> Vec<&'a Record> {
    filter(store, |r| &r.message.conversation_id == id)
}

pub fn replies_to<'a>(store: &'a Store, id: &MessageId) -> Vec<&'a Record> {
    filter(store, |r| r.message.kind.correlation_id() == Some(id))
}

/// Outbound messages awaiting (re)transmission, in send order.
pub fn outbox(store: &Store) -> Vec<&Record> {
    let mut v: Vec<&Record> = store
        .records
        .values()
        .filter(|r| r.direction == Direction::Outbound && lifecycle::is_pending_send(r.status))
        .collect();
    v.sort_by_key(|r| r.message.seq);
    v
}

pub fn in_flight(store: &Store) -> Vec<&Record> {
    filter(store, |r| {
        r.direction == Direction::Outbound && lifecycle::is_in_flight(r.status)
    })
}

/// Highest outbound sequence number used by `me`, for allocating the next one.
pub fn last_seq(store: &Store, me: &DeviceId) -> u64 {
    store
        .records
        .values()
        .filter(|r| &r.message.sender == me)
        .map(|r| r.message.seq)
        .max()
        .unwrap_or(0)
}

// ---- updates -------------------------------------------------------------

/// Insert a new record. The store is always handed back, even on error, so
/// callers never need to clone it defensively.
pub fn insert(store: Store, record: Record) -> (Store, Result<(), StoreError>) {
    let id = record.message.id.clone();
    if is_known(&store, &id) {
        return (store, Err(StoreError::Duplicate(id)));
    }
    let mut records = store.records;
    records.insert(id, record);
    (Store { records, ..store }, Ok(()))
}

/// Apply a lifecycle event to one record. Returns the store (always) and the
/// record's new status; an unchanged status means the event was a no-op.
pub fn apply(
    store: Store,
    id: &MessageId,
    event: Event,
    now: Timestamp,
) -> (Store, Result<Status, StoreError>) {
    let next = store
        .records
        .get(id)
        .ok_or_else(|| StoreError::NotFound(id.clone()))
        .and_then(|r| Ok((r, lifecycle::transition(r.status, event)?)))
        .map(|(r, status)| Record {
            status,
            updated_at: if status == r.status {
                r.updated_at
            } else {
                now
            },
            ..r.clone()
        });
    match next {
        Err(e) => (store, Err(e)),
        Ok(updated) => {
            let status = updated.status;
            let mut records = store.records;
            records.insert(id.clone(), updated);
            (Store { records, ..store }, Ok(status))
        }
    }
}

fn is_settled(r: &Record) -> bool {
    !(r.direction == Direction::Outbound
        && (lifecycle::is_pending_send(r.status)
            || lifecycle::is_in_flight(r.status)
            || r.status == Status::Created))
}

/// Drop old settled records. Unsent outbound messages are never pruned.
pub fn prune(store: Store, policy: Retention, now: Timestamp) -> Store {
    let too_old = |r: &Record| {
        policy
            .max_age_ms
            .is_some_and(|age| now.since(r.updated_at) > age)
    };
    let settled_by_age: Vec<MessageId> = history(&store)
        .into_iter()
        .filter(|r| is_settled(r))
        .map(|r| r.message.id.clone())
        .collect();
    let excess = store.records.len().saturating_sub(policy.max_records);
    let doomed: Vec<MessageId> = settled_by_age
        .into_iter()
        .enumerate()
        .filter(|(i, id)| *i < excess || store.records.get(id).is_some_and(too_old))
        .map(|(_, id)| id)
        .collect();
    let doomed_set: BTreeSet<&MessageId> = doomed.iter().collect();
    let records = store
        .records
        .into_iter()
        .filter(|(id, _)| !doomed_set.contains(id))
        .collect();
    let tombstones: VecDeque<MessageId> = store
        .tombstones
        .into_iter()
        .chain(doomed.iter().cloned())
        .collect();
    let skip = tombstones.len().saturating_sub(TOMBSTONE_CAP);
    Store {
        records,
        tombstones: tombstones.into_iter().skip(skip).collect(),
    }
}

/// Rebuild a store from persisted records (later duplicates are ignored).
pub fn from_records(records: impl IntoIterator<Item = Record>) -> Store {
    records
        .into_iter()
        .fold(Store::default(), |s, r| insert(s, r).0)
}

/// All records, for persistence.
pub fn records(store: &Store) -> Vec<Record> {
    store.records.values().cloned().collect()
}

pub fn len(store: &Store) -> usize {
    store.records.len()
}
