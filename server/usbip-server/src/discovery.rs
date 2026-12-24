//! mDNS service advertisement and discovery for USB/IP.
//!
//! Publishes `_usbip._tcp.local` so clients can discover the server without
//! knowing its IP address.
//!
//! Everybody on the network can read this. A server that only serves paired
//! clients therefore says no more than that, in the TXT entry
//! `pairing=required`. One that serves everybody has a `devices` TXT key
//! listing the exportable USB devices, formatted as comma-separated
//! `vid=0xVVVV,pid=0xPPPP,bus=B-B,n=NAME` tuples, which the Android client
//! (`ServerDiscovery.kt::parseDevices`) reads.
//!
//! A TXT entry holds at most 255 bytes, enough for about five devices. The
//! rest are left out here; clients see all of them in the device list.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use tracing::{info, warn};

use usbip_core::error::*;
use usbip_core::protocol::UsbIpDeviceEntry;
use usbip_core::tailscale::is_tailscale_address;

use crate::api::{DiscoveredServer, MdnsBrowser};

const SERVICE_TYPE: &str = "_usbip._tcp.local.";
/// Longest `key=value` string in a TXT record.
const MAX_TXT_ENTRY: usize = 255;
const DEVICES_KEY: &str = "devices";

pub struct MdnsAdvertiser {
    daemon: ServiceDaemon,
    /// Instance name shown to people, the host name.
    instance: String,
    address: IpAddr,
    port: u16,
}

impl MdnsAdvertiser {
    /// Prepare to advertise a server bound to `bind_address`. An unspecified
    /// address is replaced by the one of the default network interface.
    pub fn new(bind_address: &str, port: u16) -> UsbIpResult<Self> {
        let address = match bind_address.parse::<IpAddr>() {
            Ok(ip) if !ip.is_unspecified() => Some(ip),
            _ => get_local_ip(),
        }
        // mDNS does not cross a tailnet, and the local network has no use for
        // an address in one.
        .filter(|ip| !ip.is_loopback() && !is_tailscale_address(*ip))
        .ok_or_else(|| ErrorKind::NotSupported("no address other hosts can reach".into()))?;
        let daemon = ServiceDaemon::new()
            .map_err(|e| ErrorKind::NotSupported(format!("mDNS init failed: {e}")))?;
        let instance = gethostname::gethostname().to_string_lossy().to_string();
        Ok(Self { daemon, instance, address, port })
    }

    /// Advertise the server, replacing an earlier advertisement. Without
    /// `devices` it says that clients have to be paired.
    pub fn publish(&self, devices: Option<&[UsbIpDeviceEntry]>) -> UsbIpResult<()> {
        let encoded = encode_devices_txt(devices.unwrap_or_default());
        let mut properties = vec![("version", "1.1.1")];
        if devices.is_none() {
            properties.push(("pairing", "required"));
        }
        if !encoded.is_empty() {
            properties.push((DEVICES_KEY, &encoded));
        }
        let service = ServiceInfo::new(
            SERVICE_TYPE,
            &self.instance,
            &format!("{}.local.", self.instance),
            self.address,
            self.port,
            &properties[..],
        )
        .map_err(|e| ErrorKind::NotSupported(format!("mDNS service creation failed: {e}")))?;
        self.daemon
            .register(service)
            .map_err(|e| ErrorKind::NotSupported(format!("mDNS register failed: {e}")))?;
        info!("mDNS advertised: {} at {}:{}", self.instance, self.address, self.port);
        Ok(())
    }
}

/// Encode the device list as the `devices` TXT value.
///
/// Format: comma-separated `vid=0xVVVV,pid=0xPPPP,bus=B-B,n=NAME` tuples.
/// The `n=` field is the human-readable device name; today
/// `UsbIpDeviceEntry` carries no product string, so we fall back to a
/// stable `VVVV:PPPP` placeholder. A future change can plumb `iProduct`
/// from the descriptor tree.
///
/// Only whole tuples are included, as many as fit into one TXT entry.
pub fn encode_devices_txt(devices: &[UsbIpDeviceEntry]) -> String {
    let limit = MAX_TXT_ENTRY - DEVICES_KEY.len() - 1;
    let mut encoded = String::new();
    for d in devices {
        let (vid, pid, busid) = (d.vid(), d.pid(), d.busid_str());
        let separator = if encoded.is_empty() { "" } else { "," };
        let tuple =
            format!("{separator}vid=0x{vid:04x},pid=0x{pid:04x},bus={busid},n={vid:04x}:{pid:04x}");
        if encoded.len() + tuple.len() > limit {
            break;
        }
        encoded.push_str(&tuple);
    }
    encoded
}

