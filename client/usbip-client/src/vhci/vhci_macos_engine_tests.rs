use std::cell::RefCell;
use std::rc::Rc;

use usbip_core::urb::{RetSubmit, RetUnlink, EPIPE, EPROTO};

use super::*;

const DEVID: u32 = 0x0001_0002;
const HIGH_SPEED: u32 = 3;
const EP0: EndpointKey = (1, 0x00);
const IN: EndpointKey = (1, 0x81);
const OUT: EndpointKey = (1, 0x02);

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    Active,
    Paused,
    Halted,
}

/// A queue as macOS keeps it. Entries are numbered, and halts on errors.
struct Queue {
    state: State,
    head: u64,
    entries: Vec<Transfer>,
    /// Contents of the buffers of OUT transfers, by buffer address.
    memory: HashMap<u64, Vec<u8>>,
    completions: Vec<(u64, Status, Vec<u8>, u32)>,
}

#[derive(Clone)]
struct FakeRing(Rc<RefCell<Queue>>);

impl FakeRing {
    fn new() -> Self {
        Self(Rc::new(RefCell::new(Queue {
            state: State::Active,
            head: 0,
            entries: vec![],
            memory: HashMap::new(),
            completions: vec![],
        })))
    }

    fn push(&self, transfer: Transfer) {
        self.0.borrow_mut().entries.push(transfer);
    }

    fn push_in(&self, length: u32) {
        self.push(Transfer::Data { buffer: 0, length });
    }

    fn push_out(&self, data: &[u8]) {
        let buffer = self.0.borrow().entries.len() as u64 + 100;
        self.0.borrow_mut().memory.insert(buffer, data.to_vec());
        self.push(Transfer::Data { buffer, length: data.len() as u32 });
    }

    fn set(&self, state: State) {
        self.0.borrow_mut().state = state;
    }

    fn move_to(&self, head: u64) {
        self.0.borrow_mut().head = head;
    }

    /// Completions since the last call.
    fn done(&self) -> Vec<(u64, Status, Vec<u8>, u32)> {
        std::mem::take(&mut self.0.borrow_mut().completions)
    }
}

impl Ring for FakeRing {
    fn is_active(&self) -> bool {
        self.0.borrow().state == State::Active
    }

    fn head(&self) -> u64 {
        self.0.borrow().head
    }

    fn peek(&self, ahead: usize) -> Option<(u64, Transfer)> {
        let queue = self.0.borrow();
        assert_eq!(queue.state, State::Active, "queue touched while not active");
        let entry = queue.head + ahead as u64;
        queue.entries.get(entry as usize).map(|&transfer| (entry, transfer))
    }

    fn read(&self, buffer: u64, length: u32) -> Vec<u8> {
        let queue = self.0.borrow();
        assert_eq!(queue.state, State::Active, "buffer read while not active");
        queue.memory[&buffer][..length as usize].to_vec()
    }

    fn complete(&mut self, status: Status, data: &[u8], length: u32) -> bool {
        let mut queue = self.0.borrow_mut();
        assert_eq!(queue.state, State::Active, "completion while not active");
        let entry = queue.head;
        if let Transfer::Data { length: room, .. } = queue.entries[entry as usize] {
            assert!(data.len() <= room as usize, "buffer overrun");
        }
        queue.completions.push((entry, status, data.to_vec(), length));
        queue.head += 1;
        if status != Status::Success {
            queue.state = State::Halted;
        }
        true
    }
}

fn info(kind: EndpointKind) -> EndpointInfo {
    EndpointInfo { kind, b_interval: 4 }
}

fn engine(key: EndpointKey, kind: EndpointKind) -> (Engine<FakeRing>, FakeRing) {
    let ring = FakeRing::new();
    let mut engine = Engine::new(DEVID, HIGH_SPEED);
    engine.add_endpoint(key, info(kind), ring.clone());
    (engine, ring)
}

