//! Pure decisions for "select mode": given text the shell just captured from
//! the user's selection, should it be sent?

/// What the shell remembers between captures (supplied, not stored here).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaptureContext {
    /// Last text we sent, and when (ms).
    pub last_sent: Option<(String, u64)>,
    /// Text we last wrote into the clipboard ourselves (e.g. an incoming
    /// message). Re-capturing it would bounce it straight back: a loop.
    pub last_written_by_us: Option<String>,
    pub now_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    Empty,
    TooLong,
    Duplicate,
    EchoOfIncoming,
    LooksLikeSecret,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureDecision {
    Send(String),
    Skip(SkipReason),
}

pub const MAX_CAPTURE_BYTES: usize = 256 * 1024;
/// The same selection re-captured within this window is ignored.
pub const DUPLICATE_WINDOW_MS: u64 = 10_000;

/// Heuristic: one "word" of 12-128 chars mixing at least three character
/// classes (lower, upper, digit, symbol) looks like a password or API key.
pub fn looks_like_secret(text: &str) -> bool {
    let t = text.trim();
    let single_token = !t.chars().any(char::is_whitespace);
    let classes = [
        t.chars().any(|c| c.is_ascii_lowercase()),
        t.chars().any(|c| c.is_ascii_uppercase()),
        t.chars().any(|c| c.is_ascii_digit()),
        t.chars().any(|c| c.is_ascii_punctuation()),
    ]
    .iter()
    .filter(|b| **b)
    .count();
    single_token && (12..=128).contains(&t.chars().count()) && classes >= 3 && !t.contains("://")
}

pub fn decide_capture(captured: &str, ctx: &CaptureContext) -> CaptureDecision {
    let text = captured.trim_matches(|c: char| c == '\r' || c == '\n');
    let is_dup = ctx
        .last_sent
        .as_ref()
        .is_some_and(|(t, at)| t == text && ctx.now_ms.saturating_sub(*at) < DUPLICATE_WINDOW_MS);
    let is_echo = ctx
        .last_written_by_us
        .as_deref()
        .is_some_and(|t| t.trim() == text.trim());
    match () {
        _ if text.trim().is_empty() => CaptureDecision::Skip(SkipReason::Empty),
        _ if text.len() > MAX_CAPTURE_BYTES => CaptureDecision::Skip(SkipReason::TooLong),
        _ if is_echo => CaptureDecision::Skip(SkipReason::EchoOfIncoming),
        _ if is_dup => CaptureDecision::Skip(SkipReason::Duplicate),
        _ if looks_like_secret(text) => CaptureDecision::Skip(SkipReason::LooksLikeSecret),
        _ => CaptureDecision::Send(text.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> CaptureContext {
        CaptureContext {
            now_ms: 100_000,
            ..Default::default()
        }
    }

    #[test]
    fn sends_normal_text() {
        assert_eq!(
            decide_capture("hello world\n", &ctx()),
            CaptureDecision::Send("hello world".into())
        );
        assert_eq!(
            decide_capture("नमस्ते\nline 2", &ctx()),
            CaptureDecision::Send("नमस्ते\nline 2".into())
        );
    }

    #[test]
    fn skips_empty_and_whitespace() {
        assert_eq!(
            decide_capture("  \r\n", &ctx()),
            CaptureDecision::Skip(SkipReason::Empty)
        );
    }

    #[test]
    fn skips_recent_duplicate_but_not_old_one() {
        let c = CaptureContext {
            last_sent: Some(("same".into(), 95_000)),
            ..ctx()
        };
        assert_eq!(
            decide_capture("same", &c),
            CaptureDecision::Skip(SkipReason::Duplicate)
        );
        let c = CaptureContext {
            last_sent: Some(("same".into(), 1_000)),
            ..ctx()
        };
        assert_eq!(
            decide_capture("same", &c),
            CaptureDecision::Send("same".into())
        );
    }

    #[test]
    fn prevents_echo_loops() {
        let c = CaptureContext {
            last_written_by_us: Some("from peer".into()),
            ..ctx()
        };
        assert_eq!(
            decide_capture("from peer", &c),
            CaptureDecision::Skip(SkipReason::EchoOfIncoming)
        );
    }

    #[test]
    fn secret_heuristic() {
        assert!(looks_like_secret("Tr0ub4dor&3xyz"));
        assert!(looks_like_secret("sk-AbC123def456GHI789"));
        assert!(!looks_like_secret("ordinary sentence with Words 123!"));
        assert!(!looks_like_secret("https://Example.com/Path123"));
        assert!(!looks_like_secret("short1A!"));
        assert_eq!(
            decide_capture("Tr0ub4dor&3xyz", &ctx()),
            CaptureDecision::Skip(SkipReason::LooksLikeSecret)
        );
    }
}
