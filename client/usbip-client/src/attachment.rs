//! One import: a server connection attached to a virtual USB port.

use std::sync::Arc;
use std::time::Duration;

use tokio::task::{spawn_blocking, JoinHandle};
use tracing::{info, warn};

use usbip_core::address::ServerAddr;
use usbip_core::error::{UsbIpError, UsbIpResult};
use usbip_core::protocol::UsbIpDeviceEntry;

use crate::client::ClientConfig;
use crate::connection::{Connection, TunnelReader, TunnelWriter};
use crate::vhci::{AttachStream, VhciBackend, VhciPort};

/// How often the driver is asked whether the device is still attached.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// A device attached to a virtual port. Dropping it detaches the device.
pub(crate) struct Attachment {
    pub(crate) vhci: Arc<dyn VhciBackend>,
    pub(crate) port: VhciPort,
    /// Relays between the driver and the encrypted connection, if there is one.
    pub(crate) relay: Option<JoinHandle<()>>,
}

impl Attachment {
    /// Import a device and attach it, over a single connection.
    ///
    /// Cancel safe: if the future is dropped the device is detached again.
    pub(crate) async fn create(
        vhci: Arc<dyn VhciBackend>,
        addr: &ServerAddr,
        busid: &str,
        config: &ClientConfig,
    ) -> UsbIpResult<(UsbIpDeviceEntry, Self)> {
        if vhci.connects_itself() {
            return crate::dialed::attach(vhci, addr, busid, config).await;
        }
        let mut connection = Connection::open(addr, config).await?;
        let entry = connection.import(busid).await?;

        let (stream, relay) = match connection {
            Connection::Plain(stream) => {
                let stream = stream.into_std()?;
                stream.set_nonblocking(false)?;
                (AttachStream::Tcp(stream), None)
            },
            Connection::Secure(tunnel) => {
                let (stream, relay) = start_relay(tunnel.0, tunnel.1)?;
                (stream, Some(relay))
            },
        };
        let attach_entry = entry.clone();
        // The attachment is built on the blocking thread, so it exists, and is
        // dropped, even if nobody waits for the result any more.
        let attached = spawn_blocking(move || {
            let mut relay = AbortOnDrop(relay);
            let port = vhci.attach(stream, &attach_entry)?;
            Ok::<_, UsbIpError>(Self { vhci, port, relay: relay.0.take() })
        });
        let attachment = attached.await.map_err(std::io::Error::other)??;
        info!(%busid, port = attachment.port.port, "device attached");
        Ok((entry, attachment))
    }

    /// Wait until the device is no longer attached, whichever side ended it.
    pub(crate) async fn closed(&mut self) {
        let port = self.port.clone();
        let vhci = self.vhci.clone();
        let poll = async {
            loop {
                tokio::time::sleep(POLL_INTERVAL).await;
                match vhci.is_attached(&port) {
                    Ok(true) => {},
                    Ok(false) => return,
                    Err(e) => {
                        warn!("cannot read the virtual port status: {e}");
                        return;
                    },
                }
            }
        };
        match &mut self.relay {
            Some(relay) => tokio::select! {
                _ = poll => {},
                _ = relay => self.relay = None,
            },
            None => poll.await,
        }
    }

    /// Detach the device and wait until the driver has let go of it.
    pub(crate) async fn detach(self) {
        let _ = spawn_blocking(move || drop(self)).await;
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        if let Err(e) = self.vhci.detach(&self.port) {
            warn!(port = self.port.port, "detach failed: {e}");
        }
        if let Some(relay) = &self.relay {
            relay.abort();
        }
    }
}

pub(crate) struct AbortOnDrop(pub(crate) Option<JoinHandle<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(task) = &self.0 {
            task.abort();
        }
    }
}

/// Connect the encrypted tunnel to a local socket the driver can use.
#[cfg(unix)]
fn start_relay(
    mut from_server: TunnelReader,
    mut to_server: TunnelWriter,
) -> UsbIpResult<(AttachStream, JoinHandle<()>)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const BUFFER_SIZE: usize = 64 * 1024;

    let (driver_end, our_end) = std::os::unix::net::UnixStream::pair()?;
    our_end.set_nonblocking(true)?;
    let (mut from_driver, mut to_driver) = tokio::net::UnixStream::from_std(our_end)?.into_split();

    let relay = tokio::spawn(async move {
        let outgoing = async {
            let mut buf = vec![0u8; BUFFER_SIZE];
            loop {
                let n = from_driver.read(&mut buf).await?;
                if n == 0 {
                    return Ok::<_, UsbIpError>(());
                }
                to_server.write_all(&buf[..n]).await?;
            }
        };
        let incoming = async {
            let mut buf = vec![0u8; BUFFER_SIZE];
            loop {
                let n = from_server.read(&mut buf).await?;
                if n == 0 {
                    return Ok::<_, UsbIpError>(());
                }
                to_driver.write_all(&buf[..n]).await?;
            }
        };
        // Either direction ending closes both sockets, which the driver and
        // the server each take as the end of the session.
        let result = tokio::select! {
            result = outgoing => result,
            result = incoming => result,
        };
        if let Err(e) = result {
            warn!("encrypted connection failed: {e}");
        }
    });
    Ok((AttachStream::Unix(driver_end), relay))
}

#[cfg(not(unix))]
fn start_relay(_: TunnelReader, _: TunnelWriter) -> UsbIpResult<(AttachStream, JoinHandle<()>)> {
    Err(usbip_core::ErrorKind::NotSupported(
        "encrypted imports are not available on this platform yet".into(),
    )
    .into())
}
