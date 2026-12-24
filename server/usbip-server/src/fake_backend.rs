//! In-memory USB backend for tests and `--fake-devices`.
//!
//! Each device behaves like real hardware in the ways the protocol layer cares
//! about: IN transfers on data endpoints stay pending until data is supplied
//! or the URB is cancelled, while control and OUT transfers complete at once.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use usbip_core::error::{CorrelationId, UsbIpResult};
use usbip_core::protocol::{ExportedDevice, UsbIpDeviceEntry, UsbIpInterface};
use usbip_core::urb::{ECONNRESET, EPIPE, ESHUTDOWN};
use usbip_core::UsbErrorCode;

use crate::hotplug::{HotplugEvent, HotplugPoll, HotplugSource};
use crate::usb_backend::{
    device_not_found, Completion, Urb, UrbCompletion, UsbBackend, UsbSession,
};

#[derive(Default)]
struct DeviceState {
    open: bool,
    open_error: Option<UsbErrorCode>,
    /// Number of times the device was given back.
    releases: usize,
    /// Pending IN transfers in submission order.
    pending: VecDeque<(Urb, Completion)>,
    /// Data waiting for an IN transfer, per endpoint number.
    ready: HashMap<u8, VecDeque<Vec<u8>>>,
    /// Everything sent to OUT endpoints: (endpoint, data).
    written: Vec<(u8, Vec<u8>)>,
    /// Responses to control IN requests, keyed by setup packet.
    control: HashMap<[u8; 8], Vec<u8>>,
    /// Complete with data instead of cancelling, to simulate a lost race.
    finish_on_cancel: Option<Vec<u8>>,
}

/// One scripted device. Cloning yields another handle to the same device.
#[derive(Clone)]
pub struct FakeDevice {
    info: ExportedDevice,
    state: Arc<Mutex<DeviceState>>,
}

impl FakeDevice {
    pub fn new(entry: UsbIpDeviceEntry) -> Self {
        let info =
            ExportedDevice { entry, interfaces: vec![UsbIpInterface::new(0x03, 0x00, 0x00)] };
        Self { info, state: Arc::default() }
    }

    /// Script the response to a control IN request.
    pub fn on_control(&self, setup: [u8; 8], response: &[u8]) {
        self.state.lock().unwrap().control.insert(setup, response.to_vec());
    }

    /// Supply data on an IN endpoint, completing the oldest pending URB.
    pub fn push_in(&self, ep: u8, data: &[u8]) {
        let completed = {
            let mut state = self.state.lock().unwrap();
            match state.pending.iter().position(|(urb, _)| urb.cmd.ep == ep) {
                Some(index) => state.pending.remove(index),
                None => {
                    state.ready.entry(ep).or_default().push_back(data.to_vec());
                    None
                },
            }
        };
        if let Some((urb, done)) = completed {
            done.complete(in_result(&urb, data.to_vec()));
        }
    }

    /// Make every later `open` fail with `error`, or succeed with `None`.
    pub fn fail_open(&self, error: Option<UsbErrorCode>) {
        self.state.lock().unwrap().open_error = error;
    }

    /// Make cancellation lose the race: the URB completes with `data`.
    pub fn finish_on_cancel(&self, data: &[u8]) {
        self.state.lock().unwrap().finish_on_cancel = Some(data.to_vec());
    }

    pub fn is_open(&self) -> bool {
        self.state.lock().unwrap().open
    }

    pub fn releases(&self) -> usize {
        self.state.lock().unwrap().releases
    }

    pub fn pending(&self) -> usize {
        self.state.lock().unwrap().pending.len()
    }

    pub fn written(&self) -> Vec<(u8, Vec<u8>)> {
        self.state.lock().unwrap().written.clone()
    }
}

fn in_result(urb: &Urb, mut data: Vec<u8>) -> UrbCompletion {
    data.truncate(urb.cmd.transfer_buffer_length as usize);
    UrbCompletion { status: 0, actual_length: data.len() as u32, data, iso: Vec::new() }
}

struct FakeSession(FakeDevice);

impl UsbSession for FakeSession {
    fn submit(&self, urb: Urb, done: Completion) {
        let result = {
            let mut state = self.0.state.lock().unwrap();
            if !state.open {
                UrbCompletion::error(ESHUTDOWN)
            } else if urb.cmd.ep == 0 && urb.cmd.is_in() {
                match state.control.get(&urb.cmd.setup) {
                    Some(response) => in_result(&urb, response.clone()),
                    None => UrbCompletion::error(EPIPE),
                }
            } else if !urb.cmd.is_in() {
                let len = urb.data.len() as u32;
                state.written.push((urb.cmd.ep, urb.data));
                UrbCompletion { actual_length: len, ..UrbCompletion::default() }
            } else {
                match state.ready.get_mut(&urb.cmd.ep).and_then(VecDeque::pop_front) {
                    Some(data) => in_result(&urb, data),
                    None => {
                        state.pending.push_back((urb, done));
                        return;
                    },
                }
            }
        };
        done.complete(result);
    }

