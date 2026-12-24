//! USB/IP server: accepts connections, answers device lists, runs imports.
//!
//! ```text
//! serve()
//!   ├─ accept loop, one thread per connection
//!   │    ├─ optional encrypted tunnel (OP_REQ_SECURE)
//!   │    ├─ OP_REQ_DEVLIST -> OP_REP_DEVLIST, close
//!   │    └─ OP_REQ_IMPORT  -> OP_REP_IMPORT, then the URB phase (session.rs)
//!   └─ hotplug task: ends sessions of detached devices, refreshes mDNS
//! ```

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::{spawn_blocking, JoinSet};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, info_span, warn, Instrument};
use uuid::Uuid;
use zerocopy::{FromBytes, IntoBytes};

use usbip_core::address::listen;
use usbip_core::error::{ErrorKind, UsbErrorCode, UsbIpError, UsbIpResult};
use usbip_core::net::{clear_low_latency, configure_tcp};
use usbip_core::protocol::{
    encode_devlist_reply, encode_import_reply, parse_busid_field, ExportedDevice, OpCommon,
    UsbIpDeviceEntry, BUSID_SIZE, OP_REP_DEVLIST, OP_REP_IMPORT, OP_REQ_DEVLIST, OP_REQ_IMPORT,
    OP_REQ_SECURE, STATUS_ST_DEV_BUSY, STATUS_ST_DEV_ERR, STATUS_ST_NA, STATUS_ST_NODEV,
};
use usbip_core::secure::{server_handshake, WireReader, WireWriter};
use usbip_core::USBIP_VERSION;

use crate::api;
use crate::bandwidth::BandwidthLimit;
use crate::discovery::{MdnsAdvertiser, MdnsBrowserImpl};
use crate::exports::{ExportGuard, ExportRegistry};
use crate::hotplug::{HotplugEvent, HotplugMonitor};
use crate::importer::build_remote_importer;
use crate::metrics;
use crate::outbox::WireSink;
use crate::session;
use crate::usb::UsbDeviceManager;
use crate::usb_backend::{UsbBackend, UsbSession};

/// Time a client has to complete the operation phase.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Time sessions have to release their devices when the server stops.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
/// Connections served at once; further ones wait in the listen backlog.
const MAX_CONNECTIONS: usize = 256;
const CLASS_MASS_STORAGE: u8 = 0x08;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// IP address or host name. `::` means every address, IPv4 included.
    pub bind_address: String,
    pub port: u16,
    /// VID:PID pairs that may be listed and imported. Empty allows all.
    pub allowed_vid_pid: Vec<(u16, u16)>,
    /// Not enforced: there is no confirmation prompt yet. The server logs a
    /// warning when this is set.
    pub require_confirmation: bool,
    /// Refuse clients that do not open an encrypted tunnel. Clients may use
    /// one either way.
    pub encryption_enabled: bool,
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
            require_confirmation: true,
            encryption_enabled: false,
            tcp_nodelay: true,
            max_bandwidth: BandwidthLimit::unlimited(),
            per_client_bandwidth: None,
        }
    }
}

/// Global server state.
pub struct Server {
    pub usb: Arc<UsbDeviceManager>,
    /// Devices in use by remote clients.
    pub exports: Arc<ExportRegistry>,
    pub mdns: Option<Arc<MdnsAdvertiser>>,
    pub config: ServerConfig,
    hotplug: Mutex<Option<HotplugMonitor>>,
    shutdown: CancellationToken,
}