fn submits(engine: &mut Engine<FakeRing>) -> Vec<(CmdSubmit, Vec<u8>)> {
    let submit = |command| match command {
        Command::Submit { cmd, data, iso } => {
            assert!(iso.is_empty());
            (cmd, data)
        },
        Command::Unlink(cmd) => panic!("unexpected {cmd:?}"),
    };
    engine.take_commands().into_iter().map(submit).collect()
}

/// Sequence numbers of (unlink, unlinked URB).
fn unlinks(engine: &mut Engine<FakeRing>) -> Vec<(u32, u32)> {
    let unlink = |command| match command {
        Command::Unlink(cmd) => (cmd.seqnum, cmd.unlink_seqnum),
        Command::Submit { cmd, .. } => panic!("unexpected {cmd:?}"),
    };
    engine.take_commands().into_iter().map(unlink).collect()
}

fn ret(seqnum: u32, status: i32, actual_length: u32, data: &[u8]) -> Reply {
    let ret = RetSubmit { seqnum, status, actual_length, ..RetSubmit::default() };
    Reply::Submit { ret, data: data.to_vec(), iso: vec![] }
}

fn received(seqnum: u32, data: &[u8]) -> Reply {
    ret(seqnum, 0, data.len() as u32, data)
}

fn unlinked(seqnum: u32, status: i32) -> Reply {
    Reply::Unlink(RetUnlink { seqnum, status })
}

fn ok(entry: u64, data: &[u8]) -> (u64, Status, Vec<u8>, u32) {
    (entry, Status::Success, data.to_vec(), data.len() as u32)
}

// ─── Control transfers ───────────────────────────────────────────

const GET_DESCRIPTOR: [u8; 8] = [0x80, 6, 0, 1, 0, 0, 18, 0];
const SET_CONFIGURATION: [u8; 8] = [0, 9, 1, 0, 0, 0, 0, 0];
const SET_REPORT: [u8; 8] = [0x21, 9, 0, 2, 0, 0, 4, 0];

#[test]
fn control_in_becomes_one_urb() {
    let (mut engine, ring) = engine(EP0, EndpointKind::Control);
    ring.push(Transfer::Setup(GET_DESCRIPTOR));
    ring.push_in(18);
    ring.push(Transfer::Status);
    engine.doorbell(EP0);
    assert_eq!(ring.done(), [ok(0, &[])]);
    let sent = submits(&mut engine);
    assert_eq!(
        sent,
        [(
            CmdSubmit {
                seqnum: 1,
                devid: DEVID,
                direction: Direction::In,
                ep: 0,
                transfer_flags: 0,
                transfer_buffer_length: 18,
                start_frame: 0,
                number_of_packets: 0,
                interval: 0,
                setup: GET_DESCRIPTOR,
            },
            vec![]
        )]
    );
    // A short answer ends the data stage and is not an error.
    engine.reply(received(1, &[18, 1, 0, 2, 0, 0, 0, 64]));
    assert_eq!(ring.done(), [ok(1, &[18, 1, 0, 2, 0, 0, 0, 64]), ok(2, &[])]);
    assert!(engine.take_commands().is_empty());
}

#[test]
fn control_data_may_be_split_over_buffers() {
    let (mut engine, ring) = engine(EP0, EndpointKind::Control);
    ring.push(Transfer::Setup([0x80, 6, 0, 2, 0, 0, 8, 0]));
    ring.push_in(3);
    ring.push_in(3);
    ring.push_in(2);
    ring.push(Transfer::Status);
    ring.push(Transfer::Setup(SET_REPORT));
    ring.push_out(&[1, 2, 3]);
    ring.push_out(&[4]);
    ring.push(Transfer::Status);
    engine.doorbell(EP0);
    assert_eq!(submits(&mut engine)[0].0.transfer_buffer_length, 8);
    ring.done();
    engine.reply(received(1, &[1, 2, 3, 4, 5]));
    let done = ring.done();
    assert_eq!(done[..4], [ok(1, &[1, 2, 3]), ok(2, &[4, 5]), ok(3, &[]), ok(4, &[])]);
    assert_eq!(done[5], (6, Status::Success, vec![], 3));
    assert_eq!(submits(&mut engine)[0].1, [1, 2, 3, 4]);
}

