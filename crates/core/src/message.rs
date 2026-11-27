//! The message ADT and its wire representation.
//!
//! `WireMessage` mirrors the flat JSON shape from the protocol spec; `Message` is
//! the domain type where illegal states (a response without a correlation id,
//! a request with one) are unrepresentable. Conversion is a pure parse.

use crate::ids::{
    Content, ContentError, ConversationId, DeviceId, IdError, MessageId, Recipient, Timestamp,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

pub const MAX_METADATA_ENTRIES: usize = 32;
pub const MAX_METADATA_KEY: usize = 64;
pub const MAX_METADATA_VALUE: usize = 1024;

pub type Metadata = BTreeMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageKind {
    Request,
    Response { correlation_id: MessageId },
    Notification,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageType {
    Request,
    Response,
    Notification,
    System,
}

impl MessageKind {
    pub fn message_type(&self) -> MessageType {
        match self {
            MessageKind::Request => MessageType::Request,
            MessageKind::Response { .. } => MessageType::Response,
            MessageKind::Notification => MessageType::Notification,
            MessageKind::System => MessageType::System,
        }
    }
    pub fn correlation_id(&self) -> Option<&MessageId> {
        match self {
            MessageKind::Response { correlation_id } => Some(correlation_id),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WireMessage", into = "WireMessage")]
pub struct Message {
    pub id: MessageId,
    pub conversation_id: ConversationId,
    pub sender: DeviceId,
    pub recipient: Recipient,
    pub kind: MessageKind,
    pub content: Content,
    pub timestamp: Timestamp,
    /// Per-sender monotonically increasing sequence number.
    pub seq: u64,
    pub metadata: Metadata,
}

/// Flat wire shape (see docs/ARCHITECTURE.md §5.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireMessage {
    pub message_id: String,
    pub conversation_id: String,
    pub sender_id: String,
    pub recipient_id: String,
    pub message_type: MessageType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    pub content: String,
    pub timestamp: u64,
    pub seq: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: Metadata,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MessageError {
    #[error("invalid {field}: {source}")]
    Id {
        field: &'static str,
        source: IdError,
    },
    #[error(transparent)]
    Content(#[from] ContentError),
    #[error("response is missing correlation_id")]
    MissingCorrelation,
    #[error("correlation_id is only allowed on responses")]
    UnexpectedCorrelation,
    #[error("metadata invalid: {0}")]
    Metadata(&'static str),
}

fn id_field<T>(
    field: &'static str,
    parse: impl FnOnce(String) -> Result<T, IdError>,
    raw: String,
) -> Result<T, MessageError> {
    parse(raw).map_err(|source| MessageError::Id { field, source })
}

pub fn validate_metadata(m: Metadata) -> Result<Metadata, MessageError> {
    let bad_entry = |(k, v): (&String, &String)| {
        k.is_empty() || k.len() > MAX_METADATA_KEY || v.len() > MAX_METADATA_VALUE
    };
    match () {
        _ if m.len() > MAX_METADATA_ENTRIES => Err(MessageError::Metadata("too many entries")),
        _ if m.iter().any(bad_entry) => Err(MessageError::Metadata("key or value out of bounds")),
        _ => Ok(m),
    }
}

fn parse_kind(t: MessageType, correlation: Option<String>) -> Result<MessageKind, MessageError> {
    match (t, correlation) {
        (MessageType::Response, Some(c)) => id_field("correlation_id", MessageId::parse, c)
            .map(|correlation_id| MessageKind::Response { correlation_id }),
        (MessageType::Response, None) => Err(MessageError::MissingCorrelation),
        (_, Some(_)) => Err(MessageError::UnexpectedCorrelation),
        (MessageType::Request, None) => Ok(MessageKind::Request),
        (MessageType::Notification, None) => Ok(MessageKind::Notification),
        (MessageType::System, None) => Ok(MessageKind::System),
    }
}

impl TryFrom<WireMessage> for Message {
    type Error = MessageError;
    fn try_from(w: WireMessage) -> Result<Self, Self::Error> {
        Ok(Message {
            id: id_field("message_id", MessageId::parse, w.message_id)?,
            conversation_id: id_field("conversation_id", ConversationId::parse, w.conversation_id)?,
            sender: id_field("sender_id", DeviceId::parse, w.sender_id)?,
            recipient: id_field("recipient_id", Recipient::try_from, w.recipient_id)?,
            kind: parse_kind(w.message_type, w.correlation_id)?,
            content: Content::parse(w.content)?,
            timestamp: Timestamp(w.timestamp),
            seq: w.seq,
            metadata: validate_metadata(w.metadata)?,
        })
    }
}

impl From<Message> for WireMessage {
    fn from(m: Message) -> Self {
        WireMessage {
            message_type: m.kind.message_type(),
            correlation_id: m.kind.correlation_id().map(|c| c.as_str().to_owned()),
            message_id: m.id.into(),
            conversation_id: m.conversation_id.into(),
            sender_id: m.sender.into(),
            recipient_id: m.recipient.into(),
            content: m.content.into(),
            timestamp: m.timestamp.0,
            seq: m.seq,
            metadata: m.metadata,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(t: MessageType, corr: Option<&str>) -> WireMessage {
        WireMessage {
            message_id: "m1".into(),
            conversation_id: "c1".into(),
            sender_id: "a".into(),
            recipient_id: "*".into(),
            message_type: t,
            correlation_id: corr.map(str::to_owned),
            content: "hi\nthere".into(),
            timestamp: 5,
            seq: 1,
            metadata: Metadata::new(),
        }
    }

    #[test]
    fn response_requires_correlation() {
        assert_eq!(
            Message::try_from(wire(MessageType::Response, None)),
            Err(MessageError::MissingCorrelation)
        );
        assert!(matches!(
            Message::try_from(wire(MessageType::Response, Some("m0"))).map(|m| m.kind),
            Ok(MessageKind::Response { .. })
        ));
    }

    #[test]
    fn request_forbids_correlation() {
        assert_eq!(
            Message::try_from(wire(MessageType::Request, Some("m0"))),
            Err(MessageError::UnexpectedCorrelation)
        );
    }

    #[test]
    fn json_shape_is_flat() {
        let m = Message::try_from(wire(MessageType::Request, None)).unwrap();
        let v: serde_json::Value = serde_json::to_value(&m).unwrap();
        assert_eq!(v["message_type"], "request");
        assert_eq!(v["recipient_id"], "*");
        assert!(v.get("correlation_id").is_none());
    }

    #[test]
    fn rejects_unknown_fields_and_bad_metadata() {
        let bad = r#"{"message_id":"m","conversation_id":"c","sender_id":"a","recipient_id":"*",
            "message_type":"request","content":"x","timestamp":1,"seq":1,"evil":true}"#;
        assert!(serde_json::from_str::<Message>(bad).is_err());
        let mut w = wire(MessageType::Request, None);
        w.metadata.insert(String::new(), "v".into());
        assert!(Message::try_from(w).is_err());
    }
}
