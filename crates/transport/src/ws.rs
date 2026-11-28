//! The peer link: one WebSocket between the two computers, authorised by a
//! shared pairing code. Each JSON protocol frame travels as one text message.
//!
//! Every link gets a single I/O thread that owns the socket: it alternates
//! between writing queued outgoing frames and reading with a short timeout,
//! so callers just use channels.

use crate::spec::{Endpoint, ListenSpec, LINK_PATH};
use crate::{Closer, Link, LinkEvent, Listener, TransportError};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::{HeaderValue, StatusCode};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

/// Largest single frame accepted (messages are ≤ 1 MiB of text + JSON overhead).
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(15);

fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_FRAME_BYTES))
        .max_frame_size(Some(MAX_FRAME_BYTES))
}

/// Pure: compare secrets without early exit (avoids timing leaks).
pub fn secrets_match(given: &str, expected: &str) -> bool {
    let (a, b) = (given.as_bytes(), expected.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Pure: extract the code from an `Authorization: Bearer <code>` value.
pub fn bearer(value: Option<&str>) -> Option<&str> {
    value.and_then(|v| v.strip_prefix("Bearer ")).map(str::trim)
}

fn io_err(context: &'static str) -> impl FnOnce(std::io::Error) -> TransportError {
    move |source| TransportError::Io { context, source }
}

/// Run the I/O loop for an established socket and hand back channels.
fn spawn_link(mut ws: WebSocket<TcpStream>, peer: String) -> Link {
    let (out_tx, out_rx) = channel::<String>();
    let (in_tx, in_rx) = channel::<LinkEvent>();
    let closed = Arc::new(AtomicBool::new(false));
    let shutdown = ws.get_ref().try_clone().ok();
    let close: Closer = {
        let closed = Arc::clone(&closed);
        Arc::new(move || {
            closed.store(true, Ordering::SeqCst);
            if let Some(s) = &shutdown {
                let _ = s.shutdown(Shutdown::Both);
            }
        })
    };
    let _ = ws.get_ref().set_read_timeout(Some(POLL));
    let _ = ws.get_ref().set_nodelay(true);
    thread::spawn(move || {
        let reason = loop {
            if closed.load(Ordering::SeqCst) {
                let _ = ws.close(None);
                break "closed locally".to_owned();
            }
            // 1. Flush everything queued for sending.
            let mut send_failed = None;
            loop {
                match out_rx.try_recv() {
                    Ok(text) => {
                        if let Err(e) = ws.send(Message::text(text)) {
                            send_failed = Some(e.to_string());
                            break;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        send_failed = Some("link dropped by owner".into());
                        break;
                    }
                }
            }
            if let Some(e) = send_failed {
                break e;
            }
            // 2. Read (returns quickly thanks to the socket read timeout).
            match ws.read() {
                Ok(Message::Text(t)) => {
                    if in_tx.send(LinkEvent::Frame(t.as_str().to_owned())).is_err() {
                        break "receiver gone".into();
                    }
                }
                Ok(Message::Close(_)) => break "closed by peer".into(),
                Ok(_) => {} // ping/pong handled by tungstenite; binary ignored
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => break e.to_string(),
            }
        };
        let _ = ws.get_ref().shutdown(Shutdown::Both);
        let _ = in_tx.send(LinkEvent::Closed(reason));
    });
    Link {
        peer,
        tx: out_tx,
        rx: in_rx,
        close,
    }
}

pub fn connect(endpoint: &Endpoint, code: &str) -> Result<Link, TransportError> {
    let addr = (endpoint.host.as_str(), endpoint.port)
        .to_socket_addrs()
        .map_err(io_err("resolving address"))?
        .next()
        .ok_or_else(|| TransportError::Rejected(format!("cannot resolve {}", endpoint.host)))?;
    let stream =
        TcpStream::connect_timeout(&addr, HANDSHAKE_TIMEOUT).map_err(io_err("connecting"))?;
    let _ = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let url = format!("ws://{endpoint}{LINK_PATH}");
    let mut request = tungstenite::client::IntoClientRequest::into_client_request(url.as_str())
        .map_err(|e| TransportError::Rejected(e.to_string()))?;
    let auth = HeaderValue::from_str(&format!("Bearer {code}"))
        .map_err(|_| TransportError::Rejected("pairing code has invalid characters".into()))?;
    request.headers_mut().insert("Authorization", auth);
    match tungstenite::client::client_with_config(request, stream, Some(config())) {
        Ok((ws, _)) => Ok(spawn_link(ws, format!("ws://{endpoint}"))),
        Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(resp)))
            if resp.status() == StatusCode::UNAUTHORIZED =>
        {
            Err(TransportError::Rejected(
                "the other computer rejected the pairing code".into(),
            ))
        }
        Err(e) => Err(TransportError::Rejected(format!("handshake failed: {e}"))),
    }
}

fn reject(status: StatusCode, why: &str) -> ErrorResponse {
    let mut resp = ErrorResponse::new(Some(why.to_owned()));
    *resp.status_mut() = status;
    resp
}

pub fn listen(spec: &ListenSpec, code: String) -> Result<Listener, TransportError> {
    let listener = TcpListener::bind((spec.bind.as_str(), spec.port))
        .map_err(io_err("listening (port in use?)"))?;
    let description = listener
        .local_addr()
        .map_or_else(|_| spec.to_string(), |a| a.to_string());
    Ok(Listener::new(description, move || loop {
        let (stream, addr) = listener.accept().map_err(io_err("accepting"))?;
        let _ = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
        let expected = code.clone();
        #[allow(clippy::result_large_err)] // signature fixed by tungstenite's Callback
        let check = move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
            let given = bearer(
                req.headers()
                    .get("Authorization")
                    .and_then(|v| v.to_str().ok()),
            );
            match () {
                _ if req.uri().path() != LINK_PATH => {
                    Err(reject(StatusCode::NOT_FOUND, "not a bluestream link"))
                }
                _ if !given.is_some_and(|g| secrets_match(g, &expected)) => {
                    Err(reject(StatusCode::UNAUTHORIZED, "wrong pairing code"))
                }
                _ => Ok(resp),
            }
        };
        // A failed handshake (wrong code, port scanner…) just waits for the next caller.
        if let Ok(ws) = tungstenite::accept_hdr_with_config(stream, check, Some(config())) {
            return Ok(spawn_link(ws, format!("ws://{addr}")));
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_helpers() {
        assert!(secrets_match("abcd-1234", "abcd-1234"));
        assert!(!secrets_match("abcd-1235", "abcd-1234"));
        assert!(!secrets_match("abcd", "abcd-1234"));
        assert_eq!(bearer(Some("Bearer  xyz ")), Some("xyz"));
        assert_eq!(bearer(Some("Basic xyz")), None);
        assert_eq!(bearer(None), None);
    }

    fn recv_frame(link: &Link) -> String {
        match link.rx.recv_timeout(Duration::from_secs(5)) {
            Ok(LinkEvent::Frame(f)) => f,
            other => panic!("expected frame, got {other:?}"),
        }
    }

    #[test]
    fn round_trip_and_rejection_over_localhost() {
        let spec = ListenSpec {
            bind: "127.0.0.1".into(),
            port: 0,
        };
        // Bind to an ephemeral port by hand so we know it.
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let spec = ListenSpec { port, ..spec };
        let mut listener = listen(&spec, "s3cret".into()).unwrap();
        let server = thread::spawn(move || crate::accept(&mut listener).unwrap());
        let ep = Endpoint {
            host: "127.0.0.1".into(),
            port,
        };

        // Wrong code is refused (the listener keeps waiting).
        let bad = connect(&ep, "nope");
        assert!(matches!(bad, Err(TransportError::Rejected(m)) if m.contains("pairing code")));

        let client = connect(&ep, "s3cret").unwrap();
        let server_link = server.join().unwrap();
        client.tx.send("héllo 🚀".into()).unwrap();
        assert_eq!(recv_frame(&server_link), "héllo 🚀");
        server_link.tx.send("back".into()).unwrap();
        assert_eq!(recv_frame(&client), "back");

        (client.close)();
        let closed = server_link.rx.recv_timeout(Duration::from_secs(5));
        assert!(matches!(closed, Ok(LinkEvent::Closed(_))));
    }
}
