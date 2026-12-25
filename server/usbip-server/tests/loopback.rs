//! Server behaviour over real TCP, seen by a raw protocol client.

mod common;

use std::time::Duration;

use common::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use zerocopy::IntoBytes;

use usbip_core::protocol::*;
use usbip_core::urb::*;
use usbip_core::{Direction, UsbErrorCode};
use usbip_server::{BandwidthLimit, FakeBackend, ServerConfig};

fn submit_out(seqnum: u32, ep: u8, len: u32) -> CmdSubmit {
    CmdSubmit { direction: Direction::Out, ..submit_in(seqnum, ep, len) }
}

async fn devlist(server: &TestServer) -> Vec<u8> {
    let mut stream = TcpStream::connect(server.addr).await.unwrap();
    stream.write_all(OpCommon::new(OP_REQ_DEVLIST).as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    within(stream.read_to_end(&mut reply)).await.unwrap();
    reply
}

// ─── Transfers ───────────────────────────────────────────────────

#[tokio::test]
async fn idle_interrupt_does_not_block_other_endpoints() {
    let dev = device("1-1");
    let server = TestServer::with_devices(std::slice::from_ref(&dev)).await;
    let mut client = RawClient::import(server.addr, "1-1").await;

    client.submit(&submit_in(1, 1, 64), &[]).await;
    client.submit(&submit_in(2, 2, 64), &[]).await;
    client.submit(&submit_control_in(3, GET_DEVICE_DESCRIPTOR), &[]).await;
    client.submit(&submit_out(4, 3, 4), b"rumb").await;

    let (ret, data) = client.submit_reply().await;
    assert_eq!((ret.seqnum, ret.status, ret.actual_length), (3, 0, 18));
    assert_eq!(data, DESCRIPTOR);
    let (ret, data) = client.submit_reply().await;
    assert_eq!((ret.seqnum, ret.status, ret.actual_length), (4, 0, 4));
    assert!(data.is_empty());
    assert_eq!(dev.written(), [(3, b"rumb".to_vec())]);
    client.assert_silent().await;

    // The pending transfers complete independently, in any order.
    dev.push_in(2, b"two");
    let (ret, data) = client.submit_reply().await;
    assert_eq!((ret.seqnum, &data[..]), (2, &b"two"[..]));
    dev.push_in(1, b"one");
    let (ret, data) = client.submit_reply().await;
    assert_eq!((ret.seqnum, &data[..]), (1, &b"one"[..]));
}

#[tokio::test]
async fn control_stall_leaves_device_usable() {
    let server = TestServer::with_devices(&[device("1-1")]).await;
    let mut client = RawClient::import(server.addr, "1-1").await;
    client.submit(&submit_control_in(1, [0x80, 6, 0, 6, 0, 0, 10, 0]), &[]).await;
    let (ret, data) = client.submit_reply().await;
    assert_eq!((ret.status, ret.actual_length, data.len()), (EPIPE, 0, 0));
    client.submit(&submit_control_in(2, GET_DEVICE_DESCRIPTOR), &[]).await;
    assert_eq!(client.submit_reply().await.0.status, 0);
}

#[tokio::test]
async fn reply_header_has_zeroed_addressing_fields() {
    let server = TestServer::with_devices(&[device("1-1")]).await;
    let mut client = RawClient::import(server.addr, "1-1").await;
    client.submit(&submit_control_in(7, GET_DEVICE_DESCRIPTOR), &[]).await;
    let mut header = [0u8; 48];
    within(client.stream.read_exact(&mut header)).await.unwrap();
    assert_eq!(header[..8], [0, 0, 0, 3, 0, 0, 0, 7]);
    assert_eq!(header[8..20], [0; 12]);
}

#[tokio::test]
async fn bandwidth_limit_still_delivers_everything() {
    let dev = device("1-1");
    let limit = BandwidthLimit { bytes_per_sec: 2000 };
    let config = ServerConfig { per_client_bandwidth: Some(limit), ..open_to_all() };
    let server = TestServer::start(config, FakeBackend::with_devices(vec![dev.clone()])).await;
    let mut client = RawClient::import(server.addr, "1-1").await;
    for seqnum in 1..=3 {
        client.submit(&submit_in(seqnum, 1, 900), &[]).await;
        dev.push_in(1, &[seqnum as u8; 900]);
    }
    for seqnum in 1..=3 {
        assert_eq!(client.submit_reply().await.1, [seqnum as u8; 900]);
    }
}

// ─── Unlink ──────────────────────────────────────────────────────

#[tokio::test]
async fn unlink_of_pending_urb_cancels_it() {
    let dev = device("1-1");
    let server = TestServer::with_devices(std::slice::from_ref(&dev)).await;
    let mut client = RawClient::import(server.addr, "1-1").await;
    client.submit(&submit_in(1, 1, 64), &[]).await;
    client.unlink(2, 1).await;
    // Only the unlink is answered, there is no RET_SUBMIT.
    assert_eq!(client.unlink_reply().await, RetUnlink { seqnum: 2, status: ECONNRESET });
    client.assert_silent().await;
    assert_eq!(dev.pending(), 0);
}

#[tokio::test]
async fn unlink_that_loses_the_race_delivers_the_data_first() {
    let dev = device("1-1");
    dev.finish_on_cancel(b"late");
    let server = TestServer::with_devices(&[dev]).await;
    let mut client = RawClient::import(server.addr, "1-1").await;
    client.submit(&submit_in(1, 1, 64), &[]).await;
    client.unlink(2, 1).await;
    let (ret, data) = client.submit_reply().await;
    assert_eq!((ret.seqnum, ret.status, &data[..]), (1, 0, &b"late"[..]));
    assert_eq!(client.unlink_reply().await, RetUnlink { seqnum: 2, status: 0 });
}

#[tokio::test]
async fn unlink_of_finished_urb_succeeds() {
    let server = TestServer::with_devices(&[device("1-1")]).await;
    let mut client = RawClient::import(server.addr, "1-1").await;
    client.submit(&submit_control_in(1, GET_DEVICE_DESCRIPTOR), &[]).await;
    client.submit_reply().await;
    client.unlink(2, 1).await;
    assert_eq!(client.unlink_reply().await, RetUnlink { seqnum: 2, status: 0 });
}

/// Completion and unlink from different threads: whoever wins, the replies
/// must be one of the two sequences the kernel accepts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unlink_racing_completion_is_always_consistent() {
    use usbip_core::wire::Reply;

    let dev = device("1-1");
    let server = TestServer::with_devices(std::slice::from_ref(&dev)).await;
    let mut client = RawClient::import(server.addr, "1-1").await;
    let (mut cancelled, mut completed) = (0, 0);
    for round in 0..500u32 {
        let (urb, unlink) = (round * 2 + 1, round * 2 + 2);
        client.submit(&submit_in(urb, 1, 64), &[]).await;
        eventually("URB is pending", || dev.pending() == 1).await;
        let pusher = {
            let dev = dev.clone();
            std::thread::spawn(move || {
                if dev.pending() == 1 {
                    dev.push_in(1, &round.to_be_bytes());
                }
            })
        };
        client.unlink(unlink, urb).await;
        match client.reply().await {
            Reply::Submit { ret, data, .. } => {
                assert_eq!((ret.seqnum, &data[..]), (urb, &round.to_be_bytes()[..]));
                assert_eq!(client.unlink_reply().await, RetUnlink { seqnum: unlink, status: 0 });
                completed += 1;
            },
            Reply::Unlink(ret) => {
                assert_eq!(ret, RetUnlink { seqnum: unlink, status: ECONNRESET });
                cancelled += 1;
            },
        }
        pusher.join().unwrap();
        // A push that came too late is buffered; take it out again, and skip
        // the replies up to a final marker.
        let drain = 1_000_000 + round * 2;
        client.submit(&submit_in(drain, 1, 64), &[]).await;
        client.unlink(drain + 1, drain).await;
        client.submit(&submit_control_in(u32::MAX - round, GET_DEVICE_DESCRIPTOR), &[]).await;
        while !matches!(client.reply().await,
            Reply::Submit { ret, .. } if ret.seqnum == u32::MAX - round)
        {}
    }
    println!("{cancelled} cancelled, {completed} completed first");
    assert_eq!(cancelled + completed, 500);
}

