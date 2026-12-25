//! The operation phase of a client connection: listing and importing devices.

use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tracing::{debug, warn};
use zerocopy::{FromBytes, IntoBytes};

use usbip_core::address::ServerAddr;
use usbip_core::error::{ErrorCategory, ErrorKind, UsbIpError, UsbIpResult};
use usbip_core::keyring::{Keyring, Peer, Role};
use usbip_core::net::configure_tcp;
use usbip_core::pairing_code::PairingCode;
use usbip_core::protocol::{
    encode_import_request, OpCommon, UsbIpDeviceEntry, UsbIpInterface, OP_REP_DEVLIST,
    OP_REP_IMPORT, OP_REQ_DEVLIST, STATUS_ST_DEV_BUSY, STATUS_ST_DEV_ERR, STATUS_ST_NA,
    STATUS_ST_NODEV, STATUS_SUCCESS,
};
use usbip_core::secure::{client_pair, client_session, Mode, SecureReader, SecureWriter};
use usbip_core::MAX_DEVICES;

use crate::client::{ClientConfig, Security};

/// Time allowed for connecting, and for each exchange after that.
const TIMEOUT: Duration = Duration::from_secs(10);
/// Shorter, to be able to say that it was connecting that took too long.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);

pub(crate) type TunnelReader = SecureReader<BufReader<OwnedReadHalf>>;
pub(crate) type TunnelWriter = SecureWriter<OwnedWriteHalf>;

/// A connection that has not entered the URB phase yet.
pub(crate) struct Connection {
    wire: Wire,
    /// The server has proven who it is.
    authenticated: bool,
    /// Encryption ends after the import.
    plain_urbs: bool,
}

/// The plain variant is unbuffered on purpose: the socket is handed to the
/// kernel after the import, so nothing may be read ahead.
pub(crate) enum Wire {
    Plain(TcpStream),
    Secure(Box<(TunnelReader, TunnelWriter)>),
}

impl Connection {
    /// Connect to a server, with authentication if it is paired.
    ///
    /// With [`Security::Auto`] a server that is not known to be paired is
    /// used without protection, as it may be one that knows nothing of pairing.
    /// An address where a paired server was reached before is never downgraded
    /// that way.
    pub(crate) async fn open(addr: &ServerAddr, config: &ClientConfig) -> UsbIpResult<Self> {
        with_timeout(async {
            let keyring = open_keyring(config)?;
            let servers = match &keyring {
                Some(keyring) => keyring.peers(Role::Server)?,
                None => Vec::new(),
            };
            let required = config.security != Security::Auto || server_at(&servers, addr).is_some();
            if let (Some(keyring), false) = (&keyring, servers.is_empty()) {
                match Self::open_session(addr, config, keyring, &servers).await {
                    Err(e) if !required && is_refusal(&e) => {
                        warn!(
                            "{addr} is not a paired server ({}). The connection is neither \
                             encrypted nor authenticated",
                            e.kind()
                        );
                    },
                    result => return result.map_err(|e| add_pairing_hint(e, addr)),
                }
            } else if required {
                let error = ErrorKind::NotPaired(format!("not paired with {addr}"));
                return Err(add_pairing_hint(error.into(), addr));
            }
            let stream = connect(addr, config).await?;
            Ok(Self { wire: Wire::Plain(stream), authenticated: false, plain_urbs: true })
        })
        .await
    }