#[test]
fn control_without_data_is_sent_at_the_status_stage() {
    let (mut engine, ring) = engine(EP0, EndpointKind::Control);
    ring.push(Transfer::Setup(SET_CONFIGURATION));
    engine.doorbell(EP0);
    assert!(engine.take_commands().is_empty());
    ring.push(Transfer::Status);
    engine.doorbell(EP0);
    let sent = submits(&mut engine);
    assert_eq!((sent[0].0.direction, sent[0].0.setup), (Direction::Out, SET_CONFIGURATION));
    ring.done();
    engine.reply(ret(1, 0, 0, &[]));
    assert_eq!(ring.done(), [ok(1, &[])]);
}

#[test]
fn control_out_carries_its_data() {
    let (mut engine, ring) = engine(EP0, EndpointKind::Control);
    ring.push(Transfer::Setup(SET_REPORT));
    ring.push_out(&[1, 2, 3, 4]);
    ring.push(Transfer::Status);
    engine.doorbell(EP0);
    let sent = submits(&mut engine);
    assert_eq!((sent.len(), sent[0].0.direction), (1, Direction::Out));
    assert_eq!((sent[0].0.transfer_buffer_length, &sent[0].1), (4, &vec![1, 2, 3, 4]));
    ring.done();
    engine.reply(ret(1, 0, 4, &[]));
    assert_eq!(ring.done(), [(1, Status::Success, vec![], 4), ok(2, &[])]);
}

#[test]
fn a_control_stall_ends_the_request() {
    let (mut engine, ring) = engine(EP0, EndpointKind::Control);
    ring.push(Transfer::Setup(GET_DESCRIPTOR));
    ring.push_in(18);
    ring.push(Transfer::Status);
    engine.doorbell(EP0);
    ring.done();
    engine.take_commands();
    engine.reply(ret(1, EPIPE, 0, &[]));
    assert_eq!(ring.done(), [(1, Status::StallError, vec![], 0)]);
    // macOS resets the endpoint and goes on with the next request.
    engine.reset_endpoint(EP0);
    ring.push(Transfer::Setup(SET_CONFIGURATION));
    ring.push(Transfer::Status);
    ring.move_to(3);
    ring.set(State::Active);
    engine.queue_moved(EP0);
    engine.doorbell(EP0);
    assert_eq!(submits(&mut engine)[0].0.setup, SET_CONFIGURATION);
}

#[test]
fn set_address_stays_local() {
    let (mut engine, ring) = engine(EP0, EndpointKind::Control);
    ring.push(Transfer::Setup([0, 5, 7, 0, 0, 0, 0, 0]));
    ring.push(Transfer::Status);
    engine.doorbell(EP0);
    assert_eq!(ring.done(), [ok(0, &[]), ok(1, &[])]);
    assert!(engine.take_commands().is_empty());
}

#[test]
fn malformed_control_transfers_fail() {
    for entries in [
        vec![Transfer::Status],
        vec![Transfer::Data { buffer: 0, length: 1 }],
        vec![Transfer::Setup(SET_REPORT), Transfer::Status],
        vec![Transfer::Unsupported(0x3B)],
    ] {
        let (mut engine, ring) = engine(EP0, EndpointKind::Control);
        entries.into_iter().for_each(|entry| ring.push(entry));
        engine.doorbell(EP0);
        assert_ne!(ring.done().last().unwrap().1, Status::Success);
        assert!(engine.take_commands().is_empty());
    }
}

