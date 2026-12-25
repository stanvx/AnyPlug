//! The usbip-win2 backend, independent of how requests reach the driver.
//!
//! The driver connects to the server and imports the device by itself, so the
//! USB traffic of an unencrypted session never passes through this process.
//! The attachment belongs to the driver, not to us: if this process is killed
//! the device stays attached, and the next import of it takes it over.
//!
//! After losing a connection the driver tries to restore it by itself, 30
//! seconds later at the earliest and up to 20 times. Reconnecting is our job,
//! and faster, so those attempts are cancelled. Otherwise a device the user
//! disconnected in the meantime would come back.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};
use usbip_core::error::{ErrorKind, UsbIpError, UsbIpResult};
use usbip_core::protocol::UsbIpDeviceEntry;

use super::vhci_windows_abi::*;
use super::{AttachStream, DriverStatus, VhciBackend, VhciPort};

/// Speeds of the protocol, see `usbip_core::UsbSpeed`.
const SPEED_FULL: u32 = 2;

/// The driver has at most 255 ports.
const MAX_IMPORTED: usize = 256;

/// How long to look for reconnect attempts of the driver. It starts them a
/// moment after the device disappeared from its list.
const LOST_GRACE: Duration = Duration::from_secs(2);
/// The same after we detached the device, when attempts only exist if the
/// connection was lost at that very moment.
const DETACH_GRACE: Duration = Duration::from_millis(300);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Sends requests to the driver.
pub(super) trait Driver: Send + Sync {
    /// `DeviceIoControl`: returns the reply, at most `reply_size` bytes, or the
    /// Win32 error code.
    fn call(&self, code: u32, request: &[u8], reply_size: usize) -> Result<Vec<u8>, u32>;
}

pub(super) struct UsbipWin2<D> {
    driver: D,
    layout: Layout,
    /// The devices attached through this object, by port.
    attached: Mutex<HashMap<u32, RemoteDevice>>,
}

impl<D: Driver> UsbipWin2<D> {
    /// Find out which version of the driver is installed.
    pub(super) fn new(driver: D) -> Result<Self, DriverStatus> {
        // Cancelling the attempts for a device that cannot exist has no effect,
        // but only succeeds if the size is right.
        let nobody = RemoteDevice { host: "anyplug.invalid".into(), port: 1, busid: "none".into() };
        for layout in LAYOUTS {
            let request = layout.stop_request(&nobody).expect("the fields fit");
            match driver.call(STOP_ATTACH_ATTEMPTS, &request, request.len()) {
                Ok(_) => {
                    debug!("found the usbip-win2 driver, interface version {}", layout.name);
                    return Ok(Self { driver, layout, attached: Mutex::default() });
                },
                Err(e) if is_version_mismatch(e) => {},
                Err(e) => return Err(open_error(e)),
            }
        }
        Err(DriverStatus::Incompatible(format!(
            "the installed usbip-win2 driver has a version this AnyPlug does not support. \
             Install version {MINIMUM_VERSION} from {RELEASES_URL}, and restart Windows"
        )))
    }

    fn attached(&self) -> MutexGuard<'_, HashMap<u32, RemoteDevice>> {
        self.attached.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn imported(&self) -> UsbIpResult<Vec<Imported>> {
        let mut capacity = 4;
        loop {
            let size = IMPORTED_HEADER_SIZE + capacity * IMPORTED_DEVICE_SIZE;
            match self.driver.call(GET_IMPORTED_DEVICES, &imported_request(), size) {
                Ok(reply) => {
                    return self.layout.imported(&reply).ok_or_else(|| {
                        ErrorKind::Protocol("unexpected device list from usbip-win2".into()).into()
                    });
                },
                Err(code::INSUFFICIENT_BUFFER) if capacity < MAX_IMPORTED => capacity *= 2,
                Err(e) => return Err(driver_error("list the attached devices", e)),
            }
        }
    }

    /// Cancel the driver's reconnect attempts for a device. Returns their number.
    fn stop_attempts(&self, device: &RemoteDevice) -> UsbIpResult<u32> {
        let request = self.layout.stop_request(device)?;
        let reply = self
            .driver
            .call(STOP_ATTACH_ATTEMPTS, &request, request.len())
            .map_err(|e| driver_error("cancel reconnecting", e))?;
        self.layout
            .stopped_attempts(&reply)
            .ok_or_else(|| ErrorKind::Protocol("unexpected reply from usbip-win2".into()).into())
    }

    /// Cancel attempts that may be about to start.
    fn stop_attempts_within(&self, device: &RemoteDevice, grace: Duration) {
        let deadline = Instant::now() + grace;
        loop {
            match self.stop_attempts(device) {
                Ok(0) if Instant::now() < deadline => std::thread::sleep(POLL_INTERVAL),
                Ok(count) => {
                    debug!(busid = %device.busid, count, "cancelled reconnecting by the driver");
                    return;
                },
                Err(e) => {
                    warn!("{e}");
                    return;
                },
            }
        }
    }

