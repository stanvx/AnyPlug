//! Hotplug sources for the libusb backend.

use std::collections::{HashMap, VecDeque};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use rusb::{Context, Device, HotplugBuilder, Registration, UsbContext};
use tracing::warn;

use usbip_core::error::CorrelationId;

use crate::hotplug::{HotplugEvent, HotplugPoll, HotplugSource};
use crate::libusb_backend::busid_of;
use crate::libusb_transfer::{raw_device_descriptor, EventLoop};

/// Callbacks where libusb supports them, polling elsewhere.
pub(crate) fn source(context: &Context, events: Arc<EventLoop>) -> Box<dyn HotplugSource> {
    if rusb::has_hotplug() {
        match CallbackHotplug::register(context, events) {
            Ok(source) => return Box::new(source),
            Err(e) => warn!("libusb hotplug registration failed, polling instead: {e}"),
        }
    }
    Box::new(PollingHotplug::new(context.clone()))
}

fn identity(device: &Device<Context>) -> (String, u16, u16) {
    let ids = raw_device_descriptor(device).map_or((0, 0), |d| (d.idVendor, d.idProduct));
    (busid_of(device), ids.0, ids.1)
}

/// Forwards libusb hotplug callbacks.
struct CallbackHotplug {
    events: mpsc::Receiver<HotplugEvent>,
    _registration: Registration<Context>,
    /// Callbacks are delivered from this thread.
    _event_loop: Arc<EventLoop>,
}

struct HotplugForwarder(mpsc::Sender<HotplugEvent>);

impl rusb::Hotplug<Context> for HotplugForwarder {
    fn device_arrived(&mut self, device: Device<Context>) {
        let (busid, vid, pid) = identity(&device);
        let _ = self.0.send(HotplugEvent::Attached { busid, vid, pid });
    }

    fn device_left(&mut self, device: Device<Context>) {
        let (busid, vid, pid) = identity(&device);
        let _ = self.0.send(detached(busid, vid, pid));
    }
}

fn detached(busid: String, vid: u16, pid: u16) -> HotplugEvent {
    HotplugEvent::Detached { busid, vid, pid, correlation_id: CorrelationId::now_v7() }
}

impl CallbackHotplug {
    fn register(context: &Context, event_loop: Arc<EventLoop>) -> rusb::Result<Self> {
        let (tx, events) = mpsc::channel();
        let registration =
            HotplugBuilder::new().register(context, Box::new(HotplugForwarder(tx)))?;
        Ok(Self { events, _registration: registration, _event_loop: event_loop })
    }
}

impl HotplugSource for CallbackHotplug {
    fn poll(&mut self, timeout: Duration) -> HotplugPoll {
        match self.events.recv_timeout(timeout) {
            Ok(event) => HotplugPoll::Event(event),
            Err(mpsc::RecvTimeoutError::Timeout) => HotplugPoll::Idle,
            Err(mpsc::RecvTimeoutError::Disconnected) => HotplugPoll::Closed,
        }
    }
}

/// Compares device lists, for platforms where libusb has no hotplug support.
struct PollingHotplug {
    context: Context,
    known: HashMap<String, (u8, u16, u16)>,
    next_scan: Instant,
    queue: VecDeque<HotplugEvent>,
}

impl PollingHotplug {
    const SCAN_INTERVAL: Duration = Duration::from_secs(1);

    fn new(context: Context) -> Self {
        let known = Self::scan(&context).unwrap_or_default();
        Self {
            context,
            known,
            next_scan: Instant::now() + Self::SCAN_INTERVAL,
            queue: VecDeque::new(),
        }
    }

    fn scan(context: &Context) -> Option<HashMap<String, (u8, u16, u16)>> {
        let devices = context.devices().ok()?;
        Some(
            devices
                .iter()
                .map(|d| {
                    let (busid, vid, pid) = identity(&d);
                    (busid, (d.address(), vid, pid))
                })
                .collect(),
        )
    }
}

/// Events that lead from `old` to `new`. A changed address means the device
/// was replugged between two scans.
fn diff_devices(
    old: &HashMap<String, (u8, u16, u16)>,
    new: &HashMap<String, (u8, u16, u16)>,
) -> Vec<HotplugEvent> {
    let gone = old
        .iter()
        .filter(|(busid, device)| new.get(*busid) != Some(device))
        .map(|(busid, &(_, vid, pid))| detached(busid.clone(), vid, pid));
    let arrived = new
        .iter()
        .filter(|(busid, device)| old.get(*busid) != Some(device))
        .map(|(busid, &(_, vid, pid))| HotplugEvent::Attached { busid: busid.clone(), vid, pid });
    gone.chain(arrived).collect()
}

impl HotplugSource for PollingHotplug {
    fn poll(&mut self, timeout: Duration) -> HotplugPoll {
        if self.queue.is_empty() {
            std::thread::sleep(
                timeout.min(self.next_scan.saturating_duration_since(Instant::now())),
            );
            if Instant::now() >= self.next_scan {
                self.next_scan = Instant::now() + Self::SCAN_INTERVAL;
                if let Some(current) = Self::scan(&self.context) {
                    self.queue.extend(diff_devices(&self.known, &current));
                    self.known = current;
                }
            }
        }
        self.queue.pop_front().map_or(HotplugPoll::Idle, HotplugPoll::Event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polling_reports_replug_as_detach_then_attach() {
        let old = HashMap::from([("1-1".to_string(), (5, 1, 2)), ("1-2".to_string(), (6, 3, 4))]);
        let new = HashMap::from([("1-1".to_string(), (7, 1, 2)), ("1-2".to_string(), (6, 3, 4))]);
        let events = diff_devices(&old, &new);
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[0], HotplugEvent::Detached { busid, .. } if busid == "1-1"));
        assert!(matches!(&events[1], HotplugEvent::Attached { busid, .. } if busid == "1-1"));
        assert!(diff_devices(&new, &new).is_empty());
    }
}
