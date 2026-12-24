//! Translates the transfer queues of a macOS host controller to USB/IP.
//!
//! macOS keeps a queue of transfers for every endpoint and rings a doorbell
//! when it adds some. [`Engine`] turns them into `CMD_SUBMIT`, and replies into
//! completions. It performs no I/O: commands are collected in a list, and the
//! queues are reached through [`Ring`]. It must be used from one thread at a
//! time, that of the controller.
//!
//! ## Rules
//!
//! * macOS wants completions in queue order, and only for the first transfer.
//!   Several transfers of an endpoint may be under way, so that throughput does
//!   not depend on the round trip time; replies that are early wait.
//! * While an endpoint is paused its queue and buffers must not be touched.
//!   Replies wait until macOS resumes it with a doorbell.
//! * macOS cancels a transfer by pausing the endpoint, moving the queue past
//!   it, and resuming. It does not say so when pausing. A pending read must be
//!   unlinked right then: it might otherwise swallow data meant for its
//!   successor. If the queue did not move, the read is submitted again. Writes
//!   and control transfers must not be repeated, so they are unlinked only once
//!   the queue has moved.
//! * A URB we lost interest in is forgotten. Its reply is ignored, and the
//!   memory it was meant for never written.

use std::collections::{HashMap, VecDeque};

use tracing::warn;
use usbip_core::urb::{CmdSubmit, CmdUnlink, ECONNRESET, ENOENT};
use usbip_core::wire::{Command, Reply};
use usbip_core::Direction;

use super::vhci_macos_ci::{fits, EndpointInfo, EndpointKind, Status, Transfer};

/// Device address and endpoint address.
pub(super) type EndpointKey = (u8, u8);

/// The transfer queue of one endpoint.
pub(super) trait Ring {
    /// Whether macOS allows us to process transfers now.
    fn is_active(&self) -> bool;
    /// Identifies the first entry. Allowed in every state.
    fn head(&self) -> u64;
    /// The identity and content of the entry `ahead` places after the first.
    /// Only allowed while active.
    fn peek(&self, ahead: usize) -> Option<(u64, Transfer)>;
    /// The data of an OUT transfer returned by `peek`.
    fn read(&self, buffer: u64, length: u32) -> Vec<u8>;
    /// Complete the first entry, storing `data` in its buffer. Returns whether
    /// macOS accepted that.
    fn complete(&mut self, status: Status, data: &[u8], length: u32) -> bool;
}

/// Transfers of an endpoint that may be under way at once.
fn depth(kind: EndpointKind) -> usize {
    match kind {
        // The stages of a control transfer depend on each other.
        EndpointKind::Control | EndpointKind::Isochronous => 1,
        EndpointKind::Interrupt => 4,
        EndpointKind::Bulk => 8,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Progress {
    Waiting,
    /// Unlinked, but the transfer may still have finished first.
    Unlinking,
    Cancelled,
    Done(Outcome),
}

#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    status: Status,
    data: Vec<u8>,
    length: u32,
}

impl Outcome {
    fn failed(status: Status) -> Self {
        Self { status, data: Vec::new(), length: 0 }
    }
}

#[derive(Debug)]
struct InFlight {
    seqnum: u32,
    /// The queue entry this belongs to.
    entry: u64,
    progress: Progress,
}

/// A control transfer between its setup and status stages.
#[derive(Debug, Default)]
struct Control {
    setup: [u8; 8],
    /// Data sent so far, or received and not delivered yet.
    data: Vec<u8>,
    /// Whether the device has performed the request.
    done: bool,
}

impl Control {
    fn length(&self) -> usize {
        u16::from_le_bytes([self.setup[6], self.setup[7]]).into()
    }

    fn is_in(&self) -> bool {
        self.setup[0] & 0x80 != 0
    }

    /// The controller assigns addresses. The device already has one.
    fn is_set_address(&self) -> bool {
        self.setup[..2] == [0x00, 0x05]
    }
}

struct Endpoint<R> {
    ring: R,
    info: EndpointInfo,
    in_flight: VecDeque<InFlight>,
    control: Option<Control>,
}

/// What to do after looking at the first entry of a queue.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Look at the next one.
    Next,
    /// Wait for a doorbell or a reply.
    Wait,
    Submit(Request),
}

impl Step {
    fn completed(accepted: bool) -> Self {
        if accepted {
            Self::Next
        } else {
            Self::Wait
        }
    }
}

/// A transfer to submit.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    direction: Direction,
    length: u32,
    setup: [u8; 8],
    data: Vec<u8>,
}

