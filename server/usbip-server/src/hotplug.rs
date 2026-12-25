//! Hot-plug detection for USB device attach/detach events.
//!
//! A [`HotplugSource`] is supplied by the USB backend. [`HotplugMonitor`] runs
//! it on its own thread and hands events to the server, which ends sessions of
//! detached devices and refreshes the mDNS advertisement.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use tokio::sync::mpsc;
use usbip_core::error::CorrelationId;

/// How long a source may wait before returning control to the monitor.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Events emitted by the hotplug monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotplugEvent {
    /// A USB device was attached.
    Attached { busid: String, vid: u16, pid: u16 },
    /// A USB device was detached.
    Detached {
        busid: String,
        vid: u16,
        pid: u16,
        /// Ties the detach to the session teardown it causes in the logs.
        correlation_id: CorrelationId,
    },
}

/// Outcome of one [`HotplugSource::poll`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotplugPoll {
    Event(HotplugEvent),
    /// Nothing happened within the timeout.
    Idle,
    /// The source will never produce another event.
    Closed,
}

/// Produces hotplug events for one USB backend.
pub trait HotplugSource: Send {
    /// Wait up to `timeout` for the next event.
    fn poll(&mut self, timeout: Duration) -> HotplugPoll;
}

/// Drives a [`HotplugSource`] on a background thread.
///
/// Dropping the monitor stops the thread and releases the source.
pub struct HotplugMonitor {
    events: mpsc::UnboundedReceiver<HotplugEvent>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl HotplugMonitor {
    pub fn new(mut source: Box<dyn HotplugSource>) -> std::io::Result<Self> {
        let (tx, events) = mpsc::unbounded_channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let thread = std::thread::Builder::new().name("usb-hotplug".into()).spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match source.poll(POLL_INTERVAL) {
                    HotplugPoll::Event(event) => {
                        if tx.send(event).is_err() {
                            break;
                        }
                    },
                    HotplugPoll::Idle => {},
                    HotplugPoll::Closed => break,
                }
            }
        })?;
        Ok(Self { events, stop, thread: Some(thread) })
    }

    /// Next event, or `None` once the source has closed.
    pub async fn recv(&mut self) -> Option<HotplugEvent> {
        self.events.recv().await
    }
}

impl Drop for HotplugMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scripted(Vec<HotplugEvent>);

    impl HotplugSource for Scripted {
        fn poll(&mut self, _timeout: Duration) -> HotplugPoll {
            if self.0.is_empty() {
                HotplugPoll::Closed
            } else {
                HotplugPoll::Event(self.0.remove(0))
            }
        }
    }

    struct Idle(Arc<AtomicBool>);

    impl HotplugSource for Idle {
        fn poll(&mut self, _timeout: Duration) -> HotplugPoll {
            std::thread::sleep(Duration::from_millis(1));
            HotplugPoll::Idle
        }
    }

    impl Drop for Idle {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    #[tokio::test]
    async fn events_arrive_in_order_and_close_ends_the_stream() {
        let attach = HotplugEvent::Attached { busid: "1-1".into(), vid: 1, pid: 2 };
        let detach = HotplugEvent::Detached {
            busid: "1-1".into(),
            vid: 1,
            pid: 2,
            correlation_id: CorrelationId::now_v7(),
        };
        let source = Scripted(vec![attach.clone(), detach.clone()]);
        let mut monitor = HotplugMonitor::new(Box::new(source)).unwrap();
        assert_eq!(monitor.recv().await, Some(attach));
        assert_eq!(monitor.recv().await, Some(detach));
        assert_eq!(monitor.recv().await, None);
    }

    #[test]
    fn dropping_the_monitor_releases_the_source() {
        let dropped = Arc::new(AtomicBool::new(false));
        drop(HotplugMonitor::new(Box::new(Idle(dropped.clone()))).unwrap());
        assert!(dropped.load(Ordering::Relaxed));
    }
}
