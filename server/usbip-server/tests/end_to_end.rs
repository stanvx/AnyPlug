//! The real client against the real server. Only the USB device and the
//! kernel's virtual host controller are fakes.
#![cfg(target_os = "linux")]

mod common;

use std::io::{Read, Write};
use std::net::Shutdown;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use common::*;
use usbip_client::daemon::{
    send_daemon_command, ConnectionConfig, DaemonCommand, DaemonConfig, DaemonManager,
};
use usbip_client::{
    AttachStream, Client, ClientConfig, ImportStatus, ReconnectConfig, VhciBackend, VhciPort,
};
use usbip_core::error::{ErrorKind, UsbIpResult};
use usbip_core::protocol::UsbIpDeviceEntry;
use usbip_core::urb::{CmdSubmit, UrbHeader};
use usbip_core::wire::encode_submit;
use usbip_server::{FakeBackend, ServerConfig};

/// Stands in for `vhci_hcd`: owns the socket once it is attached and notices
/// by itself when the connection ends.
#[derive(Default)]
struct FakeKernel {
    ports: Mutex<Vec<Port>>,
}

struct Port {
    stream: AttachStream,
    devid: u32,
    attached: Arc<AtomicBool>,
    replies: mpsc::Receiver<(u32, Vec<u8>)>,
}

impl FakeKernel {
    fn attached(&self) -> usize {
        let ports = self.ports.lock().unwrap();
        ports.iter().filter(|p| p.attached.load(Ordering::SeqCst)).count()
    }

    fn attach_count(&self) -> usize {
        self.ports.lock().unwrap().len()
    }

    fn is_unix(&self, port: usize) -> bool {
        matches!(self.ports.lock().unwrap()[port].stream, AttachStream::Unix(_))
    }

    /// Submit an IN transfer on the most recent port.
    fn submit(&self, cmd: &CmdSubmit) {
        let ports = self.ports.lock().unwrap();
        writer(&ports.last().unwrap().stream).write_all(&encode_submit(cmd, &[], &[])).unwrap();
    }

    fn reply(&self) -> (u32, Vec<u8>) {
        let ports = self.ports.lock().unwrap();
        ports.last().unwrap().replies.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    /// Cut the connection of the most recent port.
    fn cut(&self) {
        shutdown(&self.ports.lock().unwrap().last().unwrap().stream);
    }
}

fn writer(stream: &AttachStream) -> Box<dyn Write + '_> {
    match stream {
        AttachStream::Tcp(s) => Box::new(s),
        AttachStream::Unix(s) => Box::new(s),
    }
}

fn shutdown(stream: &AttachStream) {
    let _ = match stream {
        AttachStream::Tcp(s) => s.shutdown(Shutdown::Both),
        AttachStream::Unix(s) => s.shutdown(Shutdown::Both),
    };
}

impl VhciBackend for FakeKernel {
    fn attach(&self, stream: AttachStream, entry: &UsbIpDeviceEntry) -> UsbIpResult<VhciPort> {
        let mut reader: Box<dyn Read + Send> = match &stream {
            AttachStream::Tcp(s) => Box::new(s.try_clone()?),
            AttachStream::Unix(s) => Box::new(s.try_clone()?),
        };
        let attached = Arc::new(AtomicBool::new(true));
        let (tx, replies) = mpsc::channel();
        let flag = attached.clone();
        std::thread::spawn(move || {
            let mut header = [0u8; 48];
            // Blocking reads: this fails at once if the socket was left in
            // non-blocking mode.
            while reader.read_exact(&mut header).is_ok() {
                let Ok(UrbHeader::RetSubmit(ret)) = UrbHeader::parse(&header) else { break };
                let mut data = vec![0u8; ret.actual_length as usize];
                if reader.read_exact(&mut data).is_err() || tx.send((ret.seqnum, data)).is_err() {
                    break;
                }
            }
            flag.store(false, Ordering::SeqCst);
        });
        let mut ports = self.ports.lock().unwrap();
        let devid = entry.devid();
        ports.push(Port { stream, devid, attached, replies });
        Ok(VhciPort { port: ports.len() as u32 - 1, devid })
    }

