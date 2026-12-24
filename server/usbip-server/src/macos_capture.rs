//! Taking a device away from Apple's drivers.
//!
//! macOS cannot detach the driver of a single interface. libusb asks for the
//! whole device instead (`USBDeviceReEnumerate` with the capture option), which
//! macOS allows to root and to programs with the `com.apple.vm.device-access`
//! entitlement. Two consequences shape this module:
//!
//! * Capturing comes before claiming, once per device. libusb counts captures
//!   and gives the device back when the count reaches zero, so one capture must
//!   be paired with exactly one release.
//! * Giving the device back makes it enumerate again, with a new address. Bus
//!   IDs are built from the port path, which stays the same.
//!
//! The decisions are free of macOS calls, so that their tests run everywhere.

use std::time::Duration;

use usbip_core::error::{ErrorKind, UsbErrorCode, UsbIpError, UsbIpResult};

/// How often opening is tried if the device goes away while being captured.
const OPEN_ATTEMPTS: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_millis(500);

/// The calls needed to take over a device.
pub(crate) trait Capturable {
    /// Whether a driver, or another program, uses the interface.
    fn driver_active(&self, interface: u8) -> rusb::Result<bool>;
    /// Take the whole device away from its drivers.
    fn capture(&self) -> rusb::Result<()>;
    fn claim(&self, interface: u8) -> rusb::Result<()>;
    fn release(&self, interface: u8);
}

/// Claim all of `interfaces` or none, capturing the device if necessary.
///
/// `captured` tells whether the device is captured already, and is updated, also
/// if claiming fails.
pub(crate) fn claim_all(
    device: &impl Capturable,
    interfaces: &[u8],
    captured: &mut bool,
) -> rusb::Result<()> {
    // An interface macOS does not know is hidden by a driver of the whole
    // device, so only a clear "no" counts.
    let in_use = |&n: &u8| !matches!(device.driver_active(n), Ok(false));
    if !*captured && interfaces.iter().any(in_use) {
        device.capture()?;
        *captured = true;
    }
    match claim_each(device, interfaces) {
        // A driver may have started in between.
        Err(rusb::Error::Access | rusb::Error::Busy | rusb::Error::NotFound) if !*captured => {
            device.capture()?;
            *captured = true;
            claim_each(device, interfaces)
        },
        result => result,
    }
}

fn claim_each(device: &impl Capturable, interfaces: &[u8]) -> rusb::Result<()> {
    for (done, &interface) in interfaces.iter().enumerate() {
        if let Err(e) = device.claim(interface) {
            interfaces[..done].iter().for_each(|&n| device.release(n));
            return Err(e);
        }
    }
    Ok(())
}

/// Open a device that may briefly disappear while it changes hands. `open` has
/// to look the device up again each time, because its address may have changed.
pub(crate) fn open_with_retry<T>(mut open: impl FnMut() -> UsbIpResult<T>) -> UsbIpResult<T> {
    retry(OPEN_ATTEMPTS, RETRY_DELAY, &mut open)
}

fn retry<T>(
    attempts: u32,
    delay: Duration,
    open: &mut impl FnMut() -> UsbIpResult<T>,
) -> UsbIpResult<T> {
    for _ in 1..attempts {
        match open() {
            Err(e) if went_away(&e) => std::thread::sleep(delay),
            result => return result,
        }
    }
    open()
}

fn went_away(e: &UsbIpError) -> bool {
    matches!(
        e.kind(),
        ErrorKind::DeviceNotFound(_)
            | ErrorKind::Usb(UsbErrorCode::NoDevice | UsbErrorCode::NotFound)
    )
}