    fn cancel(&self, seqnum: u32) {
        let (urb, done, data) = {
            let mut state = self.0.state.lock().unwrap();
            let Some(index) = state.pending.iter().position(|(u, _)| u.cmd.seqnum == seqnum) else {
                return;
            };
            let (urb, done) = state.pending.remove(index).expect("index is valid");
            (urb, done, state.finish_on_cancel.take())
        };
        done.complete(match data {
            Some(data) => in_result(&urb, data),
            None => UrbCompletion::error(ECONNRESET),
        });
    }

    fn close(&self) {
        let pending = {
            let mut state = self.0.state.lock().unwrap();
            if !state.open {
                return;
            }
            state.open = false;
            state.releases += 1;
            std::mem::take(&mut state.pending)
        };
        for (_, done) in pending {
            done.complete(UrbCompletion::error(ECONNRESET));
        }
    }
}

impl Drop for FakeSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// Backend exposing a set of [`FakeDevice`]s.
#[derive(Default)]
pub struct FakeBackend {
    devices: Arc<Mutex<Vec<FakeDevice>>>,
    hotplug: Mutex<Option<mpsc::Receiver<HotplugEvent>>>,
}

/// Plugs and unplugs devices of a [`FakeBackend`].
pub struct FakeBus {
    devices: Arc<Mutex<Vec<FakeDevice>>>,
    events: mpsc::Sender<HotplugEvent>,
}

impl FakeBackend {
    pub fn new(entries: Vec<UsbIpDeviceEntry>) -> Self {
        Self::with_devices(entries.into_iter().map(FakeDevice::new).collect())
    }

    pub fn with_devices(devices: Vec<FakeDevice>) -> Self {
        Self { devices: Arc::new(Mutex::new(devices)), hotplug: Mutex::new(None) }
    }

    /// Enable hotplug and return the handle that drives it.
    pub fn bus(&self) -> FakeBus {
        let (events, rx) = mpsc::channel();
        *self.hotplug.lock().unwrap() = Some(rx);
        FakeBus { devices: self.devices.clone(), events }
    }
}

impl FakeBus {
    pub fn plug(&self, device: FakeDevice) {
        let entry = device.info.entry.clone();
        self.devices.lock().unwrap().push(device);
        let _ = self.events.send(HotplugEvent::Attached {
            busid: entry.busid_str().into(),
            vid: entry.vid(),
            pid: entry.pid(),
        });
    }

    pub fn unplug(&self, busid: &str) {
        let mut devices = self.devices.lock().unwrap();
        let Some(index) = devices.iter().position(|d| d.info.entry.busid_str() == busid) else {
            return;
        };
        let entry = devices.remove(index).info.entry;
        let _ = self.events.send(HotplugEvent::Detached {
            busid: busid.into(),
            vid: entry.vid(),
            pid: entry.pid(),
            correlation_id: CorrelationId::now_v7(),
        });
    }
}

struct FakeHotplugSource(mpsc::Receiver<HotplugEvent>);

impl HotplugSource for FakeHotplugSource {
    fn poll(&mut self, timeout: Duration) -> HotplugPoll {
        match self.0.recv_timeout(timeout) {
            Ok(event) => HotplugPoll::Event(event),
            Err(mpsc::RecvTimeoutError::Timeout) => HotplugPoll::Idle,
            Err(mpsc::RecvTimeoutError::Disconnected) => HotplugPoll::Closed,
        }
    }
}

impl UsbBackend for FakeBackend {
    fn list_devices(&self) -> Vec<ExportedDevice> {
        self.devices.lock().unwrap().iter().map(|d| d.info.clone()).collect()
    }

    fn open(&self, busid: &str) -> UsbIpResult<Arc<dyn UsbSession>> {
        let device = self
            .devices
            .lock()
            .unwrap()
            .iter()
            .find(|d| d.info.entry.busid_str() == busid)
            .cloned()
            .ok_or_else(|| device_not_found(busid))?;
        {
            let mut state = device.state.lock().unwrap();
            if let Some(error) = state.open_error {
                return Err(error.into());
            }
            if state.open {
                return Err(UsbErrorCode::Busy.into());
            }
            state.open = true;
        }
        Ok(Arc::new(FakeSession(device)))
    }

    fn hotplug_source(&self) -> Option<Box<dyn HotplugSource>> {
        let rx = self.hotplug.lock().unwrap().take()?;
        Some(Box::new(FakeHotplugSource(rx)))
    }
}
