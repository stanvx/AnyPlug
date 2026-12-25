//! Device lookup on top of a [`UsbBackend`].
//!
//! Every path that names a device (device list, import, REST API, mDNS) goes
//! through [`UsbDeviceManager`], so they agree on busids and on which devices
//! the allowlist lets out.

use std::sync::Arc;

use usbip_core::error::UsbIpResult;
use usbip_core::protocol::{ExportedDevice, UsbIpDeviceEntry};

#[cfg(feature = "desktop")]
use crate::api::DeviceLister;
use crate::hotplug::HotplugSource;
#[cfg(feature = "desktop")]
use crate::libusb_backend::LibusbBackend;
use crate::usb_backend::{UsbBackend, UsbSession};

/// Manages USB devices for the server, delegating to a backend.
pub struct UsbDeviceManager {
    backend: Box<dyn UsbBackend>,
    /// VID:PID pairs that may be exported. Empty means all.
    allowed: Vec<(u16, u16)>,
}

impl UsbDeviceManager {
    /// Create with the default backend (libusb).
    #[cfg(feature = "desktop")]
    pub fn new() -> UsbIpResult<Self> {
        Ok(Self::with_backend(Box::new(LibusbBackend::new()?)))
    }

    /// Create with a specific backend.
    pub fn with_backend(backend: Box<dyn UsbBackend>) -> Self {
        Self { backend, allowed: Vec::new() }
    }

    /// Restrict the manager to these VID:PID pairs. An empty list allows all.
    pub fn with_allowlist(mut self, allowed: Vec<(u16, u16)>) -> Self {
        self.allowed = allowed;
        self
    }

    /// Exportable devices with their interface records.
    pub fn exportable(&self) -> Vec<ExportedDevice> {
        let mut devices = self.backend.list_devices();
        devices.retain(|d| self.is_allowed(&d.entry));
        devices
    }

    /// Records of all exportable devices.
    pub fn list_devices(&self) -> Vec<UsbIpDeviceEntry> {
        self.exportable().into_iter().map(|d| d.entry).collect()
    }

    /// Look up an exportable device. A device hidden by the allowlist is
    /// reported the same way as one that does not exist.
    pub fn get_device_entry(&self, busid: &str) -> Option<UsbIpDeviceEntry> {
        self.find(busid).map(|d| d.entry)
    }

    /// Like [`Self::get_device_entry`], with the interface records.
    pub fn find(&self, busid: &str) -> Option<ExportedDevice> {
        self.exportable().into_iter().find(|d| d.entry.busid_str() == busid)
    }

    /// Open a device that [`Self::get_device_entry`] returned.
    pub fn open(&self, busid: &str) -> UsbIpResult<Arc<dyn UsbSession>> {
        self.backend.open(busid)
    }

    pub fn hotplug_source(&self) -> Option<Box<dyn HotplugSource>> {
        self.backend.hotplug_source()
    }

    fn is_allowed(&self, entry: &UsbIpDeviceEntry) -> bool {
        self.allowed.is_empty() || self.allowed.contains(&(entry.vid(), entry.pid()))
    }
}

#[cfg(feature = "desktop")]
impl DeviceLister for UsbDeviceManager {
    fn list_devices(&self) -> Vec<UsbIpDeviceEntry> {
        self.list_devices()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb_backend::{make_test_entry, FakeBackend};

    fn manager(allowed: &[(u16, u16)]) -> UsbDeviceManager {
        UsbDeviceManager::with_backend(Box::new(FakeBackend::new(vec![
            make_test_entry("1-1", 0x046d, 0xc261),
            make_test_entry("1-1.4", 0x8087, 0x0024),
        ])))
        .with_allowlist(allowed.to_vec())
    }

    #[test]
    fn empty_allowlist_exports_everything() {
        assert_eq!(manager(&[]).list_devices().len(), 2);
    }

    #[test]
    fn allowlist_applies_to_listing_and_lookup() {
        let mgr = manager(&[(0x046d, 0xc261)]);
        assert_eq!(mgr.list_devices().len(), 1);
        assert!(mgr.get_device_entry("1-1").is_some());
        assert!(mgr.get_device_entry("1-1.4").is_none());
    }

    #[test]
    fn lookup_matches_the_whole_busid() {
        let mgr = manager(&[]);
        assert_eq!(mgr.get_device_entry("1-1.4").unwrap().vid(), 0x8087);
        assert_eq!(mgr.get_device_entry("1-1").unwrap().vid(), 0x046d);
        assert!(mgr.get_device_entry("1").is_none());
    }
}