// ─── Bulk and interrupt transfers ────────────────────────────────

#[test]
fn interrupt_reads_carry_an_interval_and_may_be_short() {
    let (mut engine, ring) = engine(IN, EndpointKind::Interrupt);
    ring.push_in(64);
    engine.doorbell(IN);
    let (cmd, _) = submits(&mut engine).remove(0);
    assert_eq!((cmd.ep, cmd.direction, cmd.interval), (1, Direction::In, 8));
    assert_eq!(cmd.transfer_buffer_length, 64);
    engine.reply(received(1, &[7; 20]));
    assert_eq!(ring.done(), [ok(0, &[7; 20])]);
}

#[test]
fn writes_report_the_length_sent() {
    let (mut engine, ring) = engine(OUT, EndpointKind::Bulk);
    ring.push_out(&[5; 31]);
    ring.push_out(&[]);
    engine.doorbell(OUT);
    let sent = submits(&mut engine);
    assert_eq!((sent[0].0.ep, &sent[0].1), (2, &vec![5; 31]));
    assert_eq!(sent[1].0.transfer_buffer_length, 0);
    engine.reply(ret(1, 0, 31, &[]));
    engine.reply(ret(2, 0, 0, &[]));
    assert_eq!(ring.done(), [(0, Status::Success, vec![], 31), ok(1, &[])]);
}

#[test]
fn completions_keep_the_order_of_the_queue() {
    let (mut engine, ring) = engine(IN, EndpointKind::Bulk);
    (0..10).for_each(|_| ring.push_in(8));
    engine.doorbell(IN);
    assert_eq!(submits(&mut engine).len(), 8, "limited read-ahead");
    engine.reply(received(2, &[2]));
    assert!(ring.done().is_empty());
    engine.reply(received(1, &[1]));
    assert_eq!(ring.done(), [ok(0, &[1]), ok(1, &[2])]);
    let sent = submits(&mut engine);
    assert_eq!(sent.iter().map(|s| s.0.seqnum).collect::<Vec<_>>(), [9, 10]);
}

#[test]
fn a_doorbell_does_not_submit_twice() {
    let (mut engine, ring) = engine(IN, EndpointKind::Bulk);
    ring.push_in(8);
    engine.doorbell(IN);
    engine.doorbell(IN);
    assert_eq!(submits(&mut engine).len(), 1);
    ring.push_in(8);
    engine.doorbell(IN);
    assert_eq!(submits(&mut engine).len(), 1);
}

#[test]
fn a_stall_stops_the_endpoint_until_it_is_reset() {
    let (mut engine, ring) = engine(IN, EndpointKind::Bulk);
    ring.push_in(8);
    ring.push_in(8);
    engine.doorbell(IN);
    engine.take_commands();
    engine.reply(ret(1, EPIPE, 0, &[]));
    assert_eq!(ring.done(), [(0, Status::StallError, vec![], 0)]);
    engine.reset_endpoint(IN);
    assert_eq!(unlinks(&mut engine), [(3, 2)]);
    ring.set(State::Active);
    engine.doorbell(IN);
    assert_eq!(submits(&mut engine)[0].0.seqnum, 4);
    // The reply to the forgotten URB does not complete its successor.
    engine.reply(received(2, &[1]));
    assert!(ring.done().is_empty());
    engine.reply(received(4, &[9]));
    assert_eq!(ring.done(), [ok(1, &[9])]);
}

#[test]
fn other_errors_are_passed_on_with_the_data_received() {
    let (mut engine, ring) = engine(IN, EndpointKind::Bulk);
    ring.push_in(8);
    engine.doorbell(IN);
    engine.reply(ret(1, EPROTO, 2, &[1, 2]));
    assert_eq!(ring.done(), [(0, Status::TransactionError, vec![1, 2], 2)]);
}

