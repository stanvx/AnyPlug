//! The seam between the USB/IP protocol and the USB stack that owns a device.
//!
//! A [`UsbBackend`] enumerates devices and opens them. An open device is a
//! [`UsbSession`]: URBs are submitted without waiting and completed later, in
//! any order, from any thread. Nothing in this interface blocks on a transfer,
//! so an idle interrupt endpoint cannot hold up the rest of the device.

use std::sync::Arc;

use usbip_core::error::{UsbIpError, UsbIpResult};
use usbip_core::protocol::{ExportedDevice, UsbIpDeviceEntry, U16BE, U32BE};
use usbip_core::urb::{CmdSubmit, IsoPacket, ESHUTDOWN};
use usbip_core::ErrorKind;
#[cfg(feature = "desktop")]
use usbip_core::UsbErrorCode;

use crate::hotplug::HotplugSource;

pub use crate::fake_backend::{FakeBackend, FakeDevice};

/// Enumerates and opens USB devices.
pub trait UsbBackend: Send + Sync {
    /// Devices that can be exported, with their interface records.
    fn list_devices(&self) -> Vec<ExportedDevice>;

    /// Take exclusive ownership of a device.
    ///
    /// May block. Dropping the session gives the device back; on error nothing
    /// may stay claimed.
    fn open(&self, busid: &str) -> UsbIpResult<Arc<dyn UsbSession>>;

    /// Source of attach and detach events, if the backend has one.
    fn hotplug_source(&self) -> Option<Box<dyn HotplugSource>> {
        None
    }
}

/// An open device.
pub trait UsbSession: Send + Sync {
    /// Start a transfer. Must not block on the transfer itself.
    ///
    /// Every failure, including failure to start, is reported through `done`.
    fn submit(&self, urb: Urb, done: Completion);

    /// Ask for a pending URB to be cancelled.
    ///
    /// The URB still completes through its [`Completion`], normally with
    /// `ECONNRESET`, or with its real result if it finished first. Unknown
    /// sequence numbers are ignored.
    fn cancel(&self, seqnum: u32);

    /// Cancel everything, wait for it, and give the device back. May block.
    /// Later calls do nothing and later submissions fail.
    fn close(&self);
}

/// A transfer to perform.
#[derive(Debug, Clone)]
pub struct Urb {
    pub cmd: CmdSubmit,
    /// Data for OUT transfers.
    pub data: Vec<u8>,
    /// Packet layout for isochronous transfers, empty otherwise.
    pub iso: Vec<IsoPacket>,
}

/// Result of a transfer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UrbCompletion {
    /// Zero or a negated Linux errno.
    pub status: i32,
    pub actual_length: u32,
    /// Received data for IN transfers; packets are concatenated for isoch.
    pub data: Vec<u8>,
    pub iso: Vec<IsoPacket>,
}

impl UrbCompletion {
    /// A completion that transferred nothing.
    pub fn error(status: i32) -> Self {
        Self { status, ..Self::default() }
    }
}

type CompletionFn = Box<dyn FnOnce(UrbCompletion) + Send>;

/// Delivers the result of one URB, exactly once.
///
/// If a backend drops it unused the URB completes with `ESHUTDOWN`, so a
/// backend bug cannot leave the remote kernel waiting forever.
///
/// The callback runs on the backend's event thread. It must not block and must
/// not own the [`UsbSession`] it belongs to.
pub struct Completion(Option<CompletionFn>);

impl Completion {
    pub fn new(callback: impl FnOnce(UrbCompletion) + Send + 'static) -> Self {
        Self(Some(Box::new(callback)))
    }

    pub fn complete(mut self, result: UrbCompletion) {
        if let Some(callback) = self.0.take() {
            callback(result);
        }
    }
}

impl Drop for Completion {
    fn drop(&mut self) {
        if let Some(callback) = self.0.take() {
            callback(UrbCompletion::error(ESHUTDOWN));
        }
    }
}

#[cfg(feature = "desktop")]
/// Map a libusb (rusb) error onto the platform-neutral [`UsbErrorCode`].
pub(crate) fn usb_error_code(e: rusb::Error) -> UsbErrorCode {
    match e {
        rusb::Error::Io => UsbErrorCode::Io,
        rusb::Error::InvalidParam => UsbErrorCode::InvalidParam,
        rusb::Error::Access => UsbErrorCode::Access,
        rusb::Error::NoDevice => UsbErrorCode::NoDevice,
        rusb::Error::NotFound => UsbErrorCode::NotFound,
        rusb::Error::Busy => UsbErrorCode::Busy,
        rusb::Error::Timeout => UsbErrorCode::Timeout,
        rusb::Error::Overflow => UsbErrorCode::Overflow,
        rusb::Error::Pipe => UsbErrorCode::Pipe,
        rusb::Error::Interrupted => UsbErrorCode::Interrupted,
        rusb::Error::NoMem => UsbErrorCode::NoMem,
        rusb::Error::NotSupported => UsbErrorCode::NotSupported,
        rusb::Error::BadDescriptor => UsbErrorCode::BadDescriptor,
        _ => UsbErrorCode::Other,
    }
}

#[cfg(all(feature = "desktop", any(target_os = "linux", target_os = "macos")))]
pub(crate) fn is_root() -> bool {
    // SAFETY: takes no arguments and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(feature = "desktop")]
pub(crate) fn map_usb_err(e: rusb::Error) -> UsbIpError {
    UsbIpError::from(usb_error_code(e))
}

pub(crate) fn device_not_found(busid: &str) -> UsbIpError {
    UsbIpError::from(ErrorKind::DeviceNotFound(busid.into()))
}

/// Build a high-speed device record for tests and `--fake-devices`.
pub fn make_test_entry(busid: &str, vid: u16, pid: u16) -> UsbIpDeviceEntry {
    let mut entry = UsbIpDeviceEntry {
        path: [0u8; 256],
        busid: [0u8; 32],
        busnum: U32BE::new(1),
        devnum: U32BE::new(1),
        speed: U32BE::new(3),
        id_vendor: U16BE::new(vid),
        id_product: U16BE::new(pid),
        bcd_device: U16BE::new(0x0100),
        b_device_class: 0,
        b_device_sub_class: 0,
        b_device_protocol: 0,
        b_configuration_value: 1,
        b_num_configurations: 1,
        b_num_interfaces: 1,
    };
    entry.set_busid(busid);
    entry.set_path(&format!("/sys/bus/usb/devices/{busid}"));
    entry
}
