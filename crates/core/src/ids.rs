//! Validated newtypes. Values of these types are valid by construction
//! ("parse, don't validate"); serde deserialization goes through the same parsers.

use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;

pub const MAX_ID_LEN: usize = 64;
/// Maximum size of message content in bytes (UTF-8).
pub const MAX_CONTENT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IdError {
    #[error("identifier is empty")]
    Empty,
    #[error("identifier longer than {MAX_ID_LEN} bytes")]
    TooLong,
    #[error("identifier contains invalid character {0:?} (allowed: A-Z a-z 0-9 _ . : -)")]
    InvalidChar(char),
}

fn is_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-')
}

/// Pure validation shared by every identifier type.
pub fn validate_id(raw: &str) -> Result<(), IdError> {
    match raw {
        "" => Err(IdError::Empty),
        s if s.len() > MAX_ID_LEN => Err(IdError::TooLong),
        s => s
            .chars()
            .find(|c| !is_id_char(*c))
            .map_or(Ok(()), |c| Err(IdError::InvalidChar(c))),
    }
}

macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn parse(raw: impl Into<String>) -> Result<Self, IdError> {
                let raw = raw.into();
                validate_id(&raw).map(|()| Self(raw))
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
        impl TryFrom<String> for $name {
            type Error = IdError;
            fn try_from(raw: String) -> Result<Self, Self::Error> {
                Self::parse(raw)
            }
        }
        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

id_type!(
    /// Globally unique message identifier (the shell generates UUIDv7 strings).
    MessageId
);
id_type!(
    /// Groups a request with its responses and follow-ups.
    ConversationId
);

/// A device identifier, or the wildcard `*` meaning "the paired peer".
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Recipient {
    AnyPeer,
    Device(DeviceId),
}

impl TryFrom<String> for Recipient {
    type Error = IdError;
    fn try_from(raw: String) -> Result<Self, Self::Error> {
        match raw.as_str() {
            "*" => Ok(Recipient::AnyPeer),
            _ => DeviceId::parse(raw).map(Recipient::Device),
        }
    }
}
impl From<Recipient> for String {
    fn from(r: Recipient) -> String {
        match r {
            Recipient::AnyPeer => "*".to_owned(),
            Recipient::Device(d) => d.into(),
        }
    }
}

impl Recipient {
    /// Whether a message addressed to `self` is meant for device `me`.
    pub fn accepts(&self, me: &DeviceId) -> bool {
        match self {
            Recipient::AnyPeer => true,
            Recipient::Device(d) => d == me,
        }
    }
}

id_type!(
    /// Stable identifier of one installation (one computer).
    DeviceId
);

/// Milliseconds since the Unix epoch. Always supplied by the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Timestamp(pub u64);

impl Timestamp {
    pub fn plus_ms(self, ms: u64) -> Timestamp {
        Timestamp(self.0.saturating_add(ms))
    }
    pub fn since(self, earlier: Timestamp) -> u64 {
        self.0.saturating_sub(earlier.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ContentError {
    #[error("content is {0} bytes; maximum is {MAX_CONTENT_BYTES}")]
    TooLarge(usize),
}

/// Message text. Any UTF-8 is accepted verbatim (newlines, emoji, RTL...),
/// only the size is bounded.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Content(String);

impl Content {
    pub fn parse(raw: impl Into<String>) -> Result<Self, ContentError> {
        let raw = raw.into();
        match raw.len() {
            n if n > MAX_CONTENT_BYTES => Err(ContentError::TooLarge(n)),
            _ => Ok(Content(raw)),
        }
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl TryFrom<String> for Content {
    type Error = ContentError;
    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Content::parse(raw)
    }
}
impl From<Content> for String {
    fn from(c: Content) -> String {
        c.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_validate() {
        assert!(MessageId::parse("01JABC-def_1.2:3").is_ok());
        assert_eq!(MessageId::parse(""), Err(IdError::Empty));
        assert_eq!(MessageId::parse("a b"), Err(IdError::InvalidChar(' ')));
        assert_eq!(MessageId::parse("x".repeat(65)), Err(IdError::TooLong));
    }

    #[test]
    fn recipient_wildcard_roundtrips() {
        let json = serde_json::to_string(&Recipient::AnyPeer).unwrap();
        assert_eq!(json, "\"*\"");
        let back: Recipient = serde_json::from_str(&json).unwrap();
        assert_eq!(back, Recipient::AnyPeer);
        assert!(serde_json::from_str::<Recipient>("\"bad id\"").is_err());
    }

    #[test]
    fn content_preserves_unicode() {
        let s = "héllo\n世界 🚀\r\n\tמה";
        assert_eq!(Content::parse(s).unwrap().as_str(), s);
        assert!(Content::parse("x".repeat(MAX_CONTENT_BYTES + 1)).is_err());
    }
}
