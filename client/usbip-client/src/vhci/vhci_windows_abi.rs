//! Binary interface of the usbip-win2 driver, as plain byte encoding.
//!
//! Written from the constants and structure layouts of
//! <https://github.com/vadimgrn/usbip-win2> (BSD 2-Clause), no code is copied.
//! Unless noted otherwise they come from `include/usbip/vhci.h` and
//! `include/usbip/consts.h` at tag `v.0.9.8.1`. The layouts were checked by
//! compiling static assertions against those headers.
//!
//! Every request starts with its own size, and the driver refuses a size it
//! does not expect. The layouts change between releases, so that check is also
//! how the version is recognized, see [`Layout`].

use usbip_core::error::{ErrorCategory, ErrorKind, UsbIpError};
use usbip_core::protocol::BUSID_SIZE;

/// Where users get the driver.
pub const RELEASES_URL: &str = "https://github.com/vadimgrn/usbip-win2/releases";

/// The oldest supported release. Older ones have other layouts, and up to
/// 0.9.8.0 cannot cancel the reconnect attempts of a single device.
pub(super) const MINIMUM_VERSION: &str = "0.9.8.1";

/// `GUID_DEVINTERFACE_USBIP_VHCI`, B4030C06-DC5F-4FCC-87EB-E5515A0935C0.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const INTERFACE_GUID: (u32, u16, u16, [u8; 8]) =
    (0xB403_0C06, 0xDC5F, 0x4FCC, [0x87, 0xEB, 0xE5, 0x51, 0x5A, 0x09, 0x35, 0xC0]);

/// `CTL_CODE(FILE_DEVICE_UNKNOWN, function, METHOD_BUFFERED, READ | WRITE)`.
const fn ctl_code(function: u32) -> u32 {
    const FILE_DEVICE_UNKNOWN: u32 = 0x22;
    const READ_WRITE: u32 = 3;
    (FILE_DEVICE_UNKNOWN << 16) | (READ_WRITE << 14) | (function << 2)
}

pub(super) const PLUGOUT_HARDWARE: u32 = ctl_code(0x801);
pub(super) const GET_IMPORTED_DEVICES: u32 = ctl_code(0x802);
pub(super) const STOP_ATTACH_ATTEMPTS: u32 = ctl_code(0x805);
/// Like `PLUGIN_HARDWARE` (0x800), but the driver does not keep trying in the
/// background if the first attempt fails.
pub(super) const PLUGIN_HARDWARE_ONCE: u32 = ctl_code(0x806);

const SERVICE_SIZE: usize = 32;
const HOST_SIZE: usize = 1025;

/// Bytes `PLUGIN_HARDWARE_ONCE` returns: the size and the port.
pub(super) const PLUGIN_REPLY_SIZE: usize = 8;

/// Size of one `imported_device`; the same in all supported layouts.
pub(super) const IMPORTED_DEVICE_SIZE: usize = 1132;
/// The device array follows the size field.
pub(super) const IMPORTED_HEADER_SIZE: usize = 4;

/// Field offsets of one driver version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Layout {
    pub name: &'static str,
    plugin_size: usize,
    /// Offset of the location (busid, service, host) in `plugin_hardware`.
    plugin_location: usize,
    plugin_wsk_events: usize,
    stop_size: usize,
    stop_location: usize,
    stop_count: usize,
    /// Offset of `devid` in `imported_device`.
    imported_devid: usize,
}

/// Supported layouts. All sizes of `stop_attach_attempts` differ, including
/// those of older releases (1104 in 0.9.7.6 to 0.9.8.0), which makes that
/// harmless request suitable for telling the versions apart.
pub(super) const LAYOUTS: [Layout; 2] = [
    Layout {
        name: "0.9.8.1",
        plugin_size: 1124,
        plugin_location: 12,
        plugin_wsk_events: 1120,
        stop_size: 1108,
        stop_location: 12,
        stop_count: 1104,
        imported_devid: 1100,
    },
    // Not released yet: the development branch at commit 77a781ea, which
    // announces itself as 0.9.8.2.
    Layout {
        name: "0.9.8.2 (development)",
        plugin_size: 1120,
        plugin_location: 12,
        plugin_wsk_events: 1117,
        stop_size: 1100,
        stop_location: 8,
        stop_count: 4,
        imported_devid: 1116,
    },
];

/// The address of a device, which also identifies it within the driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDevice {
    /// Host name or address.
    pub host: String,
    pub port: u16,
    pub busid: String,
}

/// How the driver receives data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReceiveMode {
    /// A thread per device that reads into the final buffer.
    ZeroCopy,
    /// Network callbacks without a thread switch, at the cost of a copy.
    LowLatency,
}

