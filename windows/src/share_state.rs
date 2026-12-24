//! Whether a local USB device can be shared, judged by its Windows driver.
//!
//! libusb can only open a device whose driver gives programs raw access, in
//! practice WinUSB. Almost every device comes with another one: input devices
//! use `HidUsb`, which Windows keeps to itself, and composite devices are split
//! up by `usbccgp`. No setting in AnyPlug changes that; the user has to replace
//! the driver, which takes the device away from this computer.

/// Tool to replace the driver of a USB device, recommended by libusb.
pub const ZADIG_URL: &str = "https://zadig.akeo.ie";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareState {
    Ready,
    /// Has to get the WinUSB driver first. Holds the reason.
    NeedsWinUsb(String),
}

impl ShareState {
    /// `service` is the name of the device's driver service, if it has one.
    pub fn of_driver(service: Option<&str>) -> Self {
        let service = service.unwrap_or_default();
        let reason = match service.to_ascii_lowercase().as_str() {
            "winusb" | "libusb0" | "libusbk" => return Self::Ready,
            "" => "it has no driver".to_string(),
            "hidusb" => "Windows uses it as an input device".to_string(),
            "usbccgp" => "Windows splits it into several devices".to_string(),
            "usbstor" | "uaspstor" => "Windows uses it as a drive".to_string(),
            "usbhub" | "usbhub3" => "it is a hub".to_string(),
            _ => format!("the Windows driver {service} uses it"),
        };
        Self::NeedsWinUsb(reason)
    }

    pub fn is_ready(&self) -> bool {
        *self == Self::Ready
    }

    /// One line for device lists.
    pub fn summary(&self) -> String {
        match self {
            Self::Ready => "can be shared".into(),
            Self::NeedsWinUsb(reason) => format!("cannot be shared: {reason}"),
        }
    }
}

/// How to make a device shareable, and what that costs.
pub const WINUSB_ADVICE: &str = "To share such a device, replace its driver with WinUSB, for \
example with Zadig. The device then stops working on this PC until you uninstall that driver in \
Device Manager. Never do this to your only keyboard or mouse.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_raw_access_drivers_are_ready() {
        for driver in ["WinUSB", "WINUSB", "libusbK", "libusb0"] {
            assert!(ShareState::of_driver(Some(driver)).is_ready(), "{driver}");
        }
        for driver in ["HidUsb", "usbccgp", "USBSTOR", "xusb22", "BTHUSB", "", "winusb2"] {
            assert!(!ShareState::of_driver(Some(driver)).is_ready(), "{driver}");
        }
        assert!(!ShareState::of_driver(None).is_ready());
    }

    #[test]
    fn unknown_drivers_are_named() {
        let state = ShareState::of_driver(Some("xusb22"));
        assert!(state.summary().contains("xusb22"));
    }
}
