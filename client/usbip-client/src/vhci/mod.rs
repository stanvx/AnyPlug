//! Virtual USB host controller drivers.
//!
//! The drivers of Linux, `vhci_hcd`, and Windows, usbip-win2, speak USB/IP in
//! the kernel: they take over a connected socket and exchange URBs with the
//! server themselves. A [`VhciBackend`] therefore only attaches streams to
//! ports. On macOS the backend itself plays the driver, in this process.
//!
//! The Windows driver goes further and connects to the server by itself, given
//! its address. [`VhciBackend::connects_itself`] tells the two kinds apart.
//!
//! | Platform       | Status                                           |
//! |----------------|--------------------------------------------------|
//! | Linux, Android | `vhci_hcd` through sysfs, needs root             |
//! | Windows        | usbip-win2, a separate installation              |
//! | macOS          | Needs an entitlement from Apple, untested        |

use std::net::TcpStream;

use usbip_core::error::UsbIpResult;
use usbip_core::protocol::UsbIpDeviceEntry;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod vhci_linux;
// The parts free of macOS calls are tested everywhere.
#[cfg(target_os = "macos")]
mod vhci_macos;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod vhci_macos_ci;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod vhci_macos_engine;
#[cfg(any(target_os = "macos", all(unix, test)))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod vhci_macos_session;
#[cfg(windows)]
mod vhci_windows;
// Free of Windows calls, so that its tests run everywhere.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod vhci_windows_abi;
#[cfg(any(windows, test))]
mod vhci_windows_driver;

pub use vhci_windows_abi::{RemoteDevice, RELEASES_URL};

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

    /// Whether the driver opens connections by itself. If so, devices are
    /// attached with [`Self::attach_remote`] instead of [`Self::attach`].
    fn connects_itself(&self) -> bool {
        false
    }

    /// Let the driver connect to `device`, import it, and attach it. `entry`
    /// describes the device.
    fn attach_remote(&self, _: &RemoteDevice, _: &UsbIpDeviceEntry) -> UsbIpResult<VhciPort> {
        Err(usbip_core::ErrorKind::NotSupported("the driver needs a connection".into()).into())
    }

    /// Whether the device is still attached. The driver detaches it on its own
    /// when the connection ends.
    fn is_attached(&self, port: &VhciPort) -> UsbIpResult<bool>;

    /// Detach the device. Does nothing if it is no longer attached.
    fn detach(&self, port: &VhciPort) -> UsbIpResult<()>;
}

/// Whether devices can be attached, or what the user has to do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverStatus {
    Ready,
    /// The driver is not installed, or not supported on this platform.
    Missing(String),
    Incompatible(String),
    AccessDenied(String),
}

impl DriverStatus {
    /// Look for the driver of this platform. May block briefly.
    pub fn detect() -> Self {
        #[cfg(windows)]
        return vhci_windows::status();
        #[cfg(not(windows))]
        match detect_backend() {
            Ok(_) => Self::Ready,
            Err(e) => Self::Missing(e.kind().to_string()),
        }
    }

    /// What is wrong, unless the driver is ready.
    pub fn problem(&self) -> Option<&str> {
        match self {
            Self::Ready => None,
            Self::Missing(m) | Self::Incompatible(m) | Self::AccessDenied(m) => Some(m),
        }
    }
}

/// Find the driver of this platform.
pub(crate) fn detect_backend() -> UsbIpResult<Box<dyn VhciBackend>> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    return Ok(Box::new(vhci_linux::LinuxVhciBackend::detect()?));
    #[cfg(windows)]
    return vhci_windows::detect();
    #[cfg(target_os = "macos")]
    return Ok(Box::new(vhci_macos::MacVhci::detect()?));
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", windows)))]
    Err(usbip_core::ErrorKind::NotSupported(
        "importing devices needs a virtual USB host controller, which this platform lacks".into(),
    )
    .into())
}
