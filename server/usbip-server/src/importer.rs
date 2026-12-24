//! Imports devices from other servers on behalf of the REST API.

use std::sync::Arc;

use crate::api::RemoteImporter;

/// Build the platform's `RemoteImporter`.
///
/// Importing needs the `vhci_hcd` kernel driver, so it is Linux-only for now.
/// The driver is looked up on the first import, not here.
pub fn build_remote_importer() -> Arc<dyn RemoteImporter + Send + Sync> {
    #[cfg(target_os = "linux")]
    return Arc::new(vhci::VhciImporter::default());
    #[cfg(not(target_os = "linux"))]
    return Arc::new(unsupported::UnsupportedImporter);
}

#[cfg(target_os = "linux")]
mod vhci {
    use std::collections::HashMap;
    use std::net::ToSocketAddrs;
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use usbip_client::{Client, ClientConfig, ImportedDevice};
    use usbip_core::error::{ErrorKind, UsbIpError, UsbIpResult};
    use usbip_core::protocol::UsbIpDeviceEntry;

    use crate::api::RemoteImporter;

    /// `RemoteImporter` backed by `usbip_client::Client`.
    #[derive(Default)]
    pub struct VhciImporter {
        devices: Mutex<HashMap<String, ImportedDevice>>,
    }

    impl VhciImporter {
        fn devices(&self) -> MutexGuard<'_, HashMap<String, ImportedDevice>> {
            self.devices.lock().unwrap_or_else(PoisonError::into_inner)
        }
    }

    /// Both methods must run on a blocking thread of a tokio runtime.
    impl RemoteImporter for VhciImporter {
        fn import(&self, host: &str, port: u16, busid: &str) -> UsbIpResult<UsbIpDeviceEntry> {
            let addr = (host, port).to_socket_addrs()?.next().ok_or_else(|| {
                UsbIpError::from(ErrorKind::InvalidMessage(format!("{host} has no address")))
            })?;
            // An import that ended by itself may be replaced.
            if self.devices().get(busid).is_some_and(|d| !d.is_closed()) {
                return Err(ErrorKind::DeviceBusy(format!("{busid} is already imported")).into());
            }
            let client = Client::new(ClientConfig::default())?;
            let device =
                tokio::runtime::Handle::current().block_on(client.import_device(addr, busid))?;
            let entry = device.device_entry.clone();
            self.devices().insert(busid.to_string(), device);
            Ok(entry)
        }

        fn abort(&self, busid: &str) {
            let device = self.devices().remove(busid);
            if let Some(device) = device {
                tokio::runtime::Handle::current().block_on(device.detach());
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod unsupported {
    use usbip_core::error::{ErrorKind, UsbIpError, UsbIpResult};
    use usbip_core::protocol::UsbIpDeviceEntry;

    use crate::api::RemoteImporter;

    pub struct UnsupportedImporter;

    impl RemoteImporter for UnsupportedImporter {
        fn import(&self, _host: &str, _port: u16, _busid: &str) -> UsbIpResult<UsbIpDeviceEntry> {
            Err(UsbIpError::from(ErrorKind::NotSupported(
                "importing through the REST API needs Linux with the vhci-hcd driver".into(),
            )))
        }
        fn abort(&self, _busid: &str) {}
    }
}
