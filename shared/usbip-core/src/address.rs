//! Server addresses as people write them, and sockets that listen on them.

use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::{lookup_host, TcpListener, TcpStream};
use tokio::task::JoinSet;

use crate::error::{ErrorCategory, ErrorKind, UsbIpError, UsbIpResult};
use crate::USBIP_PORT;

/// Head start of one address of a host over the next one (RFC 8305).
const NEXT_ADDRESS_DELAY: Duration = Duration::from_millis(250);

/// Host name or IP address of a server, with a port.
///
/// Parses `host`, `host:port`, `192.0.2.1:3240`, `2001:db8::1` and
/// `[2001:db8::1]:3240`. Without a port it is [`USBIP_PORT`]. A name is looked
/// up on every connection, so a server may change its address.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServerAddr {
    host: String,
    port: u16,
}

impl ServerAddr {
    /// `host` is a name or an IP address, without brackets.
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self { host: host.into(), port }
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// All addresses of the host, never empty.
    pub async fn resolve(&self) -> UsbIpResult<Vec<SocketAddr>> {
        let failed = |reason: String| {
            // Worth retrying: names cannot be looked up while Wi-Fi is down.
            UsbIpError::new(
                ErrorKind::Io(io::Error::other(format!("cannot look up {}: {reason}", self.host))),
                ErrorCategory::Transient,
            )
        };
        let found: Vec<_> = lookup_host((self.host.as_str(), self.port))
            .await
            .map_err(|e| failed(e.to_string()))?
            .collect();
        if found.is_empty() {
            return Err(failed("it has no address".into()));
        }
        Ok(found)
    }

    /// Connect to whichever address of the host answers first.
    ///
    /// The addresses are tried in the order of the system resolver, each a
    /// moment after the previous one, so that a broken IPv6 route does not
    /// hold up a working IPv4 one.
    pub async fn connect(&self) -> UsbIpResult<TcpStream> {
        let mut addresses = self.resolve().await?.into_iter();
        let mut attempts = JoinSet::new();
        let mut error = None;
        loop {
            let next = addresses.next();
            let more = next.is_some();
            if let Some(address) = next {
                attempts.spawn(TcpStream::connect(address));
            }
            let result = tokio::select! {
                result = attempts.join_next() => result,
                _ = tokio::time::sleep(NEXT_ADDRESS_DELAY), if more => continue,
            };
            match result {
                Some(Ok(Ok(stream))) => return Ok(stream),
                Some(Ok(Err(e))) => error = Some(error.unwrap_or(e)),
                Some(Err(e)) => error = Some(io::Error::other(e)),
                None => {
                    let error = error.unwrap_or_else(|| io::ErrorKind::AddrNotAvailable.into());
                    return Err(self.explain(error).into());
                },
            }
        }
    }
}

impl ServerAddr {
    fn explain(&self, e: io::Error) -> io::Error {
        let hint = match e.kind() {
            io::ErrorKind::ConnectionRefused => {
                ". The computer is on, but AnyPlug does not share devices there on this port"
            },
            io::ErrorKind::HostUnreachable | io::ErrorKind::TimedOut => {
                ". Is the computer on, and in the same network?"
            },
            _ => "",
        };
        io::Error::new(e.kind(), format!("cannot connect to {self}: {e}{hint}"))
    }
}

impl From<SocketAddr> for ServerAddr {
    fn from(address: SocketAddr) -> Self {
        let host = match address {
            SocketAddr::V6(v6) if v6.scope_id() != 0 => format!("{}%{}", v6.ip(), v6.scope_id()),
            _ => address.ip().to_string(),
        };
        Self::new(host, address.port())
    }
}

impl fmt::Display for ServerAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.host.contains(':') {
            write!(f, "[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{}:{}", self.host, self.port)
        }
    }
}

impl FromStr for ServerAddr {
    type Err = UsbIpError;

    fn from_str(text: &str) -> UsbIpResult<Self> {
        let text = text.trim();
        let invalid = |reason: &str| {
            let message = format!("bad server address \"{text}\": {reason}");
            UsbIpError::from(ErrorKind::InvalidMessage(message))
        };
        let (host, port) = if let Some(rest) = text.strip_prefix('[') {
            let (host, port) = rest.split_once(']').ok_or_else(|| invalid("missing ]"))?;
            match port {
                "" => (host, None),
                _ => (host, Some(port.strip_prefix(':').ok_or_else(|| invalid("expected :port"))?)),
            }
        } else {
            match text.split_once(':') {
                // More than one colon without brackets: an IPv6 address.
                Some((_, rest)) if rest.contains(':') => (text, None),
                Some((host, port)) => (host, Some(port)),
                None => (text, None),
            }
        };
        let port = match port {
            None => USBIP_PORT,
            Some(port) => port
                .parse()
                .ok()
                .filter(|&port| port != 0)
                .ok_or_else(|| invalid("the port must be a number from 1 to 65535"))?,
        };
        if host.contains(':') {
            let address = host.split('%').next().unwrap_or_default();
            address.parse::<Ipv6Addr>().map_err(|_| invalid("not an IPv6 address"))?;
        } else if host.is_empty() || !host.chars().all(|c| c.is_alphanumeric() || "-._".contains(c))
        {
            return Err(invalid("expected a host name or IP address"));
        }
        Ok(Self::new(host, port))
    }
}

