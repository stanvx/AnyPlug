//! USB/IP Client Daemon — persistent background service.
//!
//! Runs as a systemd service, auto-connects to configured servers/devices,
//! survives login/logout cycles, and exposes a Unix domain socket for CLI
//! control (connect/disconnect/status commands).
//!
//! ## Architecture
//!
//! ```text
//! systemd -> usbip-client daemon
//!              |
//!              |- Unix socket listener: connect, disconnect, status, shutdown
//!              |
//!              '- one monitor per device: imports it, reconnects with backoff
//! ```
//!
//! A managed device is retried after every kind of failure, since the server
//! may be off or the device unplugged at the moment. SIGTERM, SIGINT and the
//! shutdown command detach all devices before the daemon exits.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tracing::{error, info};

use usbip_core::address::ServerAddr;
use usbip_core::error::*;

use crate::client::{Client, ClientConfig, Security};
use crate::imported::{ImportStatus, Monitor};

// ── Configuration ────────────────────────────────────────────────────────

/// Daemon configuration file format (TOML).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DaemonConfig {
    /// Socket path for the Unix domain socket.
    #[serde(default = "default_socket_path")]
    pub socket_path: PathBuf,
    /// List of servers/devices to auto-connect.
    #[serde(default)]
    pub connections: Vec<ConnectionConfig>,
}

/// A single auto-connect target.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ConnectionConfig {
    /// Server, as `host`, `host:port` or `[ipv6]:port`.
    pub server: ServerAddr,
    /// USB bus ID to import.
    pub busid: String,
    /// Only connect if the server is paired. Paired servers are encrypted
    /// anyway.
    #[serde(default)]
    pub encrypt: bool,
    /// Do not encrypt the USB data of a paired server.
    #[serde(default)]
    pub plaintext: bool,
}

fn default_socket_path() -> PathBuf {
    let dir = default_run_dir();
    dir.join("usbip-client.sock")
}

fn default_run_dir() -> PathBuf {
    // Prefer /var/run for system-wide operation; fall back to user runtime dir.
    let system_run = PathBuf::from("/var/run/usbip-client");
    if system_run.exists() {
        return system_run;
    }
    if let Some(runtime) = dirs::runtime_dir() {
        runtime.join("usbip-client")
    } else if let Some(data) = dirs::data_local_dir() {
        data.join("usbip-client")
    } else {
        PathBuf::from("/tmp/usbip-client")
    }
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self { socket_path: default_socket_path(), connections: Vec::new() }
    }
}

impl DaemonConfig {
    /// Load config from a TOML file. Returns `Ok(Default)` if the file
    /// doesn't exist (so the daemon can still start without a config).
    pub fn load(path: &Path) -> UsbIpResult<Self> {
        if !path.exists() {
            info!("No config file at {}, using defaults", path.display());
            return Ok(Self::default());
        }
        let content = fs::read_to_string(path).map_err(ErrorKind::Io)?;
        let config: Self = toml::from_str(&content)
            .map_err(|e| ErrorKind::InvalidMessage(format!("bad config: {}", e)))?;
        Ok(config)
    }

    /// Default config paths, searched in order.
    pub fn default_paths() -> Vec<PathBuf> {
        let mut paths = Vec::new();
        paths.push(PathBuf::from("/etc/usbip-client/config.toml"));
        if let Some(config) = dirs::config_dir() {
            paths.push(config.join("usbip-client").join("config.toml"));
        }
        paths
    }

    /// Find the first existing config file, or return None.
    pub fn find_config() -> Option<PathBuf> {
        Self::default_paths().into_iter().find(|p| p.exists())
    }
}

// ── Unix socket protocol messages ───────────────────────────────────────

/// Command sent from CLI to daemon over the Unix socket.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "command", content = "args")]
pub enum DaemonCommand {
    /// Connect to a server and import a device.
    Connect {
        server: ServerAddr,
        busid: String,
        #[serde(default)]
        encrypt: bool,
        #[serde(default)]
        plaintext: bool,
    },
    /// Disconnect an imported device.
    Disconnect { busid: String },
    /// Query daemon status (connected devices, etc.).
    Status,
    /// Gracefully shut down the daemon.
    Shutdown,
}

/// Response from daemon to CLI.
#[derive(Debug, Serialize, Deserialize)]
pub struct DaemonResponse {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connections: Option<Vec<ConnectionStatus>>,
}

impl DaemonResponse {
    fn ok(message: String) -> Self {
        Self { status: "ok".to_string(), message: Some(message), connections: None }
    }

    fn error(message: String) -> Self {
        Self { status: "error".to_string(), message: Some(message), connections: None }
    }
}

/// Status of a single connection managed by the daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionStatus {
    pub server: ServerAddr,
    pub busid: String,
    /// "connected", "connecting", "disconnected" or "error: ...".
    pub state: String,
    pub error: Option<String>,
}

// ── Daemon manager ──────────────────────────────────────────────────────

