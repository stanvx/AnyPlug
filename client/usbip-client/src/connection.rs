//! The operation phase of a client connection: listing and importing devices.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use zerocopy::{FromBytes, IntoBytes};

use usbip_core::address::ServerAddr;
use usbip_core::error::{ErrorCategory, ErrorKind, UsbIpError, UsbIpResult};
use usbip_core::net::configure_tcp;
use usbip_core::protocol::{
    encode_import_request, OpCommon, UsbIpDeviceEntry, UsbIpInterface, OP_REP_DEVLIST,
    OP_REP_IMPORT, OP_REQ_DEVLIST, STATUS_ST_DEV_BUSY, STATUS_ST_NA, STATUS_ST_NODEV,
    STATUS_SUCCESS,
};
use usbip_core::secure::{client_handshake, SecureReader, SecureWriter};
use usbip_core::MAX_DEVICES;

use crate::client::ClientConfig;

/// Time allowed for connecting, and for each exchange after that.
const TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) type TunnelReader = SecureReader<BufReader<OwnedReadHalf>>;
pub(crate) type TunnelWriter = SecureWriter<OwnedWriteHalf>;

/// A connection that has not entered the URB phase yet.
///
/// The plain variant is unbuffered on purpose: the socket is handed to the
/// kernel after the import, so nothing may be read ahead.
pub(crate) enum Connection {
    Plain(TcpStream),
    Secure(Box<(TunnelReader, TunnelWriter)>),
}

impl Connection {
    pub(crate) async fn open(addr: &ServerAddr, config: &ClientConfig) -> UsbIpResult<Self> {
        with_timeout(async {
            let mut stream = addr.connect().await?;
            configure_tcp(&stream, config.tcp_nodelay)?;
            if !config.encrypt {
                return Ok(Self::Plain(stream));
            }
            let keys = client_handshake(&mut stream).await?;
            let (read, write) = stream.into_split();
            Ok(Self::Secure(Box::new(keys.wrap(BufReader::new(read), write))))
        })
        .await
    }

    pub(crate) async fn list_devices(&mut self) -> UsbIpResult<Vec<UsbIpDeviceEntry>> {
        with_timeout(async {
            self.write_all(OpCommon::new(OP_REQ_DEVLIST).as_bytes()).await?;
            check_status(self.read_reply(OP_REP_DEVLIST).await?, "device list")?;

            let count = u32::from_be_bytes(self.read_array().await?);
            if count > MAX_DEVICES {
                return Err(protocol_error(format!("server claims to have {count} devices")));
            }
            let mut devices = Vec::new();
            for _ in 0..count {
                let entry = self.read_entry().await?;
                for _ in 0..entry.b_num_interfaces {
                    self.read_array::<{ UsbIpInterface::SIZE }>().await?;
                }
                devices.push(entry);
            }
            Ok(devices)
        })
        .await
    }

    pub(crate) async fn import(&mut self, busid: &str) -> UsbIpResult<UsbIpDeviceEntry> {
        with_timeout(async {
            self.write_all(&encode_import_request(busid)?).await?;
            check_status(self.read_reply(OP_REP_IMPORT).await?, busid)?;
            let entry = self.read_entry().await?;
            if entry.busid_str() != busid {
                return Err(protocol_error(format!(
                    "asked for device {busid} but got {}",
                    entry.busid_str()
                )));
            }
            Ok(entry)
        })
        .await
    }

    /// Read a reply header and return its status.
    async fn read_reply(&mut self, expected: u16) -> UsbIpResult<u32> {
        let header = OpCommon::read_from_bytes(&self.read_array::<{ OpCommon::SIZE }>().await?)
            .expect("buffer has the exact size");
        if header.code.get() != expected {
            return Err(protocol_error(format!("unexpected reply 0x{:04x}", header.code.get())));
        }
        Ok(header.status.get())
    }

    async fn read_entry(&mut self) -> UsbIpResult<UsbIpDeviceEntry> {
        let record = self.read_array::<{ UsbIpDeviceEntry::SIZE }>().await?;
        Ok(UsbIpDeviceEntry::read_from_bytes(&record).expect("buffer has the exact size"))
    }

    async fn read_array<const N: usize>(&mut self) -> UsbIpResult<[u8; N]> {
        let mut buf = [0u8; N];
        match self {
            Self::Plain(stream) => stream.read_exact(&mut buf).await?,
            Self::Secure(tunnel) => tunnel.0.read_exact(&mut buf).await?,
        };
        Ok(buf)
    }

    async fn write_all(&mut self, data: &[u8]) -> UsbIpResult<()> {
        match self {
            Self::Plain(stream) => Ok(stream.write_all(data).await?),
            Self::Secure(tunnel) => tunnel.1.write_all(data).await,
        }
    }
}

async fn with_timeout<T>(
    operation: impl std::future::Future<Output = UsbIpResult<T>>,
) -> UsbIpResult<T> {
    tokio::time::timeout(TIMEOUT, operation)
        .await
        .unwrap_or_else(|_| Err(UsbIpError::from(ErrorKind::Timeout)))
}

fn check_status(status: u32, what: &str) -> UsbIpResult<()> {
    match status {
        STATUS_SUCCESS => Ok(()),
        // Worth retrying: after a lost connection the server may not have
        // noticed yet that the previous session is gone.
        STATUS_ST_DEV_BUSY => Err(UsbIpError::new(
            ErrorKind::DeviceBusy(format!("{what} is in use on the server")),
            ErrorCategory::Transient,
        )),
        STATUS_ST_NODEV => Err(ErrorKind::DeviceNotFound(what.into()).into()),
        STATUS_ST_NA => Err(ErrorKind::NotSupported(format!(
            "server refused the request for {what}; it may only accept encrypted clients (--encrypt)"
        ))
        .into()),
        other => Err(protocol_error(format!("server failed the request for {what} (status {other})"))),
    }
}

fn protocol_error(message: String) -> UsbIpError {
    UsbIpError::from(ErrorKind::Protocol(message))
}
