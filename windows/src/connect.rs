//! The `connect`, `list` and `discover` commands.

use anyhow::{bail, Context};
use usbip_client::console::termination_signal;
use usbip_client::{Client, ClientConfig, Security};
use usbip_core::address::ServerAddr;
use usbip_core::pairing_code::PairingCode;
use usbip_core::protocol::UsbIpDeviceEntry;

pub struct ConnectOptions {
    /// None to use the first server found on the network.
    pub server: Option<String>,
    /// None if the server has only one device.
    pub busid: Option<String>,
    pub reconnect: bool,
    pub encrypt: bool,
}

pub async fn connect(options: ConnectOptions) -> anyhow::Result<()> {
    // Installed first, so a signal during the import cannot leave the device
    // attached.
    let signal = termination_signal()?;
    tokio::pin!(signal);

    let client = Client::new(ClientConfig {
        auto_reconnect: options.reconnect,
        security: Security::from_flags(options.encrypt, false),
        ..ClientConfig::default()
    })?;
    let import = async {
        let addr = match &options.server {
            Some(server) => server.parse()?,
            None => {
                discover().await?.into_iter().next().context("no server found on the network")?
            },
        };
        let busid = match options.busid {
            Some(busid) => busid,
            None => only_device(&client.list_remote_devices(addr.clone()).await?, &addr)?,
        };
        println!("Connecting {busid} from {addr}...");
        anyhow::Ok(client.import_device(addr.clone(), &busid).await?)
    };
    let mut device = tokio::select! {
        device = import => device?,
        _ = &mut signal => return Ok(()),
    };
    let entry = &device.device_entry;
    println!("Connected {:04x}:{:04x}. Press Ctrl+C to disconnect.", entry.vid(), entry.pid());
    tokio::select! {
        closed = device.wait_closed() => return Ok(closed?),
        _ = &mut signal => {},
    }
    println!("Disconnecting...");
    device.detach().await;
    Ok(())
}

pub async fn list(server: &str, encrypt: bool) -> anyhow::Result<()> {
    let client = Client::new(ClientConfig {
        security: Security::from_flags(encrypt, false),
        ..ClientConfig::default()
    })?;
    let addr: ServerAddr = server.parse()?;
    let devices = client.list_remote_devices(addr.clone()).await?;
    if devices.is_empty() {
        println!("{addr} has no device to offer.");
    } else {
        print!("{}", describe(&devices));
    }
    Ok(())
}

pub async fn pair(server: &str, code: &PairingCode) -> anyhow::Result<()> {
    let client = Client::new(ClientConfig::default())?;
    let addr: ServerAddr = server.parse()?;
    let paired = client.pair(addr.clone(), code, &computer_name()).await?;
    println!("Paired with {} ({}).", paired.name, paired.key.fingerprint());
    println!("Its devices: anyplug list {addr}");
    Ok(())
}

/// How this computer is called in the list of a server.
pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into())
}

pub async fn discover() -> anyhow::Result<Vec<ServerAddr>> {
    let client = Client::new(ClientConfig::default())?;
    let found = tokio::task::spawn_blocking(move || client.discover_servers()).await??;
    Ok(found.into_iter().map(ServerAddr::from).collect())
}

fn only_device(devices: &[UsbIpDeviceEntry], addr: &ServerAddr) -> anyhow::Result<String> {
    match devices {
        [] => bail!("{addr} has no device to offer"),
        [device] => Ok(device.busid_str().to_string()),
        _ => bail!("{addr} has several devices, choose one with --busid\n{}", describe(devices)),
    }
}

fn describe(devices: &[UsbIpDeviceEntry]) -> String {
    devices
        .iter()
        .map(|d| format!("  {:<8} {:04x}:{:04x}\n", d.busid_str(), d.vid(), d.pid()))
        .collect()
}