/// A device the daemon keeps imported.
struct ManagedConnection {
    config: ConnectionConfig,
    monitor: Monitor,
}

/// State shared with the socket handlers.
struct Shared {
    client: Client,
    connections: Mutex<Vec<ManagedConnection>>,
    shutdown: CancellationToken,
}

impl Shared {
    /// Start importing a device unless it is managed already.
    async fn add(&self, config: ConnectionConfig) -> UsbIpResult<bool> {
        let mut connections = self.connections.lock().await;
        // Checked under the lock: `run` cancels first and then empties the list.
        if self.shutdown.is_cancelled() {
            return Err(ErrorKind::ConnectionClosed.into());
        }
        if connections
            .iter()
            .any(|c| c.config.busid == config.busid && c.config.server == config.server)
        {
            return Ok(false);
        }
        let client =
            self.client.with_security(Security::from_flags(config.encrypt, config.plaintext));
        let monitor = client.maintain_device(config.server.clone(), &config.busid).await?;
        info!("Managing {} from {}", config.busid, config.server);
        connections.push(ManagedConnection { config, monitor });
        Ok(true)
    }

    /// Stop managing the first device that matches, and detach it.
    async fn remove(&self, matches: impl Fn(&ConnectionConfig) -> bool) -> bool {
        let removed = {
            let mut connections = self.connections.lock().await;
            let index = connections.iter().position(|c| matches(&c.config));
            index.map(|index| connections.remove(index))
        };
        match removed {
            Some(connection) => {
                connection.monitor.stop().await;
                true
            },
            None => false,
        }
    }
}

/// The main daemon manager.
pub struct DaemonManager {
    config: DaemonConfig,
    shared: Arc<Shared>,
}

impl DaemonManager {
    /// Create a new daemon manager with the given config.
    pub fn new(config: DaemonConfig) -> UsbIpResult<Self> {
        let client = Client::new(ClientConfig { use_mdns: false, ..Default::default() })?;
        Ok(Self::with_client(config, client))
    }

    /// Create a manager that imports devices through `client`.
    pub fn with_client(config: DaemonConfig, client: Client) -> Self {
        let shared = Shared {
            client,
            connections: Mutex::new(Vec::new()),
            shutdown: CancellationToken::new(),
        };
        Self { config, shared: Arc::new(shared) }
    }

    /// Run until [`Self::shutdown`] or a termination signal, then detach all
    /// devices.
    pub async fn run(&self) -> UsbIpResult<()> {
        let signal = termination_signal()?;
        let path = &self.config.socket_path;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        if path.exists() {
            // Left behind by a crash, unless someone still answers on it.
            if UnixStream::connect(path).await.is_ok() {
                return Err(ErrorKind::Io(std::io::Error::new(
                    std::io::ErrorKind::AddrInUse,
                    format!("another daemon is running on {}", path.display()),
                ))
                .into());
            }
            fs::remove_file(path)?;
        }
        let listener = UnixListener::bind(path)?;
        info!("Daemon listening on {}", path.display());

        let mut result = Ok(());
        for connection in &self.config.connections {
            if let Err(e) = self.shared.add(connection.clone()).await {
                self.shutdown();
                result = Err(e);
                break;
            }
        }
        tokio::select! {
            _ = self.shared.shutdown.cancelled() => {},
            _ = signal => {},
            _ = accept_loop(&listener, &self.shared) => {},
        }

        info!("Daemon shutting down");
        // Refuse further commands before detaching.
        self.shared.shutdown.cancel();
        while self.shared.remove(|_| true).await {}
        let _ = fs::remove_file(path);
        result
    }

    /// Gracefully shut down the daemon.
    pub fn shutdown(&self) {
        self.shared.shutdown.cancel();
    }
}

async fn accept_loop(listener: &UnixListener, shared: &Arc<Shared>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let shared = shared.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_connection(stream, &shared).await {
                        error!("Socket handler error: {e}");
                    }
                });
            },
            Err(e) => {
                error!("Failed to accept Unix socket connection: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            },
        }
    }
}

/// Resolves on SIGINT or SIGTERM. The handlers are installed immediately, so
/// no signal is missed between this call and the first poll.
pub fn termination_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {},
            _ = terminate.recv() => {},
        }
    })
}

// ── Unix domain socket handler ──────────────────────────────────────────