    fn is_attached(&self, port: &VhciPort) -> UsbIpResult<bool> {
        let ports = self.ports.lock().unwrap();
        let p = &ports[port.port as usize];
        Ok(p.devid == port.devid && p.attached.load(Ordering::SeqCst))
    }

    fn detach(&self, port: &VhciPort) -> UsbIpResult<()> {
        let ports = self.ports.lock().unwrap();
        let port = &ports[port.port as usize];
        shutdown(&port.stream);
        port.attached.store(false, Ordering::SeqCst);
        Ok(())
    }
}

fn client(kernel: &Arc<FakeKernel>, config: ClientConfig) -> Client {
    let reconnect = ReconnectConfig { initial_delay_secs: 0, ..ReconnectConfig::default() };
    Client::new_with_vhci(ClientConfig { reconnect, ..config }, kernel.clone()).unwrap()
}

async fn exchange(kernel: &Arc<FakeKernel>, dev: &usbip_server::FakeDevice) {
    let kernel = kernel.clone();
    let dev = dev.clone();
    tokio::task::spawn_blocking(move || {
        kernel.submit(&submit_in(1, 1, 100_000));
        kernel.submit(&submit_control_in(2, GET_DEVICE_DESCRIPTOR));
        assert_eq!(kernel.reply(), (2, DESCRIPTOR.to_vec()));
        // Larger than one record of the encrypted tunnel.
        let report: Vec<u8> = (0..100_000u32).map(|i| i as u8).collect();
        dev.push_in(1, &report);
        assert_eq!(kernel.reply(), (1, report));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn plain_import_uses_one_connection_and_detaches() {
    let dev = device("1-1");
    let server = TestServer::with_devices(std::slice::from_ref(&dev)).await;
    let kernel = Arc::new(FakeKernel::default());
    let client = client(&kernel, ClientConfig::default());

    assert_eq!(client.list_remote_devices(server.addr).await.unwrap()[0].busid_str(), "1-1");
    let imported = within(client.import_device(server.addr, "1-1")).await.unwrap();
    assert_eq!(imported.status(), ImportStatus::Attached);
    assert!(!kernel.is_unix(0));
    exchange(&kernel, &dev).await;

    within(imported.detach()).await;
    eventually("server released the device", || server.server.exports.is_empty()).await;
    assert_eq!((kernel.attach_count(), kernel.attached(), dev.releases()), (1, 0, 1));
}

#[tokio::test]
async fn import_by_host_name() {
    let dev = device("1-1");
    let server = TestServer::with_devices(std::slice::from_ref(&dev)).await;
    let kernel = Arc::new(FakeKernel::default());
    let client = client(&kernel, ClientConfig::default());
    let name = usbip_core::address::ServerAddr::new("localhost", server.addr.port());

    let imported = within(client.import_device(name, "1-1")).await.unwrap();
    exchange(&kernel, &dev).await;
    within(imported.detach()).await;
}

#[tokio::test]
async fn encrypted_round_trip() {
    let dev = device("1-1");
    let config = ServerConfig { encryption_enabled: true, ..ServerConfig::default() };
    let server = TestServer::start(config, FakeBackend::with_devices(vec![dev.clone()])).await;
    let kernel = Arc::new(FakeKernel::default());
    let plain = client(&kernel, ClientConfig::default());
    let error = plain.list_remote_devices(server.addr).await.unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::NotSupported(m) if m.contains("--encrypt")));

    let client = plain.with_encryption(true);
    assert_eq!(client.list_remote_devices(server.addr).await.unwrap().len(), 1);
    let imported = within(client.import_device(server.addr, "1-1")).await.unwrap();
    assert!(kernel.is_unix(0));
    exchange(&kernel, &dev).await;
    within(imported.detach()).await;
    eventually("server released the device", || server.server.exports.is_empty()).await;
}

#[tokio::test]
async fn lost_connection_is_reimported_once() {
    for encrypt in [false, true] {
        let dev = device("1-1");
        let server = TestServer::with_devices(std::slice::from_ref(&dev)).await;
        let kernel = Arc::new(FakeKernel::default());
        let client = client(&kernel, ClientConfig { encrypt, ..ClientConfig::default() });
        let imported = within(client.import_device(server.addr, "1-1")).await.unwrap();
        kernel.cut();
        eventually("device is attached again", || {
            kernel.attach_count() == 2 && kernel.attached() == 1
        })
        .await;
        exchange(&kernel, &dev).await;
        within(imported.detach()).await;
        assert_eq!((kernel.attach_count(), kernel.attached()), (2, 0));
    }
}

#[tokio::test]
async fn without_reconnect_a_lost_connection_is_final() {
    let server = TestServer::with_devices(&[device("1-1")]).await;
    let kernel = Arc::new(FakeKernel::default());
    let client = client(&kernel, ClientConfig { auto_reconnect: false, ..Default::default() });
    let mut imported = within(client.import_device(server.addr, "1-1")).await.unwrap();
    server.stop().await;
    assert!(within(imported.wait_closed()).await.is_err());
    assert!(imported.is_closed());
    assert_eq!(kernel.attached(), 0);
}

#[tokio::test]
async fn dropping_the_handle_detaches() {
    let server = TestServer::with_devices(&[device("1-1")]).await;
    let kernel = Arc::new(FakeKernel::default());
    let client = client(&kernel, ClientConfig::default());
    drop(within(client.import_device(server.addr, "1-1")).await.unwrap());
    eventually("server released the device", || server.server.exports.is_empty()).await;
    assert_eq!((kernel.attach_count(), kernel.attached()), (1, 0));
}

#[tokio::test]
async fn import_errors_are_specific() {
    let server = TestServer::with_devices(&[device("1-1")]).await;
    let kernel = Arc::new(FakeKernel::default());
    let client = client(&kernel, ClientConfig::default());
    let _holder = RawClient::import(server.addr, "1-1").await;
    let busy = client.import_device(server.addr, "1-1").await.unwrap_err();
    assert!(matches!(busy.kind(), ErrorKind::DeviceBusy(_)));
    let missing = client.import_device(server.addr, "7-7").await.unwrap_err();
    assert!(matches!(missing.kind(), ErrorKind::DeviceNotFound(_)));
    assert_eq!(kernel.attach_count(), 0);
}

#[tokio::test]
async fn daemon_manages_devices_and_detaches_on_shutdown() {
    let dev = device("1-1");
    let server = TestServer::with_devices(&[dev.clone(), device("1-2")]).await;
    let kernel = Arc::new(FakeKernel::default());
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("daemon.sock");
    let configured =
        ConnectionConfig { server: server.addr.into(), busid: "1-1".into(), encrypt: false };
    let config = DaemonConfig { socket_path: socket_path.clone(), connections: vec![configured] };
    let daemon = DaemonManager::with_client(config, client(&kernel, ClientConfig::default()));
    let running = tokio::spawn(async move { daemon.run().await });
    eventually("configured device is attached", || kernel.attached() == 1).await;

    let send = |command| {
        let path = socket_path.clone();
        async move { within(send_daemon_command(&path, &command)).await.unwrap() }
    };
    let connect = |busid: &str| DaemonCommand::Connect {
        server: server.addr.into(),
        busid: busid.into(),
        encrypt: true,
    };
    assert_eq!(send(connect("1-2")).await.status, "ok");
    assert_eq!(kernel.attached(), 2);
    let refused = send(connect("5-5")).await;
    assert_eq!(refused.status, "error");
    assert!(refused.message.unwrap().contains("not found"));

    let states = send(DaemonCommand::Status).await.connections.unwrap();
    assert_eq!(states.len(), 2);
    assert!(states.iter().all(|c| c.state == "connected"));

    assert_eq!(send(DaemonCommand::Disconnect { busid: "1-1".into() }).await.status, "ok");
    assert_eq!(kernel.attached(), 1);
    assert_eq!(send(DaemonCommand::Shutdown).await.status, "ok");
    within(running).await.unwrap().unwrap();
    assert_eq!((kernel.attach_count(), kernel.attached()), (2, 0));
    assert!(!socket_path.exists());
}
