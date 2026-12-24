//! The URB phase of a server connection.
//!
//! The reader submits every URB as soon as it arrives and never waits for one.
//! Completions arrive in any order from the USB backend. Each one is queued and
//! then written to the socket right there, on the thread that delivered it, so
//! that no other thread has to wake up first (see [`crate::outbox`]).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::io::AsyncRead;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use usbip_core::error::{ErrorKind, UsbIpError, UsbIpResult};
use usbip_core::secure::WireWriter;
use usbip_core::urb::{
    CmdSubmit, CmdUnlink, IsoPacket, RetSubmit, RetUnlink, UrbHeader, ECONNRESET, ENODEV, ENOMEM,
    URB_HEADER_SIZE,
};
use usbip_core::wire::{read_command, Command};

use crate::bandwidth::TokenBucket;
use crate::metrics;
use crate::outbox::{Batch, Outbox, Source, WireSink};
use crate::usb_backend::{Completion, Urb, UrbCompletion, UsbSession};

/// Transfer memory one client may have outstanding, including results it has
/// not read yet.
const MAX_OUTSTANDING_BYTES: usize = 64 * 1024 * 1024;
/// URBs one client may have outstanding.
const MAX_OUTSTANDING_URBS: usize = 4096;
/// Stop reading commands while this many replies wait for the client to read
/// them.
const MAX_QUEUED_REPLIES: usize = 8192;
/// Stop adding queued replies to a write once it is this large.
const COALESCE_LIMIT: usize = 64 * 1024;
/// Leave replies to the writer task when more than this is queued. Copying and
/// sending large transfers would hold up the USB event thread, which serves
/// all devices.
const DIRECT_LIMIT: usize = 16 * 1024;

/// Why a session ended without an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEnd {
    /// The client closed the connection.
    Disconnected,
    /// The USB device went away.
    DeviceGone,
    /// The server ended the session.
    Cancelled,
}

/// Run the URB phase until either side ends it.
///
/// URBs may still be in flight on return; their results are discarded. The
/// caller must close `usb`.
pub async fn run<R, W>(
    mut reader: R,
    writer: WireWriter<W>,
    usb: Arc<dyn UsbSession>,
    cancel: CancellationToken,
    bandwidth: Option<TokenBucket>,
) -> UsbIpResult<SessionEnd>
where
    R: AsyncRead + Unpin,
    W: WireSink,
{
    let link = Arc::new(Link {
        state: Mutex::default(),
        outbox: Outbox::new(writer),
        // A limited session has to wait before writing, which only a task can.
        direct: bandwidth.is_none(),
        written: Notify::new(),
    });
    let _close = CloseOnDrop(&link);
    tokio::select! {
        _ = cancel.cancelled() => Ok(SessionEnd::Cancelled),
        end = read_loop(&mut reader, &link, &*usb) => end,
        end = link.outbox.run(&*link, bandwidth) => end.map(|()| SessionEnd::DeviceGone),
    }
}

// ─── Bookkeeping ─────────────────────────────────────────────────

/// Shared between the reader, the writer and completion callbacks.
///
/// Lock order: the outbox may take `state` while it is writing. Nothing may
/// touch the outbox while holding `state`.
struct Link<W> {
    state: Mutex<LinkState>,
    outbox: Outbox<W>,
    /// Write replies on the thread that produced them.
    direct: bool,
    /// Signalled when replies have been sent.
    written: Notify,
}

#[derive(Default)]
struct LinkState {
    /// URBs without a result yet. The value is the unlink waiting for it.
    pending: HashMap<u32, Option<u32>>,
    outstanding_bytes: usize,
    outstanding_urbs: usize,
    /// Replies not yet taken by the outbox, and their size.
    queue: VecDeque<Reply>,
    queue_bytes: usize,
    /// Replies not yet written completely; includes `queue`.
    queued_replies: usize,
    closed: bool,
}

