//! Bluetooth Classic RFCOMM on Windows via Winsock `AF_BTH` sockets.
//!
//! * listen: bind to a channel (or any), `listen`, then publish an SDP record
//!   under [`crate::SERVICE_UUID`] so clients can find us without knowing the channel.
//! * connect: either an explicit channel, or `port = 0` + service UUID, which
//!   makes Windows perform the SDP lookup itself.
//!
//! The devices must already be paired in Windows Settings → Bluetooth.

use crate::{BtAddr, Link, Listener, TransportError, DEFAULT_RFCOMM_CHANNEL, SERVICE_UUID};
use std::io::{self, Read, Write};
use std::mem::{size_of, zeroed};
use std::sync::{Arc, Once};
use windows_sys::core::GUID;
use windows_sys::Win32::Devices::Bluetooth::{AF_BTH, BTHPROTO_RFCOMM, NS_BTH, SOCKADDR_BTH};
use windows_sys::Win32::Networking::WinSock::{
    accept, bind, closesocket, connect as ws_connect, getsockname, listen as ws_listen, recv, send,
    shutdown, socket, WSAGetLastError, WSASetServiceW, WSAStartup, CSADDR_INFO, INVALID_SOCKET,
    RNRSERVICE_DELETE, RNRSERVICE_REGISTER, SD_BOTH, SOCKADDR, SOCKET, SOCKET_ADDRESS,
    SOCKET_ERROR, SOCK_STREAM, WSADATA, WSAQUERYSETW,
};

const BT_PORT_ANY: u32 = u32::MAX;
const SERVICE_NAME: &str = "Bluestream";

fn service_guid() -> GUID {
    let (data1, data2, data3, data4) = SERVICE_UUID;
    GUID {
        data1,
        data2,
        data3,
        data4,
    }
}

fn ensure_winsock() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // SAFETY: WSADATA is a plain C struct; WSAStartup fills it in.
        let mut data: WSADATA = unsafe { zeroed() };
        let _ = unsafe { WSAStartup(0x0202, &mut data) };
    });
}

fn last_error(context: &'static str) -> TransportError {
    // SAFETY: no preconditions.
    let code = unsafe { WSAGetLastError() };
    TransportError::Io {
        context,
        source: io::Error::from_raw_os_error(code),
    }
}

/// Owned socket handle; closed when the last reference drops.
struct Sock(SOCKET);

impl Drop for Sock {
    fn drop(&mut self) {
        // SAFETY: we own the handle and close it exactly once.
        unsafe { closesocket(self.0) };
    }
}

fn new_socket() -> Result<Sock, TransportError> {
    ensure_winsock();
    // SAFETY: plain socket creation.
    let s = unsafe { socket(i32::from(AF_BTH), SOCK_STREAM, BTHPROTO_RFCOMM as i32) };
    match s {
        INVALID_SOCKET => Err(last_error("creating RFCOMM socket (is Bluetooth on?)")),
        s => Ok(Sock(s)),
    }
}

fn sockaddr(address: u64, service: GUID, port: u32) -> SOCKADDR_BTH {
    SOCKADDR_BTH {
        addressFamily: AF_BTH,
        btAddr: address,
        serviceClassId: service,
        port,
    }
}

const ADDR_LEN: i32 = size_of::<SOCKADDR_BTH>() as i32;

struct SockReader(Arc<Sock>);
struct SockWriter(Arc<Sock>);

impl Read for SockReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(i32::MAX as usize) as i32;
        // SAFETY: buf is valid for `len` bytes.
        match unsafe { recv(self.0 .0, buf.as_mut_ptr(), len, 0) } {
            SOCKET_ERROR => Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() })),
            n => Ok(n as usize),
        }
    }
}

impl Write for SockWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = buf.len().min(i32::MAX as usize) as i32;
        // SAFETY: buf is valid for `len` bytes.
        match unsafe { send(self.0 .0, buf.as_ptr(), len, 0) } {
            SOCKET_ERROR => Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() })),
            n => Ok(n as usize),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn link_from(sock: Sock, peer: String) -> Link {
    let sock = Arc::new(sock);
    let closer = Arc::clone(&sock);
    Link {
        reader: Box::new(SockReader(Arc::clone(&sock))),
        writer: Box::new(SockWriter(sock)),
        close: Arc::new(move || {
            // SAFETY: handle is alive while `closer` holds a reference.
            // Bind the whole Arc: edition-2021 closures would otherwise capture
            // only the `SOCKET` field (a Copy) and drop the owner early.
            let sock: &Arc<Sock> = &closer;
            unsafe { shutdown(sock.0, SD_BOTH) };
        }),
        peer,
    }
}

fn connect_with(address: BtAddr, service: GUID, port: u32) -> Result<Link, TransportError> {
    let sock = new_socket()?;
    let addr = sockaddr(address.0, service, port);
    // SAFETY: addr is a valid SOCKADDR_BTH of ADDR_LEN bytes.
    let rc = unsafe {
        ws_connect(
            sock.0,
            (&addr as *const SOCKADDR_BTH).cast::<SOCKADDR>(),
            ADDR_LEN,
        )
    };
    match rc {
        SOCKET_ERROR => Err(last_error(
            "RFCOMM connect (paired? peer running bluestream?)",
        )),
        _ => Ok(link_from(sock, format!("rfcomm:{address}"))),
    }
}