/// Handle a single CLI connection over the Unix socket.
async fn handle_connection(mut stream: UnixStream, shared: &Shared) -> UsbIpResult<()> {
    let (reader, mut writer) = stream.split();
    let mut buf_reader = BufReader::new(reader);
    let mut line = String::new();

    // Read one line per request (JSON per line)
    loop {
        line.clear();
        let bytes_read = buf_reader.read_line(&mut line).await.map_err(ErrorKind::Io)?;

        if bytes_read == 0 {
            break; // client disconnected
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let response = match serde_json::from_str::<DaemonCommand>(trimmed) {
            Ok(cmd) => handle_command(cmd, shared).await,
            Err(e) => DaemonResponse::error(format!("invalid command: {e}")),
        };

        let response_json = serde_json::to_string(&response)
            .map_err(|e| ErrorKind::Serialization(format!("serialization error: {}", e)))?;

        writer.write_all(response_json.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        writer.flush().await?;

        // If shutdown was requested, stop handling further commands
        if shared.shutdown.is_cancelled() {
            break;
        }
    }

    Ok(())
}

/// Process a single daemon command.
async fn handle_command(cmd: DaemonCommand, shared: &Shared) -> DaemonResponse {
    if shared.shutdown.is_cancelled() {
        return DaemonResponse::error("the daemon is shutting down".into());
    }
    match cmd {
        DaemonCommand::Connect { server, busid, encrypt, plaintext } => {
            connect(ConnectionConfig { server, busid, encrypt, plaintext }, shared).await
        },

        DaemonCommand::Disconnect { busid } => {
            if shared.remove(|c| c.busid == busid).await {
                info!("Disconnected device {busid}");
                DaemonResponse::ok(format!("disconnected {busid}"))
            } else {
                DaemonResponse::error(format!("no connection found for busid {busid}"))
            }
        },

        DaemonCommand::Status => {
            let connections = shared.connections.lock().await;
            DaemonResponse {
                status: "ok".to_string(),
                message: None,
                connections: Some(connections.iter().map(connection_status).collect()),
            }
        },

        DaemonCommand::Shutdown => {
            info!("Shutdown requested via Unix socket");
            shared.shutdown.cancel();
            DaemonResponse::ok("shutting down".into())
        },
    }
}

/// Start managing a device and report how the first attempt went. If it fails
/// the device is not managed.
async fn connect(config: ConnectionConfig, shared: &Shared) -> DaemonResponse {
    let (server, busid) = (config.server.clone(), config.busid.clone());
    match shared.add(config).await {
        Ok(true) => {},
        Ok(false) => return DaemonResponse::ok(format!("already managing {busid} from {server}")),
        Err(e) => return DaemonResponse::error(format!("import failed: {e}")),
    }
    let same = |c: &ConnectionConfig| c.busid == busid && c.server == server;
    let status =
        shared.connections.lock().await.iter().find(|c| same(&c.config)).map(|c| c.monitor.watch());
    let outcome = match status {
        Some(mut status) => {
            let first = status.wait_for(|s| *s != ImportStatus::Connecting).await;
            first.map(|s| s.clone()).unwrap_or(ImportStatus::Stopped(None))
        },
        None => ImportStatus::Stopped(None),
    };
    match outcome {
        ImportStatus::Attached => DaemonResponse::ok(format!("imported {busid} from {server}")),
        ImportStatus::Retrying(reason) | ImportStatus::Stopped(Some(reason)) => {
            shared.remove(same).await;
            DaemonResponse::error(format!("import failed: {reason}"))
        },
        ImportStatus::Connecting | ImportStatus::Stopped(None) => {
            DaemonResponse::error("disconnected before the import finished".into())
        },
    }
}

fn connection_status(connection: &ManagedConnection) -> ConnectionStatus {
    let (state, error) = match connection.monitor.status() {
        ImportStatus::Connecting => ("connecting".to_string(), None),
        ImportStatus::Attached => ("connected".to_string(), None),
        ImportStatus::Retrying(e) | ImportStatus::Stopped(Some(e)) => {
            (format!("error: {e}"), Some(e))
        },
        ImportStatus::Stopped(None) => ("disconnected".to_string(), None),
    };
    ConnectionStatus {
        server: connection.config.server.clone(),
        busid: connection.config.busid.clone(),
        state,
        error,
    }
}

// ── Control client (used by the CLI to talk to the daemon) ──────────────

/// Connect to a running daemon's Unix socket and send a command.
/// Returns the parsed response.
pub async fn send_daemon_command(
    socket_path: &Path,
    cmd: &DaemonCommand,
) -> UsbIpResult<DaemonResponse> {
    let mut stream = UnixStream::connect(socket_path).await.map_err(|e| {
        let hint = match e.kind() {
            std::io::ErrorKind::PermissionDenied => "use sudo",
            _ => "start it with: sudo systemctl start usbip-client",
        };
        let message = format!("cannot reach the client service ({e}); {hint}");
        ErrorKind::Io(std::io::Error::new(e.kind(), message))
    })?;

    let cmd_json = serde_json::to_string(cmd)
        .map_err(|e| ErrorKind::Serialization(format!("serialization error: {}", e)))?;

    stream.write_all(cmd_json.as_bytes()).await?;
    stream.write_all(b"\n").await?;
    stream.flush().await?;

    // Read response (one line)
    let mut buf = String::new();
    let mut reader = BufReader::new(&mut stream);
    reader.read_line(&mut buf).await.map_err(ErrorKind::Io)?;

    let response: DaemonResponse = serde_json::from_str(buf.trim())
        .map_err(|e| ErrorKind::InvalidMessage(format!("invalid response: {}", e)))?;

    Ok(response)
}