struct Reply {
    header: UrbHeader,
    data: Vec<u8>,
    iso: Vec<IsoPacket>,
    /// For the reply that settles a URB, the bytes it had reserved.
    settles: Option<usize>,
    /// The device is gone; end the session after sending this.
    device_gone: bool,
}

impl Reply {
    fn plain(header: UrbHeader) -> Self {
        Self { header, data: Vec::new(), iso: Vec::new(), settles: None, device_gone: false }
    }

    fn unlink(seqnum: u32, status: i32) -> Self {
        Self::plain(UrbHeader::RetUnlink(RetUnlink { seqnum, status }))
    }

    fn submit(cmd: &CmdSubmit, result: UrbCompletion) -> Self {
        let error_count = result.iso.iter().filter(|p| p.status != 0).count() as i32;
        let ret = RetSubmit {
            seqnum: cmd.seqnum,
            status: result.status,
            actual_length: result.actual_length,
            start_frame: cmd.start_frame,
            number_of_packets: result.iso.len() as i32,
            error_count,
        };
        Self {
            data: result.data,
            iso: result.iso,
            device_gone: result.status == ENODEV,
            ..Self::plain(UrbHeader::RetSubmit(ret))
        }
    }

    fn wire_size(&self) -> usize {
        URB_HEADER_SIZE + self.data.len() + self.iso.len() * IsoPacket::SIZE
    }
}

impl<W: WireSink> Link<W> {
    fn lock(&self) -> MutexGuard<'_, LinkState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Send what is queued, here if that is quick, or else in the writer task.
    fn flush(&self) {
        let queued = self.lock().queue_bytes;
        if self.direct && queued <= DIRECT_LIMIT {
            self.outbox.flush(self);
        } else {
            self.outbox.wake();
        }
    }

    /// Deliver the result of a URB.
    fn complete(&self, cmd: &CmdSubmit, result: UrbCompletion) {
        self.lock().complete(cmd, result);
        self.flush();
    }
}

impl LinkState {
    /// Queue a reply. The caller holds the lock, so the order of replies
    /// matches the order of the state changes they report.
    fn queue(&mut self, reply: Reply) {
        if !self.closed {
            self.queue_bytes += reply.wire_size();
            self.queued_replies += 1;
            self.queue.push_back(reply);
        }
    }

    /// Queue the replies for a finished URB.
    ///
    /// An unlinked URB that was really cancelled is reported only by its
    /// `RET_UNLINK`. If it finished first, the result is sent as usual,
    /// followed by a `RET_UNLINK` with status zero. The importing kernel tears
    /// the connection down if these two arrive the other way round.
    fn complete(&mut self, cmd: &CmdSubmit, result: UrbCompletion) {
        let Some(unlink) = self.pending.remove(&cmd.seqnum) else {
            return;
        };
        metrics::URB_BYTES_TOTAL.inc_by(result.actual_length.into());
        let settles = Some(cmd.transfer_buffer_length as usize);
        match unlink {
            Some(unlink) if result.status == ECONNRESET => {
                self.queue(Reply { settles, ..Reply::unlink(unlink, ECONNRESET) });
            },
            unlink => {
                self.queue(Reply { settles, ..Reply::submit(cmd, result) });
                if let Some(unlink) = unlink {
                    self.queue(Reply::unlink(unlink, 0));
                }
            },
        }
    }
}

impl<W: WireSink> Source for Link<W> {
    fn next_batch(&self, buf: &mut Vec<u8>) -> Batch {
        let mut batch = Batch::default();
        let mut state = self.lock();
        while buf.len() < COALESCE_LIMIT {
            let Some(reply) = state.queue.pop_front() else { break };
            state.queue_bytes -= reply.wire_size();
            buf.extend_from_slice(&reply.header.to_bytes());
            buf.extend_from_slice(&reply.data);
            for packet in &reply.iso {
                buf.extend_from_slice(&packet.to_bytes());
            }
            batch.replies += 1;
            if let Some(settled) = reply.settles {
                batch.urbs += 1;
                batch.bytes += settled;
            }
            if reply.device_gone {
                batch.last = true;
                break;
            }
        }
        batch
    }

