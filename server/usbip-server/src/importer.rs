//! Imports devices from other servers on behalf of the REST API.

use std::path::PathBuf;
use std::sync::Arc;

use crate::api::RemoteImporter;

/// Build the platform's `RemoteImporter`.
///
/// Importing needs the `vhci_hcd` kernel driver, so it is Linux-only for now.
/// The driver is looked up on the first import, not here. `state_dir` has the
/// keys of paired servers.
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
pub fn build_remote_importer(state_dir: Option<PathBuf>) -> Arc<dyn RemoteImporter + Send + Sync> {
    #[cfg(target_os = "linux")]
    return Arc::new(vhci::VhciImporter::new(state_dir));
    #[cfg(not(target_os = "linux"))]
    return Arc::new(unsupported::UnsupportedImporter);
}

#[cfg(target_os = "linux")]
mod vhci {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use usbip_client::{Client, ClientConfig, ImportedDevice};
    use usbip_core::address::ServerAddr;
    use usbip_core::error::{ErrorKind, UsbIpResult};
    use usbip_core::protocol::UsbIpDeviceEntry;

    use crate::api::RemoteImporter;

    /// `RemoteImporter` backed by `usbip_client::Client`.
    pub struct VhciImporter {
        state_dir: Option<PathBuf>,
        devices: Mutex<HashMap<String, ImportedDevice>>,
    }

    impl VhciImporter {
        pub fn new(state_dir: Option<PathBuf>) -> Self {
            Self { state_dir, devices: Mutex::default() }
        }

        fn devices(&self) -> MutexGuard<'_, HashMap<String, ImportedDevice>> {
            self.devices.lock().unwrap_or_else(PoisonError::into_inner)
        }
    }

    /// Both methods must run on a blocking thread of a tokio runtime.
    impl RemoteImporter for VhciImporter {
        fn import(&self, host: &str, port: u16, busid: &str) -> UsbIpResult<UsbIpDeviceEntry> {
            let addr = ServerAddr::new(host, port);
            // An import that ended by itself may be replaced.
            if self.devices().get(busid).is_some_and(|d| !d.is_closed()) {
                return Err(ErrorKind::DeviceBusy(format!("{busid} is already imported")).into());
            }
            let client = Client::new(ClientConfig {
                state_dir: self.state_dir.clone(),
                ..ClientConfig::default()
            })?;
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
