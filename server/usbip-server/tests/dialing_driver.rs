//! The real client against the real server, with a stand-in for a driver that
//! connects to the server by itself, as usbip-win2 does on Windows.
#![cfg(target_os = "linux")]

mod common;

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use usbip_client::{
    AttachStream, Client, ClientConfig, ImportStatus, ReconnectConfig, RemoteDevice, VhciBackend,
    VhciPort,
};
use usbip_core::error::{ErrorKind, UsbIpResult};
use usbip_core::protocol::{encode_import_request, UsbIpDeviceEntry};
use usbip_core::wire::encode_submit;
use usbip_server::{FakeBackend, ServerConfig};

#[derive(Default)]
struct FakeDriver {
    ports: Mutex<Vec<(RemoteDevice, Option<TcpStream>)>>,
}

impl FakeDriver {
    fn last(&self) -> (RemoteDevice, TcpStream) {
        let ports = self.ports.lock().unwrap();
        let (device, stream) = ports.last().unwrap();
        (device.clone(), stream.as_ref().unwrap().try_clone().unwrap())
    }

    /// Read the device descriptor through the most recent connection.
    async fn read_descriptor(&self) {
        let (_, mut stream) = self.last();
        let read = tokio::task::spawn_blocking(move || {
            let submit = submit_control_in(1, GET_DEVICE_DESCRIPTOR);
            stream.write_all(&encode_submit(&submit, &[], &[])).unwrap();
            let mut reply = [0u8; 48 + 18];
            stream.read_exact(&mut reply).unwrap();
            assert_eq!(reply[48..], DESCRIPTOR);
        });
        within(read).await.unwrap();
    }
}

impl VhciBackend for FakeDriver {
    fn attach(&self, _: AttachStream, _: &UsbIpDeviceEntry) -> UsbIpResult<VhciPort> {
        panic!("this driver cannot use an existing connection");
    }

    fn connects_itself(&self) -> bool {
        true
    }

    fn attach_remote(
        &self,
        device: &RemoteDevice,
        entry: &UsbIpDeviceEntry,
    ) -> UsbIpResult<VhciPort> {
        let mut stream = TcpStream::connect((device.host.as_str(), device.port))?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.write_all(&encode_import_request(&device.busid)?)?;
        let mut reply = [0u8; 8 + UsbIpDeviceEntry::SIZE];
        stream.read_exact(&mut reply[..8])?;
        if reply[7] != 0 {
            return Err(ErrorKind::DeviceBusy(device.busid.clone()).into());
        }
        stream.read_exact(&mut reply[8..])?;
        let busid = &reply[8 + 256..8 + 256 + device.busid.len()];
        assert_eq!(busid, device.busid.as_bytes(), "the driver insists on this");
        let mut ports = self.ports.lock().unwrap();
        ports.push((device.clone(), Some(stream)));
        Ok(VhciPort { port: ports.len() as u32, devid: entry.devid() })
    }

    fn is_attached(&self, port: &VhciPort) -> UsbIpResult<bool> {
        let mut ports = self.ports.lock().unwrap();
        let slot = &mut ports[port.port as usize - 1].1;
        let Some(stream) = slot else { return Ok(false) };
        stream.set_nonblocking(true)?;
        let ended = matches!(stream.peek(&mut [0u8; 1]), Ok(0));
        stream.set_nonblocking(false)?;
        if ended {
            *slot = None;
        }
        Ok(!ended)
    }

    fn detach(&self, port: &VhciPort) -> UsbIpResult<()> {
        if let Some(stream) = self.ports.lock().unwrap()[port.port as usize - 1].1.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        Ok(())
    }
}

fn client(driver: &Arc<FakeDriver>, encrypt: bool) -> Client {
    let reconnect = ReconnectConfig { initial_delay_secs: 0, ..ReconnectConfig::default() };
    let config = ClientConfig { reconnect, encrypt, ..ClientConfig::default() };
    Client::new_with_vhci(config, driver.clone()).unwrap()
}

#[tokio::test]
async fn unencrypted_the_driver_talks_to_the_server_itself() {
    let dev = device("1-1");
    let server = TestServer::with_devices(std::slice::from_ref(&dev)).await;
    let driver = Arc::new(FakeDriver::default());

    let imported = within(client(&driver, false).import_device(server.addr, "1-1")).await.unwrap();
    assert_eq!(imported.status(), ImportStatus::Attached);
    let (remote, stream) = driver.last();
    assert_eq!((remote.port, remote.busid.as_str()), (server.addr.port(), "1-1"));
    assert_eq!(stream.peer_addr().unwrap(), server.addr);
    driver.read_descriptor().await;

    within(imported.detach()).await;
    eventually("server released the device", || server.server.exports.is_empty()).await;
    assert_eq!(dev.releases(), 1);
}

#[tokio::test]
async fn encrypted_the_driver_is_sent_to_a_local_relay() {
    let dev = device("1-1");
    let config = ServerConfig { encryption_enabled: true, ..ServerConfig::default() };
    let server = TestServer::start(config, FakeBackend::with_devices(vec![dev.clone()])).await;
    let driver = Arc::new(FakeDriver::default());

    let imported = within(client(&driver, true).import_device(server.addr, "1-1")).await.unwrap();
    let (remote, _) = driver.last();
    assert_eq!(remote.host, "127.0.0.1");
    assert_ne!(remote.port, server.addr.port());
    assert_ne!(remote.busid, "1-1");
    driver.read_descriptor().await;

    within(imported.detach()).await;
    eventually("server released the device", || server.server.exports.is_empty()).await;
}

#[tokio::test]
async fn a_lost_connection_is_restored() {
    for encrypt in [false, true] {
        let dev = device("1-1");
        let server = TestServer::with_devices(std::slice::from_ref(&dev)).await;
        let driver = Arc::new(FakeDriver::default());
        let client = client(&driver, encrypt);
        let imported = within(client.import_device(server.addr, "1-1")).await.unwrap();

        driver.last().1.shutdown(Shutdown::Both).unwrap();
        eventually("the device is attached again", || {
            driver.ports.lock().unwrap().len() == 2 && imported.status() == ImportStatus::Attached
        })
        .await;
        driver.read_descriptor().await;
        within(imported.detach()).await;
    }
}

#[tokio::test]
async fn an_unknown_device_is_reported_without_the_driver() {
    let server = TestServer::with_devices(&[device("1-1")]).await;
    let driver = Arc::new(FakeDriver::default());
    let error = client(&driver, false).import_device(server.addr, "9-9").await.unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::DeviceNotFound(_)), "{error}");
    assert!(driver.ports.lock().unwrap().is_empty());
}