/// An entry of the driver's device list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Imported {
    pub port: u32,
    pub devid: u32,
    pub location: RemoteDevice,
}

impl Layout {
    pub(super) fn plugin_request(
        &self,
        device: &RemoteDevice,
        mode: ReceiveMode,
    ) -> Result<Vec<u8>, UsbIpError> {
        let mut request = sized(self.plugin_size);
        put_location(&mut request[self.plugin_location..], device)?;
        request[self.plugin_wsk_events] = (mode == ReceiveMode::LowLatency).into();
        Ok(request)
    }

    pub(super) fn stop_request(&self, device: &RemoteDevice) -> Result<Vec<u8>, UsbIpError> {
        let mut request = sized(self.stop_size);
        put_location(&mut request[self.stop_location..], device)?;
        Ok(request)
    }

    /// The number of cancelled attempts, from the reply to a stop request.
    pub(super) fn stopped_attempts(&self, reply: &[u8]) -> Option<u32> {
        (reply.len() == self.stop_size).then(|| u32_at(reply, self.stop_count))
    }

    /// Parse the reply to `GET_IMPORTED_DEVICES`.
    pub(super) fn imported(&self, reply: &[u8]) -> Option<Vec<Imported>> {
        let devices = reply.get(IMPORTED_HEADER_SIZE..)?.chunks_exact(IMPORTED_DEVICE_SIZE);
        if !devices.remainder().is_empty() {
            return None;
        }
        devices.map(|device| self.imported_device(device)).collect()
    }

    fn imported_device(&self, device: &[u8]) -> Option<Imported> {
        // Port and location hash come first.
        let (busid, rest) = device[8..].split_at(BUSID_SIZE);
        let (service, rest) = rest.split_at(SERVICE_SIZE);
        Some(Imported {
            port: u32_at(device, 0),
            devid: u32_at(device, self.imported_devid),
            location: RemoteDevice {
                host: text(&rest[..HOST_SIZE])?,
                // Other programs may have used a service name.
                port: text(service)?.parse().unwrap_or(0),
                busid: text(busid)?,
            },
        })
    }
}

pub(super) fn plugout_request(port: u32) -> Vec<u8> {
    let mut request = sized(8);
    request[4..].copy_from_slice(&port.to_le_bytes());
    request
}

/// The input of `GET_IMPORTED_DEVICES`: only the size field is sent, and it
/// holds the size of a structure with one device.
pub(super) fn imported_request() -> [u8; IMPORTED_HEADER_SIZE] {
    ((IMPORTED_HEADER_SIZE + IMPORTED_DEVICE_SIZE) as u32).to_le_bytes()
}

/// A zeroed structure with its size in front.
fn sized(size: usize) -> Vec<u8> {
    let mut buf = vec![0u8; size];
    buf[..4].copy_from_slice(&(size as u32).to_le_bytes());
    buf
}

/// Fill in `imported_device_location`: busid, service, host.
fn put_location(buf: &mut [u8], device: &RemoteDevice) -> Result<(), UsbIpError> {
    let (busid, rest) = buf.split_at_mut(BUSID_SIZE);
    let (service, rest) = rest.split_at_mut(SERVICE_SIZE);
    put_text(busid, &device.busid)?;
    put_text(service, &device.port.to_string())?;
    put_text(&mut rest[..HOST_SIZE], &device.host)
}

fn put_text(field: &mut [u8], text: &str) -> Result<(), UsbIpError> {
    if text.is_empty() || text.len() >= field.len() || text.contains('\0') {
        return Err(ErrorKind::InvalidMessage(format!(
            "{text:?} must have 1 to {} bytes",
            field.len() - 1
        ))
        .into());
    }
    field[..text.len()].copy_from_slice(text.as_bytes());
    Ok(())
}

fn text(field: &[u8]) -> Option<String> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8(field[..end].to_vec()).ok()
}

pub(super) fn u32_at(buf: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(buf[offset..offset + 4].try_into().expect("four bytes"))
}

/// Win32 error codes as `DeviceIoControl` reports them. The driver's own
/// status codes have the customer bit set and arrive unchanged.
pub(super) mod code {
    pub const INVALID_FUNCTION: u32 = 1;
    pub const FILE_NOT_FOUND: u32 = 2;
    pub const PATH_NOT_FOUND: u32 = 3;
    pub const ACCESS_DENIED: u32 = 5;
    pub const NOT_READY: u32 = 21;
    pub const NETNAME_DELETED: u32 = 64;
    pub const SEM_TIMEOUT: u32 = 121;
    pub const INSUFFICIENT_BUFFER: u32 = 122;
    pub const DEVICE_NOT_CONNECTED: u32 = 1167;
    pub const NOT_FOUND: u32 = 1168;
    pub const NO_MATCH: u32 = 1169;
    pub const CONNECTION_REFUSED: u32 = 1225;
    pub const NETWORK_UNREACHABLE: u32 = 1231;
    pub const HOST_UNREACHABLE: u32 = 1232;
    pub const CONNECTION_ABORTED: u32 = 1236;
    pub const INVALID_USER_BUFFER: u32 = 1784;