#[test]
fn unsupported_transfers_fail_instead_of_hanging() {
    let (mut engine, ring) = engine(IN, EndpointKind::Bulk);
    ring.push(Transfer::Unsupported(0x3B));
    engine.doorbell(IN);
    assert_eq!(ring.done(), [(0, Status::Error, vec![], 0)]);

    let (mut engine, ring) = self::engine(IN, EndpointKind::Bulk);
    ring.push_in(17 * 1024 * 1024);
    engine.doorbell(IN);
    assert_eq!(ring.done(), [(0, Status::BadArgument, vec![], 0)]);
}

// ─── Cancelling ──────────────────────────────────────────────────

#[test]
fn a_cancelled_read_is_unlinked_and_forgotten() {
    let (mut engine, ring) = engine(IN, EndpointKind::Interrupt);
    ring.push_in(8);
    engine.doorbell(IN);
    engine.take_commands();
    ring.set(State::Paused);
    engine.pause_endpoint(IN);
    assert_eq!(unlinks(&mut engine), [(2, 1)]);
    ring.move_to(1);
    engine.queue_moved(IN);
    assert!(engine.take_commands().is_empty(), "unlinked once");
    ring.set(State::Active);
    engine.doorbell(IN);
    engine.reply(unlinked(2, ECONNRESET));
    assert!(ring.done().is_empty() && engine.take_commands().is_empty());
}

#[test]
fn reads_are_submitted_again_if_nothing_was_cancelled() {
    let (mut engine, ring) = engine(IN, EndpointKind::Interrupt);
    ring.push_in(8);
    ring.push_in(8);
    engine.doorbell(IN);
    engine.take_commands();
    ring.set(State::Paused);
    engine.pause_endpoint(IN);
    // The later one goes first.
    assert_eq!(unlinks(&mut engine), [(3, 2), (4, 1)]);
    engine.reply(unlinked(3, ECONNRESET));
    ring.set(State::Active);
    engine.doorbell(IN);
    assert!(engine.take_commands().is_empty(), "the first is still being unlinked");
    engine.reply(unlinked(4, ECONNRESET));
    assert_eq!(submits(&mut engine).len(), 2);
    engine.reply(received(5, &[1]));
    assert_eq!(ring.done(), [ok(0, &[1])]);
}

#[test]
fn data_that_beats_the_unlink_is_kept_until_the_endpoint_resumes() {
    let (mut engine, ring) = engine(IN, EndpointKind::Interrupt);
    ring.push_in(8);
    engine.doorbell(IN);
    engine.take_commands();
    ring.set(State::Paused);
    engine.pause_endpoint(IN);
    engine.reply(received(1, &[42]));
    engine.reply(unlinked(2, 0));
    assert!(ring.done().is_empty());
    engine.take_commands();
    ring.set(State::Active);
    engine.doorbell(IN);
    assert_eq!(ring.done(), [ok(0, &[42])]);
    assert!(engine.take_commands().is_empty());
}

#[test]
fn a_server_may_report_a_cancelled_urb_itself() {
    let (mut engine, ring) = engine(IN, EndpointKind::Interrupt);
    ring.push_in(8);
    engine.doorbell(IN);
    engine.take_commands();
    ring.set(State::Paused);
    engine.pause_endpoint(IN);
    engine.take_commands();
    engine.reply(ret(1, ECONNRESET, 0, &[]));
    ring.set(State::Active);
    engine.doorbell(IN);
    assert_eq!(submits(&mut engine).len(), 1);
}

#[test]
fn a_linux_server_loses_data_in_a_race_and_only_reports_the_unlink() {
    let (mut engine, ring) = engine(IN, EndpointKind::Interrupt);
    ring.push_in(8);
    engine.doorbell(IN);
    ring.set(State::Paused);
    engine.pause_endpoint(IN);
    engine.take_commands();
    ring.set(State::Active);
    engine.reply(unlinked(2, 0));
    assert_eq!(submits(&mut engine).len(), 1, "must not wait forever");
}

