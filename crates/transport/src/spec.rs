//! Pure parsing of transport addresses.
//!
//! ```text
//! connect:  tcp:HOST:PORT | rfcomm:AA:BB:CC:DD:EE:FF | rfcomm:AA:BB:CC:DD:EE:FF@CHANNEL
//! listen:   tcp:BIND:PORT | tcp:PORT | rfcomm | rfcomm:CHANNEL
//! ```

use std::fmt;

pub const DEFAULT_TCP_PORT: u16 = 47801;
/// Standard bluestream RFCOMM channel, used on every OS unless overridden.
pub const DEFAULT_RFCOMM_CHANNEL: u8 = 22;

/// A 48-bit Bluetooth device address, stored as the u64 Windows uses
/// (most significant byte first in the textual form).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BtAddr(pub u64);

impl BtAddr {
    pub fn parse(s: &str) -> Result<BtAddr, String> {
        let parts: Vec<&str> = s.split([':', '-']).collect();
        let bytes: Option<Vec<u8>> = (parts.len() == 6)
            .then(|| {
                parts
                    .iter()
                    .map(|p| {
                        (p.len() == 2)
                            .then(|| u8::from_str_radix(p, 16).ok())
                            .flatten()
                    })
                    .collect()
            })
            .flatten();
        bytes
            .map(|b| {
                BtAddr(
                    b.iter()
                        .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte)),
                )
            })
            .ok_or_else(|| format!("invalid Bluetooth address {s:?} (expected AA:BB:CC:DD:EE:FF)"))
    }

    /// Bytes most-significant first, as written.
    pub fn bytes(self) -> [u8; 6] {
        let b = self.0.to_be_bytes();
        [b[2], b[3], b[4], b[5], b[6], b[7]]
    }
}

impl fmt::Display for BtAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = self.bytes();
        write!(
            f,
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            b[0], b[1], b[2], b[3], b[4], b[5]
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    Tcp(String),
    /// `channel: None` = look the service up via SDP (Windows) or use the default channel (Linux).
    Rfcomm {
        address: BtAddr,
        channel: Option<u8>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenSpec {
    Tcp(String),
    /// `channel: None` = any free channel (Windows, advertised via SDP) or the default (Linux).
    Rfcomm {
        channel: Option<u8>,
    },
}

fn parse_channel(s: &str) -> Result<u8, String> {
    s.parse::<u8>()
        .ok()
        .filter(|c| (1..=30).contains(c))
        .ok_or_else(|| format!("invalid RFCOMM channel {s:?} (expected 1-30)"))
}

pub fn parse_endpoint(spec: &str) -> Result<Endpoint, String> {
    match spec.split_once(':') {
        Some(("tcp", addr)) if addr.contains(':') => Ok(Endpoint::Tcp(addr.to_owned())),
        Some(("tcp", host)) => Ok(Endpoint::Tcp(format!("{host}:{DEFAULT_TCP_PORT}"))),
        Some(("rfcomm", rest)) => {
            let (addr, channel) = match rest.split_once('@') {
                Some((a, c)) => (a, Some(parse_channel(c)?)),
                None => (rest, None),
            };
            Ok(Endpoint::Rfcomm {
                address: BtAddr::parse(addr)?,
                channel,
            })
        }
        _ => Err(format!(
            "unknown endpoint {spec:?}; use tcp:HOST:PORT or rfcomm:AA:BB:CC:DD:EE:FF[@CHANNEL]"
        )),
    }
}

pub fn parse_listen(spec: &str) -> Result<ListenSpec, String> {
    match spec.split_once(':').unwrap_or((spec, "")) {
        ("tcp", "") => Ok(ListenSpec::Tcp(format!("0.0.0.0:{DEFAULT_TCP_PORT}"))),
        ("tcp", addr) if addr.contains(':') => Ok(ListenSpec::Tcp(addr.to_owned())),
        ("tcp", port) => port
            .parse::<u16>()
            .map(|p| ListenSpec::Tcp(format!("0.0.0.0:{p}")))
            .map_err(|_| format!("invalid port {port:?}")),
        ("rfcomm", "") => Ok(ListenSpec::Rfcomm { channel: None }),
        ("rfcomm", c) => parse_channel(c).map(|c| ListenSpec::Rfcomm { channel: Some(c) }),
        _ => Err(format!(
            "unknown listen spec {spec:?}; use tcp[:PORT] or rfcomm[:CHANNEL]"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bt_addr_roundtrip() {
        let a = BtAddr::parse("00:1A:7d:da:71:13").unwrap();
        assert_eq!(a.0, 0x001A_7DDA_7113);
        assert_eq!(a.to_string(), "00:1A:7D:DA:71:13");
        assert!(BtAddr::parse("00:1A:7D:DA:71").is_err());
        assert!(BtAddr::parse("00:1A:7D:DA:71:1").is_err());
        assert!(BtAddr::parse("zz:1A:7D:DA:71:13").is_err());
    }

    #[test]
    fn endpoints() {
        assert_eq!(
            parse_endpoint("tcp:10.0.0.2:9000"),
            Ok(Endpoint::Tcp("10.0.0.2:9000".into()))
        );
        assert_eq!(
            parse_endpoint("tcp:laptop-b"),
            Ok(Endpoint::Tcp(format!("laptop-b:{DEFAULT_TCP_PORT}")))
        );
        assert_eq!(
            parse_endpoint("rfcomm:00:1A:7D:DA:71:13@5"),
            Ok(Endpoint::Rfcomm {
                address: BtAddr(0x001A_7DDA_7113),
                channel: Some(5)
            })
        );
        assert!(parse_endpoint("rfcomm:00:1A:7D:DA:71:13@99").is_err());
        assert!(parse_endpoint("carrier-pigeon:x").is_err());
    }

    #[test]
    fn listen_specs() {
        assert_eq!(
            parse_listen("rfcomm"),
            Ok(ListenSpec::Rfcomm { channel: None })
        );
        assert_eq!(
            parse_listen("rfcomm:22"),
            Ok(ListenSpec::Rfcomm { channel: Some(22) })
        );
        assert_eq!(
            parse_listen("tcp:9000"),
            Ok(ListenSpec::Tcp("0.0.0.0:9000".into()))
        );
        assert_eq!(
            parse_listen("tcp:127.0.0.1:0"),
            Ok(ListenSpec::Tcp("127.0.0.1:0".into()))
        );
        assert_eq!(
            parse_listen("tcp"),
            Ok(ListenSpec::Tcp(format!("0.0.0.0:{DEFAULT_TCP_PORT}")))
        );
    }
}
