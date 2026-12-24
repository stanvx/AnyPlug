//! Finds USB/IP servers among the peers of the local Tailscale client.
//!
//! The peers come from `tailscale status --json`, that is from the daemon on
//! this machine; no account or API key is involved. The daemon's LocalAPI
//! socket would give the same data, but its location and access rules differ
//! per platform while the command works everywhere. The fields used here are
//! those of `Status` and `PeerStatus` in Tailscale's `ipn/ipnstate/ipnstate.go`.
//!
//! What is learned about peers stays with the caller. The only thing sent to a
//! peer is a USB/IP device list request.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;
use zerocopy::{FromBytes, IntoBytes};

use crate::address::ServerAddr;
use crate::error::{ErrorKind, UsbIpError, UsbIpResult};
use crate::protocol::{OpCommon, OP_REP_DEVLIST, OP_REQ_DEVLIST, STATUS_ST_NA, STATUS_SUCCESS};
use crate::{MAX_DEVICES, USBIP_VERSION};

const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
/// Covers a WireGuard handshake through a relay.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PROBES: usize = 16;

/// How packets reach a peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "via", rename_all = "kebab-case")]
pub enum PeerPath {
    /// Straight to this address.
    Direct(String),
    /// Through another machine of the tailnet.
    PeerRelay(String),
    /// Through a Tailscale DERP server in this region.
    Derp(String),
    /// No recent traffic, so Tailscale has not chosen a path.
    Unknown,
}

impl PeerPath {
    /// Whether traffic takes a detour that adds latency.
    pub fn is_relayed(&self) -> bool {
        matches!(self, Self::PeerRelay(_) | Self::Derp(_))
    }
}

impl fmt::Display for PeerPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Direct(address) => write!(f, "direct via {address}"),
            Self::PeerRelay(address) => write!(f, "relayed by the peer relay {address}"),
            Self::Derp(region) => write!(f, "relayed through DERP region {region}"),
            Self::Unknown => write!(f, "path unknown"),
        }
    }
}

/// A peer that answers USB/IP requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TailscaleServer {
    /// MagicDNS name, or the address if the peer has none.
    pub host: String,
    pub address: IpAddr,
    pub port: u16,
    pub os: String,
    /// Number of exported devices, unless the server only tells encrypted
    /// clients.
    pub devices: Option<u32>,
    pub path: PeerPath,
}

// ─── `tailscale status --json` ───────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    #[serde(default)]
    backend_state: String,
    #[serde(rename = "TUN", default = "yes")]
    tun: bool,
    /// Go writes empty lists and maps as `null`.
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Option<Vec<IpAddr>>,
    #[serde(default)]
    peer: Option<HashMap<String, Peer>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Peer {
    host_name: String,
    #[serde(rename = "DNSName")]
    dns_name: String,
    #[serde(rename = "OS")]
    os: String,
    #[serde(rename = "TailscaleIPs")]
    tailscale_ips: Option<Vec<IpAddr>>,
    cur_addr: String,
    relay: String,
    peer_relay: String,
    online: bool,
    active: bool,
    sharee_node: bool,
    expired: bool,
}

fn yes() -> bool {
    true
}

impl Status {
    fn parse(json: &[u8]) -> UsbIpResult<Self> {
        let status: Self = serde_json::from_slice(json)
            .map_err(|e| unavailable(format!("cannot read the output of tailscale status: {e}")))?;
        if status.backend_state != "Running" {
            return Err(unavailable(format!(
                "Tailscale is not connected (state: {})",
                status.backend_state
            )));
        }
        Ok(status)
    }

    fn into_online_peers(self) -> Vec<Peer> {
        let mut peers: Vec<_> = self
            .peer
            .unwrap_or_default()
            .into_values()
            .filter(|p| p.online && !p.expired && !p.sharee_node && p.address().is_some())
            .collect();
        peers.sort_by(|a, b| a.dns_name.cmp(&b.dns_name));
        peers
    }
}

impl Peer {
    /// IPv4 if there is one, since servers may not listen on IPv6.
    fn address(&self) -> Option<IpAddr> {
        let addresses = self.tailscale_ips.as_deref().unwrap_or_default();
        addresses.iter().find(|a| a.is_ipv4()).or(addresses.first()).copied()
    }

    /// The same rules as `tailscale status` itself. `Relay` is always set, to
    /// the home region of the peer, so on its own it says nothing.
    fn path(&self) -> PeerPath {
        if !self.cur_addr.is_empty() {
            PeerPath::Direct(self.cur_addr.clone())
        } else if !self.peer_relay.is_empty() {
            PeerPath::PeerRelay(self.peer_relay.clone())
        } else if self.active && !self.relay.is_empty() {
            PeerPath::Derp(self.relay.clone())
        } else {
            PeerPath::Unknown
        }
    }
}