// ─── Hostile and broken peers ────────────────────────────────────

#[tokio::test]
async fn oversize_lengths_close_the_connection() {
    let dev = device("1-1");
    let server = TestServer::with_devices(std::slice::from_ref(&dev)).await;
    let oversized = MAX_TRANSFER_SIZE as u32 + 1;
    for cmd in [
        submit_in(1, 1, oversized),
        submit_out(1, 1, oversized),
        submit_in(1, 1, u32::MAX),
        CmdSubmit { number_of_packets: i32::MAX, ..submit_in(1, 1, 64) },
    ] {
        let mut client = RawClient::import(server.addr, "1-1").await;
        client.stream.write_all(&UrbHeader::CmdSubmit(cmd).to_bytes()).await.unwrap();
        client.assert_closed().await;
        eventually("device is released", || server.server.exports.is_empty()).await;
    }
    assert_eq!(dev.releases(), 4);
}

#[tokio::test]
async fn outstanding_memory_is_limited() {
    let dev = device("1-1");
    let server = TestServer::with_devices(std::slice::from_ref(&dev)).await;
    let mut client = RawClient::import(server.addr, "1-1").await;
    // Four of these fill the budget of 64 MiB.
    for seqnum in 1..=5 {
        client.submit(&submit_in(seqnum, 1, MAX_TRANSFER_SIZE as u32), &[]).await;
    }
    let (ret, _) = client.submit_reply().await;
    assert_eq!((ret.seqnum, ret.status), (5, ENOMEM));
    // Finishing one makes room again.
    dev.push_in(1, b"x");
    assert_eq!(client.submit_reply().await.0.seqnum, 1);
    client.submit(&submit_in(6, 2, MAX_TRANSFER_SIZE as u32), &[]).await;
    client.assert_silent().await;
}

