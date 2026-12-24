//! Runs a server with fake USB devices on a loopback port.
#![allow(dead_code)]

#[cfg(target_os = "linux")]
pub mod kernel;

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use zerocopy::FromBytes;

use usbip_core::keyring::Keyring;
use usbip_core::protocol::{encode_import_request, OpCommon, UsbIpDeviceEntry, OP_REP_IMPORT};
use usbip_core::urb::{CmdSubmit, CmdUnlink, RetSubmit, RetUnlink, UrbHeader};
use usbip_core::wire::{encode_submit, Reply, ReplyReader};
use usbip_core::Direction;
use usbip_server::{FakeBackend, FakeDevice, Server, ServerConfig, UsbBackend};

pub const GET_DEVICE_DESCRIPTOR: [u8; 8] = [0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 0x12, 0x00];
pub const DESCRIPTOR: [u8; 18] =
    [18, 1, 0, 2, 0, 0, 0, 64, 0x6d, 0x04, 0x61, 0xc2, 0, 1, 0, 0, 0, 1];

pub struct TestServer {
    pub server: Arc<Server>,
    pub addr: SocketAddr,
    pub state: tempfile::TempDir,
    task: JoinHandle<()>,
}

impl TestServer {
    pub async fn start(config: ServerConfig, backend: impl UsbBackend + 'static) -> Self {
        let state = tempfile::tempdir().unwrap();
        let config = ServerConfig {
            bind_address: "127.0.0.1".into(),
            state_dir: Some(state.path().into()),
            ..config
        };
        let server = Arc::new(Server::with_backend(config, Box::new(backend)).await.unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let running = server.clone();
        let task = tokio::spawn(async move { running.serve(listener).await.unwrap() });
        Self { server, addr, state, task }
    }

    pub async fn with_devices(devices: &[FakeDevice]) -> Self {
        Self::start(open_to_all(), FakeBackend::with_devices(devices.to_vec())).await
    }

    /// The keys of the server, as the command line tools see them.
    pub fn keyring(&self) -> Keyring {
        Keyring::open(Some(self.state.path())).unwrap()
    }

    pub async fn stop(self) {
        self.server.shutdown();
        within(self.task).await.unwrap();
    }
}

/// Lets clients in that are not paired.
pub fn open_to_all() -> ServerConfig {
    ServerConfig { require_pairing: false, ..ServerConfig::default() }
}

pub fn device(busid: &str) -> FakeDevice {
    let device = FakeDevice::new(usbip_server::usb_backend::make_test_entry(busid, 0x046d, 0xc261));
    device.on_control(GET_DEVICE_DESCRIPTOR, &DESCRIPTOR);
    device
}

/// Fail instead of hanging when something never happens.
pub async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(5), future).await.expect("timed out")
}

pub async fn eventually(what: &str, condition: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(tokio::time::Instant::now() < deadline, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

pub fn submit_in(seqnum: u32, ep: u8, len: u32) -> CmdSubmit {
    CmdSubmit {
        seqnum,
        devid: 0x0001_0001,
        direction: Direction::In,
        ep,
        transfer_flags: 0,
        transfer_buffer_length: len,
        start_frame: 0,
        number_of_packets: 0,
        interval: 8,
        setup: [0; 8],
    }
}

pub fn submit_control_in(seqnum: u32, setup: [u8; 8]) -> CmdSubmit {
    let len = u16::from_le_bytes([setup[6], setup[7]]);
    CmdSubmit { setup, ..submit_in(seqnum, 0, len.into()) }
}

/// Plays the importing kernel over a raw socket.
pub struct RawClient {
    pub stream: TcpStream,
    replies: ReplyReader,
}

impl RawClient {
    /// Send an import request and return the reply status.
    pub async fn request(addr: SocketAddr, busid: &str) -> (Self, u32) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.set_nodelay(true).unwrap();
        stream.write_all(&encode_import_request(busid).unwrap()).await.unwrap();
        let mut header = [0u8; OpCommon::SIZE];
        within(stream.read_exact(&mut header)).await.unwrap();
        let header = OpCommon::read_from_bytes(&header).unwrap();
        assert_eq!(header.code.get(), OP_REP_IMPORT);
        (Self { stream, replies: ReplyReader::new() }, header.status.get())
    }

    pub async fn import(addr: SocketAddr, busid: &str) -> Self {
        let (mut client, status) = Self::request(addr, busid).await;
        assert_eq!(status, 0);
        let mut record = [0u8; UsbIpDeviceEntry::SIZE];
        within(client.stream.read_exact(&mut record)).await.unwrap();
        assert_eq!(UsbIpDeviceEntry::read_from_bytes(&record).unwrap().busid_str(), busid);
        client
    }

    pub async fn submit(&mut self, cmd: &CmdSubmit, data: &[u8]) {
        self.replies.track_submit(cmd);
        self.stream.write_all(&encode_submit(cmd, data, &[])).await.unwrap();
    }

    pub async fn unlink(&mut self, seqnum: u32, unlink_seqnum: u32) {
        let cmd = CmdUnlink {
            seqnum,
            devid: 0x0001_0001,
            direction: Direction::Out,
            ep: 0,
            unlink_seqnum,
        };
        self.replies.track_unlink(&cmd);
        self.stream.write_all(&UrbHeader::CmdUnlink(cmd).to_bytes()).await.unwrap();
    }

    pub async fn reply(&mut self) -> Reply {
        within(self.replies.read(&mut self.stream)).await.unwrap().expect("server disconnected")
    }

    pub async fn submit_reply(&mut self) -> (RetSubmit, Vec<u8>) {
        match self.reply().await {
            Reply::Submit { ret, data, .. } => (ret, data),
            other => panic!("expected RET_SUBMIT, got {other:?}"),
        }
    }

    pub async fn unlink_reply(&mut self) -> RetUnlink {
        match self.reply().await {
            Reply::Unlink(ret) => ret,
            other => panic!("expected RET_UNLINK, got {other:?}"),
        }
    }

    /// Nothing may arrive for a moment.
    pub async fn assert_silent(&mut self) {
        let mut byte = [0u8; 1];
        let read =
            tokio::time::timeout(Duration::from_millis(100), self.stream.peek(&mut byte)).await;
        assert!(read.is_err(), "unexpected message or disconnect: {read:?}");
    }

    /// The server must close the connection.
    pub async fn assert_closed(&mut self) {
        let mut rest = Vec::new();
        // A reset is as good as a clean close.
        let _ = within(self.stream.read_to_end(&mut rest)).await;
        assert!(rest.is_empty(), "unexpected data before the close: {} bytes", rest.len());
    }
}
