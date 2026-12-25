//! Who may use a server, seen from both sides of a real connection.
#![cfg(target_os = "linux")]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::kernel::{client, exchange, FakeKernel};
use common::*;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use usbip_client::{Client, ClientConfig, Security};
use usbip_core::device_id::DeviceId;
use usbip_core::error::ErrorKind;
use usbip_core::keyring::{Keyring, Role};
use usbip_core::pairing_code::PairingCode;
use usbip_core::protocol::{OpCommon, STATUS_ST_NA};
use usbip_server::usb_backend::make_test_entry;
use usbip_server::{FakeBackend, FakeDevice, ServerConfig};
use zerocopy::IntoBytes;

const LIFETIME: Duration = Duration::from_secs(60);

struct Setup {
    server: TestServer,
    dev: FakeDevice,
    kernel: Arc<FakeKernel>,
    state: TempDir,
}

impl Setup {
    async fn new(config: ServerConfig) -> Self {
        let dev = device("1-1");
        let server = TestServer::start(config, FakeBackend::with_devices(vec![dev.clone()])).await;
        Self { server, dev, kernel: Arc::default(), state: tempfile::tempdir().unwrap() }
    }

    fn client(&self) -> Client {
        client(&self.kernel, self.state.path(), ClientConfig::default())
    }

    async fn paired(&self) -> Client {
        let client = self.client();
        let code = self.server.keyring().open_pairing(LIFETIME).unwrap();
        let server = client.pair(self.server.addr, &code, "couch").await.unwrap();
        assert_eq!(server.key, self.server.keyring().identity().public());
        client
    }
}

fn is_not_paired(error: &usbip_core::UsbIpError) -> bool {
    matches!(error.kind(), ErrorKind::NotPaired(_))
}

#[tokio::test]
async fn by_default_only_paired_clients_are_served() {
    let setup = Setup::new(ServerConfig::default()).await;
    // A stock client gets an answer it understands.
    assert_eq!(RawClient::request(setup.server.addr, "1-1").await.1, STATUS_ST_NA);
    let error = setup.client().list_remote_devices(setup.server.addr).await.unwrap_err();
    assert!(error.to_string().contains("usbip-client pair 127.0.0.1:"), "{error}");
    let error = setup.client().import_device(setup.server.addr, "1-1").await.unwrap_err();
    assert!(is_not_paired(&error));
    assert!(!setup.dev.is_open());

    let client = setup.paired().await;
    assert_eq!(client.list_remote_devices(setup.server.addr).await.unwrap().len(), 1);
    let imported = within(client.import_device(setup.server.addr, "1-1")).await.unwrap();
    assert!(setup.kernel.is_unix(0), "the traffic has to pass through the tunnel");
    exchange(&setup.kernel, &setup.dev).await;
    within(imported.detach()).await;
    eventually("released", || setup.server.server.exports.is_empty()).await;
}

#[tokio::test]
async fn with_the_flag_anybody_is_served_and_paired_clients_stay_encrypted() {
    let setup = Setup::new(open_to_all()).await;
    drop(RawClient::import(setup.server.addr, "1-1").await);
    eventually("released", || setup.server.server.exports.is_empty()).await;
    let error = setup.client().with_security(Security::Encrypted);
    assert!(is_not_paired(&error.list_remote_devices(setup.server.addr).await.unwrap_err()));

    let client = setup.paired().await;
    let imported = within(client.import_device(setup.server.addr, "1-1")).await.unwrap();
    assert!(setup.kernel.is_unix(0));
    within(imported.detach()).await;
}

#[tokio::test]
async fn a_lost_connection_is_reimported_once() {
    for paired in [false, true] {
        let setup = Setup::new(open_to_all()).await;
        let client = if paired { setup.paired().await } else { setup.client() };
        let imported = within(client.import_device(setup.server.addr, "1-1")).await.unwrap();
        setup.kernel.cut();
        eventually("device is attached again", || {
            setup.kernel.attach_count() == 2 && setup.kernel.attached() == 1
        })
        .await;
        assert_eq!(setup.kernel.is_unix(1), paired);
        exchange(&setup.kernel, &setup.dev).await;
        within(imported.detach()).await;
        assert_eq!((setup.kernel.attach_count(), setup.kernel.attached()), (2, 0));
    }
}

#[tokio::test]
async fn encryption_wins_over_the_flags() {
    let config = ServerConfig { encryption_enabled: true, allow_plaintext: true, ..open_to_all() };
    let setup = Setup::new(config).await;
    assert_eq!(RawClient::request(setup.server.addr, "1-1").await.1, STATUS_ST_NA);
    let client = setup.paired().await;
    assert!(client.list_remote_devices(setup.server.addr).await.is_ok());
    let client = client.with_security(Security::Plaintext);
    assert!(client.list_remote_devices(setup.server.addr).await.is_err());
}

