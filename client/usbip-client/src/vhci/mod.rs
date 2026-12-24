//! Virtual USB host controller drivers.
//!
//! Both drivers we care about, `vhci_hcd` on Linux and usbip-win2 on Windows,
//! speak USB/IP in the kernel: they take over a connected socket and exchange
//! URBs with the server themselves. A [`VhciBackend`] therefore only attaches
//! streams to ports, and never sees a URB.
//!
//! | Platform       | Status                                           |
//! |----------------|--------------------------------------------------|
//! | Linux, Android | `vhci_hcd` through sysfs, needs root             |
//! | Windows        | Not implemented, see `vhci_windows.rs`           |
//! | macOS          | No driver exists                                 |

use std::net::TcpStream;

use usbip_core::error::UsbIpResult;
use usbip_core::protocol::UsbIpDeviceEntry;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod vhci_linux;
#[cfg(windows)]
mod vhci_windows;

/// A connected stream in the URB phase, in blocking mode.
#[derive(Debug)]
pub enum AttachStream {
    Tcp(TcpStream),
    /// Local end of a relay, used for encrypted connections.
    #[cfg(unix)]
    Unix(std::os::unix::net::UnixStream),
}

/// A virtual port with a device attached to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VhciPort {
    pub port: u32,
    /// Device id the port was attached with, to notice that it was reused.
    pub devid: u32,
}

/// Attaches remote devices to virtual USB ports. Calls may block briefly.
pub trait VhciBackend: Send + Sync {
    /// Attach the device described by `entry`, reached through `stream`.
    ///
    /// The driver keeps its own reference to the socket.
    fn attach(&self, stream: AttachStream, entry: &UsbIpDeviceEntry) -> UsbIpResult<VhciPort>;

    /// Whether the device is still attached. The driver detaches it on its own
    /// when the connection ends.
    fn is_attached(&self, port: &VhciPort) -> UsbIpResult<bool>;

    /// Detach the device. Does nothing if it is no longer attached.
    fn detach(&self, port: &VhciPort) -> UsbIpResult<()>;
}

/// Find the driver of this platform.
pub(crate) fn detect_backend() -> UsbIpResult<Box<dyn VhciBackend>> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    return Ok(Box::new(vhci_linux::LinuxVhciBackend::detect()?));
    #[cfg(windows)]
    return vhci_windows::detect();
    #[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
    Err(usbip_core::ErrorKind::NotSupported(
        "importing devices needs a virtual USB host controller, which this platform lacks".into(),
    )
    .into())
}
