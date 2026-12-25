//! Asynchronous libusb transfers.
//!
//! This is the only module with unsafe USB code. It turns libusb's
//! callback-based transfers into a safe `submit`/`cancel`/`shutdown` interface.
//!
//! ## Ownership rules
//!
//! 1. A submitted transfer and its [`TransferContext`] (which owns the data
//!    buffer) belong to libusb from `libusb_submit_transfer` until the
//!    completion callback runs. libusb calls back exactly once per successful
//!    submission, also after cancellation and device removal. The callback
//!    takes ownership back and frees both, or submits the transfer again while
//!    holding the state lock.
//! 2. `State::active` holds a raw pointer to every transfer owned by libusb.
//!    It is only dereferenced (to cancel) while the state lock is held, and the
//!    callback removes the entry under the same lock before freeing. A cancel
//!    can therefore never see a freed transfer.
//! 3. The device handle must outlive its transfers. [`AsyncHandle`] waits in
//!    `Drop` until `active` is empty before the handle is closed. If libusb
//!    does not deliver a completion in time the transfer is leaked, never
//!    freed.
//! 4. The state lock is held across `libusb_submit_transfer` and
//!    `libusb_cancel_transfer`. That cannot deadlock: libusb invokes callbacks
//!    only from event handling and with its transfer locks released, and those
//!    two calls take none of the locks that are held during a callback.

