//! # bluestream-transport
//!
//! Imperative shell for moving bytes between two computers. Every transport
//! is reduced to the same tiny shape:
//!
//! * [`connect`]`(&Endpoint) -> Result<Link>`
//! * [`listen`]`(&ListenSpec) -> Result<Listener>` and [`accept`]`(&mut Listener) -> Result<Link>`
//!
//! A [`Link`] is a blocking byte reader, a byte writer and a `close` function
//! that unblocks both. Nothing above this crate knows which transport is used.
//! Address parsing is pure and lives in [`spec`].

pub mod devices;
pub mod spec;
mod tcp;

#[cfg(target_os = "linux")]
mod rfcomm_linux;
#[cfg(windows)]
mod rfcomm_windows;

use std::io::{Read, Write};
use std::sync::Arc;
use thiserror::Error;

pub use devices::{paired_devices, PairedDevice};
pub use spec::{
    parse_endpoint, parse_listen, BtAddr, Endpoint, ListenSpec, DEFAULT_RFCOMM_CHANNEL,
    DEFAULT_TCP_PORT,
};

/// The bluestream RFCOMM service class UUID (registered in SDP on Windows).
pub const SERVICE_UUID: (u32, u16, u16, [u8; 8]) = (
    0x6e1b_5a3c,
    0x2f4d,
    0x4c8a,
    [0x9b, 0x7e, 0x0d, 0x5a, 0x1c, 0x3f, 0x8e, 0x21],
);

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("{context}: {source}")]
    Io {
        context: &'static str,
        source: std::io::Error,
    },
    #[error("{0}")]
    Unsupported(&'static str),
}

pub(crate) fn io_err(context: &'static str) -> impl FnOnce(std::io::Error) -> TransportError {
    move |source| TransportError::Io { context, source }
}

pub type Closer = Arc<dyn Fn() + Send + Sync>;

pub struct Link {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    /// Shuts the link down in both directions; blocked reads return.
    pub close: Closer,
    /// Human-readable description of the remote end.
    pub peer: String,
}

pub struct Listener {
    /// Human-readable description of where we listen (actual port/channel).
    pub description: String,
    accept: Box<dyn FnMut() -> Result<Link, TransportError> + Send>,
}

pub fn connect(endpoint: &Endpoint) -> Result<Link, TransportError> {
    match endpoint {
        Endpoint::Tcp(addr) => tcp::connect(addr),
        Endpoint::Rfcomm { address, channel } => rfcomm_connect(*address, *channel),
    }
}

pub fn listen(spec: &ListenSpec) -> Result<Listener, TransportError> {
    match spec {
        ListenSpec::Tcp(addr) => tcp::listen(addr),
        ListenSpec::Rfcomm { channel } => rfcomm_listen(*channel),
    }
}

/// Block until the next inbound link arrives.
pub fn accept(listener: &mut Listener) -> Result<Link, TransportError> {
    (listener.accept)()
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

#[cfg(windows)]
fn rfcomm_connect(address: BtAddr, channel: Option<u8>) -> Result<Link, TransportError> {
    rfcomm_windows::connect(address, channel)
}
#[cfg(windows)]
fn rfcomm_listen(channel: Option<u8>) -> Result<Listener, TransportError> {
    rfcomm_windows::listen(channel)
}

#[cfg(target_os = "linux")]
fn rfcomm_connect(address: BtAddr, channel: Option<u8>) -> Result<Link, TransportError> {
    rfcomm_linux::connect(address, channel)
}
#[cfg(target_os = "linux")]
fn rfcomm_listen(channel: Option<u8>) -> Result<Listener, TransportError> {
    rfcomm_linux::listen(channel)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn rfcomm_connect(_: BtAddr, _: Option<u8>) -> Result<Link, TransportError> {
    Err(TransportError::Unsupported(
        "RFCOMM on this OS is planned for milestone 8 (macOS IOBluetooth); use tcp:",
    ))
}
#[cfg(not(any(windows, target_os = "linux")))]
fn rfcomm_listen(_: Option<u8>) -> Result<Listener, TransportError> {
    Err(TransportError::Unsupported(
        "RFCOMM on this OS is planned for milestone 8 (macOS IOBluetooth); use tcp:",
    ))
}
