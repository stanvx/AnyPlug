//! USB/IP server: accepts connections, answers device lists, runs imports.
//!
//! ```text
//! serve()
//!   ├─ accept loop, one thread per connection
//!   │    ├─ OP_REQ_PAIR    -> remember the key of a new client, close
//!   │    ├─ OP_REQ_SESSION -> authenticated and encrypted from here on
//!   │    ├─ OP_REQ_DEVLIST -> OP_REP_DEVLIST, close
//!   │    └─ OP_REQ_IMPORT  -> OP_REP_IMPORT, then the URB phase (session.rs)
//!   └─ hotplug task: ends sessions of detached devices, refreshes mDNS
//! ```

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::{spawn_blocking, JoinSet};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, info_span, warn, Instrument};
use uuid::Uuid;
use zerocopy::{FromBytes, IntoBytes};

use usbip_core::address::listen;
use usbip_core::error::{ErrorKind, UsbErrorCode, UsbIpError, UsbIpResult};
use usbip_core::keyring::{Keyring, PairingRefusal, Peer, PublicKey, Role};
use usbip_core::net::{clear_low_latency, configure_tcp};
use usbip_core::protocol::{
    encode_devlist_reply, encode_import_reply, parse_busid_field, ExportedDevice, OpCommon,
    UsbIpDeviceEntry, BUSID_SIZE, OP_REP_DEVLIST, OP_REP_IMPORT, OP_REP_LEGACY_SECURE,
    OP_REQ_DEVLIST, OP_REQ_IMPORT, OP_REQ_LEGACY_SECURE, OP_REQ_PAIR, OP_REQ_SESSION,
    STATUS_ST_DEV_BUSY, STATUS_ST_DEV_ERR, STATUS_ST_NA, STATUS_ST_NODEV,
};
use usbip_core::secure::{server_pair, server_session, Mode, Verdict, WireReader, WireWriter};
#[cfg(feature = "desktop")]
use usbip_core::state::StateDir;
use usbip_core::USBIP_VERSION;

#[cfg(feature = "desktop")]
use crate::api;
#[cfg(feature = "desktop")]
use crate::api_access::{ApiAccess, ApiOptions, TokenSource};
use crate::bandwidth::BandwidthLimit;
#[cfg(feature = "desktop")]
use crate::discovery::{MdnsAdvertiser, MdnsBrowserImpl};
use crate::exports::{ExportGuard, ExportRegistry};
use crate::hotplug::{HotplugEvent, HotplugMonitor};
#[cfg(feature = "desktop")]
use crate::importer::build_remote_importer;
use crate::metrics;
use crate::outbox::WireSink;
use crate::pending::{PendingClients, PendingGuard};
use crate::session;
use crate::usb::UsbDeviceManager;
use crate::usb_backend::{UsbBackend, UsbSession};

