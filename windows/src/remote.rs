//! Remote devices for the GUI: finds servers, lists and connects devices in
//! the background.
//!
//! The GUI thread only reads a snapshot, and is woken up when it changes.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use usbip_client::{Client, ClientConfig, DriverStatus, ImportStatus, ImportedDevice};
use usbip_core::address::ServerAddr;
use usbip_core::error::{ErrorKind, UsbIpError};

use crate::connect::computer_name;

const STATUS_INTERVAL: Duration = Duration::from_millis(250);

/// A device on a server, as entered by the user.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct DeviceKey {
    pub server: String,
    pub busid: String,
}

#[derive(Debug, Clone)]
pub struct RemoteDeviceInfo {
    pub busid: String,
    pub name: String,
}

#[derive(Debug, Clone, Default)]
pub enum Listing {
    #[default]
    None,
    Loading,
    Devices {
        server: String,
        devices: Vec<RemoteDeviceInfo>,
    },
    /// The server only serves paired computers. Holds what went wrong when
    /// trying to pair, if that has been tried.
    NotPaired {
        server: String,
        error: Option<String>,
    },
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    Connected,
    Reconnecting(String),
    Disconnecting,
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct ConnectionInfo {
    pub name: String,
    pub state: ConnectionState,
}

/// What the GUI shows.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// None while looking for the driver.
    pub driver: Option<DriverStatus>,
    pub discovering: bool,
    /// None before the first search.
    pub servers: Option<Vec<String>>,
    pub discovery_error: Option<String>,
    pub listing: Listing,
    pub connections: BTreeMap<DeviceKey, ConnectionInfo>,
}

struct Task {
    stop: CancellationToken,
    handle: JoinHandle<()>,
}

pub struct Remote {
    runtime: Handle,
    client: Client,
    shared: Shared,
    tasks: BTreeMap<DeviceKey, Task>,
}

#[derive(Clone)]
struct Shared {
    snapshot: Arc<Mutex<Snapshot>>,
    changed: Arc<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Snapshot> {
        self.snapshot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, change: impl FnOnce(&mut Snapshot)) {
        change(&mut self.lock());
        (self.changed)();
    }

    fn set_state(&self, key: &DeviceKey, state: ConnectionState) {
        let mut snapshot = self.lock();
        let Some(connection) = snapshot.connections.get_mut(key) else { return };
        if connection.state != state {
            connection.state = state;
            drop(snapshot);
            (self.changed)();
        }
    }
}

impl Remote {
    /// `changed` is called from other threads after each change.
    pub fn new(
        runtime: Handle,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        let client = Client::new(ClientConfig::default())?;
        let shared = Shared { snapshot: Arc::default(), changed: Arc::new(changed) };
        let remote = Self { runtime, client, shared, tasks: BTreeMap::new() };
        remote.check_driver();
        Ok(remote)
    }

    pub fn snapshot(&self) -> Snapshot {
        self.shared.lock().clone()
    }

    pub fn check_driver(&self) {
        let shared = self.shared.clone();
        shared.update(|s| s.driver = None);
        self.runtime.spawn_blocking(move || {
            let status = DriverStatus::detect();
            shared.update(|s| s.driver = Some(status));
        });
    }

    pub fn discover(&self) {
        let client = self.client.clone();
        let shared = self.shared.clone();
        shared.update(|s| s.discovering = true);
        self.runtime.spawn_blocking(move || {
            let result = client.discover_servers();
            shared.update(|s| {
                s.discovering = false;
                s.discovery_error = result.as_ref().err().map(|e| e.kind().to_string());
                s.servers =
                    result.ok().map(|found| found.iter().map(|addr| addr.to_string()).collect());
            });
        });
    }

    pub fn list(&self, server: String) {
        let client = self.client.clone();
        let shared = self.shared.clone();
        shared.update(|s| s.listing = Listing::Loading);
        self.runtime.spawn(async move {
            let listing = list(&client, server).await;
            shared.update(|s| s.listing = listing);
        });
    }

    /// Pair with a server and list its devices.
    pub fn pair(&self, server: String, code: String) {
        let client = self.client.clone();
        let shared = self.shared.clone();
        shared.update(|s| s.listing = Listing::Loading);
        self.runtime.spawn(async move {
            let paired = async {
                let addr = parse_address(&server)?;
                let code = code.parse().map_err(|e: UsbIpError| e.kind().to_string())?;
                let name = computer_name();
                client.pair(addr, &code, &name).await.map_err(|e| e.kind().to_string())
            };
            let listing = match paired.await {
                Ok(_) => list(&client, server).await,
                Err(e) => Listing::NotPaired { server, error: Some(e) },
            };
            shared.update(|s| s.listing = listing);
        });
    }

