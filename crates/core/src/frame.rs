//! Peer-to-peer protocol frames and their JSON codec.

use crate::ids::{DeviceId, MessageId};
use crate::message::Message;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_NAME_LEN: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptStatus {
    Read,
    Processed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case", deny_unknown_fields)]
pub enum Frame {
    Hello {
        protocol: u16,
        device_id: DeviceId,
        name: String,
    },
    Data {
        message: Message,
    },
    Ack {
        message_id: MessageId,
    },
    Receipt {
        message_id: MessageId,
        status: ReceiptStatus,
    },
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
    Bye,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FrameError {
    #[error("malformed frame: {0}")]
    Malformed(String),
    #[error("device name too long")]
    NameTooLong,
}

pub fn encode_frame(frame: &Frame) -> Vec<u8> {
    // Serializing these types cannot fail: all map keys are strings and no
    // custom Serialize impl returns an error.
    serde_json::to_vec(frame).unwrap_or_default()
}

pub fn decode_frame(bytes: &[u8]) -> Result<Frame, FrameError> {
    serde_json::from_slice::<Frame>(bytes)
        .map_err(|e| FrameError::Malformed(e.to_string()))
        .and_then(check_frame)
}

fn check_frame(frame: Frame) -> Result<Frame, FrameError> {
    match &frame {
        Frame::Hello { name, .. } if name.len() > MAX_NAME_LEN => Err(FrameError::NameTooLong),
        _ => Ok(frame),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagged_shape() {
        let f = Frame::Ack {
            message_id: MessageId::parse("m1").unwrap(),
        };
        assert_eq!(
            String::from_utf8(encode_frame(&f)).unwrap(),
            r#"{"t":"ack","message_id":"m1"}"#
        );
        assert_eq!(decode_frame(br#"{"t":"bye"}"#), Ok(Frame::Bye));
    }

    #[test]
    fn rejects_garbage() {
        assert!(decode_frame(b"\xff\xfe").is_err());
        assert!(decode_frame(br#"{"t":"ack","message_id":"has space"}"#).is_err());
        assert!(decode_frame(br#"{"t":"launch_missiles"}"#).is_err());
    }
}