impl Request {
    fn data(direction: Direction, length: u32, data: Vec<u8>) -> Self {
        Self { direction, length, setup: [0; 8], data }
    }

    fn control(control: &Control) -> Self {
        // As on Linux, a request without data counts as OUT.
        let direction =
            if control.is_in() && control.length() > 0 { Direction::In } else { Direction::Out };
        let data = if direction == Direction::In { Vec::new() } else { control.data.clone() };
        Self { direction, length: control.length() as u32, setup: control.setup, data }
    }
}

pub(super) struct Engine<R> {
    devid: u32,
    /// Speed as numbered by USB/IP.
    speed: u32,
    online: bool,
    last_seqnum: u32,
    endpoints: HashMap<EndpointKey, Endpoint<R>>,
    /// Endpoint of every URB we wait for.
    urbs: HashMap<u32, EndpointKey>,
    /// URB that each pending unlink refers to.
    unlinks: HashMap<u32, u32>,
    commands: Vec<Command>,
}

impl<R: Ring> Engine<R> {
    pub fn new(devid: u32, speed: u32) -> Self {
        Self {
            devid,
            speed,
            online: true,
            last_seqnum: 0,
            endpoints: HashMap::new(),
            urbs: HashMap::new(),
            unlinks: HashMap::new(),
            commands: Vec::new(),
        }
    }

