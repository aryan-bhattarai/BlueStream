//! Message lifecycle as an explicit, pure state machine.
//!
//! ```text
//! Outbound: Created → Queued → Sent(n) → Delivered → Read → Processed
//!                         ↑        ↓ (ack timeout / link lost)
//!                         └── Retrying(n) ── Transmit ──┘      … → Failed(reason)
//! Inbound:  Received → Read → Processed
//! ```

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    /// Retransmitted `max_attempts` times without an ack.
    MaxAttempts,
    /// Sat in the outbox longer than the configured TTL.
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    Created,
    Queued,
    Sent { attempts: u32 },
    Retrying { attempts: u32 },
    Delivered,
    Received,
    Read,
    Processed,
    Failed { reason: FailureReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Enqueue,
    Transmit,
    AckTimedOut,
    /// Link dropped while the message was in flight.
    LinkLost,
    Acked,
    /// Local user/agent read it (inbound), or the peer reported it read (outbound).
    MarkRead,
    MarkProcessed,
    GiveUp(FailureReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("invalid transition: {event:?} in state {from:?}")]
pub struct InvalidTransition {
    pub from: Status,
    pub event: Event,
}

/// The single source of truth for which status changes are legal.
pub fn transition(from: Status, event: Event) -> Result<Status, InvalidTransition> {
    use Event as E;
    use Status as S;
    let next = match (from, event) {
        (S::Created, E::Enqueue) => Some(S::Queued),
        (S::Queued, E::Transmit) => Some(S::Sent { attempts: 1 }),
        (S::Retrying { attempts }, E::Transmit) => Some(S::Sent {
            attempts: attempts + 1,
        }),
        (S::Sent { attempts } | S::Retrying { attempts }, E::AckTimedOut | E::LinkLost) => {
            Some(S::Retrying { attempts })
        }
        (S::Queued, E::LinkLost) => Some(S::Queued),
        (S::Sent { .. } | S::Retrying { .. }, E::Acked) => Some(S::Delivered),
        // Receipts may overtake a lost ack: reading implies delivery.
        (S::Sent { .. } | S::Retrying { .. } | S::Delivered | S::Received, E::MarkRead) => {
            Some(S::Read)
        }
        (
            S::Sent { .. } | S::Retrying { .. } | S::Delivered | S::Received | S::Read,
            E::MarkProcessed,
        ) => Some(S::Processed),
        // Idempotent / monotonic: late duplicates never move a record backwards.
        (S::Delivered | S::Read | S::Processed, E::Acked) => Some(from),
        (S::Read | S::Processed, E::MarkRead) => Some(from),
        (S::Processed, E::MarkProcessed) => Some(from),
        (S::Queued | S::Sent { .. } | S::Retrying { .. }, E::GiveUp(reason)) => {
            Some(S::Failed { reason })
        }
        _ => None,
    };
    next.ok_or(InvalidTransition { from, event })
}

/// Progress rank used to state the monotonicity invariant.
pub fn rank(s: Status) -> u8 {
    match s {
        Status::Created => 0,
        Status::Queued => 1,
        Status::Sent { .. } | Status::Retrying { .. } => 2,
        Status::Delivered | Status::Received => 3,
        Status::Read => 4,
        Status::Processed => 5,
        Status::Failed { .. } => 6,
    }
}

pub fn is_terminal(s: Status) -> bool {
    matches!(s, Status::Processed | Status::Failed { .. })
}

/// Waiting to go out (or to be retransmitted).
pub fn is_pending_send(s: Status) -> bool {
    matches!(s, Status::Queued | Status::Retrying { .. })
}

/// Transmitted but not yet acknowledged.
pub fn is_in_flight(s: Status) -> bool {
    matches!(s, Status::Sent { .. })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn arb_status() -> impl Strategy<Value = Status> {
        prop_oneof![
            Just(Status::Created),
            Just(Status::Queued),
            (1u32..10).prop_map(|attempts| Status::Sent { attempts }),
            (1u32..10).prop_map(|attempts| Status::Retrying { attempts }),
            Just(Status::Delivered),
            Just(Status::Received),
            Just(Status::Read),
            Just(Status::Processed),
            Just(Status::Failed {
                reason: FailureReason::MaxAttempts
            }),
        ]
    }

    fn arb_event() -> impl Strategy<Value = Event> {
        prop_oneof![
            Just(Event::Enqueue),
            Just(Event::Transmit),
            Just(Event::AckTimedOut),
            Just(Event::LinkLost),
            Just(Event::Acked),
            Just(Event::MarkRead),
            Just(Event::MarkProcessed),
            Just(Event::GiveUp(FailureReason::Expired)),
        ]
    }

    #[test]
    fn happy_path() {
        let path = [
            Event::Enqueue,
            Event::Transmit,
            Event::Acked,
            Event::MarkRead,
            Event::MarkProcessed,
        ];
        let end = path
            .iter()
            .try_fold(Status::Created, |s, e| transition(s, *e));
        assert_eq!(end, Ok(Status::Processed));
    }

    #[test]
    fn retry_counts_attempts() {
        let path = [
            Event::Enqueue,
            Event::Transmit,
            Event::AckTimedOut,
            Event::Transmit,
        ];
        let end = path
            .iter()
            .try_fold(Status::Created, |s, e| transition(s, *e));
        assert_eq!(end, Ok(Status::Sent { attempts: 2 }));
    }

    #[test]
    fn failed_is_absorbing_error() {
        let failed = Status::Failed {
            reason: FailureReason::Expired,
        };
        assert!(transition(failed, Event::Acked).is_err());
    }

    proptest! {
        #[test]
        fn transitions_never_go_backwards(events in prop::collection::vec(arb_event(), 0..30), start in arb_status()) {
            let _ = events.iter().try_fold(start, |s, e| {
                transition(s, *e).inspect(|next| assert!(rank(*next) >= rank(s), "{s:?} --{e:?}--> {next:?}"))
            });
        }

        #[test]
        fn terminal_states_never_change(s in arb_status(), e in arb_event()) {
            if is_terminal(s) {
                prop_assert!(transition(s, e).map_or(true, |n| n == s));
            }
        }
    }
}
