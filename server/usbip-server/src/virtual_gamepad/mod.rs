//! A USB gamepad that exists only in this program.
//!
//! The iOS app exports the state of a game controller through it, because iOS
//! does not let apps use the controller as a USB device. The importing computer
//! sees a standard HID gamepad and needs nothing special for it.
//!
//! Its interrupt endpoint behaves like that of real hardware: a transfer
//! completes when there is something to report, and stays pending otherwise.

mod descriptors;
mod input;
mod script;

use std::collections::VecDeque;
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use usbip_core::error::{CorrelationId, UsbIpResult};
use usbip_core::protocol::{ExportedDevice, UsbIpDeviceEntry, UsbIpInterface, U16BE, U32BE};
use usbip_core::urb::{ECONNRESET, ENOENT, EOVERFLOW, EPIPE, ESHUTDOWN};
use usbip_core::{UsbErrorCode, UsbSpeed};

use crate::hotplug::{HotplugEvent, HotplugPoll, HotplugSource};
use crate::usb_backend::{
    device_not_found, Completion, Urb, UrbCompletion, UsbBackend, UsbSession,
};
use descriptors::{descriptor, report, ENDPOINT, REPORT_SIZE};
use input::Input;

pub use descriptors::{PRODUCT_ID, VENDOR_ID};
pub use input::{Buttons, GamepadState, TRIGGER_MAX};
pub use script::run_script;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a control request leads to.
enum Answer {
    Data(Vec<u8>),
    Done,
    Stall,
}

struct Device {
    input: Input,
    /// Number of the current session, or of the last one if `open` is false.
    session: u64,
    open: bool,
    configuration: u8,
    halted: bool,
    /// Time after which a report is repeated without a change. Zero is never.
    idle: Duration,
    idle_timer: bool,
    last_report: Instant,
    /// IN transfers that wait for a report, in the order of submission.
    pending: VecDeque<(Urb, Completion)>,
}

struct Shared {
    index: u8,
    device: Mutex<Device>,
    /// Held while reports are handed over, so that they stay in order whichever
    /// threads do it. Taken before `device`.
    delivery: Mutex<()>,
    idle_changed: Condvar,
}

/// One virtual gamepad. Cloning yields another handle to the same one.
#[derive(Clone)]
pub struct Gamepad(Arc<Shared>);

impl Gamepad {
    /// `index` makes the bus ID (`1-1` for 0) and the serial number.
    pub fn new(index: u8) -> Self {
        let device = Device {
            input: Input::default(),
            session: 0,
            open: false,
            configuration: 1,
            halted: false,
            idle: Duration::ZERO,
            idle_timer: false,
            last_report: Instant::now(),
            pending: VecDeque::new(),
        };
        Self(Arc::new(Shared {
            index,
            device: Mutex::new(device),
            delivery: Mutex::new(()),
            idle_changed: Condvar::new(),
        }))
    }

    pub fn busid(&self) -> String {
        format!("1-{}", u16::from(self.0.index) + 1)
    }

    /// A computer is using it.
    pub fn is_open(&self) -> bool {
        lock(&self.0.device).open
    }

    /// Set all controls at once. A pending transfer is completed, and its reply
    /// written to the network, before this returns; it never waits for the
    /// other computer.
    pub fn set_state(&self, state: GamepadState) {
        lock(&self.0.device).input.set(state, Instant::now());
        self.0.deliver();
    }

    fn exported(&self) -> ExportedDevice {
        let busid = self.busid();
        let mut entry = UsbIpDeviceEntry {
            path: [0u8; 256],
            busid: [0u8; 32],
            busnum: U32BE::new(1),
            devnum: U32BE::new(u32::from(self.0.index) + 1),
            speed: U32BE::new(UsbSpeed::Full as u32),
            id_vendor: U16BE::new(VENDOR_ID),
            id_product: U16BE::new(PRODUCT_ID),
            bcd_device: U16BE::new(descriptors::DEVICE_VERSION),
            b_device_class: 0,
            b_device_sub_class: 0,
            b_device_protocol: 0,
            b_configuration_value: 1,
            b_num_configurations: 1,
            b_num_interfaces: 1,
        };
        entry.set_busid(&busid);
        entry.set_path(&format!("/anyplug/virtual/{busid}"));
        ExportedDevice { entry, interfaces: vec![UsbIpInterface::new(0x03, 0x00, 0x00)] }
    }

    fn open(&self) -> UsbIpResult<Arc<dyn UsbSession>> {
        let mut device = lock(&self.0.device);
        if device.open {
            return Err(UsbErrorCode::Busy.into());
        }
        device.open = true;
        device.session += 1;
        device.configuration = 1;
        device.halted = false;
        device.idle = Duration::ZERO;
        device.input.restart();
        Ok(Arc::new(GamepadSession { shared: self.0.clone(), session: device.session }))
    }
}