impl TryFrom<String> for ServerAddr {
    type Error = UsbIpError;

    fn try_from(text: String) -> UsbIpResult<Self> {
        text.parse()
    }
}

impl From<ServerAddr> for String {
    fn from(address: ServerAddr) -> Self {
        address.to_string()
    }
}

/// Listen on `bind`, an IP address or host name.
///
/// `::` accepts IPv4 as well as IPv6 clients. On a machine without IPv6 it
/// means all IPv4 addresses.
pub async fn listen(bind: &str, port: u16) -> UsbIpResult<TcpListener> {
    let host = bind.trim_start_matches('[').trim_end_matches(']');
    if host.parse() == Ok(IpAddr::V6(Ipv6Addr::UNSPECIFIED)) {
        return match listen_dual_stack(port) {
            Ok(listener) => Ok(listener),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => Err(cannot_listen(host, port, e)),
            Err(_) => TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
                .await
                .map_err(|e| cannot_listen(host, port, e)),
        };
    }
    TcpListener::bind((host, port)).await.map_err(|e| cannot_listen(host, port, e))
}

fn cannot_listen(host: &str, port: u16, e: io::Error) -> UsbIpError {
    let message = if e.kind() == io::ErrorKind::AddrInUse {
        format!("port {port} is in use. Perhaps AnyPlug already runs here, such as its service")
    } else {
        format!("cannot listen on {}: {e}", ServerAddr::new(host, port))
    };
    io::Error::new(e.kind(), message).into()
}

fn listen_dual_stack(port: u16) -> io::Result<TcpListener> {
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    // The default differs between systems.
    socket.set_only_v6(false)?;
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)).into())?;
    socket.listen(1024)?;
    socket.set_nonblocking(true)?;
    TcpListener::from_std(socket.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> String {
        text.parse::<ServerAddr>().map_or_else(|_| "invalid".into(), |a| a.to_string())
    }

    #[test]
    fn accepts_what_people_write() {
        for (text, expected) in [
            ("192.168.1.5:3240", "192.168.1.5:3240"),
            ("192.168.1.5", "192.168.1.5:3240"),
            ("couch-pc", "couch-pc:3240"),
            ("couch-pc.tail1234.ts.net:4000", "couch-pc.tail1234.ts.net:4000"),
            ("host.example.", "host.example.:3240"),
            (" pi.local ", "pi.local:3240"),
            ("::1", "[::1]:3240"),
            ("[::1]", "[::1]:3240"),
            ("[fd7a:115c:a1e0::1]:99", "[fd7a:115c:a1e0::1]:99"),
            ("[fe80::1%eth0]:99", "[fe80::1%eth0]:99"),
        ] {
            assert_eq!(parse(text), expected);
            assert_eq!(parse(&parse(text)), expected, "not stable: {text}");
        }
    }

    #[test]
    fn refuses_nonsense() {
        for text in [
            "",
            ":3240",
            "host:",
            "host:0",
            "host:70000",
            "host:usb",
            "http://host",
            "a b",
            "[::1",
            "[::1]3240",
            "[host]x",
            "1:2:3",
            "user@host",
        ] {
            assert_eq!(parse(text), "invalid", "{text}");
        }
    }

    #[test]
    fn serialises_as_text() {
        let address: ServerAddr = serde_json::from_str("\"pc\"").unwrap();
        assert_eq!(serde_json::to_string(&address).unwrap(), "\"pc:3240\"");
        assert!(serde_json::from_str::<ServerAddr>("\"pc:x\"").is_err());
        let socket: SocketAddr = "[::1]:5".parse().unwrap();
        assert_eq!(ServerAddr::from(socket).to_string(), "[::1]:5");
    }

    #[tokio::test]
    async fn dual_stack_listener_accepts_both_families() {
        let listener = listen("::", 0).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        ServerAddr::new("127.0.0.1", port).connect().await.unwrap();
        if std::net::TcpListener::bind("[::1]:0").is_ok() {
            ServerAddr::new("::1", port).connect().await.unwrap();
        }
        assert!(listen("::", port).await.is_err(), "the port is taken");
    }

    #[tokio::test]
    async fn a_name_connects_whichever_address_listens() {
        // `localhost` may resolve to ::1 first, where nothing listens.
        let listener = listen("127.0.0.1", 0).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        ServerAddr::new("localhost", port).connect().await.unwrap();
        drop(listener);
        let error = ServerAddr::new("localhost", port).connect().await.unwrap_err();
        assert_eq!(error.category(), ErrorCategory::Transient);
    }

    #[tokio::test]
    async fn failed_lookups_are_worth_retrying() {
        let error = ServerAddr::new("no-such-host.invalid", 1).resolve().await.unwrap_err();
        assert_eq!(error.category(), ErrorCategory::Transient);
        assert!(error.to_string().contains("no-such-host.invalid"));
    }
}
