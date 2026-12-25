//! Attaching with a driver that connects by itself, as on Windows.
//!
//! Without pairing, the driver talks to the server directly and nothing passes
//! through this process. An authenticated connection has to be made here, so the
//! driver is sent to a [`LoopbackRelay`] instead.

use std::sync::Arc;

use tokio::io::BufReader;
use tokio::task::spawn_blocking;
use tracing::{info, warn};

use usbip_core::address::ServerAddr;
use usbip_core::error::{ErrorCategory, ErrorKind, UsbIpError, UsbIpResult};
use usbip_core::protocol::UsbIpDeviceEntry;
use usbip_core::secure::{WireReader, WireWriter};

use crate::attachment::{AbortOnDrop, Attachment};
use crate::client::ClientConfig;
use crate::connection::{Connection, Wire};
use crate::loopback_relay::LoopbackRelay;
use crate::vhci::{RemoteDevice, VhciBackend};

/// Import a device and attach it.
///
/// Cancel safe: if the future is dropped the device is detached again.
pub(crate) async fn attach(
    vhci: Arc<dyn VhciBackend>,
    addr: &ServerAddr,
    busid: &str,
    config: &ClientConfig,
) -> UsbIpResult<(UsbIpDeviceEntry, Attachment)> {
    let mut connection = Connection::open(addr, config).await?;
    let (entry, device, relay) = if connection.is_authenticated() {
        let (entry, wire) = connection.import(busid).await?;
        let relay = LoopbackRelay::bind(&entry).await?;
        let device = relay.address().clone();
        let relay = tokio::spawn(async move {
            let (from_server, to_server) = match wire {
                Wire::Secure(tunnel) => {
                    let (reader, writer) = *tunnel;
                    (WireReader::Secure(Box::new(reader)), WireWriter::Secure(Box::new(writer)))
                },
                Wire::Plain(stream) => {
                    let (read, write) = stream.into_split();
                    (WireReader::Plain(BufReader::new(read)), WireWriter::Plain(write))
                },
            };
            if let Err(e) = relay.run(from_server, to_server).await {
                warn!("connection failed: {e}");
            }
        });
        (entry, device, Some(relay))
    } else {
        // The driver gets the address that works, so it need not look up names.
        let server = connection.peer_addr()?;
        // The driver does not tell much about the device, and is slow to notice
        // that a server is unreachable.
        let entry = find(connection.list_devices().await?, busid)?;
        let device = RemoteDevice {
            // With the interface of a link-local address.
            host: ServerAddr::from(server).host().to_string(),
            port: server.port(),
            busid: busid.into(),
        };
        (entry, device, None)
    };

    let attach_entry = entry.clone();
    // The attachment is built on the blocking thread, so it exists, and is
    // dropped, even if nobody waits for the result any more.
    let attached = spawn_blocking(move || {
        let mut relay = AbortOnDrop(relay);
        let port = vhci.attach_remote(&device, &attach_entry)?;
        Ok::<_, UsbIpError>(Attachment { vhci, port, relay: relay.0.take() })
    });
    let attachment = attached.await.map_err(std::io::Error::other)??;
    info!(%busid, port = attachment.port.port, "device attached");
    Ok((entry, attachment))
}

fn find(devices: Vec<UsbIpDeviceEntry>, busid: &str) -> UsbIpResult<UsbIpDeviceEntry> {
    devices.into_iter().find(|d| d.busid_str() == busid).ok_or_else(|| {
        // Some servers leave out devices in use, which right after a lost
        // connection may be our own previous session. Worth another try.
        UsbIpError::new(
            ErrorKind::DeviceNotFound(format!(
                "{busid} (the server does not offer it; it may be unplugged or in use)"
            )),
            ErrorCategory::Transient,
        )
    })
}