/// Time a client has to complete the operation phase.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How soon a revocation ends sessions that are already open.
const REVOCATION_INTERVAL: Duration = Duration::from_secs(1);
/// How long an import waits for a device that is in use. A client that detaches
/// and imports again at once arrives before its last session has ended here.
const RELEASE_GRACE: Duration = Duration::from_secs(2);
/// Time sessions have to release their devices when the server stops.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
/// Connections served at once; further ones wait in the listen backlog.
const MAX_CONNECTIONS: usize = 256;
/// Connections of one computer that have not got through the operation phase.
/// Further ones are dropped, so that a single computer cannot keep the others
/// out by opening connections and saying nothing.
const MAX_PENDING_PER_CLIENT: usize = 16;
const CLASS_MASS_STORAGE: u8 = 0x08;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// IP address or host name. `::` means every address, IPv4 included.
    pub bind_address: String,
    pub port: u16,
    /// VID:PID pairs that may be listed and imported. Empty allows all.
    pub allowed_vid_pid: Vec<(u16, u16)>,
    /// Only serve clients that were paired with this server. If false, anybody
    /// who can reach the port can use the devices, and their traffic is not
    /// encrypted unless they are paired. The kernel's own `usbip` client needs
    /// that.
    pub require_pairing: bool,
    /// Let paired clients leave the URBs unencrypted, see [`Mode::Plain`].
    pub allow_plaintext: bool,
    /// Refuse everything that is not encrypted. Overrides both of the above.
    pub encryption_enabled: bool,
    /// Name shown to clients that pair, by default the host name.
    pub name: Option<String>,
    /// Where the keys are, by default [`usbip_core::state::default_path`].
    pub state_dir: Option<PathBuf>,
    pub tcp_nodelay: bool,
    /// Global default bandwidth limit (0 = unlimited).
    pub max_bandwidth: BandwidthLimit,
    /// Per-client bandwidth override.
    pub per_client_bandwidth: Option<BandwidthLimit>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_address: "::".into(),
            port: 3240,
            allowed_vid_pid: Vec::new(),
            require_pairing: true,
            allow_plaintext: false,
            encryption_enabled: false,
            name: None,
            state_dir: None,
            tcp_nodelay: true,
            max_bandwidth: BandwidthLimit::unlimited(),
            per_client_bandwidth: None,
        }
    }
}

impl ServerConfig {
    pub fn accepts_unpaired(&self) -> bool {
        !self.require_pairing && !self.encryption_enabled
    }

    fn accepts_plaintext(&self) -> bool {
        self.allow_plaintext && !self.encryption_enabled
    }
}

/// Global server state.
pub struct Server {
    pub usb: Arc<UsbDeviceManager>,
    /// Devices in use by remote clients.
    pub exports: Arc<ExportRegistry>,
    #[cfg(feature = "desktop")]
    pub mdns: Option<Arc<MdnsAdvertiser>>,
    pub config: ServerConfig,
    /// Missing only if unpaired clients are accepted anyway.
    keyring: Option<Keyring>,
    hotplug: Mutex<Option<HotplugMonitor>>,
    pending: PendingClients,
    shutdown: CancellationToken,
}

impl Server {
    #[cfg(feature = "desktop")]
    /// Create a server using libusb.
    pub async fn new(config: ServerConfig) -> UsbIpResult<Self> {
        Self::with_manager(config, UsbDeviceManager::new()?)
    }

    /// Create a server with a specific USB backend.
    pub async fn with_backend(
        config: ServerConfig,
        backend: Box<dyn UsbBackend>,
    ) -> UsbIpResult<Self> {
        Self::with_manager(config, UsbDeviceManager::with_backend(backend))
    }

    fn with_manager(config: ServerConfig, usb: UsbDeviceManager) -> UsbIpResult<Self> {
        let keyring = match Keyring::open(config.state_dir.as_deref()) {
            Ok(keyring) => Some(keyring),
            Err(e) if config.accepts_unpaired() => {
                warn!("clients cannot pair: {}", e.kind());
                None
            },
            Err(e) => return Err(e),
        };
        let hotplug = usb.hotplug_source().map(HotplugMonitor::new).transpose()?;
        let usb = usb.with_allowlist(config.allowed_vid_pid.clone());
        #[cfg(feature = "desktop")]
        let mdns = MdnsAdvertiser::new(&config.bind_address, config.port)
            .map_err(|e| info!("not advertising over mDNS: {}", e.kind()))
            .ok()
            .map(Arc::new);
        Ok(Self {
            usb: Arc::new(usb),
            exports: ExportRegistry::new(),
            #[cfg(feature = "desktop")]
            mdns,
            config,
            keyring,
            hotplug: Mutex::new(hotplug),
            pending: PendingClients::new(MAX_PENDING_PER_CLIENT),
            shutdown: CancellationToken::new(),
        })
    }

    /// Listen on the configured address until [`Self::shutdown`].
    pub async fn run(&self) -> UsbIpResult<()> {
        self.serve(self.bind().await?).await
    }