    /// Commands to send, in order.
    pub fn take_commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.commands)
    }

    pub fn add_endpoint(&mut self, key: EndpointKey, info: EndpointInfo, ring: R) {
        self.remove_endpoint(key);
        let endpoint = Endpoint { ring, info, in_flight: VecDeque::new(), control: None };
        self.endpoints.insert(key, endpoint);
    }

    pub fn update_endpoint(&mut self, key: EndpointKey, info: EndpointInfo) {
        if let Some(endpoint) = self.endpoints.get_mut(&key) {
            endpoint.info = info;
        }
    }

    pub fn remove_endpoint(&mut self, key: EndpointKey) {
        self.abandon(key);
        self.endpoints.remove(&key);
    }

    pub fn remove_device(&mut self, address: u8) {
        let keys: Vec<_> = self.endpoints.keys().filter(|k| k.0 == address).copied().collect();
        keys.into_iter().for_each(|key| self.remove_endpoint(key));
    }

    /// The endpoint has been paused, perhaps to cancel transfers.
    pub fn pause_endpoint(&mut self, key: EndpointKey) {
        let Some(endpoint) = self.endpoints.get_mut(&key) else { return };
        if key.1 & 0x80 == 0 || endpoint.info.kind == EndpointKind::Control {
            return;
        }
        // Last one first, so that data cannot go to a later transfer while an
        // earlier one is cancelled.
        let mut unlink = Vec::new();
        for urb in endpoint.in_flight.iter_mut().rev() {
            if urb.progress == Progress::Waiting {
                urb.progress = Progress::Unlinking;
                unlink.push(urb.seqnum);
            }
        }
        unlink.into_iter().for_each(|seqnum| self.unlink(seqnum));
    }

    /// The first entry of the queue may have changed.
    pub fn queue_moved(&mut self, key: EndpointKey) {
        let Some(endpoint) = self.endpoints.get(&key) else { return };
        let head = endpoint.ring.head();
        if endpoint.in_flight.front().is_some_and(|urb| urb.entry != head) {
            self.abandon(key);
        }
    }

    /// The endpoint has been reset after an error. Nothing is left over.
    pub fn reset_endpoint(&mut self, key: EndpointKey) {
        self.abandon(key);
    }

    /// There may be new entries in the queue, or it has been resumed.
    pub fn doorbell(&mut self, key: EndpointKey) {
        loop {
            match self.step(key) {
                Step::Next => continue,
                Step::Wait => {},
                Step::Submit(request) => {
                    let entry = self.endpoints[&key].ring.head();
                    self.submit(key, entry, request);
                },
            }
            return self.read_ahead(key);
        }
    }

    /// Process a message from the server.
    pub fn reply(&mut self, reply: Reply) {
        let seqnum = match &reply {
            Reply::Submit { ret, .. } => ret.seqnum,
            // Whatever the status: if the URB had finished before, its result
            // would have arrived before.
            Reply::Unlink(ret) => match self.unlinks.remove(&ret.seqnum) {
                Some(seqnum) => seqnum,
                None => return,
            },
        };
        let Some(key) = self.urbs.remove(&seqnum) else { return };
        let Some(endpoint) = self.endpoints.get_mut(&key) else { return };
        let Some(urb) = endpoint.in_flight.iter_mut().find(|urb| urb.seqnum == seqnum) else {
            return;
        };
        let unlinked = urb.progress == Progress::Unlinking;
        urb.progress = match reply {
            Reply::Submit { ret, .. } if unlinked && matches!(ret.status, ECONNRESET | ENOENT) => {
                Progress::Cancelled
            },
            Reply::Submit { ret, data, .. } => {
                let length = if data.is_empty() { ret.actual_length } else { data.len() as u32 };
                Progress::Done(Outcome { status: Status::from_urb(ret.status), data, length })
            },
            Reply::Unlink(_) => Progress::Cancelled,
        };
        self.doorbell(key);
    }

    /// The connection is gone. Everything fails from now on.
    pub fn disconnected(&mut self) {
        self.online = false;
        self.urbs.clear();
        self.unlinks.clear();
        self.commands.clear();
        for urb in self.endpoints.values_mut().flat_map(|e| &mut e.in_flight) {
            if !matches!(urb.progress, Progress::Done(_)) {
                urb.progress = Progress::Done(Outcome::failed(Status::Offline));
            }
        }
        let keys: Vec<_> = self.endpoints.keys().copied().collect();
        keys.into_iter().for_each(|key| self.doorbell(key));
    }

    fn step(&mut self, key: EndpointKey) -> Step {
        let Some(endpoint) = self.endpoints.get_mut(&key) else { return Step::Wait };
        if !endpoint.ring.is_active() {
            return Step::Wait;
        }
        if let Some(first) = endpoint.in_flight.front() {
            if first.entry != endpoint.ring.head() || first.progress == Progress::Cancelled {
                self.abandon(key);
                return Step::Next;
            }
            if !matches!(first.progress, Progress::Done(_)) {
                return Step::Wait;
            }
            let Some(InFlight { progress: Progress::Done(outcome), .. }) =
                endpoint.in_flight.pop_front()
            else {
                unreachable!("checked above");
            };
            return Step::completed(endpoint.finish(outcome));
        }
        let Some((_, transfer)) = endpoint.ring.peek(0) else { return Step::Wait };
        match transfer {
            Transfer::Link { respond: true } => {
                Step::completed(endpoint.ring.complete(Status::Success, &[], 0))
            },
            Transfer::Link { respond: false } => {
                warn!(?key, "the transfer queue starts with a link; cannot continue");
                Step::Wait
            },
            _ if !self.online => endpoint.fail(Status::Offline),
            transfer if endpoint.info.kind == EndpointKind::Control => endpoint.control(transfer),
            Transfer::Data { length, .. } if !fits(length) => endpoint.fail(Status::BadArgument),
            Transfer::Data { buffer, length } => {
                Step::Submit(endpoint.data_request(key, buffer, length))
            },
            other => {
                warn!(?key, ?other, "unexpected transfer");
                endpoint.fail(Status::Error)
            },
        }
    }

    /// Submit the transfers behind those already under way.
    fn read_ahead(&mut self, key: EndpointKey) {
        while self.online {
            let Some(endpoint) = self.endpoints.get(&key) else { return };
            let under_way = endpoint.in_flight.len();
            let steady = endpoint
                .in_flight
                .iter()
                .all(|urb| matches!(urb.progress, Progress::Waiting | Progress::Done(_)));
            if under_way == 0
                || under_way >= depth(endpoint.info.kind)
                || !steady
                || !endpoint.ring.is_active()
            {
                return;
            }
            match endpoint.ring.peek(under_way) {
                Some((entry, Transfer::Data { buffer, length })) if fits(length) => {
                    let request = endpoint.data_request(key, buffer, length);
                    self.submit(key, entry, request);
                },
                _ => return,
            }
        }
    }

    fn submit(&mut self, key: EndpointKey, entry: u64, request: Request) {
        let seqnum = self.next_seqnum();
        let Some(endpoint) = self.endpoints.get_mut(&key) else { return };
        endpoint.in_flight.push_back(InFlight { seqnum, entry, progress: Progress::Waiting });
        self.urbs.insert(seqnum, key);
        let cmd = CmdSubmit {
            seqnum,
            devid: self.devid,
            direction: request.direction,
            ep: key.1 & 0x0F,
            transfer_flags: 0,
            transfer_buffer_length: request.length,
            start_frame: 0,
            number_of_packets: 0,
            interval: endpoint.info.urb_interval(self.speed),
            setup: request.setup,
        };
        self.commands.push(Command::Submit { cmd, data: request.data, iso: Vec::new() });
    }

    fn unlink(&mut self, unlink_seqnum: u32) {
        let seqnum = self.next_seqnum();
        self.unlinks.insert(seqnum, unlink_seqnum);
        // Linux leaves direction and endpoint empty as well.
        self.commands.push(Command::Unlink(CmdUnlink {
            seqnum,
            devid: self.devid,
            direction: Direction::Out,
            ep: 0,
            unlink_seqnum,
        }));
    }

    /// Forget all transfers of an endpoint, unlinking those under way.
    fn abandon(&mut self, key: EndpointKey) {
        let Some(endpoint) = self.endpoints.get_mut(&key) else { return };
        endpoint.control = None;
        for urb in std::mem::take(&mut endpoint.in_flight).into_iter().rev() {
            self.urbs.remove(&urb.seqnum);
            if urb.progress == Progress::Waiting {
                self.unlink(urb.seqnum);
            }
        }
    }

    fn next_seqnum(&mut self) -> u32 {
        loop {
            self.last_seqnum = self.last_seqnum.wrapping_add(1);
            let seqnum = self.last_seqnum;
            if seqnum != 0
                && !self.urbs.contains_key(&seqnum)
                && !self.unlinks.contains_key(&seqnum)
            {
                return seqnum;
            }
        }
    }
}