impl Server {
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
        let hotplug = usb.hotplug_source().map(HotplugMonitor::new).transpose()?;
        let usb = usb.with_allowlist(config.allowed_vid_pid.clone());
        let mdns = MdnsAdvertiser::new(&config.bind_address, config.port)
            .map_err(|e| info!("not advertising over mDNS: {}", e.kind()))
            .ok()
            .map(Arc::new);
        Ok(Self {
            usb: Arc::new(usb),
            exports: ExportRegistry::new(),
            mdns,
            config,
            hotplug: Mutex::new(hotplug),
            shutdown: CancellationToken::new(),
        })
    }

    /// Listen on the configured address until [`Self::shutdown`].
    pub async fn run(&self) -> UsbIpResult<()> {
        self.serve(self.bind().await?).await
    }

    /// Run the USB/IP server together with the REST API on `api_port`.
    pub async fn run_with_api(&self, api_port: u16) -> UsbIpResult<()> {
        let listener = self.bind().await?;
        let api_listener = listen(&self.config.bind_address, api_port).await?;
        info!("REST API listening on {}", api_listener.local_addr()?);
        let router = api::build_router(Arc::new(self.app_state(api_port)));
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

    /// Stop accepting clients, end all sessions and give the devices back.
    /// [`Self::run`] returns once that is done.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    /// Serve clients from `listener` until [`Self::shutdown`].
    pub async fn serve(&self, listener: TcpListener) -> UsbIpResult<()> {
        info!("USB/IP server listening on {}", listener.local_addr()?);
        if self.config.require_confirmation {
            warn!(
                "connection confirmation is not implemented: any client that can reach this \
                 port may import {}. Use --allow and --bind to restrict access, and \
                 --no-confirm to silence this warning",
                if self.config.allowed_vid_pid.is_empty() {
                    "every USB device"
                } else {
                    "the allowed devices"
                }
            );
        }
        self.advertise().await;

        let hotplug = self.hotplug.lock().unwrap_or_else(PoisonError::into_inner).take();
        let mut clients = JoinSet::new();
        tokio::select! {
            _ = self.shutdown.cancelled() => {},
            _ = self.accept_loop(&listener, &mut clients) => {},
            _ = self.hotplug_loop(hotplug) => {},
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
                        Ok(done) => {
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
    /// connection has ended.
    ///
    /// The shared runtime would pass a connection back and forth between its
    /// threads, which adds a wakeup to many URBs. A thread that belongs to one
    /// connection sleeps in the kernel until exactly its socket is readable.
    fn start_connection(
        &self,
        stream: TcpStream,
        peer: SocketAddr,
    ) -> std::io::Result<oneshot::Receiver<()>> {
        let stream = stream.into_std()?;
        let connection = self.connection(peer);
        let (finished, done) = oneshot::channel::<()>();
        std::thread::Builder::new().name("usbip-client".into()).spawn(move || {
            let _finished = finished;
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
            match runtime {
                Ok(runtime) => runtime.block_on(connection(stream)),
                Err(e) => warn!(%peer, "cannot serve client: {e}"),
            }
        })?;
        Ok(done)
    }

    fn connection(
        &self,
        peer: SocketAddr,
    ) -> impl FnOnce(std::net::TcpStream) -> BoxFuture<'static, ()> + Send + 'static {
        let connection = Connection {
            usb: self.usb.clone(),
            exports: self.exports.clone(),
            config: self.config.clone(),
            shutdown: self.shutdown.clone(),
        };
        let span = info_span!("client", %peer, correlation_id = %Uuid::now_v7());
        move |stream| {
            async move {
                debug!("connected");
                metrics::CLIENTS_CONNECTED.inc();
                // Registers the socket with the runtime of this thread.
                let result = match TcpStream::from_std(stream) {
                    Ok(stream) => connection.handle(stream, peer).await,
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
        let Some(mdns) = self.mdns.clone() else { return };
        let usb = self.usb.clone();
        let published = spawn_blocking(move || mdns.publish(&usb.list_devices())).await;
        if let Ok(Err(e)) = published {
            warn!("mDNS advertisement failed: {e}");
        }
    }

    /// Get list of exportable devices.
    pub async fn exportable_devices(&self) -> Vec<UsbIpDeviceEntry> {
        self.usb.list_devices()
    }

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
        // restarts; command line settings win for everything else.
        let mut config = api::load_config();
        config.bind_address = self.config.bind_address.clone();
        config.port = self.config.port;
        config.api_port = api_port;
        config.encryption_enabled = self.config.encryption_enabled;
        api::AppState {
            start_time: std::time::Instant::now(),
            exports: self.exports.clone(),
            imports: Arc::default(),
            device_lister: self.usb.clone(),
            mdns_browser,
            remote_importer: build_remote_importer(),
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
    shutdown: CancellationToken,
}

/// A client request from the operation phase.
enum Request {
    DeviceList,
    Import(String),
}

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
    async fn handle(self, mut stream: TcpStream, peer: SocketAddr) -> UsbIpResult<()> {
        configure_tcp(&stream, self.config.tcp_nodelay)?;

        let opening = async {
            let mut op = read_op(&mut stream).await?;
            let keys = if op.code.get() == OP_REQ_SECURE {
                Some(server_handshake(&mut stream).await?)
            } else {
                None
            };
            let encrypted = keys.is_some();
            let (read, write) = stream.into_split();
            let read = BufReader::with_capacity(16 * 1024, read);
            let (mut reader, writer) = match keys {
                Some(keys) => {
                    let (reader, writer) = keys.wrap(read, write);
                    (WireReader::Secure(Box::new(reader)), WireWriter::Secure(Box::new(writer)))
                },
                None => (WireReader::Plain(read), WireWriter::Plain(write)),
            };
            if encrypted {
                op = read_op(&mut reader).await?;
            }
            let request = read_request(&mut reader, op.code.get()).await?;
            Ok::<_, UsbIpError>((reader, writer, request, encrypted))
        };
        let (reader, mut writer, request, encrypted) = tokio::select! {
            _ = self.shutdown.cancelled() => return Ok(()),
            opened = tokio::time::timeout(HANDSHAKE_TIMEOUT, opening) => {
                opened.map_err(|_| UsbIpError::from(ErrorKind::Timeout))??
            },
        };

        if self.config.encryption_enabled && !encrypted {
            warn!("refused unencrypted client; it has to connect with --encrypt");
            let code = match request {
                Request::DeviceList => OP_REP_DEVLIST,
                Request::Import(_) => OP_REP_IMPORT,
            };
            return writer.write_all(OpCommon::with_status(code, STATUS_ST_NA).as_bytes()).await;
        }

        match request {
            Request::DeviceList => {
                let usb = self.usb.clone();
                let devices = blocking(move || usb.exportable()).await?;
                debug!("sending device list: {} devices", devices.len());
                writer.write_all(&encode_devlist_reply(&devices)).await
            },
            Request::Import(busid) => self.import(&busid, peer, reader, writer).await,
        }
    }

    async fn import<R, W>(
        &self,
        busid: &str,
        peer: SocketAddr,
        reader: R,
        mut writer: WireWriter<W>,
    ) -> UsbIpResult<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + WireSink + AsRef<TcpStream> + Unpin,
    {
        let cancel = self.shutdown.child_token();
        let (export, device) = match self.open_export(busid, peer, cancel.clone()).await {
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
        info!(%busid, encrypted = writer.is_encrypted(), "device imported");

        let bandwidth =
            self.config.per_client_bandwidth.unwrap_or(self.config.max_bandwidth).into_bucket();
        let result = match writer.write_all(&encode_import_reply(&device.entry)).await {
            Ok(()) => session::run(reader, writer, export.usb.clone(), cancel, bandwidth).await,
            Err(e) => Err(e),
        };

        // Closing waits for cancelled transfers and talks to the device.
        let closed = blocking(move || drop(export)).await;
        match result {
            Ok(end) => info!(%busid, "session ended: {end:?}"),
            Err(e) => return Err(e),
        }
        closed
    }

    /// Reserve and claim a device. On failure returns the status to report;
    /// everything acquired so far has been released again.
    async fn open_export(
        &self,
        busid: &str,
        peer: SocketAddr,
        cancel: CancellationToken,
    ) -> Result<(ActiveExport, ExportedDevice), (u32, UsbIpError)> {
        let usb = self.usb.clone();
        let exports = self.exports.clone();
        let busid = busid.to_string();
        blocking(move || {
            let device = usb.find(&busid).ok_or_else(|| {
                (STATUS_ST_NODEV, UsbIpError::from(ErrorKind::DeviceNotFound(busid.clone())))
            })?;
            let guard = exports.reserve(peer, device.entry.clone(), cancel).ok_or_else(|| {
                (STATUS_ST_DEV_BUSY, UsbIpError::from(ErrorKind::DeviceBusy(busid.clone())))
            })?;
            let session = usb.open(&busid).map_err(|e| (import_status(&e), e))?;
            Ok((ActiveExport { usb: session, _guard: guard }, device))
        })
        .await
        .unwrap_or_else(|e| Err((STATUS_ST_DEV_ERR, e)))
    }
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
