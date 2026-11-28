//! Pure parsing of link addresses.
//!
//! ```text
//! connect:  HOST | HOST:PORT | ws://HOST:PORT        (e.g. 192.168.1.20, laptop.local:47801)
//! listen:   PORT | ADDR:PORT | ""                    (default 0.0.0.0:47801)
//! ```

use std::fmt;

/// Port the peer link listens on unless configured otherwise.
pub const DEFAULT_LINK_PORT: u16 = 47801;
/// URL path of the peer link (a different path is rejected).
pub const LINK_PATH: &str = "/bluestream/v1/link";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.host.contains(':') {
            write!(f, "[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{}:{}", self.host, self.port)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenSpec {
    pub bind: String,
    pub port: u16,
}

impl fmt::Display for ListenSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.bind, self.port)
    }
}

fn parse_port(s: &str) -> Result<u16, String> {
    s.parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(|| format!("invalid port {s:?}"))
}

fn valid_host(h: &str) -> bool {
    !h.is_empty()
        && h.chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-_:".contains(c))
}

/// Split `host[:port]`, also accepting `[ipv6]:port`.
fn split_host_port(s: &str) -> Result<(String, Option<u16>), String> {
    match s.strip_prefix('[') {
        Some(rest) => {
            let (host, after) = rest.split_once(']').ok_or("missing ']' in IPv6 address")?;
            match after.strip_prefix(':') {
                Some(p) => Ok((host.to_owned(), Some(parse_port(p)?))),
                None if after.is_empty() => Ok((host.to_owned(), None)),
                None => Err(format!("unexpected {after:?} after IPv6 address")),
            }
        }
        // A bare IPv6 address has several colons and no port.
        None if s.matches(':').count() > 1 => Ok((s.to_owned(), None)),
        None => match s.rsplit_once(':') {
            Some((h, p)) => Ok((h.to_owned(), Some(parse_port(p)?))),
            None => Ok((s.to_owned(), None)),
        },
    }
}

pub fn parse_endpoint(spec: &str) -> Result<Endpoint, String> {
    let s = spec.trim();
    let s = s.strip_prefix("ws://").unwrap_or(s);
    let s = s.split('/').next().unwrap_or(s);
    let (host, port) = split_host_port(s)?;
    if !valid_host(&host) {
        return Err(format!(
            "invalid address {spec:?}; use an IP or hostname like 192.168.1.20 or laptop.local"
        ));
    }
    Ok(Endpoint {
        host,
        port: port.unwrap_or(DEFAULT_LINK_PORT),
    })
}

pub fn parse_listen(spec: &str) -> Result<ListenSpec, String> {
    match spec.trim() {
        "" => Ok(ListenSpec {
            bind: "0.0.0.0".into(),
            port: DEFAULT_LINK_PORT,
        }),
        s if s.chars().all(|c| c.is_ascii_digit()) => Ok(ListenSpec {
            bind: "0.0.0.0".into(),
            port: parse_port(s)?,
        }),
        s => match split_host_port(s)? {
            (bind, Some(port)) if valid_host(&bind) => Ok(ListenSpec { bind, port }),
            (bind, None) if valid_host(&bind) => Ok(ListenSpec {
                bind,
                port: DEFAULT_LINK_PORT,
            }),
            _ => Err(format!("invalid listen address {s:?}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints() {
        assert_eq!(
            parse_endpoint("192.168.1.20"),
            Ok(Endpoint {
                host: "192.168.1.20".into(),
                port: DEFAULT_LINK_PORT
            })
        );
        assert_eq!(
            parse_endpoint(" laptop.local:9000 "),
            Ok(Endpoint {
                host: "laptop.local".into(),
                port: 9000
            })
        );
        assert_eq!(
            parse_endpoint("ws://10.0.0.2:47801/bluestream/v1/link").map(|e| e.port),
            Ok(47801)
        );
        assert_eq!(
            parse_endpoint("[fe80::1]:5000").map(|e| e.to_string()),
            Ok("[fe80::1]:5000".into())
        );
        assert!(parse_endpoint("").is_err());
        assert!(parse_endpoint("host:0").is_err());
        assert!(parse_endpoint("bad host").is_err());
    }

    #[test]
    fn listen_specs() {
        assert_eq!(
            parse_listen(""),
            Ok(ListenSpec {
                bind: "0.0.0.0".into(),
                port: DEFAULT_LINK_PORT
            })
        );
        assert_eq!(parse_listen("9000").map(|l| l.port), Ok(9000));
        assert_eq!(
            parse_listen("127.0.0.1:9000"),
            Ok(ListenSpec {
                bind: "127.0.0.1".into(),
                port: 9000
            })
        );
        assert!(parse_listen("x y").is_err());
    }
}