impl<R: Ring> Endpoint<R> {
    fn data_request(&self, key: EndpointKey, buffer: u64, length: u32) -> Request {
        if key.1 & 0x80 != 0 {
            Request::data(Direction::In, length, Vec::new())
        } else {
            Request::data(Direction::Out, length, self.ring.read(buffer, length))
        }
    }

    /// Handle one stage of a control transfer.
    fn control(&mut self, transfer: Transfer) -> Step {
        if let Transfer::Setup(setup) = transfer {
            self.control = Some(Control { setup, ..Control::default() });
            return Step::completed(self.ring.complete(Status::Success, &[], 0));
        }
        let Some(control) = &mut self.control else {
            warn!(?transfer, "control transfer without a setup stage");
            return self.fail(Status::Error);
        };
        match transfer {
            Transfer::Data { length, .. } if control.done && control.is_in() => {
                Step::completed(self.deliver(length))
            },
            Transfer::Data { .. } if control.is_in() && !control.done => {
                Step::Submit(Request::control(control))
            },
            Transfer::Data { buffer, length } if !control.done => {
                let missing = control.length().saturating_sub(control.data.len()) as u32;
                let part = self.ring.read(buffer, length.min(missing));
                control.data.extend(part);
                if control.data.len() >= control.length() {
                    Step::Submit(Request::control(control))
                } else {
                    Step::completed(self.ring.complete(Status::Success, &[], length))
                }
            },
            Transfer::Status if control.done || control.is_set_address() => {
                self.control = None;
                Step::completed(self.ring.complete(Status::Success, &[], 0))
            },
            // The data stage is missing. For IN that is the choice of macOS.
            Transfer::Status if control.is_in() || control.length() == 0 => {
                Step::Submit(Request::control(control))
            },
            _ => self.fail(Status::ProtocolError),
        }
    }

    /// Complete the first entry with the result of its URB.
    fn finish(&mut self, outcome: Outcome) -> bool {
        let Outcome { status, data, length } = outcome;
        let Some(control) = &mut self.control else {
            return self.ring.complete(status, &data, length);
        };
        if status != Status::Success {
            self.control = None;
            return self.ring.complete(status, &[], 0);
        }
        control.done = true;
        match self.ring.peek(0) {
            Some((_, Transfer::Data { length, .. })) if control.is_in() => {
                control.data = data;
                self.deliver(length)
            },
            Some((_, Transfer::Data { length, .. })) => {
                self.ring.complete(Status::Success, &[], length)
            },
            _ => {
                self.control = None;
                self.ring.complete(Status::Success, &[], 0)
            },
        }
    }

    /// Hand over the next part of the data that a control transfer received.
    fn deliver(&mut self, length: u32) -> bool {
        let Some(control) = &mut self.control else { return false };
        let length = control.data.len().min(length as usize);
        let part: Vec<u8> = control.data.drain(..length).collect();
        self.ring.complete(Status::Success, &part, length as u32)
    }

    fn fail(&mut self, status: Status) -> Step {
        self.control = None;
        Step::completed(self.ring.complete(status, &[], 0))
    }
}

#[cfg(test)]
#[path = "vhci_macos_engine_tests.rs"]
mod tests;
