//! Linux and Android backend: the `vhci_hcd` kernel module.
//!
//! The module is controlled through files in sysfs:
//!
//! - `status`, `status.1`, ...: one line per port, one file per controller
//! - `attach`: write `port sockfd devid speed` to attach a socket
//! - `detach`: write `port` to detach
//!
//! `sockfd` must be open in the process that writes it. The kernel takes its
//! own reference, so the descriptor can be closed afterwards.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

use usbip_core::error::{ErrorKind, UsbIpError, UsbIpResult};
use usbip_core::protocol::UsbIpDeviceEntry;

use super::{AttachStream, VhciBackend, VhciPort};

#[path = "vhci_linux_records.rs"]
mod records;
use records::{Attached, Record};

const SYSFS_PATH: &str = "/sys/devices/platform/vhci_hcd.0";

/// `sta` column values, from `enum usbip_device_status`.
const PORT_FREE: u32 = 4;
const PORT_NOT_ASSIGNED: u32 = 5;
const PORT_USED: u32 = 6;

/// Kernel `enum usb_device_speed`.
const SPEED_LOW: u32 = 1;
const SPEED_HIGH: u32 = 3;
const SPEED_SUPER: u32 = 5;
const SPEED_SUPER_PLUS: u32 = 6;

/// Attempts to claim a port when another process takes the free one first.
const ATTACH_ATTEMPTS: usize = 8;
const MODULE_TIMEOUT: Duration = Duration::from_secs(2);
const DETACH_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(20);

pub(super) struct LinuxVhciBackend {
    sysfs: PathBuf,
    /// Directory for [`records`], if there is a place for it.
    records: Option<PathBuf>,
    /// Records of the devices attached by this process, by port.
    attached: Mutex<HashMap<u32, Record>>,
}

impl LinuxVhciBackend {
    /// Find the kernel module, loading it if necessary.
    pub(super) fn detect() -> UsbIpResult<Self> {
        let records = usbip_core::state::default_path().ok().map(|path| path.join("attached"));
        let backend = Self { sysfs: SYSFS_PATH.into(), records, attached: Mutex::default() };
        if !backend.is_loaded() {
            info!("loading the vhci-hcd kernel module");
            load_module()?;
            if !wait_until(MODULE_TIMEOUT, || backend.is_loaded()) {
                return Err(not_supported(format!(
                    "vhci-hcd was loaded but {SYSFS_PATH} did not appear"
                )));
            }
        }
        backend.detach_abandoned();
        Ok(backend)
    }

    /// Detach devices of earlier processes that were killed.
    fn detach_abandoned(&self) {
        let Some(directory) = &self.records else { return };
        let abandoned = match records::take_abandoned(directory) {
            Ok(abandoned) => abandoned,
            Err(e) => return debug!("cannot look for devices left attached: {e}"),
        };
        for Attached { port, devid, sockfd } in abandoned {
            // The port may be free by now, or used by somebody else.
            let is_same = |p: &PortStatus| {
                (p.number, p.state, p.devid, p.sockfd) == (port, PORT_USED, devid, sockfd)
            };
            if !self.ports().is_ok_and(|ports| ports.iter().any(is_same)) {
                continue;
            }
            match self.detach(&VhciPort { port, devid }) {
                Ok(()) => info!(port, "detached a device that a killed process left attached"),
                Err(e) => warn!(port, "cannot detach a device left attached: {e}"),
            }
        }
    }

    /// Without a record the device can still be used, so failing is harmless.
    fn record(
        &self,
        stream: &AttachStream,
        port: u32,
        devid: u32,
        sockfd: RawFd,
    ) -> Option<Record> {
        // The other end of a relay ends with this process, and the device too.
        let AttachStream::Tcp(_) = stream else { return None };
        let attached = Attached { port, devid, sockfd: sockfd.try_into().ok()? };
        records::record(self.records.as_ref()?, attached)
            .map_err(|e| debug!("cannot record the attached device: {e}"))
            .ok()
    }

    /// The device is no longer attached. Its port may have a new one by now.
    fn forget(&self, port: &VhciPort) {
        let mut attached = self.attached();
        if attached.get(&port.port).is_some_and(|record| record.devid() == port.devid) {
            attached.remove(&port.port);
        }
    }