fn unavailable(message: String) -> UsbIpError {
    ErrorKind::NotSupported(message).into()
}

/// Where to look for the command. The apps for macOS and Windows do not always
/// put it on the path.
fn candidates() -> Vec<PathBuf> {
    vec![
        PathBuf::from("tailscale"),
        #[cfg(target_os = "macos")]
        PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"),
        #[cfg(windows)]
        PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe"),
    ]
}

async fn status() -> UsbIpResult<Status> {
    for program in candidates() {
        let run = Command::new(&program)
            .args(["status", "--json"])
            // Makes the macOS app act as the command line tool.
            .env("TAILSCALE_BE_CLI", "1")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        match timeout(STATUS_TIMEOUT, run).await {
            Err(_) => return Err(unavailable("tailscale status does not answer".into())),
            Ok(Err(e)) if e.kind() == io::ErrorKind::NotFound => {},
            Ok(Err(e)) => return Err(unavailable(format!("cannot run {program:?}: {e}"))),
            Ok(Ok(output)) if output.status.success() => return Status::parse(&output.stdout),
            Ok(Ok(output)) => {
                let message = String::from_utf8_lossy(&output.stderr);
                return Err(unavailable(format!("tailscale status failed: {}", message.trim())));
            },
        }
    }
    Err(unavailable("the tailscale command was not found; is Tailscale installed?".into()))
}

// ─── Public interface ────────────────────────────────────────────

/// List the online peers that serve USB/IP on `port`.
pub async fn discover(port: u16) -> UsbIpResult<Vec<TailscaleServer>> {
    let mut servers = probe_peers(status().await?.into_online_peers(), port).await;
    if !servers.is_empty() {
        // The probes were the first traffic to many peers. Only now does
        // Tailscale know how it reaches them.
        if let Ok(after) = status().await {
            update_paths(&mut servers, &after.into_online_peers());
        }
    }
    Ok(servers)
}

/// The address of this machine in its tailnet, for listening there only.
pub async fn own_address() -> UsbIpResult<IpAddr> {
    own_address_in(&status().await?)
}