    fn sent(&self, batch: Batch) {
        let mut state = self.lock();
        state.queued_replies -= batch.replies;
        state.outstanding_urbs -= batch.urbs;
        state.outstanding_bytes -= batch.bytes;
        drop(state);
        self.written.notify_one();
    }

    fn is_empty(&self) -> bool {
        self.lock().queue.is_empty()
    }
}

/// Makes completions that arrive after the session ended do nothing, and
/// closes the socket even though they still hold a reference to it.
struct CloseOnDrop<'a, W: WireSink>(&'a Link<W>);

impl<W: WireSink> Drop for CloseOnDrop<'_, W> {
    fn drop(&mut self) {
        {
            let mut state = self.0.lock();
            state.closed = true;
            state.pending.clear();
            state.queue.clear();
            state.queue_bytes = 0;
        }
        self.0.outbox.close();
    }
}

// ─── Reader ──────────────────────────────────────────────────────

async fn read_loop<R: AsyncRead + Unpin, W: WireSink>(
    reader: &mut R,
    link: &Arc<Link<W>>,
    usb: &dyn UsbSession,
) -> UsbIpResult<SessionEnd> {
    while let Some(command) = read_command(reader).await? {
        match command {
            Command::Submit { cmd, data, iso } => submit(link, usb, Urb { cmd, data, iso })?,
            Command::Unlink(cmd) => unlink(link, usb, &cmd)?,
        }
        // A client that sends commands but does not read replies must not make
        // the queue grow without bound.
        loop {
            let written = link.written.notified();
            if link.lock().queued_replies <= MAX_QUEUED_REPLIES {
                break;
            }
            written.await;
        }
    }
    Ok(SessionEnd::Disconnected)
}

fn submit<W: WireSink>(link: &Arc<Link<W>>, usb: &dyn UsbSession, urb: Urb) -> UsbIpResult<()> {
    metrics::URB_SUBMIT_TOTAL.inc();
    let cmd = urb.cmd.clone();
    {
        let mut state = link.lock();
        if state.pending.contains_key(&cmd.seqnum) {
            return Err(protocol_error(format!("seqnum {} is already in use", cmd.seqnum)));
        }
        let bytes = state.outstanding_bytes + cmd.transfer_buffer_length as usize;
        if bytes > MAX_OUTSTANDING_BYTES || state.outstanding_urbs >= MAX_OUTSTANDING_URBS {
            debug!(seqnum = cmd.seqnum, "client exceeds its transfer budget");
            state.queue(Reply::submit(&cmd, UrbCompletion::error(ENOMEM)));
            drop(state);
            link.flush();
            return Ok(());
        }
        state.outstanding_bytes = bytes;
        state.outstanding_urbs += 1;
        state.pending.insert(cmd.seqnum, None);
    }
    // Outside the lock: the backend may complete the URB before returning.
    let link = link.clone();
    usb.submit(urb, Completion::new(move |result| link.complete(&cmd, result)));
    Ok(())
}

fn unlink<W: WireSink>(link: &Link<W>, usb: &dyn UsbSession, cmd: &CmdUnlink) -> UsbIpResult<()> {
    {
        let mut state = link.lock();
        match state.pending.get_mut(&cmd.unlink_seqnum) {
            Some(Some(_)) => {
                return Err(protocol_error(format!("URB {} unlinked twice", cmd.unlink_seqnum)));
            },
            Some(waiting) => *waiting = Some(cmd.seqnum),
            None => {
                // Its RET_SUBMIT is already queued ahead of this reply.
                state.queue(Reply::unlink(cmd.seqnum, 0));
                drop(state);
                link.flush();
                return Ok(());
            },
        }
    }
    usb.cancel(cmd.unlink_seqnum);
    Ok(())
}

fn protocol_error(message: String) -> UsbIpError {
    UsbIpError::from(ErrorKind::Protocol(message))
}