    #[cfg(feature = "desktop")]
    /// Run the USB/IP server together with the REST API.
    pub async fn run_with_api(&self, options: ApiOptions) -> UsbIpResult<()> {
        let listener = self.bind().await?;
        let state = StateDir::open(self.config.state_dir.as_deref())?;
        let token = TokenSource::open(state)?;
        api::keep_identity();
        let access = ApiAccess::new(token, &options.allowed_hosts, &options.allowed_origins)?;
        let api_listener = listen(&options.bind_address, options.port).await?;
        let address = api_listener.local_addr()?;
        info!("REST API listening on {address}; \"usbip-server token\" prints the token for it");
        if !address.ip().to_canonical().is_loopback() {
            warn!(
                "the REST API can be reached over the network, and its token is sent \
                 unencrypted; use a TLS proxy or a VPN"
            );
        }
        let router = api::build_router(Arc::new(self.app_state(options.port)), access);
        let api = tokio::spawn(async move {
            if let Err(e) = axum::serve(api_listener, router).await {
                warn!("API server error: {e}");
            }
        });
        let result = self.serve(listener).await;
        api.abort();
        result
    }

    async fn bind(&self) -> UsbIpResult<TcpListener> {
        listen(&self.config.bind_address, self.config.port).await
    }

    /// Who may connect. Missing only if anybody may and there is no place for
    /// keys.
    pub fn keyring(&self) -> Option<&Keyring> {
        self.keyring.as_ref()
    }

    /// Stop accepting clients, end all sessions and give the devices back.
    /// [`Self::run`] returns once that is done.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    /// Serve clients from `listener` until [`Self::shutdown`].
    pub async fn serve(&self, listener: TcpListener) -> UsbIpResult<()> {
        info!("USB/IP server listening on {}", listener.local_addr()?);
        let _lock = self.keyring.as_ref().map(Keyring::announce_server).transpose()?;
        if self.config.accepts_unpaired() {
            warn!(
                "ANYONE who can reach this port can use {}: read what is typed on keyboards, \
                 and read and change drives. Pair the clients and leave out --allow-unpaired, \
                 or limit access with --allow and --bind",
                if self.config.allowed_vid_pid.is_empty() {
                    "every USB device"
                } else {
                    "the allowed devices"
                }
            );
        } else if let Some(keyring) = &self.keyring {
            let clients = keyring.peers(Role::Client)?.len();
            info!(clients, "only paired clients are served; \"pair\" adds one");
        }
        self.advertise().await;

        let hotplug = self.hotplug.lock().unwrap_or_else(PoisonError::into_inner).take();
        let mut clients = JoinSet::new();
        tokio::select! {
            _ = self.shutdown.cancelled() => {},
            _ = self.accept_loop(&listener, &mut clients) => {},
            _ = self.hotplug_loop(hotplug) => {},
            _ = self.revocation_loop() => {},
        }
        drop(listener);

        // Sessions watch `shutdown` themselves; wait for the USB devices.
        let drained = tokio::time::timeout(SHUTDOWN_TIMEOUT, async {
            while clients.join_next().await.is_some() {}
        });
        if drained.await.is_err() {
            warn!("some sessions did not end in time");
        }
        Ok(())
    }

