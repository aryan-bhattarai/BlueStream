//! Link-manager state machine: when to dial (or accept), when to back off.
//! The shell performs the action; this module only decides.

use crate::retry::{delay_for, Backoff};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnState {
    Idle,
    /// Dialing / accepting; `attempt` counts consecutive failures + 1.
    Connecting {
        attempt: u32,
    },
    Connected,
    BackingOff {
        attempt: u32,
    },
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnEvent {
    Start,
    Established,
    AttemptFailed,
    Lost,
    BackoffElapsed,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnAction {
    /// Dial (client role) or accept (server role) now.
    Connect,
    Wait {
        ms: u64,
    },
    /// Tell the user/agents we've given up (only with a bounded policy).
    GiveUp,
    Nothing,
}

pub fn step(
    state: ConnState,
    event: ConnEvent,
    policy: Backoff,
    jitter: f64,
) -> (ConnState, ConnAction) {
    use ConnEvent as E;
    use ConnState as S;
    let back_off = |attempt: u32| match delay_for(policy, attempt, jitter) {
        Some(ms) => (S::BackingOff { attempt }, ConnAction::Wait { ms }),
        None => (S::Stopped, ConnAction::GiveUp),
    };
    match (state, event) {
        (S::Stopped, _) | (_, E::Stop) => (S::Stopped, ConnAction::Nothing),
        (S::Idle, E::Start) => (S::Connecting { attempt: 1 }, ConnAction::Connect),
        (S::Connecting { .. }, E::Established) => (S::Connected, ConnAction::Nothing),
        (S::Connecting { attempt }, E::AttemptFailed) => back_off(attempt),
        // A link that was up resets the failure count; reconnect promptly.
        (S::Connected, E::Lost) => back_off(1),
        (S::BackingOff { attempt }, E::BackoffElapsed) => (
            S::Connecting {
                attempt: attempt + 1,
            },
            ConnAction::Connect,
        ),
        (s, _) => (s, ConnAction::Nothing),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_cycle() {
        let p = Backoff {
            base_ms: 100,
            max_ms: 400,
            max_attempts: Some(2),
        };
        let run = |events: &[ConnEvent]| {
            events
                .iter()
                .fold((ConnState::Idle, ConnAction::Nothing), |(s, _), e| {
                    step(s, *e, p, 0.0)
                })
        };
        use ConnEvent::*;
        assert_eq!(
            run(&[Start]),
            (ConnState::Connecting { attempt: 1 }, ConnAction::Connect)
        );
        assert_eq!(
            run(&[Start, AttemptFailed]),
            (
                ConnState::BackingOff { attempt: 1 },
                ConnAction::Wait { ms: 50 }
            )
        );
        assert_eq!(
            run(&[Start, AttemptFailed, BackoffElapsed, AttemptFailed]),
            (
                ConnState::BackingOff { attempt: 2 },
                ConnAction::Wait { ms: 100 }
            )
        );
        assert_eq!(
            run(&[
                Start,
                AttemptFailed,
                BackoffElapsed,
                AttemptFailed,
                BackoffElapsed,
                AttemptFailed
            ]),
            (ConnState::Stopped, ConnAction::GiveUp)
        );
        assert_eq!(
            run(&[Start, Established, Lost]).0,
            ConnState::BackingOff { attempt: 1 }
        );
        assert_eq!(run(&[Start, Stop, Start]).0, ConnState::Stopped);
    }
}
