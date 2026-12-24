use std::sync::Arc;

use super::*;

/// A driver that keeps its devices in memory, with the layout of `layout`.
struct FakeDriver {
    layout: Option<Layout>,
    open_error: Option<u32>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Raw `imported_device` records by port.
    devices: Vec<(u32, Vec<u8>)>,
    plugin_error: Option<u32>,
    /// Reconnect attempts that show up after this many stop requests.
    attempts_after: Option<u32>,
    stops: u32,
    calls: Vec<u32>,
}

impl FakeDriver {
    fn new(layout: Layout) -> Arc<Self> {
        Arc::new(Self { layout: Some(layout), open_error: None, state: Mutex::default() })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn count(&self, code: u32) -> usize {
        self.state().calls.iter().filter(|c| **c == code).count()
    }
}

impl Driver for Arc<FakeDriver> {
    fn call(&self, code: u32, request: &[u8], reply_size: usize) -> Result<Vec<u8>, u32> {
        if let Some(e) = self.open_error {
            return Err(e);
        }
        let Some(layout) = self.layout else { return Err(code::INVALID_USER_BUFFER) };
        let expected = |sample: &[u8]| {
            if request.len() == sample.len() && request[..4] == sample[..4] {
                Ok(())
            } else {
                Err(code::INVALID_USER_BUFFER)
            }
        };
        let mut state = self.state();
        state.calls.push(code);
        match code {
            STOP_ATTACH_ATTEMPTS => {
                expected(&layout.stop_request(&device()).unwrap())?;
                state.stops += 1;
                let mut reply = request.to_vec();
                if state.attempts_after.is_some_and(|n| state.stops > n) {
                    state.attempts_after = None;
                    let count = if layout == LAYOUTS[0] { 1104 } else { 4 };
                    reply[count] = 1;
                }
                Ok(reply)
            },
            PLUGIN_HARDWARE_ONCE => {
                expected(&layout.plugin_request(&device(), ReceiveMode::ZeroCopy).unwrap())?;
                if let Some(e) = state.plugin_error {
                    return Err(e);
                }
                assert_eq!(reply_size, 8);
                let port = state.devices.len() as u32 + 1;
                let mut record = vec![0u8; IMPORTED_DEVICE_SIZE];
                record[..4].copy_from_slice(&port.to_le_bytes());
                // The location has the same inner layout everywhere.
                record[8..8 + 1089].copy_from_slice(&request[12..12 + 1089]);
                state.devices.push((port, record));
                Ok([&request[..4], &port.to_le_bytes()].concat())
            },
            GET_IMPORTED_DEVICES => {
                assert_eq!(request, imported_request());
                let size = 4 + state.devices.len() * IMPORTED_DEVICE_SIZE;
                if size > reply_size {
                    return Err(code::INSUFFICIENT_BUFFER);
                }
                let records = state.devices.iter().flat_map(|(_, r)| r.iter().copied());
                Ok(request.iter().copied().chain(records).collect())
            },
            PLUGOUT_HARDWARE => {
                let port = u32_at(request, 4);
                let before = state.devices.len();
                state.devices.retain(|(p, _)| *p != port);
                if state.devices.len() == before {
                    Err(code::DEVICE_NOT_CONNECTED)
                } else {
                    Ok(vec![])
                }
            },
            _ => Err(code::INVALID_FUNCTION),
        }
    }
}

fn device() -> RemoteDevice {
    RemoteDevice { host: "192.168.1.5".into(), port: 3240, busid: "1-2".into() }
}

fn entry() -> UsbIpDeviceEntry {
    use zerocopy::FromZeros;
    let mut entry = UsbIpDeviceEntry::new_zeroed();
    entry.set_busid("1-2");
    entry
}

fn backend(driver: &Arc<FakeDriver>) -> UsbipWin2<Arc<FakeDriver>> {
    UsbipWin2::new(driver.clone()).unwrap_or_else(|e| panic!("{e:?}"))
}

#[test]
fn attaches_and_detaches_with_every_layout() {
    for layout in LAYOUTS {
        let driver = FakeDriver::new(layout);
        let vhci = backend(&driver);
        assert!(vhci.connects_itself());

        let port = vhci.attach_remote(&device(), &entry()).unwrap();
        assert_eq!(port.port, 1);
        assert!(vhci.is_attached(&port).unwrap());

        vhci.detach(&port).unwrap();
        assert!(!vhci.is_attached(&port).unwrap());
        assert!(driver.state().devices.is_empty());
        vhci.detach(&port).unwrap();
        assert_eq!(driver.count(PLUGOUT_HARDWARE), 1);
    }
}

#[test]
fn a_long_device_list_is_read_completely() {
    let driver = FakeDriver::new(LAYOUTS[0]);
    let vhci = backend(&driver);
    let ports: Vec<_> = (0..9)
        .map(|n| {
            let device = RemoteDevice { busid: format!("1-{n}"), ..device() };
            vhci.attach_remote(&device, &entry()).unwrap()
        })
        .collect();
    assert!(ports.iter().all(|p| vhci.is_attached(p).unwrap()));
}

/// A lost connection makes the driver reconnect by itself, which starts after
/// the device has left the list.
#[test]
fn cancels_reconnecting_by_the_driver() {
    let driver = FakeDriver::new(LAYOUTS[0]);
    let vhci = backend(&driver);
    let port = vhci.attach_remote(&device(), &entry()).unwrap();
    {
        let mut state = driver.state();
        state.devices.clear();
        state.attempts_after = Some(state.stops + 3);
    }
    assert!(!vhci.is_attached(&port).unwrap());
    vhci.detach(&port).unwrap();
    assert_eq!(driver.state().attempts_after, None, "the attempts were not cancelled");
    assert_eq!(driver.count(PLUGOUT_HARDWARE), 0);
}

#[test]
fn a_reused_port_is_left_alone() {
    let driver = FakeDriver::new(LAYOUTS[0]);
    let vhci = backend(&driver);
    let port = vhci.attach_remote(&device(), &entry()).unwrap();
    driver.state().devices.clear();
    let other = RemoteDevice { busid: "9-9".into(), ..device() };
    backend(&driver).attach_remote(&other, &entry()).unwrap();

    assert!(!vhci.is_attached(&port).unwrap());
    vhci.detach(&port).unwrap();
    assert_eq!(driver.state().devices.len(), 1);
}

#[test]
fn takes_over_a_device_left_by_a_killed_process() {
    let driver = FakeDriver::new(LAYOUTS[0]);
    let old = backend(&driver).attach_remote(&device(), &entry()).unwrap();

    let vhci = backend(&driver);
    let port = vhci.attach_remote(&device(), &entry()).unwrap();
    assert_eq!(port.port, old.port);
    assert_eq!(driver.count(PLUGIN_HARDWARE_ONCE), 1);
    // But not from itself.
    let again = vhci.attach_remote(&device(), &entry()).unwrap_err();
    assert!(matches!(again.kind(), ErrorKind::DeviceBusy(_)), "{again}");
    assert!(vhci.is_attached(&port).unwrap());
}

#[test]
fn attach_errors_are_explained() {
    let driver = FakeDriver::new(LAYOUTS[0]);
    let vhci = backend(&driver);
    driver.state().plugin_error = Some(0xE102_0004);
    let error = vhci.attach_remote(&device(), &entry()).unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::DeviceNotFound(_)), "{error}");
}

#[test]
fn detection_tells_problems_apart() {
    let detect = |layout, open_error| {
        let driver = FakeDriver { layout, open_error, state: Mutex::default() };
        UsbipWin2::new(Arc::new(driver)).map(|_| ()).unwrap_err()
    };
    let missing = detect(None, Some(code::FILE_NOT_FOUND));
    assert!(matches!(&missing, DriverStatus::Missing(m) if m.contains(RELEASES_URL)));
    let incompatible = detect(None, None);
    assert!(matches!(&incompatible, DriverStatus::Incompatible(m) if m.contains(RELEASES_URL)));
    let denied = detect(None, Some(code::ACCESS_DENIED));
    assert!(matches!(&denied, DriverStatus::AccessDenied(m) if m.contains("administrator")));
}

#[test]
fn input_devices_use_the_low_latency_mode() {
    let mut entry = entry();
    for (speed, mode) in [
        (1, ReceiveMode::LowLatency),
        (2, ReceiveMode::LowLatency),
        (3, ReceiveMode::ZeroCopy),
        (5, ReceiveMode::ZeroCopy),
    ] {
        entry.speed.set(speed);
        assert_eq!(receive_mode(&entry), mode);
    }
}
