//! USB/IP client: lists and imports devices of a server.
//!
//! ```text
//! import_device()
//!   ├─ TCP connect, authentication if paired          (connection.rs)
//!   ├─ OP_REQ_IMPORT -> OP_REP_IMPORT
//!   ├─ hand the socket to the virtual USB driver     (vhci/)
//!   └─ monitor task: watch the port, reconnect       (imported.rs)
//! ```
//!
//! After the attach the kernel driver exchanges URBs with the server itself.
//! Only an encrypted connection still passes through this process, which
//! relays between the driver and the tunnel.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use tracing::info;

use usbip_core::address::ServerAddr;
use usbip_core::error::UsbIpResult;
use usbip_core::keyring::{Keyring, Peer};
use usbip_core::pairing_code::PairingCode;
use usbip_core::protocol::UsbIpDeviceEntry;
use usbip_core::tailscale::{self, TailscaleServer};

use crate::attachment::Attachment;
use crate::connection::Connection;
use crate::discovery::MdnsBrowser;
use crate::imported::{ImportedDevice, Monitor, Retry, Target};
use crate::reconnect::ReconnectConfig;
use crate::vhci::{detect_backend, VhciBackend};

/// How a connection to a server is protected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Security {
    /// Encrypted if paired with the server, and otherwise not at all. Once a
    /// paired server was reached at an address, that address is always
    /// encrypted.
    #[default]
    Auto,
    /// Only paired servers, encrypted.
    Encrypted,
    /// Only paired servers, but the USB data is not encrypted. See
    /// [`usbip_core::secure::Mode::Plain`] for the risks.
    Plaintext,
}

impl Security {
    /// From the `--encrypt` and `--plaintext` options.
    pub fn from_flags(encrypt: bool, plaintext: bool) -> Self {
        match (encrypt, plaintext) {
            (true, _) => Self::Encrypted,
            (false, true) => Self::Plaintext,
            (false, false) => Self::Auto,
        }
    }
}

/// Client configuration.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Server address (if manual connection).
    pub server_addr: Option<SocketAddr>,
    /// Use mDNS for discovery.
    pub use_mdns: bool,
    /// Reconnect on transient disconnect.
    pub auto_reconnect: bool,
    /// Reconnect configuration (backoff, retry limits).
    pub reconnect: ReconnectConfig,
    /// TCP nodelay.
    pub tcp_nodelay: bool,
    pub security: Security,
    /// Where the keys are, by default [`usbip_core::state::default_path`].
    pub state_dir: Option<PathBuf>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            server_addr: None,
            use_mdns: true,
            auto_reconnect: true,
            reconnect: ReconnectConfig::default(),
            tcp_nodelay: true,
            security: Security::Auto,
            state_dir: None,
        }
    }
}

/// USB/IP client. Clones share the virtual USB driver.
#[derive(Clone)]
pub struct Client {
    config: ClientConfig,
    /// Looked up on the first import, so listing works without the driver.
    vhci: Arc<Mutex<Option<Arc<dyn VhciBackend>>>>,
}

impl Client {
    pub fn new(config: ClientConfig) -> UsbIpResult<Self> {
        Ok(Self { config, vhci: Arc::default() })
    }

    /// Construct a client with an injected virtual USB driver.
    pub fn new_with_vhci(config: ClientConfig, vhci: Arc<dyn VhciBackend>) -> UsbIpResult<Self> {
        Ok(Self { config, vhci: Arc::new(Mutex::new(Some(vhci))) })
    }

    /// The same client with other requirements.
    pub fn with_security(&self, security: Security) -> Self {
        let mut client = self.clone();
        client.config.security = security;
        client
    }

    /// Pair with a server that shows `code`. `own_name` is how this computer
    /// is called in the server's list. Returns the server, which is remembered.
    pub async fn pair(
        &self,
        addr: impl Into<ServerAddr>,
        code: &PairingCode,
        own_name: &str,
    ) -> UsbIpResult<Peer> {
        Connection::pair(&addr.into(), &self.config, code, own_name).await
    }

    /// Identity of this computer and the servers it is paired with.
    pub fn keyring(&self) -> UsbIpResult<Keyring> {
        Keyring::open(self.config.state_dir.as_deref())
    }

    /// Discover servers via mDNS.
    pub fn discover_servers(&self) -> UsbIpResult<Vec<SocketAddr>> {
        let browser = MdnsBrowser::new()?;
        browser.browse()
    }

    /// Find servers among the online peers of the local Tailscale client that
    /// listen on `port`.
    pub async fn discover_tailscale(&self, port: u16) -> UsbIpResult<Vec<TailscaleServer>> {
        tailscale::discover(port).await
    }

    /// Connect to a server and list its devices.
    pub async fn list_remote_devices(
        &self,
        addr: impl Into<ServerAddr>,
    ) -> UsbIpResult<Vec<UsbIpDeviceEntry>> {
        Connection::open(&addr.into(), &self.config).await?.list_devices().await
    }

    /// Import a device and attach it to the local system.
    ///
    /// Returns once the device is attached. If `auto_reconnect` is set, a lost
    /// connection is re-established in the background with exponential
    /// backoff until a permanent error or the retry limit.
    pub async fn import_device(
        &self,
        addr: impl Into<ServerAddr>,
        busid: &str,
    ) -> UsbIpResult<ImportedDevice> {
        let addr = addr.into();
        let vhci = self.backend().await?;
        let (entry, attachment) =
            Attachment::create(vhci.clone(), &addr, busid, &self.config).await?;
        info!("imported {:04x}:{:04x} ({busid}) from {addr}", entry.vid(), entry.pid());
        let retry = if self.config.auto_reconnect { Retry::Transient } else { Retry::Never };
        let monitor = Monitor::spawn(self.target(vhci, addr, busid, retry), Some(attachment));
        Ok(ImportedDevice::new(busid.to_string(), entry, monitor))
    }

    /// Keep trying to import a device in the background, whatever goes wrong,
    /// until the returned monitor is stopped.
    #[cfg(unix)]
    pub(crate) async fn maintain_device(
        &self,
        addr: impl Into<ServerAddr>,
        busid: &str,
    ) -> UsbIpResult<Monitor> {
        let vhci = self.backend().await?;
        Ok(Monitor::spawn(self.target(vhci, addr.into(), busid, Retry::Always), None))
    }

    fn target(
        &self,
        vhci: Arc<dyn VhciBackend>,
        addr: ServerAddr,
        busid: &str,
        retry: Retry,
    ) -> Target {
        Target { vhci, config: self.config.clone(), addr, busid: busid.to_string(), retry }
    }

    async fn backend(&self) -> UsbIpResult<Arc<dyn VhciBackend>> {
        let slot = self.vhci.clone();
        // Looking for the driver may load a kernel module.
        tokio::task::spawn_blocking(move || {
            let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(vhci) = &*slot {
                return Ok(vhci.clone());
            }
            let vhci: Arc<dyn VhciBackend> = Arc::from(detect_backend()?);
            *slot = Some(vhci.clone());
            Ok(vhci)
        })
        .await
        .map_err(std::io::Error::other)?
    }
}