    async fn accept_loop(&self, listener: &TcpListener, clients: &mut JoinSet<()>) {
        loop {
            tokio::select! {
                accepted = listener.accept(), if clients.len() < MAX_CONNECTIONS => match accepted {
                    // IPv4 clients of a dual-stack socket look like ::ffff:192.0.2.1.
                    Ok((stream, peer)) => match self.start_connection(stream, canonical(peer)) {
                        Ok(None) => debug!(%peer, "too many unfinished connections, dropping one"),
                        Ok(Some(done)) => {
                            clients.spawn(async {
                                let _ = done.await;
                            });
                        },
                        Err(e) => warn!(%peer, "cannot serve client: {e}"),
                    },
                    Err(e) => {
                        // Out of file descriptors or an aborted connection;
                        // neither is a reason to stop serving others.
                        warn!("accept failed: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    },
                },
                Some(_) = clients.join_next(), if !clients.is_empty() => {},
            }
        }
    }

    /// Serve a client on a thread of its own. The receiver resolves when the
    /// connection has ended. Nothing if the client has too many unfinished ones.
    ///
    /// The shared runtime would pass a connection back and forth between its
    /// threads, which adds a wakeup to many URBs. A thread that belongs to one
    /// connection sleeps in the kernel until exactly its socket is readable.
    fn start_connection(
        &self,
        stream: TcpStream,
        peer: SocketAddr,
    ) -> std::io::Result<Option<oneshot::Receiver<()>>> {
        let Some(pending) = self.pending.enter(peer.ip()) else { return Ok(None) };
        let stream = stream.into_std()?;
        let connection = self.connection(peer, pending);
        let (finished, done) = oneshot::channel::<()>();
        std::thread::Builder::new().name("usbip-client".into()).spawn(move || {
            let _finished = finished;
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
            match runtime {
                Ok(runtime) => runtime.block_on(connection(stream)),
                Err(e) => warn!(%peer, "cannot serve client: {e}"),
            }
        })?;
        Ok(Some(done))
    }

    fn connection(
        &self,
        peer: SocketAddr,
        pending: PendingGuard,
    ) -> impl FnOnce(std::net::TcpStream) -> BoxFuture<'static, ()> + Send + 'static {
        let connection = Connection {
            usb: self.usb.clone(),
            exports: self.exports.clone(),
            config: self.config.clone(),
            keyring: self.keyring.clone(),
            shutdown: self.shutdown.clone(),
        };
        let span = info_span!("client", %peer, correlation_id = %Uuid::now_v7());
        move |stream| {
            async move {
                debug!("connected");
                metrics::CLIENTS_CONNECTED.inc();
                // Registers the socket with the runtime of this thread.
                let result = match TcpStream::from_std(stream) {
                    Ok(stream) => connection.handle(stream, peer, pending).await,
                    Err(e) => Err(e.into()),
                };
                if let Err(e) = result {
                    warn!("connection failed: {e}");
                }
                metrics::CLIENTS_CONNECTED.dec();
            }
            .instrument(span)
            .boxed()
        }
    }

    /// End sessions of clients that are revoked or limited meanwhile, which is done by
    /// another process. Never returns.
    async fn revocation_loop(&self) {
        let Some(keyring) = &self.keyring else { return std::future::pending().await };
        loop {
            tokio::time::sleep(REVOCATION_INTERVAL).await;
            if self.exports.is_empty() {
                continue;
            }
            // An unreadable file is no reason to end anything.
            let Ok(clients) = keyring.peers(Role::Client) else { continue };
            let may_use = |key: &PublicKey, entry: &UsbIpDeviceEntry| {
                clients.iter().any(|c| c.key == *key && c.may_use(entry.vid(), entry.pid()))
            };
            for export in self.exports.end_disallowed(may_use) {
                warn!(peer = %export.peer, "ending session: the client may no longer use the device");
            }
        }
    }

    /// Apply hotplug events. Never returns, so it can be raced against the
    /// accept loop.
    async fn hotplug_loop(&self, monitor: Option<HotplugMonitor>) {
        if let Some(mut monitor) = monitor {
            while let Some(event) = monitor.recv().await {
                match event {
                    HotplugEvent::Attached { busid, vid, pid } => {
                        info!("USB device attached: {vid:04x}:{pid:04x} at {busid}");
                    },
                    HotplugEvent::Detached { busid, vid, pid, correlation_id } => {
                        info!(%correlation_id, "USB device detached: {vid:04x}:{pid:04x} at {busid}");
                        if let Some(export) = self.exports.end_session(&busid) {
                            warn!(
                                %correlation_id,
                                peer = %export.peer,
                                "ending session: device {vid:04x}:{pid:04x} at {busid} is gone"
                            );
                        }
                    },
                }
                self.advertise().await;
            }
        }
        std::future::pending().await
    }

    /// Publish the current device list over mDNS. Failure is not fatal, since
    /// clients can always connect by address.
    async fn advertise(&self) {
        #[cfg(feature = "desktop")]
        if let Some(mdns) = self.mdns.clone() {
            let usb = self.usb.clone();
            let public = self.config.accepts_unpaired();
            let published = spawn_blocking(move || {
                let devices = public.then(|| usb.list_devices());
                mdns.publish(devices.as_deref())
            })
            .await;
            if let Ok(Err(e)) = published {
                warn!("mDNS advertisement failed: {e}");
            }
        }
    }

    /// Get list of exportable devices.
    pub async fn exportable_devices(&self) -> Vec<UsbIpDeviceEntry> {
        self.usb.list_devices()
    }

    #[cfg(feature = "desktop")]
    /// Build the `AppState` shared by the REST API handlers.
    pub fn app_state(&self, api_port: u16) -> api::AppState {
        struct NoopBrowser;
        impl api::MdnsBrowser for NoopBrowser {
            fn browse(&self, _: u32) -> Vec<api::DiscoveredServer> {
                Vec::new()
            }
        }
        let mdns_browser: Arc<dyn api::MdnsBrowser + Send + Sync> = match MdnsBrowserImpl::new() {
            Ok(b) => Arc::new(b),
            // Scans return nothing on hosts without mDNS.
            Err(_) => Arc::new(NoopBrowser),
        };
        // Load persisted server_id / server_name first so they survive
        // restarts; everything else is set on the command line.
        let mut config = api::load_config();
        config.bind_address = self.config.bind_address.clone();
        config.port = self.config.port;
        config.api_port = api_port;
        config.encryption_enabled = !self.config.accepts_unpaired();
        api::AppState {
            start_time: std::time::Instant::now(),
            exports: self.exports.clone(),
            imports: Arc::default(),
            device_lister: self.usb.clone(),
            mdns_browser,
            remote_importer: build_remote_importer(self.config.state_dir.clone()),
            config: Arc::new(tokio::sync::RwLock::new(config)),
            latency_tx: api::new_latency_sender(),
        }
    }
}

// ─── Connection handling ─────────────────────────────────────────

/// Everything a single client connection needs.
struct Connection {
    usb: Arc<UsbDeviceManager>,
    exports: Arc<ExportRegistry>,
    config: ServerConfig,
    keyring: Option<Keyring>,
    shutdown: CancellationToken,
}

/// Who a client is, once that is settled.
#[derive(Clone, Copy)]
struct Client {
    peer: SocketAddr,
    /// Proven key of a paired client.
    key: Option<PublicKey>,
    /// Encryption ends after the operation phase.
    plain_urbs: bool,
}

/// A client request from the operation phase.
enum Request {
    DeviceList,
    Import(String),
}

/// A connection whose client may be served.
type Opened = (WireReader<BufReader<OwnedReadHalf>>, WireWriter<OwnedWriteHalf>, Request, Client);

/// An open device together with its reservation.
///
/// Releases the device first and the reservation second, however it is
/// dropped, so nobody can import a device that is still claimed.
struct ActiveExport {
    usb: Arc<dyn UsbSession>,
    _guard: ExportGuard,
}

impl Drop for ActiveExport {
    fn drop(&mut self) {
        self.usb.close();
    }
}

impl Connection {
    async fn handle(
        self,
        stream: TcpStream,
        peer: SocketAddr,
        pending: PendingGuard,
    ) -> UsbIpResult<()> {
        configure_tcp(&stream, self.config.tcp_nodelay)?;

        let opened = tokio::select! {
            _ = self.shutdown.cancelled() => return Ok(()),
            opened = tokio::time::timeout(HANDSHAKE_TIMEOUT, self.open(stream, peer)) => {
                opened.map_err(|_| UsbIpError::from(ErrorKind::Timeout))??
            },
        };
        let Some((reader, mut writer, request, client)) = opened else { return Ok(()) };
        drop(pending);

        match request {
            Request::DeviceList => {
                let usb = self.usb.clone();
                let mut devices = blocking(move || usb.exportable()).await?;
                let allowed = self.paired_client(&client)?;
                devices.retain(|d| may_use(&allowed, &d.entry));
                debug!("sending device list: {} devices", devices.len());
                writer.write_all(&encode_devlist_reply(&devices)).await
            },
            Request::Import(busid) => self.import(&busid, client, reader, writer).await,
        }
    }

    /// The operation phase up to and including the request. Returns nothing if
    /// the client was refused, or only wanted to pair.
    async fn open(&self, mut stream: TcpStream, peer: SocketAddr) -> UsbIpResult<Option<Opened>> {
        let op = read_op(&mut stream).await?;
        match (op.code.get(), &self.keyring) {
            (OP_REQ_PAIR, Some(keyring)) => {
                let name = self.config.name.clone().unwrap_or_else(own_name);
                pair(&mut stream, keyring, &name).await?;
                Ok(None)
            },
            (OP_REQ_SESSION, Some(keyring)) => {
                let decide = |key: &PublicKey, mode| {
                    Ok(match keyring.find(Role::Client, key)? {
                        None => Verdict::NotPaired,
                        Some(_) if mode == Mode::Plain && !self.config.accepts_plaintext() => {
                            Verdict::PlainNotAllowed
                        },
                        Some(client) => {
                            debug!(name = %client.name, "paired client");
                            Verdict::Accepted
                        },
                    })
                };
                let (keys, key, mode) =
                    server_session(&mut stream, keyring.identity(), decide).await?;
                let (read, write) = stream.into_split();
                let (reader, writer) = keys.wrap(buffered(read), write);
                let mut reader = WireReader::Secure(Box::new(reader));
                let writer = WireWriter::Secure(Box::new(writer));
                let op = read_op(&mut reader).await?;
                let request = read_request(&mut reader, op.code.get()).await?;
                let client = Client { peer, key: Some(key), plain_urbs: mode == Mode::Plain };
                Ok(Some((reader, writer, request, client)))
            },
            (OP_REQ_LEGACY_SECURE, _) => {
                warn!("refused an old AnyPlug client; update it and pair it");
                let reply = OpCommon::with_status(OP_REP_LEGACY_SECURE, STATUS_ST_NA);
                Ok(stream.write_all(reply.as_bytes()).await.map(|()| None)?)
            },
            (code, _) => {
                let request = read_request(&mut stream, code).await?;
                if !self.config.accepts_unpaired() {
                    warn!(
                        "refused a client that is not paired; pair it with \"usbip-server pair\", \
                         or use --allow-unpaired for clients that cannot, such as the kernel's usbip"
                    );
                    let code = match request {
                        Request::DeviceList => OP_REP_DEVLIST,
                        Request::Import(_) => OP_REP_IMPORT,
                    };
                    let reply = OpCommon::with_status(code, STATUS_ST_NA);
                    return Ok(stream.write_all(reply.as_bytes()).await.map(|()| None)?);
                }
                let (read, write) = stream.into_split();
                let client = Client { peer, key: None, plain_urbs: true };
                let reader = WireReader::Plain(buffered(read));
                Ok(Some((reader, WireWriter::Plain(write), request, client)))
            },
        }
    }

    async fn import<R, W>(
        &self,
        busid: &str,
        client: Client,
        mut reader: WireReader<R>,
        mut writer: WireWriter<W>,
    ) -> UsbIpResult<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + WireSink + AsRef<TcpStream> + Unpin,
    {
        let cancel = self.shutdown.child_token();
        let (export, device) = match self.open_when_released(busid, client, cancel.clone()).await {
            Ok(opened) => opened,
            Err((status, e)) => {
                warn!(%busid, status, "import refused: {e}");
                let reply = OpCommon::with_status(OP_REP_IMPORT, status);
                return writer.write_all(reply.as_bytes()).await;
            },
        };
        if device.interfaces.iter().any(|i| i.class == CLASS_MASS_STORAGE) {
            // Bulk data does not belong in the voice queue of a Wi-Fi network.
            clear_low_latency(writer.get_ref().as_ref());
        }
        info!(%busid, paired = client.key.is_some(), encrypted = !client.plain_urbs, "device imported");

        let bandwidth =
            self.config.per_client_bandwidth.unwrap_or(self.config.max_bandwidth).into_bucket();
        let result = async {
            writer.write_all(&encode_import_reply(&device.entry)).await?;
            if client.plain_urbs {
                reader = reader.into_plain()?;
                writer = writer.into_plain();
            }
            session::run(reader, writer, export.usb.clone(), cancel, bandwidth).await
        }
        .await;

        // Closing waits for cancelled transfers and talks to the device.
        let closed = blocking(move || drop(export)).await;
        match result {
            Ok(end) => info!(%busid, "session ended: {end:?}"),
            Err(e) => return Err(e),
        }
        closed
    }

    /// The current entry of a client that has proven its key. Fails if it was
    /// revoked since.
    fn paired_client(&self, client: &Client) -> UsbIpResult<Option<Peer>> {
        let (Some(key), Some(keyring)) = (&client.key, &self.keyring) else { return Ok(None) };
        let revoked = || ErrorKind::NotPaired("the client was just revoked".into()).into();
        keyring.find(Role::Client, key)?.ok_or_else(revoked).map(Some)
    }

    /// Like [`Self::open_export`], but gives another session [`RELEASE_GRACE`]
    /// to release the device.
    async fn open_when_released(
        &self,
        busid: &str,
        client: Client,
        cancel: CancellationToken,
    ) -> Result<(ActiveExport, ExportedDevice), (u32, UsbIpError)> {
        let deadline = tokio::time::Instant::now() + RELEASE_GRACE;
        loop {
            // Before the attempt, so that a release right after it counts.
            let released = self.exports.released();
            let opened = self.open_export(busid, client, cancel.clone()).await;
            let reserved =
                matches!(&opened, Err((_, e)) if matches!(e.kind(), ErrorKind::DeviceBusy(_)));
            if !reserved {
                return opened;
            }
            tokio::select! {
                _ = cancel.cancelled() => return opened,
                waited = tokio::time::timeout_at(deadline, released) => {
                    if waited.is_err() {
                        return opened;
                    }
                },
            }
        }
    }

    /// Reserve and claim a device. On failure returns the status to report;
    /// everything acquired so far has been released again.
    async fn open_export(
        &self,
        busid: &str,
        client: Client,
        cancel: CancellationToken,
    ) -> Result<(ActiveExport, ExportedDevice), (u32, UsbIpError)> {
        let usb = self.usb.clone();
        let exports = self.exports.clone();
        let busid = busid.to_string();
        let allowed = self.paired_client(&client).map_err(|e| (STATUS_ST_DEV_ERR, e))?;
        blocking(move || {
            // To a client, devices it may not use do not exist.
            let device =
                usb.find(&busid).filter(|d| may_use(&allowed, &d.entry)).ok_or_else(|| {
                    (STATUS_ST_NODEV, UsbIpError::from(ErrorKind::DeviceNotFound(busid.clone())))
                })?;
            let guard = exports
                .reserve_for(client.peer, client.key, device.entry.clone(), cancel)
                .ok_or_else(|| {
                    (STATUS_ST_DEV_BUSY, UsbIpError::from(ErrorKind::DeviceBusy(busid.clone())))
                })?;
            let session = usb.open(&busid).map_err(|e| (import_status(&e), e))?;
            Ok((ActiveExport { usb: session, _guard: guard }, device))
        })
        .await
        .unwrap_or_else(|e| Err((STATUS_ST_DEV_ERR, e)))
    }
}

/// Clients that need not be paired may use everything.
fn may_use(client: &Option<Peer>, entry: &UsbIpDeviceEntry) -> bool {
    client.as_ref().is_none_or(|client| client.may_use(entry.vid(), entry.pid()))
}

/// Pairing attempts are logged, since failed ones may be an attack.
async fn pair(stream: &mut TcpStream, keyring: &Keyring, name: &str) -> UsbIpResult<()> {
    match server_pair(stream, keyring, name).await? {
        Ok(client) => {
            info!(name = %client.name, fingerprint = %client.key.fingerprint(), "paired a client");
        },
        Err(PairingRefusal::NotOpen) => {
            warn!("a client tried to pair, but there is no valid code; see \"usbip-server pair\"");
        },
        Err(PairingRefusal::WrongCode { attempts_left: 0 }) => {
            warn!("too many wrong pairing codes, the current one is no longer valid");
        },
        Err(PairingRefusal::WrongCode { attempts_left }) => {
            warn!(attempts_left, "a client tried to pair with a wrong code");
        },
    }
    Ok(())
}

fn own_name() -> String {
    gethostname::gethostname().to_string_lossy().into_owned()
}

fn buffered(read: OwnedReadHalf) -> BufReader<OwnedReadHalf> {
    BufReader::with_capacity(16 * 1024, read)
}

fn canonical(peer: SocketAddr) -> SocketAddr {
    match peer.ip().to_canonical() {
        // An IPv6 address also has a scope that must be kept.
        IpAddr::V6(_) => peer,
        v4 => SocketAddr::new(v4, peer.port()),
    }
}

fn import_status(e: &UsbIpError) -> u32 {
    match e.kind() {
        ErrorKind::DeviceNotFound(_)
        | ErrorKind::Usb(UsbErrorCode::NoDevice | UsbErrorCode::NotFound) => STATUS_ST_NODEV,
        ErrorKind::DeviceBusy(_) | ErrorKind::Usb(UsbErrorCode::Busy) => STATUS_ST_DEV_BUSY,
        _ => STATUS_ST_DEV_ERR,
    }
}

/// Run a blocking USB call off the async threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> UsbIpResult<T> {
    spawn_blocking(f)
        .await
        .map_err(|e| UsbIpError::from(std::io::Error::other(format!("USB worker failed: {e}"))))
}

async fn read_op<R: AsyncRead + Unpin>(reader: &mut R) -> UsbIpResult<OpCommon> {
    let mut buf = [0u8; OpCommon::SIZE];
    reader.read_exact(&mut buf).await?;
    let op = OpCommon::read_from_bytes(&buf).expect("buffer has the exact size");
    if op.version.get() != USBIP_VERSION {
        return Err(UsbIpError::from(ErrorKind::Protocol(format!(
            "unsupported protocol version 0x{:04x}",
            op.version.get()
        ))));
    }
    Ok(op)
}

async fn read_request<R: AsyncRead + Unpin>(reader: &mut R, code: u16) -> UsbIpResult<Request> {
    match code {
        OP_REQ_DEVLIST => Ok(Request::DeviceList),
        OP_REQ_IMPORT => {
            let mut field = [0u8; BUSID_SIZE];
            reader.read_exact(&mut field).await?;
            // An unreadable busid cannot match a device, which yields a
            // proper "no such device" reply.
            Ok(Request::Import(parse_busid_field(&field).unwrap_or("").to_string()))
        },
        other => Err(UsbIpError::from(ErrorKind::Protocol(format!(
            "unexpected operation 0x{other:04x}"
        )))),
    }
}