    pub fn connect(&mut self, key: DeviceKey, name: String) {
        if self.tasks.get(&key).is_some_and(|task| !task.handle.is_finished()) {
            return;
        }
        let state = ConnectionState::Connecting;
        self.shared.update(|s| {
            s.connections.insert(key.clone(), ConnectionInfo { name, state });
        });
        let stop = CancellationToken::new();
        let handle = self.runtime.spawn(keep_connected(
            self.client.clone(),
            key.clone(),
            stop.clone(),
            self.shared.clone(),
        ));
        self.tasks.insert(key, Task { stop, handle });
    }

    /// Detach a device, or remove one that failed from the list.
    pub fn disconnect(&mut self, key: &DeviceKey) {
        match self.tasks.get(key) {
            Some(task) if !task.handle.is_finished() => {
                self.shared.set_state(key, ConnectionState::Disconnecting);
                task.stop.cancel();
            },
            _ => self.shared.update(|s| {
                s.connections.remove(key);
            }),
        }
    }

    /// Detach everything and wait for it.
    pub fn disconnect_all(&mut self) {
        let tasks = std::mem::take(&mut self.tasks);
        for task in tasks.values() {
            task.stop.cancel();
        }
        self.runtime.block_on(async {
            for task in tasks.into_values() {
                let _ = task.handle.await;
            }
        });
    }
}

async fn list(client: &Client, server: String) -> Listing {
    let addr = match parse_address(&server) {
        Ok(addr) => addr,
        Err(e) => return Listing::Failed(e),
    };
    match client.list_remote_devices(addr).await {
        Ok(devices) => Listing::Devices {
            devices: devices
                .iter()
                .map(|d| RemoteDeviceInfo {
                    busid: d.busid_str().to_string(),
                    name: format!("{:04x}:{:04x}", d.vid(), d.pid()),
                })
                .collect(),
            server,
        },
        Err(e) if matches!(e.kind(), ErrorKind::NotPaired(_)) => {
            tracing::info!("{}", e.kind());
            Listing::NotPaired { server, error: None }
        },
        Err(e) => Listing::Failed(e.kind().to_string()),
    }
}

fn parse_address(server: &str) -> Result<ServerAddr, String> {
    if server.trim().is_empty() {
        return Err("Enter the address of the server, such as 192.168.1.10".into());
    }
    server.parse().map_err(|e: UsbIpError| e.kind().to_string())
}

/// Runs until the device is detached for good, or `stop` is cancelled.
async fn keep_connected(client: Client, key: DeviceKey, stop: CancellationToken, shared: Shared) {
    let import = async {
        let addr = parse_address(&key.server)?;
        client.import_device(addr, &key.busid).await.map_err(|e| e.kind().to_string())
    };
    let imported = tokio::select! {
        // Dropping the import detaches a device that was about to be attached.
        _ = stop.cancelled() => None,
        imported = import => Some(imported),
    };
    let result = match imported {
        None => Ok(()),
        Some(Ok(device)) => watch_device(device, &key, &stop, &shared).await,
        Some(Err(e)) => Err(e),
    };
    match result {
        Ok(()) => shared.update(|s| {
            s.connections.remove(&key);
        }),
        Err(e) => shared.set_state(&key, ConnectionState::Failed(e)),
    }
}

async fn watch_device(
    device: ImportedDevice,
    key: &DeviceKey,
    stop: &CancellationToken,
    shared: &Shared,
) -> Result<(), String> {
    loop {
        shared.set_state(
            key,
            match device.status() {
                ImportStatus::Attached => ConnectionState::Connected,
                ImportStatus::Connecting => ConnectionState::Connecting,
                ImportStatus::Retrying(reason) => ConnectionState::Reconnecting(reason),
                ImportStatus::Stopped(None) => return Ok(()),
                ImportStatus::Stopped(Some(reason)) => return Err(reason),
            },
        );
        tokio::select! {
            _ = stop.cancelled() => {
                shared.set_state(key, ConnectionState::Disconnecting);
                device.detach().await;
                return Ok(());
            },
            _ = tokio::time::sleep(STATUS_INTERVAL) => {},
        }
    }
}
