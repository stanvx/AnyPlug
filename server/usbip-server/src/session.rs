//! The URB phase of a server connection.
//!
//! The reader submits every URB as soon as it arrives and never waits for one.
//! Completions arrive in any order from the USB backend and go through a queue
//! to the writer, which sends whatever is queued without waiting for more.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, Notify};
use tokio_util::sync::CancellationToken;
use tracing::debug;

use usbip_core::error::{ErrorKind, UsbIpError, UsbIpResult};
use usbip_core::secure::WireWriter;
use usbip_core::urb::{
    CmdSubmit, CmdUnlink, IsoPacket, RetSubmit, RetUnlink, UrbHeader, ECONNRESET, ENODEV, ENOMEM,
};
use usbip_core::wire::{read_command, Command};

use crate::bandwidth::TokenBucket;
use crate::metrics;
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
    W: AsyncWrite + Unpin,
{
    let (replies, queue) = mpsc::unbounded_channel();
    let link = Arc::new(Link { state: Mutex::default(), replies, written: Notify::new() });
    let _close = CloseOnDrop(&link);
    tokio::select! {
        _ = cancel.cancelled() => Ok(SessionEnd::Cancelled),
        end = read_loop(&mut reader, &link, &*usb) => end,
        end = write_loop(writer, queue, &link, bandwidth) => end,
    }
}

// ─── Bookkeeping ─────────────────────────────────────────────────

/// Shared between the reader, the writer and completion callbacks.
struct Link {
    state: Mutex<LinkState>,
    replies: mpsc::UnboundedSender<Reply>,
    /// Signalled by the writer when replies have been sent.
    written: Notify,
}

#[derive(Default)]
struct LinkState {
    /// URBs without a result yet. The value is the unlink waiting for it.
    pending: HashMap<u32, Option<u32>>,
    outstanding_bytes: usize,
    outstanding_urbs: usize,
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
}

impl Link {
    fn lock(&self) -> MutexGuard<'_, LinkState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue a reply. Taking the locked state proves that the order of replies
    /// matches the order of the state changes they report.
    fn queue(&self, state: &mut LinkState, reply: Reply) {
        if !state.closed && self.replies.send(reply).is_ok() {
            state.queued_replies += 1;
        }
    }

    /// Deliver the result of a URB.
    ///
    /// An unlinked URB that was really cancelled is reported only by its
    /// `RET_UNLINK`. If it finished first, the result is sent as usual,
    /// followed by a `RET_UNLINK` with status zero. The importing kernel tears
    /// the connection down if these two arrive the other way round.
    fn complete(&self, cmd: &CmdSubmit, result: UrbCompletion) {
        let mut state = self.lock();
        let Some(unlink) = state.pending.remove(&cmd.seqnum) else {
            return;
        };
        metrics::URB_BYTES_TOTAL.inc_by(result.actual_length.into());
        let settles = Some(cmd.transfer_buffer_length as usize);
        match unlink {
            Some(unlink) if result.status == ECONNRESET => {
                let reply = Reply { settles, ..Reply::unlink(unlink, ECONNRESET) };
                self.queue(&mut state, reply);
            },
            unlink => {
                let reply = Reply { settles, ..Reply::submit(cmd, result) };
                self.queue(&mut state, reply);
                if let Some(unlink) = unlink {
                    self.queue(&mut state, Reply::unlink(unlink, 0));
                }
            },
        }
    }
}

/// Makes completions that arrive after the session ended do nothing.
struct CloseOnDrop<'a>(&'a Link);

impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.closed = true;
        state.pending.clear();
    }
}

// ─── Reader ──────────────────────────────────────────────────────

async fn read_loop<R: AsyncRead + Unpin>(
    reader: &mut R,
    link: &Arc<Link>,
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

fn submit(link: &Arc<Link>, usb: &dyn UsbSession, urb: Urb) -> UsbIpResult<()> {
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
            link.queue(&mut state, Reply::submit(&cmd, UrbCompletion::error(ENOMEM)));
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

fn unlink(link: &Link, usb: &dyn UsbSession, cmd: &CmdUnlink) -> UsbIpResult<()> {
    {
        let mut state = link.lock();
        match state.pending.get_mut(&cmd.unlink_seqnum) {
            Some(Some(_)) => {
                return Err(protocol_error(format!("URB {} unlinked twice", cmd.unlink_seqnum)));
            },
            Some(waiting) => *waiting = Some(cmd.seqnum),
            None => {
                // Its RET_SUBMIT is already queued ahead of this reply.
                link.queue(&mut state, Reply::unlink(cmd.seqnum, 0));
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

// ─── Writer ──────────────────────────────────────────────────────

async fn write_loop<W: AsyncWrite + Unpin>(
    mut writer: WireWriter<W>,
    mut queue: mpsc::UnboundedReceiver<Reply>,
    link: &Link,
    mut bandwidth: Option<TokenBucket>,
) -> UsbIpResult<SessionEnd> {
    let mut buf = Vec::new();
    // `link` holds a sender, so the queue only closes with the session.
    while let Some(first) = queue.recv().await {
        buf.clear();
        let mut next = Some(first);
        let (mut replies, mut urbs, mut bytes) = (0, 0, 0);
        let mut device_gone = false;
        while let Some(reply) = next {
            buf.extend_from_slice(&reply.header.to_bytes());
            buf.extend_from_slice(&reply.data);
            for packet in &reply.iso {
                buf.extend_from_slice(&packet.to_bytes());
            }
            replies += 1;
            if let Some(settled) = reply.settles {
                urbs += 1;
                bytes += settled;
            }
            device_gone |= reply.device_gone;
            next = if buf.len() < COALESCE_LIMIT { queue.try_recv().ok() } else { None };
        }

        if let Some(bucket) = &mut bandwidth {
            bucket.throttle(buf.len() as u64).await;
        }
        writer.write_all(&buf).await?;
        {
            let mut state = link.lock();
            state.queued_replies -= replies;
            state.outstanding_urbs -= urbs;
            state.outstanding_bytes -= bytes;
        }
        link.written.notify_one();
        if device_gone {
            return Ok(SessionEnd::DeviceGone);
        }
        // Do not keep the memory of one huge transfer around.
        if buf.capacity() > 4 * COALESCE_LIMIT {
            buf = Vec::new();
        }
    }
    Ok(SessionEnd::Disconnected)
}