impl Shared {
    /// Complete pending transfers as long as there is something to report.
    fn deliver(&self) {
        let _order = lock(&self.delivery);
        loop {
            let (urb, done, state) = {
                let mut device = lock(&self.device);
                if device.pending.is_empty() || device.halted || device.configuration == 0 {
                    return;
                }
                let now = Instant::now();
                let Some(state) = device.input.next(now) else { return };
                device.last_report = now;
                let (urb, done) = device.pending.pop_front().expect("checked above");
                (urb, done, state)
            };
            let data = report(&state);
            done.complete(if (urb.cmd.transfer_buffer_length as usize) < REPORT_SIZE {
                UrbCompletion::error(EOVERFLOW)
            } else {
                received(data.to_vec())
            });
        }
    }

    /// Repeat the last report whenever the idle time passes. Runs on its own
    /// thread, and only if a host asked for it, which is rare.
    fn run_idle_timer(&self) {
        let mut device = lock(&self.device);
        loop {
            if !device.open || device.idle.is_zero() {
                device.idle_timer = false;
                return;
            }
            let left = device.idle.saturating_sub(device.last_report.elapsed());
            if left.is_zero() {
                device.input.repeat();
                device.last_report = Instant::now();
                drop(device);
                self.deliver();
                device = lock(&self.device);
            } else {
                let waited = self.idle_changed.wait_timeout(device, left);
                device = waited.unwrap_or_else(PoisonError::into_inner).0;
            }
        }
    }

    fn set_idle(self: &Arc<Self>, device: &mut Device, idle: Duration) {
        device.idle = idle;
        self.idle_changed.notify_all();
        if !idle.is_zero() && !device.idle_timer {
            let shared = self.clone();
            device.idle_timer = std::thread::Builder::new()
                .name("gamepad-idle".into())
                .spawn(move || shared.run_idle_timer())
                .is_ok();
        }
    }

    /// Carry out a control request (USB 2.0 section 9.4, HID 1.11 section 7).
    fn control(self: &Arc<Self>, device: &mut Device, setup: [u8; 8]) -> Answer {
        let [kind, request, value_low, value_high, index, ..] = setup;
        match (kind, request) {
            // GET_DESCRIPTOR, of the device and of the interface
            (0x80 | 0x81, 0x06) => {
                let serial = format!("gamepad-{}", u16::from(self.index) + 1);
                descriptor(value_high, value_low, &serial).map_or(Answer::Stall, Answer::Data)
            },
            // GET_STATUS
            (0x80 | 0x81, 0x00) => Answer::Data(vec![0, 0]),
            (0x82, 0x00) => Answer::Data(vec![u8::from(device.halted && index == 0x81), 0]),
            // GET_CONFIGURATION, SET_CONFIGURATION
            (0x80, 0x08) => Answer::Data(vec![device.configuration]),
            (0x00, 0x09) if value_low <= 1 => {
                device.configuration = value_low;
                device.halted = false;
                device.input.restart();
                Answer::Done
            },
            // GET_INTERFACE, SET_INTERFACE
            (0x81, 0x0A) => Answer::Data(vec![0]),
            (0x01, 0x0B) if value_low == 0 => Answer::Done,
            // CLEAR_FEATURE and SET_FEATURE, ENDPOINT_HALT
            (0x02, 0x01 | 0x03) if index == 0x81 && value_low == 0 => {
                device.halted = request == 0x03;
                Answer::Done
            },
            (0x02, 0x01) => Answer::Done,
            // SET_ADDRESS, which the importing side has already dealt with
            (0x00, 0x05) => Answer::Done,
            // GET_REPORT, input
            (0xA1, 0x01) if value_high == 1 => {
                Answer::Data(report(&device.input.current()).to_vec())
            },
            // GET_IDLE, SET_IDLE in units of 4 ms
            (0xA1, 0x02) => Answer::Data(vec![(device.idle.as_millis() / 4) as u8]),
            (0x21, 0x0A) => {
                self.set_idle(device, Duration::from_millis(4) * u32::from(value_high));
                Answer::Done
            },
            // Among others SET_REPORT: there are no output or feature reports.
            _ => Answer::Stall,
        }
    }
}

fn received(data: Vec<u8>) -> UrbCompletion {
    UrbCompletion { actual_length: data.len() as u32, data, ..UrbCompletion::default() }
}

struct GamepadSession {
    shared: Arc<Shared>,
    session: u64,
}

impl GamepadSession {
    /// The device, unless this session has been closed.
    fn device(&self) -> Option<MutexGuard<'_, Device>> {
        Some(lock(&self.shared.device)).filter(|d| d.open && d.session == self.session)
    }
}

