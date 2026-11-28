//! LAN discovery: every running bluestream broadcasts a small UDP beacon so the
//! other computer can be picked from a list instead of typing an IP address.
//! Beacons carry no secrets — connecting still needs the pairing code.

use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::thread;
use std::time::Duration;

pub const DISCOVERY_PORT: u16 = 47803;
const APP: &str = "bluestream";
const INTERVAL: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Beacon {
    pub app: String,
    pub v: u8,
    pub device_id: String,
    pub name: String,
    /// Link port when this computer accepts connections, else 0.
    pub port: u16,
}

impl Beacon {
    pub fn new(device_id: &str, name: &str, port: u16) -> Beacon {
        Beacon {
            app: APP.into(),
            v: 1,
            device_id: device_id.into(),
            name: name.chars().take(64).collect(),
            port,
        }
    }
}

pub fn encode(b: &Beacon) -> Vec<u8> {
    serde_json::to_vec(b).unwrap_or_default()
}

/// Pure: parse a datagram; anything that isn't a bluestream beacon is `None`.
pub fn decode(bytes: &[u8]) -> Option<Beacon> {
    serde_json::from_slice::<Beacon>(bytes)
        .ok()
        .filter(|b| b.app == APP && b.v == 1 && b.device_id.len() <= 64)
}

/// This computer's LAN address (the one used to reach other machines).
pub fn local_ip() -> Option<IpAddr> {
    // Connecting a UDP socket sends nothing; it only picks the outgoing interface.
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    s.local_addr()
        .ok()
        .map(|a| a.ip())
        .filter(|ip| !ip.is_unspecified())
}

/// Pure: the subnet-directed broadcast for a /24, plus the limited broadcast.
fn broadcast_targets(ip: Option<IpAddr>) -> Vec<SocketAddr> {
    let limited = SocketAddr::from((Ipv4Addr::BROADCAST, DISCOVERY_PORT));
    match ip {
        Some(IpAddr::V4(v4)) => {
            let [a, b, c, _] = v4.octets();
            vec![
                limited,
                SocketAddr::from((Ipv4Addr::new(a, b, c, 255), DISCOVERY_PORT)),
            ]
        }
        _ => vec![limited],
    }
}

/// Broadcast `beacon()` every few seconds (forever).
pub fn start_announcer(beacon: impl Fn() -> Beacon + Send + 'static) {
    thread::spawn(move || {
        let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else {
            return;
        };
        let _ = socket.set_broadcast(true);
        loop {
            let payload = encode(&beacon());
            broadcast_targets(local_ip()).iter().for_each(|t| {
                let _ = socket.send_to(&payload, t);
            });
            thread::sleep(INTERVAL);
        }
    });
}

/// Listen for beacons; `found` is called with each one and its sender's IP.
/// Returns an error if the discovery port is unavailable.
pub fn start_listener(found: impl Fn(Beacon, IpAddr) + Send + 'static) -> std::io::Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT))?;
    thread::spawn(move || {
        let mut buf = [0u8; 1024];
        while let Ok((n, from)) = socket.recv_from(&mut buf) {
            if let Some(b) = decode(&buf[..n]) {
                found(b, from.ip());
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beacon_round_trip_and_filtering() {
        let b = Beacon::new("laptop-a", "Laptop A", 47801);
        assert_eq!(decode(&encode(&b)), Some(b));
        assert_eq!(
            decode(b"{\"app\":\"other\",\"v\":1,\"device_id\":\"x\",\"name\":\"y\",\"port\":1}"),
            None
        );
        assert_eq!(decode(b"garbage"), None);
    }

    #[test]
    fn broadcast_targets_include_subnet() {
        let t = broadcast_targets(Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 66))));
        assert!(t.contains(&SocketAddr::from((
            Ipv4Addr::new(192, 168, 1, 255),
            DISCOVERY_PORT
        ))));
    }
}