#[tokio::test]
async fn duplicate_seqnum_closes_the_connection() {
    let server = TestServer::with_devices(&[device("1-1")]).await;
    let mut client = RawClient::import(server.addr, "1-1").await;
    client.submit(&submit_in(1, 1, 64), &[]).await;
    client.submit(&submit_in(1, 1, 64), &[]).await;
    client.assert_closed().await;
}

#[tokio::test]
async fn garbage_and_wrong_version_are_refused() {
    let server = TestServer::with_devices(&[device("1-1")]).await;
    for request in
        [[0xFF; 8], [0x01, 0x06, 0x80, 0x05, 0, 0, 0, 0], [1, 0x11, 0x12, 0x34, 0, 0, 0, 0]]
    {
        let mut stream = TcpStream::connect(server.addr).await.unwrap();
        stream.write_all(&request).await.unwrap();
        let mut reply = Vec::new();
        let _ = within(stream.read_to_end(&mut reply)).await;
        assert!(reply.is_empty());
    }
    assert_eq!(devlist(&server).await.len(), 12 + 312 + 4);
}

// ─── Import and release ──────────────────────────────────────────

#[tokio::test]
async fn device_list_has_interface_records() {
    let server = TestServer::with_devices(&[device("1-1"), device("2-1.4")]).await;
    let reply = devlist(&server).await;
    assert_eq!(reply[..12], [0x01, 0x11, 0x00, 0x05, 0, 0, 0, 0, 0, 0, 0, 2]);
    assert_eq!(reply.len(), 12 + 2 * (312 + 4));
    assert_eq!(reply[12 + 312..12 + 316], [3, 0, 0, 0]);
}

#[tokio::test]
async fn busy_unknown_and_failing_devices_are_reported() {
    let dev = device("1-1");
    let server = TestServer::with_devices(&[dev.clone(), device("1-2")]).await;
    let holder = RawClient::import(server.addr, "1-1").await;

    for (busid, expected) in
        [("1-1", STATUS_ST_DEV_BUSY), ("9-9", STATUS_ST_NODEV), ("1", STATUS_ST_NODEV)]
    {
        let (mut client, status) = RawClient::request(server.addr, busid).await;
        assert_eq!(status, expected, "{busid}");
        // No device record follows an error.
        client.assert_closed().await;
    }

    drop(holder);
    eventually("device is released", || !dev.is_open()).await;
    eventually("reservation is gone", || server.server.exports.is_empty()).await;
    for (error, expected) in [
        (UsbErrorCode::Access, STATUS_ST_DEV_ERR),
        (UsbErrorCode::Busy, STATUS_ST_DEV_BUSY),
        (UsbErrorCode::NoDevice, STATUS_ST_NODEV),
    ] {
        dev.fail_open(Some(error));
        assert_eq!(RawClient::request(server.addr, "1-1").await.1, expected);
    }
    // A failed claim must not leave the device reserved.
    dev.fail_open(None);
    RawClient::import(server.addr, "1-1").await;
}