use std::collections::HashMap;
use std::os::raw::c_int;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::{addr_of, addr_of_mut, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{JoinHandle, ThreadId};
use std::time::Duration;

use rusb::constants::{
    LIBUSB_ENDPOINT_IN, LIBUSB_TRANSFER_ADD_ZERO_PACKET, LIBUSB_TRANSFER_CANCELLED,
    LIBUSB_TRANSFER_ERROR, LIBUSB_TRANSFER_TYPE_BULK, LIBUSB_TRANSFER_TYPE_CONTROL,
    LIBUSB_TRANSFER_TYPE_INTERRUPT, LIBUSB_TRANSFER_TYPE_ISOCHRONOUS,
};
use rusb::ffi::{
    libusb_alloc_transfer, libusb_cancel_transfer, libusb_device_descriptor, libusb_free_transfer,
    libusb_get_device_descriptor, libusb_iso_packet_descriptor, libusb_submit_transfer,
    libusb_transfer,
};
use rusb::{Context, Device, DeviceHandle, TransferType, UsbContext};
use tracing::{error, warn};

/// How long [`AsyncHandle`] waits for cancelled transfers before leaking them.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// A transfer to submit.
pub(crate) struct TransferRequest {
    /// Caller-chosen identifier, unique among transfers in flight.
    pub id: u32,
    pub kind: TransferType,
    /// Endpoint address including the direction bit; ignored for control.
    pub endpoint: u8,
    /// Data to send, or space to receive into. Control transfers start with
    /// the 8-byte setup packet, whose `wLength` must match the remainder.
    pub buffer: Vec<u8>,
    /// Isochronous packet lengths; their sum must not exceed the buffer.
    pub packet_lengths: Vec<u32>,
    /// Terminate a bulk OUT transfer with a zero-length packet if needed.
    pub zero_packet: bool,
}

/// Outcome of a transfer that reached the device.
pub(crate) struct TransferResult {
    /// `LIBUSB_TRANSFER_*` status.
    pub status: c_int,
    /// Bytes transferred, not counting a setup packet.
    pub actual_length: usize,
    /// The buffer from the request.
    pub buffer: Vec<u8>,
    /// Isochronous packets as (`LIBUSB_TRANSFER_*` status, actual length).
    pub packets: Vec<(c_int, u32)>,
}

type DoneFn = Box<dyn FnOnce(rusb::Result<TransferResult>) + Send>;

/// State owned by libusb while a transfer is in flight.
struct TransferContext {
    shared: Arc<Shared>,
    id: u32,
    buffer: Vec<u8>,
    done: DoneFn,
}

struct TransferPtr(NonNull<libusb_transfer>);

// SAFETY: libusb transfers may be cancelled from any thread, and the pointer is
// only dereferenced under the state lock (rule 2).
unsafe impl Send for TransferPtr {}

#[derive(Default)]
struct State {
    closed: bool,
    active: HashMap<u32, ActiveTransfer>,
}

struct ActiveTransfer {
    transfer: TransferPtr,
    /// Whether we asked libusb to cancel it.
    cancelled: bool,
}

/// What to do with a transfer that libusb reports as cancelled.
#[derive(Debug, PartialEq, Eq)]
enum Cancelled {
    Report,
    /// Nothing was lost yet, so nobody needs to know.
    SubmitAgain,
    Fail,
}

/// On macOS, cancelling a transfer also cancels all others of that endpoint.
/// To the client those must not look as if it had cancelled them itself.
fn after_cancel(requested: bool, closed: bool, is_plain_in: bool, actual: c_int) -> Cancelled {
    if requested || closed {
        Cancelled::Report
    } else if is_plain_in && actual == 0 {
        Cancelled::SubmitAgain
    } else {
        Cancelled::Fail
    }
}

struct Shared {
    state: Mutex<State>,
    drained: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // No code panics while holding the lock with a half-made update.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An open device that performs transfers asynchronously.
pub(crate) struct AsyncHandle {
    shared: Arc<Shared>,
    /// Closed only after `Drop` has drained `shared` (rule 3).
    handle: DeviceHandle<Context>,
    /// Keeps completions flowing until the handle is closed.
    events: Arc<EventLoop>,
}

impl AsyncHandle {
    pub fn new(handle: DeviceHandle<Context>, events: Arc<EventLoop>) -> Self {
        let shared = Arc::new(Shared { state: Mutex::default(), drained: Condvar::new() });
        Self { shared, handle, events }
    }

    /// The underlying handle, for configuration calls. Do not perform
    /// synchronous transfers on it.
    pub fn handle(&self) -> &DeviceHandle<Context> {
        &self.handle
    }

    /// Submit a transfer. `done` runs exactly once: on the event thread when
    /// the transfer completes, or right here if it cannot be started.
    pub fn submit(
        &self,
        request: TransferRequest,
        done: impl FnOnce(rusb::Result<TransferResult>) + Send + 'static,
    ) {
        if let Err((e, done)) = self.try_submit(request, Box::new(done)) {
            done(Err(e));
        }
    }

    fn try_submit(
        &self,
        request: TransferRequest,
        done: DoneFn,
    ) -> Result<(), (rusb::Error, DoneFn)> {
        let transfer_type = match request.kind {
            TransferType::Control => LIBUSB_TRANSFER_TYPE_CONTROL,
            TransferType::Isochronous => LIBUSB_TRANSFER_TYPE_ISOCHRONOUS,
            TransferType::Bulk => LIBUSB_TRANSFER_TYPE_BULK,
            TransferType::Interrupt => LIBUSB_TRANSFER_TYPE_INTERRUPT,
        };
        let packet_total: u64 = request.packet_lengths.iter().map(|&l| u64::from(l)).sum();
        let (Ok(length), Ok(packet_count)) =
            (c_int::try_from(request.buffer.len()), c_int::try_from(request.packet_lengths.len()))
        else {
            return Err((rusb::Error::InvalidParam, done));
        };
        if packet_total > request.buffer.len() as u64 {
            return Err((rusb::Error::InvalidParam, done));
        }

        // SAFETY: plain allocation; the result is checked for null.
        let Some(transfer) = NonNull::new(unsafe { libusb_alloc_transfer(packet_count) }) else {
            return Err((rusb::Error::NoMem, done));
        };
        let context = Box::into_raw(Box::new(TransferContext {
            shared: self.shared.clone(),
            id: request.id,
            buffer: request.buffer,
            done,
        }));

        // SAFETY: `transfer` was just allocated with room for `packet_count`
        // packet descriptors and is not shared yet. `context` is a live box, so
        // `buffer` points to `length` bytes that stay put until it is freed.
        unsafe {
            let t = transfer.as_ptr();
            (*t).dev_handle = self.handle.as_raw();
            (*t).endpoint =
                if transfer_type == LIBUSB_TRANSFER_TYPE_CONTROL { 0 } else { request.endpoint };
            (*t).transfer_type = transfer_type;
            (*t).flags = if request.zero_packet { LIBUSB_TRANSFER_ADD_ZERO_PACKET } else { 0 };
            // No timeout: the remote host decides when to give up.
            (*t).timeout = 0;
            (*t).buffer = (*context).buffer.as_mut_ptr();
            (*t).length = length;
            (*t).num_iso_packets = packet_count;
            (*t).user_data = context.cast();
            (*t).callback = on_complete;
            let packets = addr_of_mut!((*t).iso_packet_desc).cast::<libusb_iso_packet_descriptor>();
            for (i, &len) in request.packet_lengths.iter().enumerate() {
                (*packets.add(i)).length = len;
            }
        }

        let error = {
            let mut state = self.shared.lock();
            let refused = if state.closed {
                Some(rusb::Error::NoDevice)
            } else {
                state.active.contains_key(&request.id).then_some(rusb::Error::InvalidParam)
            };
            refused.or_else(|| {
                // SAFETY: fully initialised above, and the handle is open.
                match unsafe { libusb_submit_transfer(transfer.as_ptr()) } {
                    0 => {
                        // The callback may already be waiting for this lock.
                        let transfer = TransferPtr(transfer);
                        state
                            .active
                            .insert(request.id, ActiveTransfer { transfer, cancelled: false });
                        None
                    },
                    code => Some(error_from_libusb(code)),
                }
            })
        };
        let Some(error) = error else { return Ok(()) };

        // SAFETY: submission failed, so libusb never took ownership (rule 1).
        let context = unsafe {
            libusb_free_transfer(transfer.as_ptr());
            Box::from_raw(context)
        };
        Err((error, context.done))
    }

    /// Request cancellation. The transfer still completes through its
    /// callback. Does nothing if `id` is not in flight.
    pub fn cancel(&self, id: u32) {
        let mut state = self.shared.lock();
        if let Some(active) = state.active.get_mut(&id) {
            active.cancelled = true;
            // SAFETY: present in `active`, so not freed (rule 2).
            // Errors mean it is already completing.
            unsafe { libusb_cancel_transfer(active.transfer.0.as_ptr()) };
        }
    }

    /// Refuse new transfers, cancel all active ones and wait for them.
    pub fn shutdown(&self) {
        let mut state = self.shared.lock();
        state.closed = true;
        for active in state.active.values() {
            // SAFETY: as in `cancel`.
            unsafe { libusb_cancel_transfer(active.transfer.0.as_ptr()) };
        }
        if self.events.is_current_thread() {
            // Waiting here would wait for ourselves. Reaching this is a bug: a
            // completion callback must not own the device session.
            error!("USB session closed from its own event thread");
        } else {
            state = self
                .shared
                .drained
                .wait_timeout_while(state, DRAIN_TIMEOUT, |s| !s.active.is_empty())
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        if !state.active.is_empty() {
            error!(count = state.active.len(), "USB transfers did not finish; leaking them");
            state.active.clear();
        }
    }
}

impl Drop for AsyncHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Completion callback, invoked by libusb on the event thread.
extern "system" fn on_complete(transfer: *mut libusb_transfer) {
    // SAFETY: as below. Until the context is taken out, it still belongs to the
    // transfer, which may therefore be submitted again as it is.
    let foreign_cancel = unsafe {
        (*transfer).status == LIBUSB_TRANSFER_CANCELLED && {
            let context = (*transfer).user_data.cast::<TransferContext>();
            let shared = (*context).shared.clone();
            let state = shared.lock();
            let requested = state.active.get(&(*context).id).is_none_or(|a| a.cancelled);
            let is_plain_in = (*transfer).endpoint & LIBUSB_ENDPOINT_IN != 0
                && (*transfer).transfer_type != LIBUSB_TRANSFER_TYPE_ISOCHRONOUS;
            match after_cancel(requested, state.closed, is_plain_in, (*transfer).actual_length) {
                Cancelled::Report => false,
                Cancelled::Fail => true,
                Cancelled::SubmitAgain => {
                    if libusb_submit_transfer(transfer) == 0 {
                        return;
                    }
                    true
                },
            }
        }
    };
    // SAFETY: libusb passes back the transfer submitted by `try_submit`, whose
    // `user_data` is the leaked `TransferContext`. libusb is done with both and
    // calls back once per submission, so ownership returns to us (rule 1). The
    // packet descriptors were allocated with the transfer.
    let (context, result) = unsafe {
        let context = *Box::from_raw((*transfer).user_data.cast::<TransferContext>());
        let descriptors =
            addr_of!((*transfer).iso_packet_desc).cast::<libusb_iso_packet_descriptor>();
        let packets = (0..(*transfer).num_iso_packets.max(0) as usize)
            .map(|i| {
                let packet = descriptors.add(i);
                ((*packet).status, (*packet).actual_length)
            })
            .collect();
        let TransferContext { shared, id, buffer, done } = context;
        let result = TransferResult {
            status: if foreign_cancel { LIBUSB_TRANSFER_ERROR } else { (*transfer).status },
            actual_length: (*transfer).actual_length.max(0) as usize,
            buffer,
            packets,
        };
        ((shared, id, done), result)
    };
    let (shared, id, done) = context;

    {
        let mut state = shared.lock();
        state.active.remove(&id);
        // Notifying costs a system call, so only do it when someone waits.
        if state.closed && state.active.is_empty() {
            shared.drained.notify_all();
        }
    }
    // SAFETY: no longer reachable through `active`, and libusb allows freeing a
    // transfer from its own callback.
    unsafe { libusb_free_transfer(transfer) };

    // A panic must not unwind into C.
    if catch_unwind(AssertUnwindSafe(|| done(Ok(result)))).is_err() {
        error!("panic in USB completion callback");
    }
}

fn error_from_libusb(code: c_int) -> rusb::Error {
    use rusb::constants::*;
    match code {
        LIBUSB_ERROR_IO => rusb::Error::Io,
        LIBUSB_ERROR_INVALID_PARAM => rusb::Error::InvalidParam,
        LIBUSB_ERROR_ACCESS => rusb::Error::Access,
        LIBUSB_ERROR_NO_DEVICE => rusb::Error::NoDevice,
        LIBUSB_ERROR_NOT_FOUND => rusb::Error::NotFound,
        LIBUSB_ERROR_BUSY => rusb::Error::Busy,
        LIBUSB_ERROR_TIMEOUT => rusb::Error::Timeout,
        LIBUSB_ERROR_OVERFLOW => rusb::Error::Overflow,
        LIBUSB_ERROR_PIPE => rusb::Error::Pipe,
        LIBUSB_ERROR_INTERRUPTED => rusb::Error::Interrupted,
        LIBUSB_ERROR_NO_MEM => rusb::Error::NoMem,
        LIBUSB_ERROR_NOT_SUPPORTED => rusb::Error::NotSupported,
        _ => rusb::Error::Other,
    }
}

/// Read the device descriptor verbatim. rusb decodes the BCD version fields
/// lossily, and `bcdDevice` has to reach the client unchanged.
pub(crate) fn raw_device_descriptor(
    device: &Device<Context>,
) -> rusb::Result<libusb_device_descriptor> {
    let mut descriptor = std::mem::MaybeUninit::<libusb_device_descriptor>::zeroed();
    // SAFETY: the device is referenced by `device`, the out pointer is valid
    // for writes, and an all-zero descriptor is a valid value.
    unsafe {
        match libusb_get_device_descriptor(device.as_raw(), descriptor.as_mut_ptr()) {
            0 => Ok(descriptor.assume_init()),
            code => Err(error_from_libusb(code)),
        }
    }
}

/// Thread that runs libusb event handling for a context.
pub(crate) struct EventLoop {
    context: Context,
    stop: Arc<AtomicBool>,
    thread_id: ThreadId,
    thread: Option<JoinHandle<()>>,
}

impl EventLoop {
    pub fn spawn(context: Context) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (stop_flag, events) = (stop.clone(), context.clone());
        let thread = std::thread::Builder::new().name("usb-events".into()).spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                match events.handle_events(Some(Duration::from_secs(1))) {
                    Ok(()) | Err(rusb::Error::Interrupted) => {},
                    Err(e) => {
                        warn!("libusb event handling failed: {e}");
                        std::thread::sleep(Duration::from_millis(50));
                    },
                }
            }
        })?;
        Ok(Self { context, stop, thread_id: thread.thread().id(), thread: Some(thread) })
    }

    fn is_current_thread(&self) -> bool {
        std::thread::current().id() == self.thread_id
    }
}

impl Drop for EventLoop {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.context.interrupt_handle_events();
        if !self.is_current_thread() {
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_requested_cancellations_are_reported_as_such() {
        assert_eq!(after_cancel(true, false, true, 0), Cancelled::Report);
        assert_eq!(after_cancel(false, true, true, 0), Cancelled::Report);
        assert_eq!(after_cancel(false, false, true, 0), Cancelled::SubmitAgain);
        // Data would be lost or sent twice.
        assert_eq!(after_cancel(false, false, true, 8), Cancelled::Fail);
        assert_eq!(after_cancel(false, false, false, 0), Cancelled::Fail);
    }

    #[test]
    fn event_loop_stops_promptly_when_dropped() {
        let Ok(context) = Context::new() else {
            eprintln!("libusb is not available here; skipping");
            return;
        };
        let events = EventLoop::spawn(context).unwrap();
        let start = std::time::Instant::now();
        drop(events);
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}