    async fn open_session(
        addr: &ServerAddr,
        config: &ClientConfig,
        keyring: &Keyring,
        servers: &[Peer],
    ) -> UsbIpResult<Self> {
        let plain_urbs = config.security == Security::Plaintext;
        let mode = if plain_urbs { Mode::Plain } else { Mode::Encrypted };
        let mut stream = connect(addr, config).await?;
        let mut server = None;
        let keys = client_session(&mut stream, keyring.identity(), mode, |key| {
            server = servers.iter().find(|s| s.key == *key);
            if server.is_some() {
                return Ok(());
            }
            Err(ErrorKind::NotPaired(format!(
                "the server at {addr} has an unknown key ({}). It is another computer than the \
                 one paired with, was set up again, or somebody intercepts the connection",
                key.fingerprint()
            ))
            .into())
        })
        .await?;
        if let Some(server) = server {
            let expected = server_at(servers, addr);
            if expected.map(|s| s.key) != Some(server.key) {
                if let Some(expected) = expected {
                    warn!("{addr} is now {:?}, it used to be {:?}", server.name, expected.name);
                }
                // From now on this address is not used without protection.
                if let Err(e) = keyring.record_address(&server.key, &addr.to_string()) {
                    warn!("cannot remember that {addr} is {:?}: {}", server.name, e.kind());
                }
            }
            debug!(server = %server.name, plain_urbs, "authenticated");
        }
        let (read, write) = stream.into_split();
        let tunnel = Box::new(keys.wrap(BufReader::new(read), write));
        Ok(Self { wire: Wire::Secure(tunnel), authenticated: true, plain_urbs })
    }

    /// Exchange keys with a server and remember it.
    pub(crate) async fn pair(
        addr: &ServerAddr,
        config: &ClientConfig,
        code: &PairingCode,
        own_name: &str,
    ) -> UsbIpResult<Peer> {
        let keyring = Keyring::open(config.state_dir.as_deref())?;
        let mut stream = with_timeout(connect(addr, config)).await?;
        let paired = client_pair(&mut stream, keyring.identity(), code, own_name);
        let (key, name) = with_timeout(paired).await?;
        keyring.add_server(key, &name, &addr.to_string())?;
        keyring
            .find(Role::Server, &key)?
            .ok_or_else(|| ErrorKind::NotPaired("the server was removed again".into()).into())
    }

    pub(crate) fn is_authenticated(&self) -> bool {
        self.authenticated
    }

    pub(crate) fn peer_addr(&self) -> UsbIpResult<SocketAddr> {
        Ok(match &self.wire {
            Wire::Plain(stream) => stream.peer_addr()?,
            Wire::Secure(tunnel) => tunnel.1.get_ref().peer_addr()?,
        })
    }

    pub(crate) async fn list_devices(&mut self) -> UsbIpResult<Vec<UsbIpDeviceEntry>> {
        with_timeout(async {
            self.write_all(OpCommon::new(OP_REQ_DEVLIST).as_bytes()).await?;
            let status = self.read_reply(OP_REP_DEVLIST).await?;
            self.check_status(status, "device list")?;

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

    /// Import a device. The connection that is returned carries its URBs.
    pub(crate) async fn import(mut self, busid: &str) -> UsbIpResult<(UsbIpDeviceEntry, Wire)> {
        let entry = with_timeout(async {
            self.write_all(&encode_import_request(busid)?).await?;
            let status = self.read_reply(OP_REP_IMPORT).await?;
            self.check_status(status, busid)?;
            let entry = self.read_entry().await?;
            if entry.busid_str() != busid {
                return Err(protocol_error(format!(
                    "asked for device {busid} but got {}",
                    entry.busid_str()
                )));
            }
            Ok(entry)
        })
        .await?;
        let wire = match self.wire {
            Wire::Secure(tunnel) if self.plain_urbs => {
                let (reader, writer) = *tunnel;
                let reader = reader.into_inner()?;
                if !reader.buffer().is_empty() {
                    return Err(protocol_error("the server sent more than was asked for".into()));
                }
                let stream = reader.into_inner().reunite(writer.into_inner());
                Wire::Plain(stream.map_err(std::io::Error::other)?)
            },
            wire => wire,
        };
        Ok((entry, wire))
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
        match &mut self.wire {
            Wire::Plain(stream) => stream.read_exact(&mut buf).await?,
            Wire::Secure(tunnel) => tunnel.0.read_exact(&mut buf).await?,
        };
        Ok(buf)
    }

    async fn write_all(&mut self, data: &[u8]) -> UsbIpResult<()> {
        match &mut self.wire {
            Wire::Plain(stream) => Ok(stream.write_all(data).await?),
            Wire::Secure(tunnel) => tunnel.1.write_all(data).await,
        }
    }
}

async fn connect(addr: &ServerAddr, config: &ClientConfig) -> UsbIpResult<TcpStream> {
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, addr.connect()).await.map_err(|_| {
        let message = format!(
            "no answer from {addr}. Is the computer on, in the same network, and does its firewall \
             allow TCP port {}?",
            addr.port()
        );
        ErrorKind::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, message))
    })??;
    configure_tcp(&stream, config.tcp_nodelay)?;
    Ok(stream)
}

