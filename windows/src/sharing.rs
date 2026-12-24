//! Runs the USB/IP server for the GUI and the Windows service.

use std::sync::{Arc, Mutex, PoisonError};

use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use usbip_core::error::UsbIpResult;
use usbip_core::keyring::Keyring;
use usbip_server::{Server, ServerConfig};

/// A server that can be started and stopped.
pub struct Sharing {
    runtime: Handle,
    running: Option<Running>,
    failure: Arc<Mutex<Option<String>>>,
}

struct Running {
    server: Arc<Server>,
    task: JoinHandle<()>,
}

impl Sharing {
    pub fn new(runtime: Handle) -> Self {
        Self { runtime, running: None, failure: Arc::default() }
    }

    pub fn start(&mut self, config: ServerConfig) -> UsbIpResult<()> {
        if self.is_running() {
            return Ok(());
        }
        *self.failure() = None;
        let server = Arc::new(self.runtime.block_on(Server::new(config))?);
        let task = self.runtime.spawn({
            let server = server.clone();
            let failure = self.failure.clone();
            async move {
                if let Err(e) = server.run().await {
                    tracing::error!("sharing failed: {e}");
                    *failure.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(e.kind().to_string());
                }
            }
        });
        self.running = Some(Running { server, task });
        Ok(())
    }

    pub fn is_running(&self) -> bool {
        self.running.as_ref().is_some_and(|r| !r.task.is_finished())
    }

    /// The keys of the running server.
    pub fn keyring(&self) -> Option<&Keyring> {
        self.running.as_ref().filter(|_| self.is_running())?.server.keyring()
    }

    /// Port, and the number of devices in use by others, while running.
    pub fn status(&self) -> Option<(u16, usize)> {
        let running = self.running.as_ref().filter(|_| self.is_running())?;
        Some((running.server.config.port, running.server.exports.len()))
    }

    /// Why the server ended by itself.
    pub fn last_failure(&self) -> Option<String> {
        self.failure().clone()
    }

    /// Stop and wait until all devices are given back to Windows.
    pub fn stop(&mut self) {
        if let Some(Running { server, task }) = self.running.take() {
            server.shutdown();
            let _ = self.runtime.block_on(task);
        }
    }

    fn failure(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.failure.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Sharing {
    fn drop(&mut self) {
        self.stop();
    }
}
