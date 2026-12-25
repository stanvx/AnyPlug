//! Registry of devices currently in use by a remote client.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::futures::Notified;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use usbip_core::keyring::PublicKey;
use usbip_core::protocol::UsbIpDeviceEntry;

use crate::metrics;

/// One exported device.
#[derive(Debug, Clone)]
pub struct Export {
    pub peer: SocketAddr,
    pub entry: UsbIpDeviceEntry,
    /// The paired client that uses it; none if clients need not be paired.
    pub client: Option<PublicKey>,
    /// Cancelling this ends the session.
    cancel: CancellationToken,
}

/// Maps busids to their active export. A device is exported to one client at a
/// time.
#[derive(Debug, Default)]
pub struct ExportRegistry {
    exports: Mutex<HashMap<String, Export>>,
    released: Notify,
}

impl ExportRegistry {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Reserve a device for `peer`. Returns `None` if it is already in use.
    ///
    /// The reservation lasts until the guard is dropped, whichever way the
    /// import or session ends.
    pub fn reserve(
        self: &Arc<Self>,
        peer: SocketAddr,
        entry: UsbIpDeviceEntry,
        cancel: CancellationToken,
    ) -> Option<ExportGuard> {
        self.reserve_for(peer, None, entry, cancel)
    }

    /// Like [`Self::reserve`], for a paired client.
    pub fn reserve_for(
        self: &Arc<Self>,
        peer: SocketAddr,
        client: Option<PublicKey>,
        entry: UsbIpDeviceEntry,
        cancel: CancellationToken,
    ) -> Option<ExportGuard> {
        let busid = entry.busid_str().to_string();
        let mut exports = self.lock();
        if exports.contains_key(&busid) {
            return None;
        }
        exports.insert(busid.clone(), Export { peer, entry, client, cancel });
        metrics::DEVICES_EXPORTED.set(exports.len() as i64);
        Some(ExportGuard { registry: self.clone(), busid })
    }

    /// Completes when a device becomes available after this call, whether or
    /// not the future was polled by then.
    pub fn released(&self) -> Notified<'_> {
        self.released.notified()
    }

    pub fn get(&self, busid: &str) -> Option<Export> {
        self.lock().get(busid).cloned()
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// End the session using `busid`. Returns the export that was ended.
    ///
    /// The device becomes available again once the session has released it.
    pub fn end_session(&self, busid: &str) -> Option<Export> {
        let export = self.get(busid)?;
        export.cancel.cancel();
        Some(export)
    }

    /// End the sessions of paired clients that `may_use` no longer accepts,
    /// and return them.
    pub fn end_disallowed(
        &self,
        may_use: impl Fn(&PublicKey, &UsbIpDeviceEntry) -> bool,
    ) -> Vec<Export> {
        let revoked: Vec<_> = self
            .lock()
            .values()
            .filter(|e| {
                !e.cancel.is_cancelled() && e.client.is_some_and(|key| !may_use(&key, &e.entry))
            })
            .cloned()
            .collect();
        revoked.iter().for_each(|export| export.cancel.cancel());
        revoked
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Export>> {
        self.exports.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Holds a reservation in an [`ExportRegistry`].
#[derive(Debug)]
#[must_use = "dropping the guard makes the device available again"]
pub struct ExportGuard {
    registry: Arc<ExportRegistry>,
    busid: String,
}

impl Drop for ExportGuard {
    fn drop(&mut self) {
        let mut exports = self.registry.lock();
        exports.remove(&self.busid);
        metrics::DEVICES_EXPORTED.set(exports.len() as i64);
        drop(exports);
        self.registry.released.notify_waiters();
    }
}
