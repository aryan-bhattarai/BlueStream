//! # bluestream-core
//!
//! The functional core of bluestream. Everything here is pure: no I/O, no
//! clocks, no randomness, no threads. Time and identifiers are inputs; side
//! effects are returned as data (`engine::Effect`) for the shell to perform.
//!
//! Module map (see docs/ARCHITECTURE.md §8):
//! - [`capture`]: select-mode send/skip decisions
//! - [`ids`]: validated identifier/content newtypes
//! - [`message`]: the `Message` ADT and its wire form
//! - [`frame`]: peer protocol frames + JSON codec
//! - [`framing`]: length-prefix stream framing
//! - [`lifecycle`]: message status state machine
//! - [`store`]: immutable message buffer + queries + retention
//! - [`retry`]: backoff policy
//! - [`connection`]: link-manager state machine
//! - [`engine`]: composes all of the above into `step`/`submit`/`mark`

pub mod capture;
pub mod connection;
pub mod engine;
pub mod frame;
pub mod framing;
pub mod ids;
pub mod lifecycle;
pub mod message;
pub mod retry;
pub mod store;

/// Encode a frame all the way to bytes ready for a transport.
pub fn frame_to_bytes(frame: &frame::Frame) -> Result<Vec<u8>, framing::FramingError> {
    framing::encode(&frame::encode_frame(frame))
}