/// Without a place for keys this computer cannot be paired with anything, which
/// only matters if the user asks for it. Keys that exist but cannot be read are an
/// error, since a paired server would otherwise be used without protection.
fn open_keyring(config: &ClientConfig) -> UsbIpResult<Option<Keyring>> {
    use std::io::ErrorKind::{NotFound, PermissionDenied, ReadOnlyFilesystem};
    match Keyring::open(config.state_dir.as_deref()) {
        Ok(keyring) => Ok(Some(keyring)),
        Err(e)
            if config.security == Security::Auto
                && !Keyring::may_exist(config.state_dir.as_deref()) =>
        {
            match e.kind() {
                ErrorKind::Io(io)
                    if matches!(io.kind(), NotFound | PermissionDenied | ReadOnlyFilesystem) =>
                {
                    warn!("cannot use the keys of paired servers: {io}");
                    Ok(None)
                },
                _ => Err(e),
            }
        },
        Err(e) => Err(e),
    }
}

fn server_at<'a>(servers: &'a [Peer], addr: &ServerAddr) -> Option<&'a Peer> {
    let addr = addr.to_string();
    servers.iter().find(|s| s.addresses.iter().any(|a| a.eq_ignore_ascii_case(&addr)))
}

fn is_refusal(e: &UsbIpError) -> bool {
    matches!(e.kind(), ErrorKind::NotPaired(_) | ErrorKind::NotSupported(_))
}

/// Tell the user what to do.
fn add_pairing_hint(e: UsbIpError, addr: &ServerAddr) -> UsbIpError {
    let ErrorKind::NotPaired(message) = e.kind() else { return e };
    let command = if cfg!(windows) {
        "anyplug pair-with"
    } else if cfg!(target_os = "linux") {
        "sudo usbip-client pair"
    } else {
        "usbip-client pair"
    };
    let own_keys = if usbip_core::state::root_has_other_keys() {
        " If you paired with sudo, use sudo here too."
    } else {
        ""
    };
    ErrorKind::NotPaired(format!(
        "{message}. Pair first with \"{command} {addr} CODE\"; the other computer shows the code \
         with \"sudo usbip-server pair\" or \"Pair\" in the Windows app.{own_keys}"
    ))
    .into()
}

async fn with_timeout<T>(
    operation: impl std::future::Future<Output = UsbIpResult<T>>,
) -> UsbIpResult<T> {
    tokio::time::timeout(TIMEOUT, operation)
        .await
        .unwrap_or_else(|_| Err(UsbIpError::from(ErrorKind::Timeout)))
}

impl Connection {
    fn check_status(&self, status: u32, what: &str) -> UsbIpResult<()> {
        match status {
            STATUS_SUCCESS => Ok(()),
            // Worth retrying: after a lost connection the server may not have
            // noticed yet that the previous session is gone.
            STATUS_ST_DEV_BUSY => Err(UsbIpError::new(
                ErrorKind::DeviceBusy(format!("{what} is in use on the server")),
                ErrorCategory::Transient,
            )),
            STATUS_ST_NODEV => Err(ErrorKind::DeviceNotFound(format!(
                "the server does not share {what}; \"list\" shows what it shares"
            ))
            .into()),
            STATUS_ST_NA => {
                let error = "the server only serves paired computers".to_string();
                let addr = self.peer_addr()?.into();
                Err(add_pairing_hint(ErrorKind::NotPaired(error).into(), &addr))
            },
            STATUS_ST_DEV_ERR => Err(protocol_error(format!(
                "the server could not open {what}. Its log says why; on Linux and macOS it has to \
                 run as root"
            ))),
            other => Err(protocol_error(format!(
                "server failed the request for {what} (status {other})"
            ))),
        }
    }
}

fn protocol_error(message: String) -> UsbIpError {
    UsbIpError::from(ErrorKind::Protocol(message))
}
