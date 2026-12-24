//! The virtual gamepad, as a computer that imported it sees it.

mod common;

use std::time::Duration;

use common::*;
use usbip_core::urb::{ECONNRESET, EPIPE};
use usbip_server::virtual_gamepad::{Buttons, Gamepad, GamepadBackend, GamepadBus, GamepadState};

const REPORT: usize = 14;

fn setup(kind: u8, request: u8, value: u16, index: u16, length: u16) -> [u8; 8] {
    let [vl, vh] = value.to_le_bytes();
    let [il, ih] = index.to_le_bytes();
    let [ll, lh] = length.to_le_bytes();
    [kind, request, vl, vh, il, ih, ll, lh]
}

fn pressed(buttons: Buttons) -> GamepadState {
    GamepadState { buttons, ..GamepadState::default() }
}

struct Rig {
    server: TestServer,
    bus: GamepadBus,
    gamepad: Gamepad,
}

impl Rig {
    async fn new() -> Self {
        let (backend, bus) = GamepadBackend::new();
        let gamepad = Gamepad::new(0);
        bus.plug(gamepad.clone());
        let server = TestServer::start(open_to_all(), backend).await;
        Self { server, bus, gamepad }
    }
}

async fn control(client: &mut RawClient, seqnum: u32, setup: [u8; 8]) -> (i32, Vec<u8>) {
    client.submit(&submit_control_in(seqnum, setup), &[]).await;
    let (ret, data) = client.submit_reply().await;
    assert_eq!(ret.seqnum, seqnum);
    (ret.status, data)
}

async fn poll(client: &mut RawClient, seqnum: u32) -> Vec<u8> {
    client.submit(&submit_in(seqnum, 1, 16), &[]).await;
    let (ret, data) = client.submit_reply().await;
    assert_eq!((ret.seqnum, ret.status, data.len()), (seqnum, 0, REPORT));
    data
}

#[tokio::test]
async fn enumerates_as_a_hid_gamepad() {
    let rig = Rig::new().await;
    let mut client = RawClient::import(rig.server.addr, "1-1").await;
    let (status, device) = control(&mut client, 1, setup(0x80, 6, 0x0100, 0, 64)).await;
    assert_eq!((status, device.len()), (0, 18));
    assert_eq!(device[8..12], [0x09, 0x12, 0x01, 0x00]);
    let (_, head) = control(&mut client, 2, setup(0x80, 6, 0x0200, 0, 9)).await;
    let total = u16::from_le_bytes([head[2], head[3]]);
    let (_, configuration) = control(&mut client, 3, setup(0x80, 6, 0x0200, 0, 255)).await;
    assert_eq!((head.len(), configuration.len()), (9, usize::from(total)));
    let report_length = u16::from_le_bytes([configuration[25], configuration[26]]);
    let (_, report) = control(&mut client, 4, setup(0x81, 6, 0x2200, 0, report_length)).await;
    assert_eq!(report.len(), usize::from(report_length));
    assert_eq!((report[0], report.last()), (0x05, Some(&0xC0)));
    // No Microsoft OS descriptor, no output reports.
    assert_eq!(control(&mut client, 5, setup(0x80, 6, 0x03EE, 0, 18)).await.0, EPIPE);
    assert_eq!(control(&mut client, 6, setup(0xA1, 1, 0x0200, 0, 8)).await.0, EPIPE);
}

#[tokio::test]
async fn a_transfer_waits_for_a_change() {
    let rig = Rig::new().await;
    let mut client = RawClient::import(rig.server.addr, "1-1").await;
    // The first report tells where the controls are.
    assert_eq!(poll(&mut client, 1).await[..2], [0x00, 0x80]);
    client.submit(&submit_in(2, 1, 16), &[]).await;
    client.assert_silent().await;
    rig.gamepad.set_state(GamepadState::default());
    client.assert_silent().await;
    rig.gamepad.set_state(pressed(Buttons::B));
    assert_eq!(client.submit_reply().await.1[..2], [0x02, 0x80]);
    // GET_REPORT works at any time.
    assert_eq!(control(&mut client, 3, setup(0xA1, 1, 0x0100, 0, 14)).await.1[0], 0x02);

    client.submit(&submit_in(4, 1, 16), &[]).await;
    client.unlink(5, 4).await;
    assert_eq!(client.unlink_reply().await.status, ECONNRESET);
}

