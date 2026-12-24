//! The `connect`, `list` and `discover` commands.

use std::net::SocketAddr;

use anyhow::{bail, Context};
use usbip_client::console::termination_signal;
use usbip_client::{Client, ClientConfig};
use usbip_core::protocol::UsbIpDeviceEntry;

use crate::address;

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
        encrypt: options.encrypt,
        ..ClientConfig::default()
    })?;
    let import = async {
        let addr = match &options.server {
            Some(server) => resolve(server).await?,
            None => *discover().await?.first().context("no server found on the network")?,
        };
        let busid = match options.busid {
            Some(busid) => busid,
            None => only_device(&client.list_remote_devices(addr).await?, addr)?,
        };
        println!("Connecting {busid} from {addr}...");
        anyhow::Ok(client.import_device(addr, &busid).await?)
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
    let client = Client::new(ClientConfig { encrypt, ..ClientConfig::default() })?;
    let addr = resolve(server).await?;
    let devices = client.list_remote_devices(addr).await?;
    if devices.is_empty() {
        println!("{addr} has no device to offer.");
    } else {
        print!("{}", describe(&devices));
    }
    Ok(())
}

pub async fn discover() -> anyhow::Result<Vec<SocketAddr>> {
    let client = Client::new(ClientConfig::default())?;
    Ok(tokio::task::spawn_blocking(move || client.discover_servers()).await??)
}

async fn resolve(server: &str) -> anyhow::Result<SocketAddr> {
    address::resolve(server).await.map_err(anyhow::Error::msg)
}

fn only_device(devices: &[UsbIpDeviceEntry], addr: SocketAddr) -> anyhow::Result<String> {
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
