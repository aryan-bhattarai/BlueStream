//! Bluetooth Classic RFCOMM on Linux via BlueZ `AF_BLUETOOTH` sockets.
//!
//! Milestone 1 uses a fixed channel (default 22) instead of registering an SDP
//! record; Windows peers connect with `rfcomm:ADDR@22`. Devices must be paired
//! (`bluetoothctl pair/trust`) first.

use crate::{BtAddr, Link, Listener, TransportError, DEFAULT_RFCOMM_CHANNEL};
use std::fs::File;
use std::io;
use std::mem::size_of;
use std::os::fd::{FromRawFd, RawFd};
use std::sync::Arc;

const AF_BLUETOOTH: libc::c_int = 31;
const BTPROTO_RFCOMM: libc::c_int = 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct SockaddrRc {
    rc_family: libc::sa_family_t,
    /// Little-endian (reversed) device address.
    rc_bdaddr: [u8; 6],
    rc_channel: u8,
}

fn sockaddr(address: BtAddr, channel: u8) -> SockaddrRc {
    let b = address.bytes();
    SockaddrRc {
        rc_family: AF_BLUETOOTH as libc::sa_family_t,
        rc_bdaddr: [b[5], b[4], b[3], b[2], b[1], b[0]],
        rc_channel: channel,
    }
}

fn from_sockaddr(sa: &SockaddrRc) -> BtAddr {
    let b = sa.rc_bdaddr;
    BtAddr(
        [b[5], b[4], b[3], b[2], b[1], b[0]]
            .iter()
            .fold(0u64, |acc, x| (acc << 8) | u64::from(*x)),
    )
}

fn os_err(context: &'static str) -> TransportError {
    TransportError::Io {
        context,
        source: io::Error::last_os_error(),
    }
}

fn new_socket() -> Result<RawFd, TransportError> {
    // SAFETY: plain socket creation.
    match unsafe {
        libc::socket(
            AF_BLUETOOTH,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
            BTPROTO_RFCOMM,
        )
    } {
        -1 => Err(os_err("creating RFCOMM socket (is bluetoothd running?)")),
        fd => Ok(fd),
    }
}

const ADDR_LEN: libc::socklen_t = size_of::<SockaddrRc>() as libc::socklen_t;

fn link_from(fd: RawFd, peer: String) -> Result<Link, TransportError> {
    // SAFETY: we own `fd` and transfer ownership to the File.
    let file = unsafe { File::from_raw_fd(fd) };
    let reader = file.try_clone().map_err(crate::io_err("dup rfcomm fd"))?;
    let closer = Arc::new(file.try_clone().map_err(crate::io_err("dup rfcomm fd"))?);
    Ok(Link {
        reader: Box::new(reader),
        writer: Box::new(file),
        close: Arc::new(move || {
            use std::os::fd::AsRawFd;
            // SAFETY: `closer` keeps its dup of the fd alive.
            unsafe { libc::shutdown(closer.as_raw_fd(), libc::SHUT_RDWR) };
        }),
        peer,
    })
}

pub fn connect(address: BtAddr, channel: Option<u8>) -> Result<Link, TransportError> {
    let fd = new_socket()?;
    let addr = sockaddr(address, channel.unwrap_or(DEFAULT_RFCOMM_CHANNEL));
    // SAFETY: addr is a valid sockaddr_rc.
    if unsafe { libc::connect(fd, (&addr as *const SockaddrRc).cast(), ADDR_LEN) } == -1 {
        let err = os_err("RFCOMM connect (paired? peer listening on that channel?)");
        unsafe { libc::close(fd) };
        return Err(err);
    }
    link_from(fd, format!("rfcomm:{address}"))
}

pub fn listen(channel: Option<u8>) -> Result<Listener, TransportError> {
    let fd = new_socket()?;
    let channel = channel.unwrap_or(DEFAULT_RFCOMM_CHANNEL);
    let addr = sockaddr(BtAddr(0), channel);
    // SAFETY: valid sockaddr_rc; fd owned here.
    let ok = unsafe { libc::bind(fd, (&addr as *const SockaddrRc).cast(), ADDR_LEN) } == 0
        && unsafe { libc::listen(fd, 2) } == 0;
    if !ok {
        let err = os_err("RFCOMM bind/listen (channel in use?)");
        unsafe { libc::close(fd) };
        return Err(err);
    }
    // SAFETY: takes ownership so the listening socket is closed with the Listener.
    let owner = unsafe { File::from_raw_fd(fd) };
    Ok(Listener::new(format!("rfcomm:any@{channel}"), move || {
        use std::os::fd::AsRawFd;
        let mut remote = sockaddr(BtAddr(0), 0);
        let mut len = ADDR_LEN;
        // SAFETY: remote is a valid out-buffer of `len` bytes.
        match unsafe {
            libc::accept(
                owner.as_raw_fd(),
                (&mut remote as *mut SockaddrRc).cast(),
                &mut len,
            )
        } {
            -1 => Err(os_err("RFCOMM accept")),
            client => link_from(client, format!("rfcomm:{}", from_sockaddr(&remote))),
        }
    }))
}