#[tokio::test]
async fn plaintext_needs_consent_of_both_and_gives_the_kernel_the_socket() {
    let setup = Setup::new(ServerConfig::default()).await;
    let client = setup.paired().await.with_security(Security::Plaintext);
    let error = client.import_device(setup.server.addr, "1-1").await.unwrap_err();
    assert!(error.to_string().contains("--allow-plaintext"), "{error}");

    let setup = Setup::new(ServerConfig { allow_plaintext: true, ..ServerConfig::default() }).await;
    let client = setup.paired().await.with_security(Security::Plaintext);
    let imported = within(client.import_device(setup.server.addr, "1-1")).await.unwrap();
    assert!(!setup.kernel.is_unix(0));
    exchange(&setup.kernel, &setup.dev).await;
    within(imported.detach()).await;
    // It does not open the server to others.
    assert_eq!(RawClient::request(setup.server.addr, "1-1").await.1, STATUS_ST_NA);
}

#[tokio::test]
async fn codes_that_are_wrong_or_used_do_not_pair() {
    let setup = Setup::new(ServerConfig::default()).await;
    let wrong: PairingCode = "0000-0000-0000".parse().unwrap();
    let error = setup.client().pair(setup.server.addr, &wrong, "x").await.unwrap_err();
    assert!(error.to_string().contains("not waiting"), "{error}");

    let code = setup.server.keyring().open_pairing(LIFETIME).unwrap();
    let error = setup.client().pair(setup.server.addr, &wrong, "x").await.unwrap_err();
    assert!(error.to_string().contains("wrong"), "{error}");
    setup.client().pair(setup.server.addr, &code, "x").await.unwrap();
    let other = tempfile::tempdir().unwrap();
    let other = client(&setup.kernel, other.path(), ClientConfig::default());
    assert!(is_not_paired(&other.pair(setup.server.addr, &code, "y").await.unwrap_err()));
    assert_eq!(setup.server.keyring().peers(Role::Client).unwrap().len(), 1);
}

#[tokio::test]
async fn a_client_the_server_does_not_know_is_refused() {
    let setup = Setup::new(ServerConfig::default()).await;
    let ring = Keyring::open(Some(setup.state.path())).unwrap();
    let server = setup.server.keyring().identity().public();
    ring.add_server(server, "server", &setup.server.addr.to_string()).unwrap();
    let error = setup.client().list_remote_devices(setup.server.addr).await.unwrap_err();
    assert!(is_not_paired(&error) && error.to_string().contains("does not know this computer"));
}

#[tokio::test]
async fn revoking_ends_the_session_and_keeps_the_client_out() {
    let setup = Setup::new(open_to_all()).await;
    let client = setup.paired().await;
    let mut imported = within(client.import_device(setup.server.addr, "1-1")).await.unwrap();
    assert_eq!(setup.server.keyring().revoke(Role::Client, "couch").unwrap().len(), 1);
    eventually("released", || setup.server.server.exports.is_empty()).await;
    // Not even without protection, although this server would allow that.
    let reason = within(imported.wait_closed()).await.unwrap_err();
    assert!(reason.to_string().contains("does not know this computer"), "{reason}");
}

#[tokio::test]
async fn a_limited_client_sees_and_uses_only_its_devices() {
    let gamepad = device("1-1");
    let drive = FakeDevice::new(make_test_entry("1-2", 0x0781, 0x5567));
    let devices = vec![gamepad.clone(), drive.clone()];
    let server =
        TestServer::start(ServerConfig::default(), FakeBackend::with_devices(devices)).await;
    let (kernel, state) = (Arc::<FakeKernel>::default(), tempfile::tempdir().unwrap());
    let client = client(&kernel, state.path(), ClientConfig::default());
    let allow = |vid, pid| Some(vec![DeviceId { vid, pid }]);

    let code = server.keyring().open_limited_pairing(LIFETIME, allow(0x046d, 0xc261)).unwrap();
    client.pair(server.addr, &code, "couch").await.unwrap();
    let listed = client.list_remote_devices(server.addr).await.unwrap();
    assert_eq!(listed.iter().map(|d| d.busid_str()).collect::<Vec<_>>(), ["1-1"]);
    let error = client.import_device(server.addr, "1-2").await.unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::DeviceNotFound(_)), "{error}");
    assert!(!drive.is_open());

    // A new limit ends sessions that it does not cover.
    let _imported = within(client.import_device(server.addr, "1-1")).await.unwrap();
    server.keyring().limit("couch", allow(0x0781, 0x5567)).unwrap();
    eventually("released", || server.server.exports.is_empty()).await;
    server.keyring().limit("couch", None).unwrap();
    assert_eq!(client.list_remote_devices(server.addr).await.unwrap().len(), 2);
}

