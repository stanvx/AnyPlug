//! Lets a driver that connects by itself use an existing server connection.
//!
//! Listens on a loopback port, plays the server for the import request, and
//! then relays between the driver and the real server.
//!
//! Other local processes can connect to that port too, before the driver does.
//! So the device is offered under a random busid that only the driver is told,
//! and a connection that does not ask for it is dropped. The first one that
//! does closes the port.

use std::net::Ipv4Addr;
use std::time::Duration;

use rand::rngs::OsRng;
use rand::RngCore;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tracing::warn;
use usbip_core::error::{ErrorKind, UsbIpResult};
use usbip_core::protocol::{encode_import_reply, encode_import_request, UsbIpDeviceEntry};
use usbip_core::secure::WireWriter;

use crate::vhci::RemoteDevice;

/// Time for the driver to connect and ask for the device.
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(15);
/// Connections that may be waiting to send their request at the same time.
///
/// The driver sends its request at once. Whoever connects without doing so only
/// occupies one of these for [`REQUEST_TIMEOUT`].
const MAX_PENDING: usize = 256;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(1);
const BUFFER_SIZE: usize = 64 * 1024;

pub(crate) struct LoopbackRelay {
    listener: TcpListener,
    address: RemoteDevice,
    /// The import request of the driver, byte for byte.
    request: Vec<u8>,
    reply: Vec<u8>,
}

impl LoopbackRelay {
    /// Listen for the driver, to offer it the device described by `entry`.
    pub(crate) async fn bind(entry: &UsbIpDeviceEntry) -> UsbIpResult<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let busid = secret_busid();
        // The driver insists on getting the busid it asked for.
        let mut entry = entry.clone();
        entry.set_busid(&busid);
        Ok(Self {
            listener,
            request: encode_import_request(&busid)?,
            reply: encode_import_reply(&entry),
            address: RemoteDevice { host: Ipv4Addr::LOCALHOST.to_string(), port, busid },
        })
    }

    /// What the driver has to be told.
    pub(crate) fn address(&self) -> &RemoteDevice {
        &self.address
    }

    /// Wait for the driver, then relay until either side ends the connection.
    pub(crate) async fn run<R, W>(self, from_server: R, to_server: WireWriter<W>) -> UsbIpResult<()>
    where
        R: AsyncRead + Unpin,
        W: tokio::io::AsyncWrite + Unpin,
    {
        let Self { listener, request, reply, .. } = self;
        let mut driver = tokio::time::timeout(ACCEPT_TIMEOUT, accept(&listener, &request))
            .await
            .map_err(|_| ErrorKind::Timeout)??;
        drop(listener);
        driver.write_all(&reply).await?;
        let (from_driver, to_driver) = driver.into_split();
        relay(from_driver, to_driver, from_server, to_server).await
    }
}

/// 31 characters, the most a busid can have, with 124 random bits.
fn secret_busid() -> String {
    let mut random = [0u8; 16];
    OsRng.fill_bytes(&mut random);
    let mut busid = format!("{:032x}", u128::from_ne_bytes(random));
    busid.pop();
    busid
}

/// Accept connections until one sends exactly `request`.
async fn accept(listener: &TcpListener, request: &[u8]) -> UsbIpResult<TcpStream> {
    let mut pending = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if pending.len() < MAX_PENDING => {
                let stream = match accepted {
                    Ok((stream, _)) => stream,
                    // Such as a connection that was reset meanwhile.
                    Err(e) => {
                        warn!("accepting a local connection failed: {e}");
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        continue;
                    },
                };
                let request = request.to_vec();
                pending.spawn(async move { check_request(stream, &request).await });
            },
            Some(checked) = pending.join_next() => match checked {
                Ok(Some(stream)) => return Ok(stream),
                _ => warn!("another local process connected to the relay, ignoring it"),
            },
        }
    }
}

async fn check_request(mut stream: TcpStream, expected: &[u8]) -> Option<TcpStream> {
    stream.set_nodelay(true).ok()?;
    let mut request = vec![0u8; expected.len()];
    let read = stream.read_exact(&mut request);
    tokio::time::timeout(REQUEST_TIMEOUT, read).await.ok()?.ok()?;
    // Compared without an early exit, although timing it over a new connection
    // per guess would hardly be practical.
    let difference = request.iter().zip(expected).fold(0, |acc, (a, b)| acc | (a ^ b));
    (difference == 0).then_some(stream)
}

/// Returning closes both connections, which each side takes as the end of the
/// session.
async fn relay<R, W>(
    mut from_driver: OwnedReadHalf,
    mut to_driver: OwnedWriteHalf,
    mut from_server: R,
    mut to_server: WireWriter<W>,
) -> UsbIpResult<()>
where
    R: AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let outgoing = async {
        let mut buf = vec![0u8; BUFFER_SIZE];
        loop {
            match from_driver.read(&mut buf).await? {
                0 => return Ok(()),
                n => to_server.write_all(&buf[..n]).await?,
            }
        }
    };
    let incoming = async {
        let mut buf = vec![0u8; BUFFER_SIZE];
        loop {
            match from_server.read(&mut buf).await? {
                0 => return Ok(()),
                n => to_driver.write_all(&buf[..n]).await?,
            }
        }
    };
    tokio::select! {
        result = outgoing => result,
        result = incoming => result,
    }
}

#[cfg(test)]
#[path = "loopback_relay_tests.rs"]
mod tests;
