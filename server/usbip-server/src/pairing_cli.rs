//! The commands that pair and revoke clients.
//!
//! They work on the key files, which a running server reads for every new
//! connection. So they need no connection to the server, but have to run as the
//! user who runs it.

use std::time::Duration;

use tokio::time::{sleep, Instant};
use usbip_core::device_id::DeviceId;
use usbip_core::error::{ErrorKind, UsbIpResult};
use usbip_core::keyring::{Keyring, Peer, Role};

use crate::discovery::get_local_ip;

const POLL_INTERVAL: Duration = Duration::from_millis(300);

/// Show a pairing code and wait until a client has used it. The code stops
/// working when the future is dropped. An empty `allow` does not limit the client.
pub async fn pair(keyring: &Keyring, lifetime: Duration, allow: &[DeviceId]) -> UsbIpResult<()> {
    let before = keyring.peers(Role::Client)?;
    let code =
        keyring.open_limited_pairing(lifetime, (!allow.is_empty()).then(|| allow.to_vec()))?;
    let _close = CloseOnDrop(keyring);
    let minutes = lifetime.as_secs().div_ceil(60);
    println!("Pairing code: {code}");
    println!();
    let server = match get_local_ip() {
        Some(address) => address.to_string(),
        None => gethostname::gethostname().to_string_lossy().into_owned(),
    };
    println!("Enter it on the other computer within {minutes} min:");
    println!("  Linux:    sudo usbip-client pair {server} {code}");
    println!("  Windows:  anyplug pair-with {server} {code}, or \"Pair\" in the window");
    if !keyring.state().server_is_running() {
        println!();
        println!("Warning: no running server uses {}.", keyring.state().path().display());
        println!("Start it, or run this command as the user who runs the server.");
    }

    let deadline = Instant::now() + lifetime;
    loop {
        sleep(POLL_INTERVAL).await;
        if let Some(client) =
            keyring.peers(Role::Client)?.into_iter().find(|client| !before.contains(client))
        {
            println!();
            println!("Paired with {}", describe(&client));
            return Ok(());
        }
        if !keyring.is_pairing_open()? {
            let reason = if Instant::now() < deadline {
                "the code was entered wrong too often, or replaced by another one"
            } else {
                "the code has expired"
            };
            return Err(ErrorKind::NotPaired(format!("not paired: {reason}")).into());
        }
    }
}

struct CloseOnDrop<'a>(&'a Keyring);

impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        let _ = self.0.close_pairing();
    }
}

/// Print paired computers.
pub fn list(keyring: &Keyring, role: Role) -> UsbIpResult<()> {
    let peers = keyring.peers(role)?;
    match (role, peers.is_empty()) {
        (Role::Client, true) => println!("No client is paired; \"pair\" adds one."),
        (Role::Client, false) => println!("Paired clients, which may use the devices:"),
        (Role::Server, true) => println!("Not paired with any server."),
        (Role::Server, false) => println!("Paired servers:"),
    }
    for peer in &peers {
        println!("  {}", describe(peer));
    }
    Ok(())
}

/// Forget computers by name, address or fingerprint. A running server ends
/// their sessions.
pub fn revoke(keyring: &Keyring, role: Role, which: &str) -> UsbIpResult<()> {
    let removed = keyring.revoke(role, which)?;
    if removed.is_empty() {
        return Err(ErrorKind::NotPaired(format!("no paired computer is called {which:?}")).into());
    }
    for peer in &removed {
        println!("Removed {}", describe(peer));
    }
    Ok(())
}

/// Change which devices a client may use. `None` means all. A running server
/// ends sessions with other devices.
pub fn limit(keyring: &Keyring, which: &str, devices: Option<Vec<DeviceId>>) -> UsbIpResult<()> {
    let changed = keyring.limit(which, devices)?;
    if changed.is_empty() {
        return Err(ErrorKind::NotPaired(format!("no paired client is called {which:?}")).into());
    }
    for peer in &changed {
        println!("{}", describe(peer));
    }
    Ok(())
}

fn describe(peer: &Peer) -> String {
    let when = chrono::DateTime::from_timestamp(peer.paired_at as i64, 0)
        .map(|t| t.format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let mut text = format!("{}  {}  since {when}", peer.name, peer.key.fingerprint());
    if !peer.addresses.is_empty() {
        text.push_str(&format!("  at {}", peer.addresses.join(", ")));
    }
    if let Some(devices) = &peer.devices {
        let devices: Vec<_> = devices.iter().map(DeviceId::to_string).collect();
        let devices = if devices.is_empty() { "nothing".into() } else { devices.join(", ") };
        text.push_str(&format!("  may only use {devices}"));
    }
    text
}
