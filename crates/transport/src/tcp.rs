//! TCP transport: development, testing and LAN fallback.

use crate::{io_err, Link, Listener, TransportError};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;

fn link_from(stream: TcpStream) -> Result<Link, TransportError> {
    let _ = stream.set_nodelay(true);
    let peer = stream
        .peer_addr()
        .map(|a| format!("tcp:{a}"))
        .unwrap_or_else(|_| "tcp:?".into());
    let reader = stream.try_clone().map_err(io_err("cloning tcp stream"))?;
    let closer = stream.try_clone().map_err(io_err("cloning tcp stream"))?;
    Ok(Link {
        reader: Box::new(reader),
        writer: Box::new(stream),
        close: Arc::new(move || {
            let _ = closer.shutdown(Shutdown::Both);
        }),
        peer,
    })
}

pub fn connect(addr: &str) -> Result<Link, TransportError> {
    TcpStream::connect(addr)
        .map_err(io_err("tcp connect"))
        .and_then(link_from)
}

pub fn listen(addr: &str) -> Result<Listener, TransportError> {
    let listener = TcpListener::bind(addr).map_err(io_err("tcp bind"))?;
    let description = listener
        .local_addr()
        .map(|a| format!("tcp:{a}"))
        .unwrap_or_else(|_| format!("tcp:{addr}"));
    Ok(Listener::new(description, move || {
        listener
            .accept()
            .map_err(io_err("tcp accept"))
            .and_then(|(s, _)| link_from(s))
    }))
}
