//! Owns the server, its runtime and the virtual gamepads.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::Serialize;
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

use usbip_core::address::listen;
use usbip_core::error::UsbIpResult;
use usbip_core::keyring::{Keyring, Role};
use usbip_server::virtual_gamepad::{Gamepad, GamepadBackend, GamepadBus, GamepadState};
use usbip_server::{Server, ServerConfig};

pub const CONTROLLERS: usize = 4;
/// How often the status is compared with what was last announced.
const STATUS_INTERVAL: Duration = Duration::from_millis(500);

type Changed = Arc<dyn Fn() + Send + Sync>;

#[derive(Serialize)]
struct Status {
    sharing: bool,
    pairing: bool,
    computers: Vec<Computer>,
    controllers: Vec<Controller>,
}

#[derive(Serialize)]
struct Computer {
    name: String,
    fingerprint: String,
}

#[derive(Serialize)]
struct Controller {
    controller: usize,
    fingerprint: Option<String>,
}

struct Running {
    server: Arc<Server>,
    bus: GamepadBus,
    port: u16,
    task: JoinHandle<()>,
}

#[derive(Default)]
struct Inner {
    running: Option<Running>,
    connected: [bool; CONTROLLERS],
}

pub struct Engine {
    /// Fixed, so that input never waits for a lock that `start` or `stop` hold.
    gamepads: [Gamepad; CONTROLLERS],
    keyring: Keyring,
    config: ServerConfig,
    changed: Changed,
    inner: Arc<Mutex<Inner>>,
    /// Serializes `start` and `stop`, which wait for the runtime.
    switching: Mutex<()>,
    runtime: Runtime,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn status(keyring: &Keyring, inner: &Mutex<Inner>) -> UsbIpResult<String> {
    let computers = keyring.peers(Role::Client)?;
    let pairing = keyring.is_pairing_open()?;
    let inner = lock(inner);
    let user = |controller: usize| {
        let busid = Gamepad::new(controller as u8).busid();
        let export = inner.running.as_ref()?.server.exports.get(&busid)?;
        export.client.map(|key| key.fingerprint())
    };
    let status = Status {
        sharing: inner.running.as_ref().is_some_and(|r| !r.task.is_finished()),
        pairing,
        computers: computers
            .into_iter()
            .map(|c| Computer { fingerprint: c.key.fingerprint(), name: c.name })
            .collect(),
        controllers: (0..CONTROLLERS)
            .filter(|i| inner.connected[*i])
            .map(|controller| Controller { controller, fingerprint: user(controller) })
            .collect(),
    };
    Ok(serde_json::to_string(&status).map_err(std::io::Error::other)?)
}

impl Engine {
    pub fn new(directory: &Path, name: &str, changed: Changed) -> UsbIpResult<Self> {
        // Only the accept loop and the status run here. Each connection has a
        // thread of its own.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("anyplug")
            .enable_all()
            .build()?;
        Ok(Self {
            gamepads: std::array::from_fn(|i| Gamepad::new(i as u8)),
            keyring: Keyring::open(Some(directory))?,
            config: ServerConfig {
                name: Some(name.into()),
                state_dir: Some(directory.into()),
                ..ServerConfig::default()
            },
            changed,
            inner: Arc::default(),
            switching: Mutex::new(()),
            runtime,
        })
    }

    pub fn start(&self, port: u16) -> UsbIpResult<u16> {
        let _switching = lock(&self.switching);
        if let Some(running) = &lock(&self.inner).running {
            if !running.task.is_finished() {
                return Ok(running.port);
            }
        }
        let (backend, bus) = GamepadBackend::new();
        let (server, listener) = self.runtime.block_on(async {
            let server = Server::with_backend(self.config.clone(), Box::new(backend)).await?;
            Ok::<_, usbip_core::UsbIpError>((server, listen("::", port).await?))
        })?;
        let port = listener.local_addr()?.port();
        let server = Arc::new(server);
        let task = self.runtime.spawn(serve(
            server.clone(),
            listener,
            self.keyring.clone(),
            Arc::downgrade(&self.inner),
            self.changed.clone(),
        ));
        let mut inner = lock(&self.inner);
        for (gamepad, _) in self.gamepads.iter().zip(inner.connected).filter(|(_, c)| *c) {
            bus.plug(gamepad.clone());
        }
        inner.running = Some(Running { server, bus, port, task });
        Ok(port)
    }

    pub fn stop(&self) {
        let _switching = lock(&self.switching);
        let Some(running) = lock(&self.inner).running.take() else { return };
        running.server.shutdown();
        let _ = self.runtime.block_on(running.task);
    }

    pub fn set_connected(&self, controller: usize, connected: bool) {
        let Some(gamepad) = self.gamepads.get(controller) else { return };
        if !connected {
            gamepad.set_state(GamepadState::default());
        }
        let mut inner = lock(&self.inner);
        if std::mem::replace(&mut inner.connected[controller], connected) == connected {
            return;
        }
        if let Some(running) = &inner.running {
            match connected {
                true => running.bus.plug(gamepad.clone()),
                false => running.bus.unplug(&gamepad.busid()),
            }
        }
    }

    pub fn set_state(&self, controller: usize, state: GamepadState) {
        if let Some(gamepad) = self.gamepads.get(controller) {
            gamepad.set_state(state);
        }
    }

    pub fn open_pairing(&self, minutes: u32) -> UsbIpResult<String> {
        let lifetime = Duration::from_secs(u64::from(minutes.clamp(1, 60)) * 60);
        self.keyring.open_pairing(lifetime).map(|code| code.to_string())
    }

    pub fn close_pairing(&self) -> UsbIpResult<()> {
        self.keyring.close_pairing()
    }

    pub fn forget(&self, fingerprint: &str) -> UsbIpResult<()> {
        self.keyring.revoke(Role::Client, fingerprint).map(drop)
    }

    pub fn status(&self) -> UsbIpResult<String> {
        status(&self.keyring, &self.inner)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Serve computers, and announce changes meanwhile. No announcement is made
/// after this has ended.
async fn serve(
    server: Arc<Server>,
    listener: tokio::net::TcpListener,
    keyring: Keyring,
    inner: std::sync::Weak<Mutex<Inner>>,
    changed: Changed,
) {
    let announce = async {
        let mut last = None;
        loop {
            let now = inner.upgrade().and_then(|inner| status(&keyring, &inner).ok());
            if now.is_some() && now != last {
                last = now;
                changed();
            }
            tokio::time::sleep(STATUS_INTERVAL).await;
        }
    };
    tokio::select! {
        _ = server.serve(listener) => {},
        _ = announce => {},
    }
}
