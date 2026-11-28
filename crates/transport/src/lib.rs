//! # bluestream-transport
//!
//! Imperative shell for the connection between the two computers: a WebSocket
//! peer link over the local network (any OS), plus UDP discovery.
//!
//! * [`connect`]`(&Endpoint, code) -> Result<Link>`
//! * [`listen`]`(&ListenSpec, code) -> Result<Listener>` and [`accept`]`(&mut Listener) -> Result<Link>`
//!
//! A [`Link`] is a pair of channels (frames out, events in) and a `close`
//! function. Nothing above this crate knows it is a WebSocket. Address parsing
//! is pure and lives in [`spec`].

pub mod discovery;
pub mod spec;
mod ws;

use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use thiserror::Error;

pub use spec::{parse_endpoint, parse_listen, Endpoint, ListenSpec, DEFAULT_LINK_PORT, LINK_PATH};
pub use ws::{bearer, secrets_match, MAX_FRAME_BYTES};

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("{context}: {source}")]
    Io {
        context: &'static str,
        source: std::io::Error,
    },
    #[error("{0}")]
    Rejected(String),
}

pub type Closer = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEvent {
    /// One protocol frame (JSON text).
    Frame(String),
    /// The link is gone; no more events follow.
    Closed(String),
}

pub struct Link {
    /// Human-readable description of the remote end.
    pub peer: String,
    /// Queue a frame for sending.
    pub tx: Sender<String>,
    /// Incoming frames, then exactly one `Closed`.
    pub rx: Receiver<LinkEvent>,
    /// Shut the link down; `rx` then yields `Closed`.
    pub close: Closer,
}

pub struct Listener {
    /// Where we listen (actual address and port).
    pub description: String,
    accept: Box<dyn FnMut() -> Result<Link, TransportError> + Send>,
}

impl Listener {
    pub(crate) fn new(
        description: String,
        accept: impl FnMut() -> Result<Link, TransportError> + Send + 'static,
    ) -> Self {
        Listener {
            description,
            accept: Box::new(accept),
        }
    }
}

pub fn connect(endpoint: &Endpoint, pairing_code: &str) -> Result<Link, TransportError> {
    ws::connect(endpoint, pairing_code)
}

pub fn listen(spec: &ListenSpec, pairing_code: &str) -> Result<Listener, TransportError> {
    ws::listen(spec, pairing_code.to_owned())
}

/// Block until the next authorised peer connects.
pub fn accept(listener: &mut Listener) -> Result<Link, TransportError> {
    (listener.accept)()
}
