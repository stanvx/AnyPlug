//! The real client against the real server. Only the USB device and the
//! kernel's virtual host controller are fakes.
#![cfg(target_os = "linux")]

mod common;

use std::sync::Arc;

use common::kernel::{client, exchange, FakeKernel};
use common::*;
use usbip_client::daemon::{
    send_daemon_command, ConnectionConfig, DaemonCommand, DaemonConfig, DaemonManager,
};
use usbip_client::{ClientConfig, ImportStatus};
use usbip_core::error::ErrorKind;

#[tokio::test]
async fn plain_import_uses_one_connection_and_detaches() {
    let dev = device("1-1");
    let server = TestServer::with_devices(std::slice::from_ref(&dev)).await;
    let kernel = Arc::new(FakeKernel::default());
    let state = tempfile::tempdir().unwrap();
    let client = client(&kernel, state.path(), ClientConfig::default());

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
    let state = tempfile::tempdir().unwrap();
    let client = client(&kernel, state.path(), ClientConfig::default());
    let name = usbip_core::address::ServerAddr::new("localhost", server.addr.port());

    let imported = within(client.import_device(name, "1-1")).await.unwrap();
    exchange(&kernel, &dev).await;
    within(imported.detach()).await;
}

#[tokio::test]
async fn without_reconnect_a_lost_connection_is_final() {
    let server = TestServer::with_devices(&[device("1-1")]).await;
    let kernel = Arc::new(FakeKernel::default());
    let state = tempfile::tempdir().unwrap();
    let client =
        client(&kernel, state.path(), ClientConfig { auto_reconnect: false, ..Default::default() });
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
    let state = tempfile::tempdir().unwrap();
    let client = client(&kernel, state.path(), ClientConfig::default());
    drop(within(client.import_device(server.addr, "1-1")).await.unwrap());
    eventually("server released the device", || server.server.exports.is_empty()).await;
    assert_eq!((kernel.attach_count(), kernel.attached()), (1, 0));
}

#[tokio::test]
async fn import_errors_are_specific() {
    let server = TestServer::with_devices(&[device("1-1")]).await;
    let kernel = Arc::new(FakeKernel::default());
    let state = tempfile::tempdir().unwrap();
    let client = client(&kernel, state.path(), ClientConfig::default());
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
    let state = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("daemon.sock");
    let configured = ConnectionConfig {
        server: server.addr.into(),
        busid: "1-1".into(),
        encrypt: false,
        plaintext: false,
    };
    let config = DaemonConfig { socket_path: socket_path.clone(), connections: vec![configured] };
    let daemon =
        DaemonManager::with_client(config, client(&kernel, state.path(), ClientConfig::default()));
    let running = tokio::spawn(async move { daemon.run().await });
    eventually("configured device is attached", || kernel.attached() == 1).await;

    let send = |command| {
        let path = socket_path.clone();
        async move { within(send_daemon_command(&path, &command)).await.unwrap() }
    };
    let connect = |busid: &str| DaemonCommand::Connect {
        server: server.addr.into(),
        busid: busid.into(),
        encrypt: false,
        plaintext: false,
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