#[test]
fn writes_are_unlinked_only_when_really_cancelled() {
    let (mut engine, ring) = engine(OUT, EndpointKind::Bulk);
    ring.push_out(&[1]);
    engine.doorbell(OUT);
    engine.take_commands();
    ring.set(State::Paused);
    engine.pause_endpoint(OUT);
    engine.queue_moved(OUT);
    assert!(engine.take_commands().is_empty());
    engine.reply(ret(1, 0, 1, &[]));
    assert!(ring.done().is_empty(), "paused");
    ring.set(State::Active);
    engine.doorbell(OUT);
    assert_eq!(ring.done(), [(0, Status::Success, vec![], 1)]);

    ring.push_out(&[2]);
    engine.doorbell(OUT);
    engine.take_commands();
    ring.set(State::Paused);
    engine.pause_endpoint(OUT);
    ring.move_to(2);
    engine.queue_moved(OUT);
    assert_eq!(unlinks(&mut engine), [(3, 2)]);
}

// ─── Lifecycle ───────────────────────────────────────────────────

#[test]
fn removing_a_device_unlinks_its_urbs_only() {
    let (mut engine, ring) = engine(IN, EndpointKind::Interrupt);
    let other = FakeRing::new();
    engine.add_endpoint((2, 0x81), info(EndpointKind::Interrupt), other.clone());
    ring.push_in(8);
    other.push_in(8);
    engine.doorbell(IN);
    engine.doorbell((2, 0x81));
    engine.take_commands();
    engine.remove_device(1);
    assert_eq!(unlinks(&mut engine), [(3, 1)]);
    engine.doorbell(IN);
    engine.reply(received(1, &[1]));
    engine.reply(received(2, &[2]));
    assert!(ring.done().is_empty());
    assert_eq!(other.done(), [ok(0, &[2])]);
}

#[test]
fn a_lost_connection_fails_everything() {
    let (mut engine, ring) = engine(IN, EndpointKind::Bulk);
    let (paused, control) = (FakeRing::new(), FakeRing::new());
    engine.add_endpoint(OUT, info(EndpointKind::Bulk), paused.clone());
    engine.add_endpoint(EP0, EndpointInfo::CONTROL, control.clone());
    ring.push_in(8);
    paused.push_out(&[1]);
    engine.doorbell(IN);
    engine.doorbell(OUT);
    paused.set(State::Paused);
    engine.disconnected();
    assert_eq!(ring.done(), [(0, Status::Offline, vec![], 0)]);
    assert!(paused.done().is_empty());
    paused.set(State::Active);
    engine.doorbell(OUT);
    assert_eq!(paused.done(), [(0, Status::Offline, vec![], 0)]);
    control.push(Transfer::Setup(GET_DESCRIPTOR));
    engine.doorbell(EP0);
    assert_eq!(control.done(), [(0, Status::Offline, vec![], 0)]);
    engine.remove_device(1);
    assert!(engine.take_commands().is_empty(), "there is nobody to send them to");
}

#[test]
fn sequence_numbers_wrap_without_colliding() {
    let (mut engine, ring) = engine(IN, EndpointKind::Bulk);
    engine.last_seqnum = u32::MAX - 1;
    engine.urbs.insert(1, OUT);
    ring.push_in(8);
    ring.push_in(8);
    engine.doorbell(IN);
    let sent = submits(&mut engine);
    assert_eq!(sent.iter().map(|s| s.0.seqnum).collect::<Vec<_>>(), [u32::MAX, 2]);
}

#[test]
fn unknown_replies_are_ignored() {
    let (mut engine, ring) = engine(IN, EndpointKind::Bulk);
    engine.reply(received(77, &[1]));
    engine.reply(unlinked(78, 0));
    engine.doorbell((9, 9));
    assert!(ring.done().is_empty() && engine.take_commands().is_empty());
}