const NO_GUID: GUID = GUID {
    data1: 0,
    data2: 0,
    data3: 0,
    data4: [0; 8],
};

/// No channel given: try the standard bluestream channel first, then let
/// Windows look the service up via SDP (a Windows peer may have fallen back
/// to another channel).
pub fn connect(address: BtAddr, channel: Option<u8>) -> Result<Link, TransportError> {
    match channel {
        Some(c) => connect_with(address, NO_GUID, u32::from(c)),
        None => connect_with(address, NO_GUID, u32::from(DEFAULT_RFCOMM_CHANNEL))
            .or_else(|_| connect_with(address, service_guid(), 0)),
    }
}

/// An SDP record we published; withdrawn on drop.
struct SdpRecord {
    name: Vec<u16>,
    guid: Box<GUID>,
    local: Box<SOCKADDR_BTH>,
}

impl SdpRecord {
    fn set(&mut self, op: i32) -> i32 {
        let mut csa = CSADDR_INFO {
            LocalAddr: SOCKET_ADDRESS {
                lpSockaddr: (&mut *self.local as *mut SOCKADDR_BTH).cast(),
                iSockaddrLength: ADDR_LEN,
            },
            RemoteAddr: SOCKET_ADDRESS {
                lpSockaddr: std::ptr::null_mut(),
                iSockaddrLength: 0,
            },
            iSocketType: SOCK_STREAM,
            iProtocol: BTHPROTO_RFCOMM as i32,
        };
        let qs = WSAQUERYSETW {
            dwSize: size_of::<WSAQUERYSETW>() as u32,
            lpszServiceInstanceName: self.name.as_mut_ptr(),
            lpServiceClassId: &mut *self.guid,
            dwNameSpace: NS_BTH,
            dwNumberOfCsAddrs: 1,
            lpcsaBuffer: &mut csa,
            ..Default::default()
        };
        // SAFETY: every pointer in `qs` refers to memory owned by `self`/`csa`, alive for the call.
        unsafe { WSASetServiceW(&qs, op, 0) }
    }
}

impl Drop for SdpRecord {
    fn drop(&mut self) {
        let _ = self.set(RNRSERVICE_DELETE);
    }
}

pub fn listen(channel: Option<u8>) -> Result<Listener, TransportError> {
    // Bind the requested channel; with none requested, prefer the standard
    // bluestream channel so every OS agrees, falling back to any free one.
    let try_bind = |port: u32| -> Result<Sock, TransportError> {
        let sock = new_socket()?;
        let addr = sockaddr(0, NO_GUID, port);
        // SAFETY: addr is a valid SOCKADDR_BTH.
        match unsafe { bind(sock.0, (&addr as *const SOCKADDR_BTH).cast(), ADDR_LEN) } {
            SOCKET_ERROR => Err(last_error("RFCOMM bind (channel in use?)")),
            _ => Ok(sock),
        }
    };
    let sock = match channel {
        Some(c) => try_bind(u32::from(c))?,
        None => try_bind(u32::from(DEFAULT_RFCOMM_CHANNEL)).or_else(|_| try_bind(BT_PORT_ANY))?,
    };
    // SAFETY: bound socket.
    if unsafe { ws_listen(sock.0, 2) } == SOCKET_ERROR {
        return Err(last_error("RFCOMM listen"));
    }
    // SAFETY: zeroed SOCKADDR_BTH is valid; getsockname fills it.
    let mut local: SOCKADDR_BTH = unsafe { zeroed() };
    let mut len = ADDR_LEN;
    if unsafe { getsockname(sock.0, (&mut local as *mut SOCKADDR_BTH).cast(), &mut len) }
        == SOCKET_ERROR
    {
        return Err(last_error("RFCOMM getsockname"));
    }
    let (local_addr, local_port) = (BtAddr(local.btAddr), local.port);

    let mut sdp = SdpRecord {
        name: SERVICE_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect(),
        guid: Box::new(service_guid()),
        local: Box::new(local),
    };
    let sdp_note = match sdp.set(RNRSERVICE_REGISTER) {
        0 => "advertised via SDP",
        _ => "SDP registration failed; clients must use @channel",
    };
    let description = format!("rfcomm:{local_addr}@{local_port} ({sdp_note})");

    Ok(Listener::new(description, move || {
        // Capture whole values (not just `sock.0`), so the listening socket
        // and the SDP record live exactly as long as this closure.
        let (sock, _advertised): (&Sock, &SdpRecord) = (&sock, &sdp);
        // SAFETY: zeroed SOCKADDR_BTH is valid; accept fills it.
        let mut remote: SOCKADDR_BTH = unsafe { zeroed() };
        let mut len = ADDR_LEN;
        let s = unsafe { accept(sock.0, (&mut remote as *mut SOCKADDR_BTH).cast(), &mut len) };
        match s {
            INVALID_SOCKET => Err(last_error("RFCOMM accept")),
            s => Ok(link_from(
                Sock(s),
                format!("rfcomm:{}", BtAddr(remote.btAddr)),
            )),
        }
    }))
}