impl UsbSession for GamepadSession {
    fn submit(&self, urb: Urb, done: Completion) {
        let Some(mut device) = self.device() else {
            return done.complete(UrbCompletion::error(ESHUTDOWN));
        };
        let result = match (urb.cmd.ep, urb.cmd.is_in()) {
            (0, _) => match self.shared.control(&mut device, urb.cmd.setup) {
                Answer::Data(mut data) => {
                    let wanted = u16::from_le_bytes([urb.cmd.setup[6], urb.cmd.setup[7]]);
                    data.truncate(u32::from(wanted).min(urb.cmd.transfer_buffer_length) as usize);
                    received(data)
                },
                Answer::Done => UrbCompletion::default(),
                Answer::Stall => UrbCompletion::error(EPIPE),
            },
            (ENDPOINT, true) if device.halted => UrbCompletion::error(EPIPE),
            (ENDPOINT, true) if device.configuration != 0 => {
                device.pending.push_back((urb, done));
                drop(device);
                return self.shared.deliver();
            },
            _ => UrbCompletion::error(ENOENT),
        };
        drop(device);
        done.complete(result);
    }

    fn cancel(&self, seqnum: u32) {
        let cancelled = self.device().and_then(|mut device| {
            let index = device.pending.iter().position(|(urb, _)| urb.cmd.seqnum == seqnum)?;
            device.pending.remove(index)
        });
        if let Some((_, done)) = cancelled {
            done.complete(UrbCompletion::error(ECONNRESET));
        }
    }

    fn close(&self) {
        let pending = {
            let Some(mut device) = self.device() else { return };
            device.open = false;
            self.shared.idle_changed.notify_all();
            std::mem::take(&mut device.pending)
        };
        for (_, done) in pending {
            done.complete(UrbCompletion::error(ECONNRESET));
        }
    }
}

impl Drop for GamepadSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// Exports the gamepads that are plugged into it.
pub struct GamepadBackend {
    gamepads: Arc<Mutex<Vec<Gamepad>>>,
    events: Mutex<Option<mpsc::Receiver<HotplugEvent>>>,
}

/// Plugs gamepads into a [`GamepadBackend`] and removes them.
#[derive(Clone)]
pub struct GamepadBus {
    gamepads: Arc<Mutex<Vec<Gamepad>>>,
    events: mpsc::Sender<HotplugEvent>,
}

impl GamepadBackend {
    pub fn new() -> (Self, GamepadBus) {
        let (events, receiver) = mpsc::channel();
        let gamepads: Arc<Mutex<Vec<Gamepad>>> = Arc::default();
        let bus = GamepadBus { gamepads: gamepads.clone(), events };
        (Self { gamepads, events: Mutex::new(Some(receiver)) }, bus)
    }
}

impl GamepadBus {
    /// Replaces a gamepad with the same index.
    pub fn plug(&self, gamepad: Gamepad) {
        let busid = gamepad.busid();
        self.unplug(&busid);
        lock(&self.gamepads).push(gamepad);
        // Fails if no server listens, which is fine.
        let _ = self.events.send(HotplugEvent::Attached { busid, vid: VENDOR_ID, pid: PRODUCT_ID });
    }

    /// Ends the session of the computer that uses it.
    pub fn unplug(&self, busid: &str) {
        let mut gamepads = lock(&self.gamepads);
        let Some(index) = gamepads.iter().position(|g| g.busid() == busid) else { return };
        gamepads.remove(index);
        let _ = self.events.send(HotplugEvent::Detached {
            busid: busid.into(),
            vid: VENDOR_ID,
            pid: PRODUCT_ID,
            correlation_id: CorrelationId::now_v7(),
        });
    }
}

impl UsbBackend for GamepadBackend {
    fn list_devices(&self) -> Vec<ExportedDevice> {
        lock(&self.gamepads).iter().map(Gamepad::exported).collect()
    }

    fn open(&self, busid: &str) -> UsbIpResult<Arc<dyn UsbSession>> {
        let gamepad = lock(&self.gamepads).iter().find(|g| g.busid() == busid).cloned();
        gamepad.ok_or_else(|| device_not_found(busid))?.open()
    }

    fn hotplug_source(&self) -> Option<Box<dyn HotplugSource>> {
        let events = lock(&self.events).take()?;
        Some(Box::new(PlugEvents(events)))
    }
}

struct PlugEvents(mpsc::Receiver<HotplugEvent>);

impl HotplugSource for PlugEvents {
    fn poll(&mut self, timeout: Duration) -> HotplugPoll {
        match self.0.recv_timeout(timeout) {
            Ok(event) => HotplugPoll::Event(event),
            Err(mpsc::RecvTimeoutError::Timeout) => HotplugPoll::Idle,
            Err(mpsc::RecvTimeoutError::Disconnected) => HotplugPoll::Closed,
        }
    }
}