impl Drop for MdnsAdvertiser {
    fn drop(&mut self) {
        if let Err(e) = self.daemon.unregister(&format!("{}.{SERVICE_TYPE}", self.instance)) {
            warn!("mDNS unregister error: {e}");
        }
        let _ = self.daemon.shutdown();
    }
}

/// Get the first non-loopback IPv4 address.
pub(crate) fn get_local_ip() -> Option<IpAddr> {
    use std::net::UdpSocket;

    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("1.1.1.1:80").ok()?;
    match socket.local_addr().ok()? {
        std::net::SocketAddr::V4(addr) => Some(IpAddr::V4(*addr.ip())),
        std::net::SocketAddr::V6(addr) => Some(IpAddr::V6(*addr.ip())),
    }
}

/// mDNS browser for `_usbip._tcp.local`.
///
/// Used by the server's REST API (`POST /api/scan`) to discover remote
/// USB/IP servers on the LAN. Implements the `api::MdnsBrowser` trait
/// so tests can swap it out.
pub struct MdnsBrowserImpl {
    daemon: ServiceDaemon,
}

impl Drop for MdnsBrowserImpl {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

impl MdnsBrowserImpl {
    pub fn new() -> UsbIpResult<Self> {
        let daemon = ServiceDaemon::new()
            .map_err(|e| ErrorKind::NotSupported(format!("mDNS init failed: {}", e)))?;
        Ok(Self { daemon })
    }
}

impl MdnsBrowser for MdnsBrowserImpl {
    fn browse(&self, timeout_secs: u32) -> Vec<DiscoveredServer> {
        let receiver = match self.daemon.browse(SERVICE_TYPE) {
            Ok(r) => r,
            Err(e) => {
                warn!("mDNS browse failed: {}", e);
                return Vec::new();
            },
        };

        let timeout = Duration::from_secs(timeout_secs as u64);
        let deadline = std::time::Instant::now() + timeout;
        let mut by_name: HashMap<String, DiscoveredServer> = HashMap::new();

        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match receiver.recv_timeout(remaining) {
                Ok(ServiceEvent::ServiceResolved(info)) => {
                    let host = info
                        .get_addresses()
                        .iter()
                        .next()
                        .map(|a| a.to_string())
                        .unwrap_or_default();
                    let txt: HashMap<String, String> = info
                        .get_properties()
                        .iter()
                        .map(|p| (p.key().to_string(), p.val_str().to_string()))
                        .collect();
                    by_name.entry(info.get_fullname().to_string()).or_insert(DiscoveredServer {
                        host,
                        port: info.get_port(),
                        txt,
                    });
                },
                Ok(ServiceEvent::SearchStopped(_)) => break,
                Err(_) => break,
                _ => {},
            }
        }

        let _ = self.daemon.stop_browse(SERVICE_TYPE);
        by_name.into_values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb_backend::make_test_entry;

    #[test]
    fn encode_devices_txt_empty() {
        assert_eq!(encode_devices_txt(&[]), "");
    }

    #[test]
    fn encode_devices_txt_single() {
        let devices = vec![make_test_entry("1-1", 0x1234, 0x5678)];
        assert_eq!(encode_devices_txt(&devices), "vid=0x1234,pid=0x5678,bus=1-1,n=1234:5678");
    }

    #[test]
    fn encode_devices_txt_multi_preserves_order() {
        let devices =
            vec![make_test_entry("1-1", 0x046d, 0xc261), make_test_entry("1-2", 0x8087, 0x0024)];
        assert_eq!(
            encode_devices_txt(&devices),
            "vid=0x046d,pid=0xc261,bus=1-1,n=046d:c261,vid=0x8087,pid=0x0024,bus=1-2,n=8087:0024"
        );
    }

    #[test]
    fn encode_devices_txt_keeps_whole_tuples_within_the_limit() {
        let devices: Vec<_> =
            (0..20).map(|i| make_test_entry(&format!("1-{i}"), 0x1234, i)).collect();
        let encoded = encode_devices_txt(&devices);
        assert!("devices=".len() + encoded.len() <= 255);
        assert!(encoded.matches("vid=").count() >= 5);
        assert_eq!(encoded.matches("vid=").count(), encoded.matches("n=1234:").count());
    }
}