    /// Take over a device that is attached already, because an earlier process
    /// was killed or the user attached it with another program.
    fn adopt(&self, device: &RemoteDevice) -> UsbIpResult<Option<VhciPort>> {
        let Some(found) = self.imported()?.into_iter().find(|i| i.location == *device) else {
            return Ok(None);
        };
        let mut attached = self.attached();
        if attached.get(&found.port) == Some(device) {
            return Err(
                ErrorKind::DeviceBusy(format!("{} is already attached", device.busid)).into()
            );
        }
        info!(busid = %device.busid, port = found.port, "device was still attached");
        attached.insert(found.port, device.clone());
        Ok(Some(VhciPort { port: found.port, devid: found.devid }))
    }
}

/// The driver recommends its low latency mode for devices with small and
/// frequent transfers, and the other one for storage and video. Input devices
/// are nearly always low or full speed.
fn receive_mode(entry: &UsbIpDeviceEntry) -> ReceiveMode {
    if entry.speed_val() <= SPEED_FULL {
        ReceiveMode::LowLatency
    } else {
        ReceiveMode::ZeroCopy
    }
}

impl<D: Driver> VhciBackend for UsbipWin2<D> {
    fn attach(&self, _: AttachStream, _: &UsbIpDeviceEntry) -> UsbIpResult<VhciPort> {
        Err(ErrorKind::NotSupported("usbip-win2 cannot use an existing connection".into()).into())
    }

    fn connects_itself(&self) -> bool {
        true
    }

    fn attach_remote(
        &self,
        device: &RemoteDevice,
        entry: &UsbIpDeviceEntry,
    ) -> UsbIpResult<VhciPort> {
        self.stop_attempts(device)?;
        if let Some(port) = self.adopt(device)? {
            return Ok(port);
        }
        let request = self.layout.plugin_request(device, receive_mode(entry))?;
        let reply = self
            .driver
            .call(PLUGIN_HARDWARE_ONCE, &request, PLUGIN_REPLY_SIZE)
            .map_err(|e| attach_error(e, device))?;
        let port = match reply.len() {
            PLUGIN_REPLY_SIZE => u32_at(&reply, 4),
            _ => 0,
        };
        if port == 0 || port > MAX_IMPORTED as u32 {
            return Err(ErrorKind::Protocol("unexpected reply from usbip-win2".into()).into());
        }
        self.attached().insert(port, device.clone());
        Ok(VhciPort { port, devid: entry.devid() })
    }

    fn is_attached(&self, port: &VhciPort) -> UsbIpResult<bool> {
        let Some(device) = self.attached().get(&port.port).cloned() else {
            return Ok(false);
        };
        // The port may have been reused for something else since.
        Ok(self.imported()?.iter().any(|i| i.port == port.port && i.location == device))
    }

    fn detach(&self, port: &VhciPort) -> UsbIpResult<()> {
        let listed = self.is_attached(port);
        let Some(device) = self.attached().remove(&port.port) else {
            return Ok(());
        };
        if !listed? {
            self.stop_attempts_within(&device, LOST_GRACE);
            return Ok(());
        }
        match self.driver.call(PLUGOUT_HARDWARE, &plugout_request(port.port), 0) {
            Ok(_) | Err(code::DEVICE_NOT_CONNECTED) => {},
            Err(e) => return Err(driver_error("detach the device", e)),
        }
        self.stop_attempts_within(&device, DETACH_GRACE);
        Ok(())
    }
}

/// Explain why the driver could not be opened.
pub(super) fn open_error(error: u32) -> DriverStatus {
    match error {
        code::ACCESS_DENIED => DriverStatus::AccessDenied(access_denied().kind().to_string()),
        code::FILE_NOT_FOUND | code::PATH_NOT_FOUND | code::NOT_READY => missing(),
        other => DriverStatus::Incompatible(format!(
            "{}. Reinstall version {MINIMUM_VERSION} from {RELEASES_URL}, and restart Windows",
            driver_error("answer", other).kind()
        )),
    }
}

pub(super) fn missing() -> DriverStatus {
    DriverStatus::Missing(format!(
        "using remote devices needs the free usbip-win2 driver, which is not installed or not \
         running. Install version {MINIMUM_VERSION} or later from {RELEASES_URL}, and restart \
         Windows"
    ))
}

impl From<DriverStatus> for UsbIpError {
    fn from(status: DriverStatus) -> Self {
        match status {
            DriverStatus::AccessDenied(message) => {
                std::io::Error::new(std::io::ErrorKind::PermissionDenied, message).into()
            },
            DriverStatus::Missing(m) | DriverStatus::Incompatible(m) => {
                ErrorKind::NotSupported(m).into()
            },
            DriverStatus::Ready => ErrorKind::NotSupported("the driver is ready".into()).into(),
        }
    }
}

#[cfg(test)]
#[path = "vhci_windows_tests.rs"]
mod tests;