/// Somebody else answers at the address of a paired server: with another key,
/// or pretending to be a server without encryption.
#[tokio::test]
async fn a_paired_address_is_never_used_with_another_server() {
    let setup = Setup::new(ServerConfig::default()).await;
    let client = setup.paired().await;
    let ring = Keyring::open(Some(setup.state.path())).unwrap();
    let real = setup.server.keyring().identity().public();

    let impostor = TestServer::with_devices(&[device("1-1")]).await;
    ring.record_address(&real, &impostor.addr.to_string()).unwrap();
    let error = client.import_device(impostor.addr, "1-1").await.unwrap_err();
    assert!(is_not_paired(&error) && error.to_string().contains("unknown key"), "{error}");

    let stock = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = stock.local_addr().unwrap();
    let requests = tokio::spawn(async move {
        let mut codes = Vec::new();
        while let Ok(Ok((mut stream, _))) =
            tokio::time::timeout(Duration::from_millis(500), stock.accept()).await
        {
            let mut header = [0u8; 8];
            stream.read_exact(&mut header).await.unwrap();
            codes.push(u16::from_be_bytes([header[2], header[3]]));
        }
        codes
    });
    ring.record_address(&real, &addr.to_string()).unwrap();
    assert!(client.import_device(addr, "1-1").await.is_err());
    assert_eq!(requests.await.unwrap(), [0x8F02], "no attempt without protection");
    assert_eq!(setup.kernel.attach_count(), 0);
}

#[tokio::test]
async fn a_paired_server_is_recognized_at_a_new_address() {
    let setup = Setup::new(open_to_all()).await;
    let client = setup.paired().await;
    let other_name = usbip_core::address::ServerAddr::new("localhost", setup.server.addr.port());
    let imported = within(client.import_device(other_name.clone(), "1-1")).await.unwrap();
    assert!(setup.kernel.is_unix(0));
    within(imported.detach()).await;
    let ring = Keyring::open(Some(setup.state.path())).unwrap();
    assert!(ring.server_at(&other_name.to_string()).unwrap().is_some());

    // Servers that were never paired still work.
    let stock = TestServer::with_devices(&[device("1-1")]).await;
    assert_eq!(client.list_remote_devices(stock.addr).await.unwrap().len(), 1);
}

#[tokio::test]
async fn the_old_unauthenticated_tunnel_is_refused() {
    let setup = Setup::new(open_to_all()).await;
    let mut stream = TcpStream::connect(setup.server.addr).await.unwrap();
    stream.write_all(OpCommon::new(0x8F01).as_bytes()).await.unwrap();
    stream.write_all(&[9; 32]).await.unwrap();
    let mut reply = [0u8; 8];
    within(stream.read_exact(&mut reply)).await.unwrap();
    assert_eq!(reply, [0x01, 0x11, 0x0F, 0x01, 0, 0, 0, 1]);
}

/// Time from a report of the device to its arrival at the kernel. Run with
/// `cargo test --release -p usbip-server --test pairing -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn report_latency() {
    for (label, paired, security) in [
        ("stock", false, Security::Auto),
        ("paired, encrypted", true, Security::Encrypted),
        ("paired, plaintext", true, Security::Plaintext),
    ] {
        let setup = Setup::new(ServerConfig { allow_plaintext: true, ..open_to_all() }).await;
        let client = if paired { setup.paired().await } else { setup.client() };
        let client = client.with_security(security);
        let imported = client.import_device(setup.server.addr, "1-1").await.unwrap();
        let (kernel, dev) = (setup.kernel.clone(), setup.dev.clone());
        let mut samples = tokio::task::spawn_blocking(move || {
            let run = |seqnum| {
                kernel.submit(&submit_in(seqnum, 1, 8));
                std::thread::sleep(Duration::from_millis(1));
                let start = Instant::now();
                dev.push_in(1, &[1, 2, 3, 4, 5, 6, 7, 8]);
                kernel.reply();
                start.elapsed().as_nanos() as f64 / 1000.0
            };
            (1..=5000).map(run).skip(500).collect::<Vec<_>>()
        })
        .await
        .unwrap();
        samples.sort_by(f64::total_cmp);
        let at = |q: f64| samples[(samples.len() as f64 * q) as usize];
        println!(
            "{label:20} p50 {:6.1} us  p95 {:6.1} us  p99 {:6.1} us",
            at(0.5),
            at(0.95),
            at(0.99)
        );
        imported.detach().await;
    }
}

/// Otherwise somebody else could answer at the address of a paired server.
#[tokio::test]
async fn unreadable_keys_do_not_lead_to_an_unprotected_connection() {
    let setup = Setup::new(open_to_all()).await;
    let client = setup.paired().await;
    let peers = setup.state.path().join("peers.json");
    std::fs::rename(&peers, setup.state.path().join("moved")).unwrap();
    // Reading a directory fails for root too, unlike missing permissions.
    std::fs::create_dir(&peers).unwrap();
    assert!(client.list_remote_devices(setup.server.addr).await.is_err());
}

#[tokio::test]
async fn silent_connections_do_not_keep_paired_clients_out() {
    let setup = Setup::new(ServerConfig::default()).await;
    let client = setup.paired().await;
    let mut idle = Vec::new();
    for _ in 0..64 {
        idle.push(TcpStream::connect(setup.server.addr).await.unwrap());
    }
    // Those beyond the limit are dropped instead of waiting.
    let mut dropped = 0;
    for stream in &mut idle {
        let mut byte = [0u8; 1];
        let read = stream.read(&mut byte);
        if tokio::time::timeout(Duration::from_millis(50), read).await.is_ok() {
            dropped += 1;
        }
    }
    assert_eq!(dropped, 48);
    drop(idle);
    let start = Instant::now();
    while client.list_remote_devices(setup.server.addr).await.is_err() {
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
