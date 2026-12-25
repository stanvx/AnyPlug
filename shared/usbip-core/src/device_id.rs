//! The vendor and product ID of a USB device, written like `046d:c261`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Identifies a kind of device: two devices of the same model have the same one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceId {
    pub vid: u16,
    pub pid: u16,
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04x}:{:04x}", self.vid, self.pid)
    }
}

impl FromStr for DeviceId {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let parse = |id: &str| {
            let valid = (1..=4).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit());
            valid.then(|| u16::from_str_radix(id, 16).ok()).flatten()
        };
        text.split_once(':')
            .and_then(|(vid, pid)| Some(Self { vid: parse(vid)?, pid: parse(pid)? }))
            .ok_or_else(|| format!("{text:?} is not VID:PID, such as 046d:c261"))
    }
}

impl TryFrom<String> for DeviceId {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        text.parse()
    }
}

impl From<DeviceId> for String {
    fn from(id: DeviceId) -> Self {
        id.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_form() {
        let id: DeviceId = "46D:c261".parse().unwrap();
        assert_eq!(id, DeviceId { vid: 0x046d, pid: 0xc261 });
        assert_eq!(id.to_string(), "046d:c261");
        for bad in ["", "046d", "046d:", "046d:c261:1", "+46d:c261", "12345:1", "x:y"] {
            assert!(bad.parse::<DeviceId>().is_err(), "{bad}");
        }
    }
}