/// The new connection can arrive before the old session has ended.
#[tokio::test]
async fn an_import_waits_for_the_last_session_to_end() {
    let server = TestServer::with_devices(&[device("1-1")]).await;
    let holder = RawClient::import(server.addr, "1-1").await;
    let again = tokio::spawn(RawClient::import(server.addr, "1-1"));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!again.is_finished());
    drop(holder);
    within(again).await.unwrap();
}

#[tokio::test]
async fn disconnect_with_urbs_in_flight_releases_the_device() {
    let dev = device("1-1");
    let server = TestServer::with_devices(std::slice::from_ref(&dev)).await;
    for round in 1..=3 {
        let mut client = RawClient::import(server.addr, "1-1").await;
        for seqnum in 1..=16 {
            client.submit(&submit_in(seqnum, 1, 512), &[]).await;
        }
        eventually("URBs are pending", || dev.pending() == 16).await;
        drop(client);
        eventually("reservation is gone", || server.server.exports.is_empty()).await;
        assert_eq!((dev.pending(), dev.is_open(), dev.releases()), (0, false, round));
    }
}

#[tokio::test]
async fn allowlist_applies_to_list_and_import() {
    let config = ServerConfig { allowed_vid_pid: vec![(0x1234, 1)], ..open_to_all() };
    let server = TestServer::start(config, FakeBackend::with_devices(vec![device("1-1")])).await;
    assert_eq!(devlist(&server).await, [0x01, 0x11, 0x00, 0x05, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(RawClient::request(server.addr, "1-1").await.1, STATUS_ST_NODEV);
}

#[tokio::test]
async fn encryption_can_be_required() {
    let config = ServerConfig { encryption_enabled: true, ..open_to_all() };
    let dev = device("1-1");
    let server = TestServer::start(config, FakeBackend::with_devices(vec![dev.clone()])).await;
    assert_eq!(devlist(&server).await, [0x01, 0x11, 0x00, 0x05, 0, 0, 0, 1]);
    assert_eq!(RawClient::request(server.addr, "1-1").await.1, STATUS_ST_NA);
    assert!(!dev.is_open());
}

#[tokio::test]
async fn shutdown_ends_sessions_and_releases_devices() {
    let dev = device("1-1");
    let server = TestServer::with_devices(std::slice::from_ref(&dev)).await;
    let mut client = RawClient::import(server.addr, "1-1").await;
    client.submit(&submit_in(1, 1, 64), &[]).await;
    eventually("URB is pending", || dev.pending() == 1).await;
    server.stop().await;
    assert_eq!((dev.is_open(), dev.releases()), (false, 1));
    client.assert_closed().await;
}

// ─── Hotplug ─────────────────────────────────────────────────────

#[tokio::test]
async fn unplugging_ends_the_session_and_replugging_works() {
    let dev = device("1-1");
    let backend = FakeBackend::with_devices(vec![dev.clone(), device("1-2")]);
    let bus = backend.bus();
    let server = TestServer::start(open_to_all(), backend).await;
    let mut client = RawClient::import(server.addr, "1-1").await;
    let mut other = RawClient::import(server.addr, "1-2").await;
    client.submit(&submit_in(1, 1, 64), &[]).await;

    bus.unplug("1-1");
    client.assert_closed().await;
    assert_eq!(RawClient::request(server.addr, "1-1").await.1, STATUS_ST_NODEV);
    other.submit(&submit_control_in(1, GET_DEVICE_DESCRIPTOR), &[]).await;
    assert_eq!(other.submit_reply().await.0.status, 0);

    eventually("device is released", || !dev.is_open()).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    bus.plug(dev);
    RawClient::import(server.addr, "1-1").await;
}