/// What to do about a device that cannot be claimed.
pub(crate) fn hint(e: rusb::Error, root: bool) -> Option<&'static str> {
    match e {
        rusb::Error::Access | rusb::Error::Busy if !root => Some(
            "a macOS driver or another program uses this device; run usbip-server as root \
             to take it over, see docs/SETUP.md",
        ),
        rusb::Error::Access | rusb::Error::Busy => Some(
            "macOS did not hand over this device; close programs that use it, such as \
             virtual machines, and replug it",
        ),
        rusb::Error::NotSupported => Some("this version of macOS cannot hand over USB devices"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// A device whose drivers, if any, block claiming until it is captured.
    #[derive(Default)]
    struct Fake {
        drivers: Vec<u8>,
        /// Interfaces whose driver is only noticed when claiming.
        late_drivers: Vec<u8>,
        hidden: bool,
        refuse_capture: bool,
        captured: Cell<u32>,
        claimed: RefCell<Vec<u8>>,
    }

    impl Capturable for Fake {
        fn driver_active(&self, interface: u8) -> rusb::Result<bool> {
            if self.hidden && self.captured.get() == 0 {
                return Err(rusb::Error::NotFound);
            }
            Ok(self.captured.get() == 0 && self.drivers.contains(&interface))
        }
        fn capture(&self) -> rusb::Result<()> {
            if self.refuse_capture {
                return Err(rusb::Error::Access);
            }
            assert!(self.claimed.borrow().is_empty(), "captured with interfaces claimed");
            self.captured.set(self.captured.get() + 1);
            Ok(())
        }
        fn claim(&self, interface: u8) -> rusb::Result<()> {
            let blocked =
                self.drivers.contains(&interface) || self.late_drivers.contains(&interface);
            if self.captured.get() == 0 && blocked {
                return Err(rusb::Error::Access);
            }
            self.claimed.borrow_mut().push(interface);
            Ok(())
        }
        fn release(&self, interface: u8) {
            self.claimed.borrow_mut().retain(|&n| n != interface);
        }
    }

    #[test]
    fn a_device_without_drivers_is_not_captured() {
        let (device, mut captured) = (Fake::default(), false);
        claim_all(&device, &[0, 1], &mut captured).unwrap();
        assert_eq!((captured, device.captured.get()), (false, 0));
        assert_eq!(*device.claimed.borrow(), [0, 1]);
    }

    #[test]
    fn several_drivers_need_one_capture() {
        let device = Fake { drivers: vec![1, 2], ..Fake::default() };
        let mut captured = false;
        claim_all(&device, &[0, 1, 2], &mut captured).unwrap();
        assert_eq!((captured, device.captured.get()), (true, 1));
        // Claiming again, as after a configuration change, keeps the capture.
        device.claimed.borrow_mut().clear();
        claim_all(&device, &[0, 1, 2], &mut captured).unwrap();
        assert_eq!(device.captured.get(), 1);
    }

    #[test]
    fn drivers_of_the_whole_device_are_noticed() {
        let device = Fake { hidden: true, ..Fake::default() };
        let mut captured = false;
        claim_all(&device, &[0], &mut captured).unwrap();
        assert!(captured);
    }

    #[test]
    fn a_driver_that_starts_late_causes_a_capture_without_claims() {
        let device = Fake { late_drivers: vec![1], ..Fake::default() };
        let mut captured = false;
        claim_all(&device, &[0, 1], &mut captured).unwrap();
        assert!(captured);
        assert_eq!(*device.claimed.borrow(), [0, 1]);
    }

    #[test]
    fn a_refused_capture_leaves_nothing_claimed() {
        for device in [
            Fake { drivers: vec![0], refuse_capture: true, ..Fake::default() },
            Fake { late_drivers: vec![1], refuse_capture: true, ..Fake::default() },
        ] {
            let mut captured = false;
            let result = claim_all(&device, &[0, 1], &mut captured);
            assert_eq!(result, Err(rusb::Error::Access));
            assert!(!captured && device.claimed.borrow().is_empty());
        }
    }

    #[test]
    fn opening_waits_for_a_device_that_reenumerates() {
        let mut results = vec![Ok(9), Err(UsbErrorCode::NoDevice), Err(UsbErrorCode::NotFound)];
        let mut open = || results.pop().unwrap().map_err(UsbIpError::from);
        assert_eq!(retry(3, Duration::ZERO, &mut open).unwrap(), 9);
    }

    #[test]
    fn opening_gives_up_on_other_errors_and_in_the_end() {
        for (error, expected) in [(UsbErrorCode::Access, 1), (UsbErrorCode::NoDevice, 3)] {
            let mut calls = 0;
            let mut open = || -> UsbIpResult<()> {
                calls += 1;
                Err(error.into())
            };
            assert!(retry(3, Duration::ZERO, &mut open).is_err());
            assert_eq!(calls, expected);
        }
    }

    #[test]
    fn hints_tell_a_missing_privilege_from_a_refusal() {
        assert!(hint(rusb::Error::Access, false).unwrap().contains("root"));
        assert!(!hint(rusb::Error::Access, true).unwrap().contains("root"));
        assert_eq!(hint(rusb::Error::NoDevice, true), None);
    }
}