    fn attached(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Record>> {
        self.attached.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_loaded(&self) -> bool {
        self.sysfs.join("status").exists()
    }

    /// Read all ports of all controllers.
    fn ports(&self) -> UsbIpResult<Vec<PortStatus>> {
        let mut ports = parse_status(&fs::read_to_string(self.sysfs.join("status"))?)?;
        for controller in 1.. {
            match fs::read_to_string(self.sysfs.join(format!("status.{controller}"))) {
                Ok(text) => ports.extend(parse_status(&text)?),
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(ports)
    }

    /// Write one command. The kernel expects it in a single `write` call.
    fn write(&self, file: &str, command: &str) -> io::Result<()> {
        fs::OpenOptions::new()
            .write(true)
            .open(self.sysfs.join(file))?
            .write_all(command.as_bytes())
    }
}

impl VhciBackend for LinuxVhciBackend {
    fn attach(&self, stream: AttachStream, entry: &UsbIpDeviceEntry) -> UsbIpResult<VhciPort> {
        let sockfd = prepare_socket(&stream)?;
        let devid = entry.devid();
        // The driver has no separate setting for SuperSpeedPlus, and older
        // versions reject the value.
        let speed = entry.speed_val().min(SPEED_SUPER);
        let hub = match entry.speed_val() {
            SPEED_LOW..=SPEED_HIGH => Hub::High,
            SPEED_SUPER | SPEED_SUPER_PLUS => Hub::Super,
            other => {
                return Err(not_supported(format!(
                    "the server reports an unknown speed ({other}) for {}",
                    entry.busid_str()
                )));
            },
        };

        for _ in 0..ATTACH_ATTEMPTS {
            let Some(port) =
                self.ports()?.into_iter().find(|p| p.hub == hub && p.state == PORT_FREE)
            else {
                return Err(UsbIpError::from(ErrorKind::DeviceBusy(
                    "all virtual USB ports of this speed are in use".into(),
                )));
            };
            let record = self.record(&stream, port.number, devid, sockfd);
            match self.write("attach", &format!("{} {sockfd} {devid} {speed}", port.number)) {
                Ok(()) => {
                    let mut attached = self.attached();
                    attached.remove(&port.number);
                    attached.extend(record.map(|record| (port.number, record)));
                    return Ok(VhciPort { port: port.number, devid });
                },
                Err(e) if e.kind() == io::ErrorKind::ResourceBusy => {
                    debug!(port = port.number, "port was taken by someone else");
                },
                Err(e) => return Err(explain(e, "attach")),
            }
        }
        Err(UsbIpError::from(ErrorKind::DeviceBusy("no virtual USB port could be claimed".into())))
    }

    fn is_attached(&self, port: &VhciPort) -> UsbIpResult<bool> {
        let ports = self.ports()?;
        Ok(ports.iter().find(|p| p.number == port.port).is_some_and(|p| match p.state {
            // Attached but not enumerated yet; the kernel shows no devid.
            PORT_NOT_ASSIGNED => true,
            PORT_USED => p.devid == port.devid,
            _ => false,
        }))
    }

    fn detach(&self, port: &VhciPort) -> UsbIpResult<()> {
        if !self.is_attached(port)? {
            self.forget(port);
            return Ok(());
        }
        match self.write("detach", &port.port.to_string()) {
            Ok(()) => {},
            // The connection ended in the meantime.
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
                self.forget(port);
                return Ok(());
            },
            Err(e) => return Err(explain(e, "detach")),
        }
        // The kernel tears the port down in the background.
        if !wait_until(DETACH_TIMEOUT, || !self.is_attached(port).unwrap_or(false)) {
            return Err(UsbIpError::from(ErrorKind::Timeout));
        }
        self.forget(port);
        Ok(())
    }
}

/// Make sure the socket is blocking and return its descriptor.
fn prepare_socket(stream: &AttachStream) -> io::Result<RawFd> {
    match stream {
        AttachStream::Tcp(s) => s.set_nonblocking(false).map(|()| s.as_raw_fd()),
        AttachStream::Unix(s) => s.set_nonblocking(false).map(|()| s.as_raw_fd()),
    }
}

/// Which root hub of a controller a port belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hub {
    /// USB 2.0 and slower.
    High,
    Super,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PortStatus {
    hub: Hub,
    number: u32,
    state: u32,
    devid: u32,
    sockfd: u32,
}

/// Parse a status file:
///
/// ```text
/// hub port sta spd dev      sockfd local_busid
/// hs  0000 004 000 00000000 000000 0-0
/// ```
fn parse_status(text: &str) -> UsbIpResult<Vec<PortStatus>> {
    text.lines()
        .skip(1)
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            parse_port(line)
                .ok_or_else(|| not_supported(format!("unknown vhci-hcd status format: {line:?}")))
        })
        .collect()
}

fn parse_port(line: &str) -> Option<PortStatus> {
    let mut columns = line.split_whitespace();
    let hub = match columns.next()? {
        "hs" => Hub::High,
        "ss" => Hub::Super,
        _ => return None,
    };
    let number = columns.next()?.parse().ok()?;
    let state = columns.next()?.parse().ok()?;
    let devid = u32::from_str_radix(columns.nth(1)?, 16).ok()?;
    let sockfd = columns.next()?.parse().ok()?;
    Some(PortStatus { hub, number, state, devid, sockfd })
}

fn load_module() -> UsbIpResult<()> {
    let mut reason = String::from("modprobe was not found");
    // /sbin is often missing from the PATH of unprivileged users.
    for program in ["modprobe", "/sbin/modprobe"] {
        match Command::new(program).arg("vhci-hcd").output() {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => {
                reason = String::from_utf8_lossy(&output.stderr).trim().to_string();
                break;
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {},
            Err(e) => reason = e.to_string(),
        }
    }
    Err(not_supported(format!(
        "the vhci-hcd kernel module is not loaded and could not be loaded ({reason}). \
         Run `sudo modprobe vhci-hcd`; on Debian and Ubuntu it may need the \
         linux-modules-extra package"
    )))
}

fn explain(e: io::Error, action: &str) -> UsbIpError {
    if e.kind() == io::ErrorKind::PermissionDenied {
        return UsbIpError::from(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("no permission to {action} virtual USB devices; run as root"),
        ));
    }
    e.into()
}

fn not_supported(message: String) -> UsbIpError {
    UsbIpError::from(ErrorKind::NotSupported(message))
}

fn wait_until(timeout: Duration, condition: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while !condition() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    true
}

#[cfg(test)]
#[path = "vhci_linux_tests.rs"]
mod tests;