    // The driver's codes, from userspace/resources/messages.mc: customer bit,
    // severity 3, facility, and a number that counts up per facility.
    pub const USBIP_VERSION: u32 = 0xE100_0002;
    pub const USBIP_PROTOCOL: u32 = 0xE100_0003;
    pub const USBIP_PORT_FULL: u32 = 0xE100_0004;
    pub const USBIP_ABI: u32 = 0xE100_0005;
}

/// Whether the driver refused a request because of its size or code.
pub(super) fn is_version_mismatch(error: u32) -> bool {
    matches!(
        error,
        code::INVALID_FUNCTION
            | code::INSUFFICIENT_BUFFER
            | code::INVALID_USER_BUFFER
            | code::USBIP_ABI
    )
}

/// The server's `ST_*` status, if the driver passed one on.
///
/// Microsoft documents that omitted message numbers count per facility, which
/// gives 1 to 5 in the order of the protocol's status values. A compiler that
/// counts across facilities would give 6 to 10; the ranges do not overlap, so
/// both are accepted.
fn server_status(error: u32) -> Option<u32> {
    const FACILITY_DEVICE: u32 = 0xE102_0000;
    match error.checked_sub(FACILITY_DEVICE)? {
        n @ 1..=5 => Some(n),
        n @ 6..=10 => Some(n - 5),
        _ => None,
    }
}

/// Explain why the driver could not attach a device.
pub(super) fn attach_error(error: u32, device: &RemoteDevice) -> UsbIpError {
    use usbip_core::protocol::{STATUS_ST_DEV_BUSY, STATUS_ST_NA, STATUS_ST_NODEV};

    let RemoteDevice { host, port, busid } = device;
    let transient = |kind| UsbIpError::new(kind, ErrorCategory::Transient);
    let network = |what: &str, kind| {
        transient(ErrorKind::Io(std::io::Error::new(kind, format!("{host}:{port} {what}"))))
    };
    match server_status(error) {
        Some(STATUS_ST_DEV_BUSY) => {
            return transient(ErrorKind::DeviceBusy(format!("{busid} is in use on the server")));
        },
        Some(STATUS_ST_NODEV) => return ErrorKind::DeviceNotFound(busid.clone()).into(),
        Some(STATUS_ST_NA) => {
            return ErrorKind::NotSupported(format!(
                "server refused {busid}; it may only accept encrypted clients (--encrypt)"
            ))
            .into();
        },
        Some(status) => {
            return ErrorKind::Protocol(format!("server failed to export {busid} ({status})"))
                .into();
        },
        None => {},
    }
    match error {
        code::SEM_TIMEOUT => transient(ErrorKind::Timeout),
        code::CONNECTION_REFUSED => {
            network("refused the connection", std::io::ErrorKind::ConnectionRefused)
        },
        code::NETWORK_UNREACHABLE | code::HOST_UNREACHABLE => {
            network("is unreachable", std::io::ErrorKind::NotConnected)
        },
        code::NOT_FOUND | code::NO_MATCH => {
            network("could not be resolved", std::io::ErrorKind::NotConnected)
        },
        code::CONNECTION_ABORTED | code::NETNAME_DELETED => {
            network("closed the connection", std::io::ErrorKind::ConnectionAborted)
        },
        code::USBIP_VERSION | code::USBIP_PROTOCOL => ErrorKind::Protocol(format!(
            "the usbip-win2 driver did not understand the server at {host}:{port}"
        ))
        .into(),
        code::USBIP_PORT_FULL => {
            ErrorKind::DeviceBusy("all virtual USB ports are in use".into()).into()
        },
        code::ACCESS_DENIED => access_denied(),
        other => driver_error("attach the device", other),
    }
}

pub(super) fn access_denied() -> UsbIpError {
    UsbIpError::from(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "Windows denied access to the usbip-win2 driver. Run AnyPlug as administrator; the \
         driver normally accepts every user, so a security policy or sandbox may block it",
    ))
}