/// Whether Tailscale assigned `address`: 100.64.0.0/10 or fd7a:115c:a1e0::/48.
pub fn is_tailscale_address(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(v4) => v4.octets()[0] == 100 && v4.octets()[1] & 0xc0 == 64,
        IpAddr::V6(v6) => v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

fn own_address_in(status: &Status) -> UsbIpResult<IpAddr> {
    if !status.tun {
        return Err(unavailable(
            "Tailscale runs without a network interface (userspace networking), so nothing can \
             listen on its address; use \"tailscale serve\" with --bind 127.0.0.1 instead"
                .into(),
        ));
    }
    let addresses = status.tailscale_ips.as_deref().unwrap_or_default();
    addresses
        .iter()
        .find(|a| a.is_ipv4())
        .or(addresses.first())
        .copied()
        .ok_or_else(|| unavailable("this machine has no Tailscale address".into()))
}

async fn probe_peers(peers: Vec<Peer>, port: u16) -> Vec<TailscaleServer> {
    let slots = Arc::new(Semaphore::new(MAX_PROBES));
    let mut probes = JoinSet::new();
    for peer in peers {
        let Some(address) = peer.address() else { continue };
        let slots = slots.clone();
        probes.spawn(async move {
            let _slot = slots.acquire_owned().await.ok()?;
            let devices = timeout(PROBE_TIMEOUT, count_devices(address, port)).await.ok()??;
            let name = peer.dns_name.trim_end_matches('.');
            Some(TailscaleServer {
                host: if name.is_empty() { address.to_string() } else { name.to_string() },
                address,
                port,
                path: peer.path(),
                os: peer.os,
                devices,
            })
        });
    }
    let mut servers: Vec<TailscaleServer> = Vec::new();
    while let Some(probe) = probes.join_next().await {
        servers.extend(probe.ok().flatten());
    }
    servers.sort_by(|a, b| a.host.cmp(&b.host));
    servers
}

fn update_paths(servers: &mut [TailscaleServer], peers: &[Peer]) {
    for server in servers {
        if let Some(peer) = peers.iter().find(|p| p.address() == Some(server.address)) {
            server.path = peer.path();
        }
    }
}

/// Ask for the device list and read only its start. `None` if this is not a
/// USB/IP server, `Some(None)` if it refuses unencrypted requests.
async fn count_devices(address: IpAddr, port: u16) -> Option<Option<u32>> {
    let mut stream = ServerAddr::new(address.to_string(), port).connect().await.ok()?;
    stream.write_all(OpCommon::new(OP_REQ_DEVLIST).as_bytes()).await.ok()?;
    let mut header = [0u8; OpCommon::SIZE];
    stream.read_exact(&mut header).await.ok()?;
    let header = OpCommon::read_from_bytes(&header).ok()?;
    if header.version.get() != USBIP_VERSION || header.code.get() != OP_REP_DEVLIST {
        return None;
    }
    match header.status.get() {
        STATUS_SUCCESS => Some(Some(stream.read_u32().await.ok()?).filter(|&n| n <= MAX_DEVICES)),
        STATUS_ST_NA => Some(None),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use crate::address::listen;

    /// Shaped like the output of Tailscale 1.9x, cut down to a few peers. The
    /// keys and names are made up.
    const STATUS: &str = include_str!("../tests/data/tailscale-status.json");

    fn peers() -> Vec<Peer> {
        Status::parse(STATUS.as_bytes()).unwrap().into_online_peers()
    }

    #[test]
    fn reads_online_peers_and_their_paths() {
        let found: Vec<_> = peers().iter().map(|p| (p.host_name.clone(), p.path())).collect();
        assert_eq!(
            found,
            [
                ("derp".to_string(), PeerPath::Derp("fra".into())),
                ("direct".into(), PeerPath::Direct("192.0.2.7:41641".into())),
                ("idle".into(), PeerPath::Unknown),
                ("via-peer".into(), PeerPath::PeerRelay("198.51.100.4:40000:vni:7".into())),
            ]
        );
        assert_eq!(found.iter().filter(|(_, path)| path.is_relayed()).count(), 2);
    }

    #[test]
    fn own_address_prefers_ipv4_and_needs_an_interface() {
        let mut status = Status::parse(STATUS.as_bytes()).unwrap();
        assert_eq!(own_address_in(&status).unwrap(), "100.100.1.1".parse::<IpAddr>().unwrap());
        status.tun = false;
        assert!(own_address_in(&status).is_err());
        status.tun = true;
        status.tailscale_ips = None;
        assert!(own_address_in(&status).is_err());
    }

    #[test]
    fn stopped_empty_and_broken_status() {
        let stopped = br#"{"BackendState":"Stopped","TailscaleIPs":null,"Peer":null}"#;
        let error = Status::parse(stopped).unwrap_err().to_string();
        assert!(error.contains("Stopped"), "{error}");
        let alone = br#"{"BackendState":"Running","Peer":null}"#;
        assert!(Status::parse(alone).unwrap().into_online_peers().is_empty());
        assert!(Status::parse(b"<html>").is_err());
    }

    #[test]
    fn recognises_tailscale_addresses() {
        let check = |a: &str| is_tailscale_address(a.parse().unwrap());
        assert!(check("100.64.0.1") && check("100.127.255.254") && check("fd7a:115c:a1e0::53"));
        assert!(!check("100.128.0.1") && !check("192.168.1.1") && !check("fd00::1"));
    }

    #[cfg(target_os = "linux")]
    fn local(name: &str, address: &str) -> Peer {
        Peer {
            dns_name: format!("{name}.example.ts.net."),
            tailscale_ips: Some(vec![address.parse().unwrap()]),
            online: true,
            ..Peer::default()
        }
    }

    // Other systems have no 127.0.0.2.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn only_usbip_servers_are_reported() {
        let server = listen("127.0.0.1", 0).await.unwrap();
        let port = server.local_addr().unwrap().port();
        // Not a USB/IP server, and one that wants encryption.
        let web = listen("127.0.0.2", port).await.unwrap();
        let strict = listen("127.0.0.3", port).await.unwrap();
        let answer = |listener: tokio::net::TcpListener, reply: Vec<u8>| async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 8];
            stream.read_exact(&mut request).await.unwrap();
            assert_eq!(request, [0x01, 0x11, 0x80, 0x05, 0, 0, 0, 0]);
            stream.write_all(&reply).await.unwrap();
        };
        tokio::spawn(answer(server, vec![0x01, 0x11, 0, 5, 0, 0, 0, 0, 0, 0, 0, 2]));
        tokio::spawn(answer(web, b"HTTP/1.1 400 Bad Request\r\n\r\n".to_vec()));
        tokio::spawn(answer(strict, vec![0x01, 0x11, 0, 5, 0, 0, 0, 1]));

        let peers = vec![
            local("usb", "127.0.0.1"),
            local("web", "127.0.0.2"),
            local("strict", "127.0.0.3"),
            local("closed", "127.0.0.4"),
        ];
        let mut found = probe_peers(peers, port).await;
        let summary: Vec<_> = found.iter().map(|s| (s.host.as_str(), s.devices)).collect();
        assert_eq!(summary, [("strict.example.ts.net", None), ("usb.example.ts.net", Some(2))]);

        let after = Peer { active: true, relay: "fra".into(), ..local("usb", "127.0.0.1") };
        update_paths(&mut found, &[after]);
        assert_eq!(found[1].path, PeerPath::Derp("fra".into()));
        assert_eq!(found[0].path, PeerPath::Unknown);
    }
}
