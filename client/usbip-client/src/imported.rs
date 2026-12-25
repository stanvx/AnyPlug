//! Keeps a device imported: watches the attachment and reconnects.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::{error, info, warn};

use usbip_core::address::ServerAddr;
use usbip_core::error::{ErrorKind, UsbIpError, UsbIpResult};
use usbip_core::protocol::UsbIpDeviceEntry;

use crate::attachment::Attachment;
use crate::client::ClientConfig;
use crate::reconnect::{decide_reconnect, ReconnectDecision, ReconnectState};
use crate::vhci::VhciBackend;

/// A session shorter than this does not reset the reconnect backoff, so a
/// server that accepts and immediately drops us is not hammered.
const STABLE_SESSION: Duration = Duration::from_secs(5);

/// Where an import currently stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportStatus {
    Connecting,
    Attached,
    /// Not attached; the next attempt follows after a delay.
    Retrying(String),
    /// Detached for good. Holds the reason unless that was requested.
    Stopped(Option<String>),
}

/// Handle for an imported device. Dropping it detaches the device in the
/// background; use [`Self::detach`] to wait for that.
#[derive(Debug)]
pub struct ImportedDevice {
    pub busid: String,
    pub device_entry: UsbIpDeviceEntry,
    monitor: Monitor,
}

impl ImportedDevice {
    pub(crate) fn new(busid: String, device_entry: UsbIpDeviceEntry, monitor: Monitor) -> Self {
        Self { busid, device_entry, monitor }
    }

    pub fn status(&self) -> ImportStatus {
        self.monitor.status()
    }

    /// Whether the device is detached for good.
    pub fn is_closed(&self) -> bool {
        matches!(self.status(), ImportStatus::Stopped(_))
    }

    /// Detach the device and wait until it is gone.
    pub async fn detach(self) {
        self.monitor.stop().await;
    }

    /// Wait until the device is detached for good: the connection is lost and
    /// reconnecting is disabled or has failed.
    pub async fn wait_closed(&mut self) -> UsbIpResult<()> {
        match self.monitor.wait_for(|s| matches!(s, ImportStatus::Stopped(_))).await {
            ImportStatus::Stopped(Some(reason)) => Err(UsbIpError::from(ErrorKind::Io(
                std::io::Error::new(std::io::ErrorKind::ConnectionAborted, reason),
            ))),
            _ => Ok(()),
        }
    }
}

/// When to try again after an import failed or ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Retry {
    Never,
    /// Only after errors that are likely to go away.
    Transient,
    /// After any error, such as a device that is currently unplugged.
    #[cfg(unix)]
    Always,
}

/// Everything needed to import one device again.
pub(crate) struct Target {
    pub vhci: Arc<dyn VhciBackend>,
    pub config: ClientConfig,
    pub addr: ServerAddr,
    pub busid: String,
    pub retry: Retry,
}

/// Controls the background task that keeps a device imported.
#[derive(Debug)]
pub(crate) struct Monitor {
    status: watch::Receiver<ImportStatus>,
    cancel: DropGuard,
    task: JoinHandle<()>,
}

impl Monitor {
    /// Start watching `current`, or start by importing if there is none.
    pub(crate) fn spawn(target: Target, current: Option<Attachment>) -> Self {
        let cancel = CancellationToken::new();
        let (tx, status) = watch::channel(match current {
            Some(_) => ImportStatus::Attached,
            None => ImportStatus::Connecting,
        });
        let token = cancel.clone();
        let task = tokio::spawn(async move {
            let result = keep_imported(&target, current, &token, &tx).await;
            if let Err(e) = &result {
                error!(busid = %target.busid, server = %target.addr, "import ended: {e}");
            }
            tx.send_replace(ImportStatus::Stopped(result.err().map(|e| e.kind().to_string())));
        });
        Self { status, cancel: cancel.drop_guard(), task }
    }

    pub(crate) fn status(&self) -> ImportStatus {
        self.status.borrow().clone()
    }

    #[cfg(unix)]
    pub(crate) fn watch(&self) -> watch::Receiver<ImportStatus> {
        self.status.clone()
    }

    pub(crate) async fn wait_for(
        &mut self,
        condition: impl FnMut(&ImportStatus) -> bool,
    ) -> ImportStatus {
        match self.status.wait_for(condition).await {
            Ok(status) => status.clone(),
            Err(_) => ImportStatus::Stopped(Some("the import task failed".into())),
        }
    }

    pub(crate) async fn stop(self) {
        drop(self.cancel);
        let _ = self.task.await;
    }
}

async fn keep_imported(
    target: &Target,
    mut current: Option<Attachment>,
    cancel: &CancellationToken,
    status: &watch::Sender<ImportStatus>,
) -> UsbIpResult<()> {
    let mut backoff = ReconnectState::Active;
    loop {
        let failure = match current.take() {
            Some(mut attachment) => {
                status.send_replace(ImportStatus::Attached);
                let since = Instant::now();
                let cancelled = tokio::select! {
                    _ = cancel.cancelled() => true,
                    _ = attachment.closed() => false,
                };
                attachment.detach().await;
                if cancelled {
                    return Ok(());
                }
                if since.elapsed() >= STABLE_SESSION {
                    backoff = ReconnectState::Active;
                }
                UsbIpError::from(ErrorKind::ConnectionClosed)
            },
            None => {
                status.send_replace(ImportStatus::Connecting);
                let attempt = Attachment::create(
                    target.vhci.clone(),
                    &target.addr,
                    &target.busid,
                    &target.config,
                );
                tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    attempt = attempt => match attempt {
                        Ok((_, attachment)) => {
                            current = Some(attachment);
                            continue;
                        },
                        Err(e) => e,
                    },
                }
            },
        };

        let reason = failure.kind().to_string();
        let judged = match target.retry {
            Retry::Never => return Err(failure),
            Retry::Transient => Err(failure),
            #[cfg(unix)]
            Retry::Always => Err(UsbIpError::from(ErrorKind::ConnectionClosed)),
        };
        let delay = match decide_reconnect(&judged, &mut backoff, &target.config.reconnect) {
            ReconnectDecision::RetryAfter(delay) => delay,
            ReconnectDecision::Stop => return judged,
        };
        warn!(
            busid = %target.busid,
            server = %target.addr,
            delay_ms = delay.as_millis() as u64,
            "not attached ({reason}), retrying"
        );
        status.send_replace(ImportStatus::Retrying(reason));
        tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            _ = tokio::time::sleep(delay) => {},
        }
        info!(busid = %target.busid, server = %target.addr, "reconnecting");
    }
}