pub(super) fn driver_error(action: &str, error: u32) -> UsbIpError {
    ErrorKind::NotSupported(format!(
        "the usbip-win2 driver failed to {action} (error {error}, 0x{error:08x})"
    ))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> RemoteDevice {
        RemoteDevice { host: "192.168.1.5".into(), port: 3240, busid: "1-2.3".into() }
    }

    fn field(buf: &[u8], offset: usize) -> String {
        text(&buf[offset..]).unwrap()
    }

    /// Values computed by `winioctl.h`.
    #[test]
    fn control_codes() {
        assert_eq!(PLUGOUT_HARDWARE, 0x22E004);
        assert_eq!(GET_IMPORTED_DEVICES, 0x22E008);
        assert_eq!(STOP_ATTACH_ATTEMPTS, 0x22E014);
        assert_eq!(PLUGIN_HARDWARE_ONCE, 0x22E018);
    }

    #[test]
    fn plugin_requests() {
        for (layout, size, wsk_events) in [(LAYOUTS[0], 1124, 1120), (LAYOUTS[1], 1120, 1117)] {
            let request = layout.plugin_request(&device(), ReceiveMode::LowLatency).unwrap();
            assert_eq!(request.len(), size);
            assert_eq!(u32_at(&request, 0) as usize, size);
            assert_eq!(field(&request, 12), "1-2.3");
            assert_eq!(field(&request, 44), "3240");
            assert_eq!(field(&request, 76), "192.168.1.5");
            assert_eq!(request[wsk_events], 1);

            let request = layout.plugin_request(&device(), ReceiveMode::ZeroCopy).unwrap();
            assert_eq!(request[wsk_events], 0);
        }
    }

    #[test]
    fn stop_requests() {
        for (layout, size, location, count) in
            [(LAYOUTS[0], 1108, 12, 1104), (LAYOUTS[1], 1100, 8, 4)]
        {
            let mut request = layout.stop_request(&device()).unwrap();
            assert_eq!(request.len(), size);
            assert_eq!(field(&request, location), "1-2.3");
            assert_eq!(field(&request, location + 32), "3240");
            assert_eq!(field(&request, location + 64), "192.168.1.5");
            request[count] = 3;
            assert_eq!(layout.stopped_attempts(&request), Some(3));
            assert_eq!(layout.stopped_attempts(&request[1..]), None);
        }
    }

    #[test]
    fn device_list() {
        assert_eq!(imported_request(), 1136u32.to_le_bytes());
        for (layout, devid) in [(LAYOUTS[0], 1100), (LAYOUTS[1], 1116)] {
            let mut reply = vec![0u8; 4 + 2 * 1132];
            let second = &mut reply[4 + 1132..];
            second[0] = 7;
            put_location(&mut second[8..], &device()).unwrap();
            second[devid..devid + 4].copy_from_slice(&0x0001_0004u32.to_le_bytes());

            let devices = layout.imported(&reply).unwrap();
            assert_eq!(devices.len(), 2);
            assert_eq!(devices[1], Imported { port: 7, devid: 0x10004, location: device() });

            assert_eq!(layout.imported(&reply[..4]), Some(vec![]));
            assert_eq!(layout.imported(&reply[..reply.len() - 1]), None);
            assert_eq!(layout.imported(&[]), None);
        }
    }

    #[test]
    fn plugout() {
        assert_eq!(plugout_request(3), [8, 0, 0, 0, 3, 0, 0, 0]);
    }

    #[test]
    fn fields_must_fit() {
        let too_long = RemoteDevice { busid: "x".repeat(32), ..device() };
        assert!(LAYOUTS[0].plugin_request(&too_long, ReceiveMode::ZeroCopy).is_err());
        let longest = RemoteDevice { busid: "x".repeat(31), ..device() };
        assert!(LAYOUTS[0].plugin_request(&longest, ReceiveMode::ZeroCopy).is_ok());
        let empty = RemoteDevice { host: String::new(), ..device() };
        assert!(LAYOUTS[0].stop_request(&empty).is_err());
    }

    #[test]
    fn errors_decide_whether_to_retry() {
        for (code, category) in [
            (0xE102_0002, ErrorCategory::Transient), // busy
            (0xE102_0007, ErrorCategory::Transient),
            (0xE102_0004, ErrorCategory::Permanent), // no such device
            (0xE102_0001, ErrorCategory::Permanent), // refused
            (code::SEM_TIMEOUT, ErrorCategory::Transient),
            (code::CONNECTION_REFUSED, ErrorCategory::Transient),
            (code::USBIP_VERSION, ErrorCategory::Permanent),
            (code::USBIP_PORT_FULL, ErrorCategory::Permanent),
            (code::ACCESS_DENIED, ErrorCategory::Permanent),
            (12345, ErrorCategory::Permanent),
        ] {
            assert_eq!(attach_error(code, &device()).category(), category, "0x{code:x}");
        }
    }
}
