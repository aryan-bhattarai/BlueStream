//! Retry / backoff policy as pure functions.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backoff {
    pub base_ms: u64,
    pub max_ms: u64,
    /// `None` = retry forever.
    pub max_attempts: Option<u32>,
}

impl Backoff {
    /// Defaults for waiting on a message ack.
    pub const ACK: Backoff = Backoff {
        base_ms: 2_000,
        max_ms: 30_000,
        max_attempts: Some(8),
    };
    /// Defaults for re-dialing a lost link (forever, capped at 30 s).
    pub const RECONNECT: Backoff = Backoff {
        base_ms: 500,
        max_ms: 30_000,
        max_attempts: None,
    };
}

/// Delay before attempt number `attempt` (1-based), or `None` to give up.
/// `jitter` in `[0.0, 1.0)` is supplied by the shell; the result is scaled to
/// `[delay/2, delay)` ("equal jitter") so peers don't retry in lockstep.
pub fn delay_for(policy: Backoff, attempt: u32, jitter: f64) -> Option<u64> {
    let within_budget = policy.max_attempts.is_none_or(|max| attempt <= max);
    within_budget.then(|| {
        let exp = policy
            .base_ms
            .saturating_mul(1u64 << attempt.saturating_sub(1).min(32));
        let capped = exp.min(policy.max_ms);
        let half = capped / 2;
        half + (half as f64 * jitter.clamp(0.0, 0.999_999)) as u64
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn grows_then_caps_then_stops() {
        let p = Backoff {
            base_ms: 100,
            max_ms: 1_000,
            max_attempts: Some(6),
        };
        let delays: Vec<_> = (1..=7).map(|a| delay_for(p, a, 0.999_999)).collect();
        assert_eq!(delays[0], Some(99));
        assert_eq!(delays[3], Some(799));
        assert_eq!(delays[5], Some(999));
        assert_eq!(delays[6], None);
    }

    proptest! {
        #[test]
        fn always_bounded(attempt in 0u32..10_000, jitter in 0.0f64..1.0) {
            let d = delay_for(Backoff::RECONNECT, attempt, jitter).unwrap();
            prop_assert!(d <= Backoff::RECONNECT.max_ms);
        }
    }
}