#[tokio::test]
async fn a_tap_between_two_polls_is_seen_and_sticks_are_current() {
    let rig = Rig::new().await;
    let mut client = RawClient::import(rig.server.addr, "1-1").await;
    poll(&mut client, 1).await;
    rig.gamepad.set_state(pressed(Buttons::A));
    for left_x in 0..500 {
        rig.gamepad.set_state(GamepadState { left_x, ..GamepadState::default() });
    }
    let (tap, release) = (poll(&mut client, 2).await, poll(&mut client, 3).await);
    assert_eq!(tap[..4], [0x01, 0x80, 0xF3, 0x01]);
    assert_eq!(release[..4], [0x00, 0x80, 0xF3, 0x01]);
    client.submit(&submit_in(4, 1, 16), &[]).await;
    client.assert_silent().await;
}

#[tokio::test]
async fn reports_stay_in_order_with_several_transfers_pending() {
    let rig = Rig::new().await;
    let mut client = RawClient::import(rig.server.addr, "1-1").await;
    poll(&mut client, 1).await;
    let gamepad = rig.gamepad.clone();
    let feeder = std::thread::spawn(move || {
        for i in 1..=2000i16 {
            gamepad.set_state(GamepadState { left_x: i, ..GamepadState::default() });
        }
    });
    let (mut last, mut seqnum) = (0, 4);
    for seqnum in 2..=4 {
        client.submit(&submit_in(seqnum, 1, 16), &[]).await;
    }
    while last < 2000 {
        let (_, data) = client.submit_reply().await;
        let x = i16::from_le_bytes([data[2], data[3]]);
        assert!(x > last, "{x} after {last}");
        last = x;
        seqnum += 1;
        client.submit(&submit_in(seqnum, 1, 16), &[]).await;
    }
    feeder.join().unwrap();
}

#[tokio::test]
async fn idle_rate_repeats_the_report() {
    let rig = Rig::new().await;
    let mut client = RawClient::import(rig.server.addr, "1-1").await;
    poll(&mut client, 1).await;
    // 5 * 4 ms
    assert_eq!(control(&mut client, 2, setup(0x21, 0x0A, 0x0500, 0, 0)).await.0, 0);
    assert_eq!(control(&mut client, 3, setup(0xA1, 0x02, 0, 0, 1)).await.1, [5]);
    let start = tokio::time::Instant::now();
    for seqnum in 4..9 {
        poll(&mut client, seqnum).await;
    }
    assert!(start.elapsed() >= Duration::from_millis(75), "{:?}", start.elapsed());
    assert_eq!(control(&mut client, 9, setup(0x21, 0x0A, 0, 0, 0)).await.0, 0);
    // A repeat that fell due before that may still come.
    let mut seqnum = 10;
    client.submit(&submit_in(seqnum, 1, 16), &[]).await;
    // Not `readable()`, which may also succeed without any data.
    let mut first = [0];
    let reply = client.stream.peek(&mut first);
    if tokio::time::timeout(Duration::from_millis(50), reply).await.is_ok() {
        client.submit_reply().await;
        seqnum += 1;
        client.submit(&submit_in(seqnum, 1, 16), &[]).await;
    }
    client.assert_silent().await;
}

#[tokio::test]
async fn unplugging_ends_the_session_and_another_can_be_plugged_in() {
    let rig = Rig::new().await;
    let mut client = RawClient::import(rig.server.addr, "1-1").await;
    assert!(rig.gamepad.is_open());
    assert_ne!(RawClient::request(rig.server.addr, "1-1").await.1, 0);
    rig.bus.unplug("1-1");
    client.assert_closed().await;
    assert_ne!(RawClient::request(rig.server.addr, "1-1").await.1, 0);
    eventually("the gamepad is given back", || !rig.gamepad.is_open()).await;

    rig.bus.plug(Gamepad::new(0));
    let mut again = RawClient::import(rig.server.addr, "1-1").await;
    poll(&mut again, 1).await;
    let devices = rig.server.server.exportable_devices().await;
    assert_eq!((devices.len(), devices[0].speed_val()), (1, 2));
}
