//! Messages of the user-mode USB host controller of macOS.
//!
//! `IOUSBHostControllerInterface` lets a program act as the hardware of a USB
//! host controller. The kernel describes commands and transfers with 16-byte
//! messages, much like the transfer request blocks of xHCI. Layouts follow
//! Apple's `IOUSBHostControllerInterfaceDefinitions.h`; `vhci_macos.rs` checks
//! the constants against the framework bindings at compile time.

use usbip_core::urb::{
    ENODEV, EOVERFLOW, EPIPE, EPROTO, EREMOTEIO, ESHUTDOWN, ETIMEDOUT, MAX_TRANSFER_SIZE,
};
use usbip_core::UsbSpeed;

/// Message types, bits 0 to 5 of the control word.
pub(super) mod kind {
    pub const CONTROLLER_CAPABILITIES: u32 = 0x00;
    pub const PORT_CAPABILITIES: u32 = 0x01;
    pub const CONTROLLER_POWER_ON: u32 = 0x10;
    pub const CONTROLLER_FRAME_NUMBER: u32 = 0x14;
    pub const PORT_POWER_ON: u32 = 0x18;
    pub const PORT_POWER_OFF: u32 = 0x19;
    pub const PORT_RESUME: u32 = 0x1A;
    pub const PORT_SUSPEND: u32 = 0x1B;
    pub const PORT_RESET: u32 = 0x1C;
    pub const PORT_DISABLE: u32 = 0x1D;
    pub const PORT_STATUS: u32 = 0x1E;
    pub const DEVICE_CREATE: u32 = 0x20;
    pub const DEVICE_DESTROY: u32 = 0x21;
    pub const DEVICE_UPDATE: u32 = 0x24;
    pub const ENDPOINT_CREATE: u32 = 0x28;
    pub const ENDPOINT_DESTROY: u32 = 0x29;
    pub const ENDPOINT_PAUSE: u32 = 0x2B;
    pub const ENDPOINT_UPDATE: u32 = 0x2C;
    pub const ENDPOINT_RESET: u32 = 0x2D;
    pub const ENDPOINT_SET_NEXT_TRANSFER: u32 = 0x2E;
    pub const SETUP_TRANSFER: u32 = 0x38;
    pub const NORMAL_TRANSFER: u32 = 0x39;
    pub const STATUS_TRANSFER: u32 = 0x3A;
    pub const ISOCHRONOUS_TRANSFER: u32 = 0x3B;
    pub const LINK: u32 = 0x3C;
}

pub(super) const TYPE_MASK: u32 = 0x3F;
pub(super) const STATUS_SHIFT: u32 = 8;
pub(super) const STATUS_MASK: u32 = 0xF << STATUS_SHIFT;
pub(super) const NO_RESPONSE: u32 = 1 << 14;
pub(super) const VALID: u32 = 1 << 15;
pub(super) const LENGTH_MASK: u32 = 0x0FFF_FFFF;

/// The only root port of our controllers; ports are numbered from one.
pub(super) const ROOT_PORT: u32 = 1;

/// One message, in either direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Message {
    pub control: u32,
    pub data0: u32,
    pub data1: u64,
}

impl Message {
    pub fn kind(&self) -> u32 {
        self.control & TYPE_MASK
    }

    pub fn is_valid(&self) -> bool {
        self.control & VALID != 0
    }

    /// Target of a device or endpoint command.
    pub fn target(&self) -> (u8, u8) {
        (self.data0 as u8, (self.data0 >> 8) as u8)
    }

    /// The answer to this command.
    pub fn response(&self, status: Status) -> Self {
        let control = self.control & !STATUS_MASK | (status as u32) << STATUS_SHIFT;
        Self { control: control | NO_RESPONSE | VALID, ..*self }
    }

    /// The transfer this message asks for, or `None` if the kernel has not
    /// filled it in yet.
    pub fn transfer(&self) -> Option<Transfer> {
        self.is_valid().then(|| match self.kind() {
            kind::SETUP_TRANSFER => Transfer::Setup(self.data1.to_le_bytes()),
            kind::NORMAL_TRANSFER => {
                Transfer::Data { buffer: self.data1, length: self.data0 & LENGTH_MASK }
            },
            kind::STATUS_TRANSFER => Transfer::Status,
            kind::LINK => Transfer::Link { respond: self.control & NO_RESPONSE == 0 },
            other => Transfer::Unsupported(other),
        })
    }
}

/// An entry of the transfer queue of an endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Transfer {
    /// The setup stage of a control transfer. The data and status stages
    /// follow as separate entries.
    Setup([u8; 8]),
    /// A bulk or interrupt transfer, or the data stage of a control transfer.
    Data {
        buffer: u64,
        length: u32,
    },
    Status,
    /// The queue continues elsewhere.
    Link {
        respond: bool,
    },
    /// Isochronous transfers and anything we do not know.
    Unsupported(u32),
}

/// The device and endpoint address of a doorbell. The upper half is a stream
/// number, which USB/IP cannot express.
pub(super) fn doorbell_target(doorbell: u32) -> (u8, u8) {
    (doorbell as u8, (doorbell >> 8) as u8)
}

/// Describes a controller with one port, as needed to create it.
pub(super) fn capabilities() -> [Message; 2] {
    const COMMAND_TIMEOUT: u32 = 3;
    const CONNECTION_LATENCY: u32 = 2;
    /// In units of 8 mA. What a USB 3 port supplies.
    const MAX_POWER: u32 = 900 / 8;
    let message = |kind: u32, control: u32, data0: u32| Message {
        control: kind | NO_RESPONSE | VALID | control,
        data0,
        data1: 0,
    };
    let port_count = 1;
    [
        message(
            kind::CONTROLLER_CAPABILITIES,
            port_count << 16,
            COMMAND_TIMEOUT | CONNECTION_LATENCY << 4,
        ),
        message(kind::PORT_CAPABILITIES, ROOT_PORT << 16, MAX_POWER),
    ]
}

/// `IOUSBHostCIMessageStatus`, as far as we report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum Status {
    Success = 1,
    Offline = 2,
    NotPermitted = 3,
    BadArgument = 4,
    Timeout = 5,
    NoResources = 6,
    ProtocolError = 8,
    TransactionError = 9,
    OverrunError = 10,
    StallError = 11,
    Error = 13,
}

impl Status {
    /// Translate the status of a `RET_SUBMIT`.
    pub fn from_urb(status: i32) -> Self {
        match status {
            // A short transfer is fine: macOS sees the length.
            0 | EREMOTEIO => Self::Success,
            EPIPE => Self::StallError,
            EOVERFLOW => Self::OverrunError,
            ETIMEDOUT => Self::Timeout,
            ENODEV | ESHUTDOWN => Self::Offline,
            EPROTO => Self::TransactionError,
            // Includes a server that cancelled a transfer by itself.
            _ => Self::TransactionError,
        }
    }
}

/// `IOUSBHostCIDeviceSpeed`. macOS counts full speed before low speed.
pub(super) const fn device_speed(speed: u32) -> u32 {
    const LOW: u32 = UsbSpeed::Low as u32;
    const HIGH: u32 = UsbSpeed::High as u32;
    const SUPER: u32 = UsbSpeed::Super as u32;
    const SUPER_PLUS: u32 = UsbSpeed::SuperPlus as u32;
    match speed {
        LOW => 2,
        HIGH => 3,
        SUPER => 4,
        SUPER_PLUS => 5,
        _ => 1,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EndpointKind {
    Control,
    Isochronous,
    Bulk,
    Interrupt,
}

/// What we need to know about an endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct EndpointInfo {
    pub kind: EndpointKind,
    pub b_interval: u8,
}

impl EndpointInfo {
    pub const CONTROL: Self = Self { kind: EndpointKind::Control, b_interval: 0 };

    /// Find the endpoint descriptor in `descriptors`, which may start with
    /// others, such as a configuration descriptor.
    pub fn parse(mut descriptors: &[u8]) -> Option<Self> {
        const ENDPOINT: u8 = 5;
        loop {
            let length = usize::from(*descriptors.first()?);
            if length < 2 || length > descriptors.len() {
                return None;
            }
            let (descriptor, rest) = descriptors.split_at(length);
            if descriptor[1] == ENDPOINT && length >= 7 {
                let kind = match descriptor[3] & 3 {
                    0 => EndpointKind::Control,
                    1 => EndpointKind::Isochronous,
                    2 => EndpointKind::Bulk,
                    _ => EndpointKind::Interrupt,
                };
                return Some(Self { kind, b_interval: descriptor[6] });
            }
            descriptors = rest;
        }
    }

    /// Polling interval of a URB as Linux counts it: in (micro)frames, and zero
    /// where it has no meaning. Linux servers refuse interrupt URBs without.
    pub fn urb_interval(&self, speed: u32) -> i32 {
        if self.kind != EndpointKind::Interrupt {
            return 0;
        }
        let interval = self.b_interval.max(1);
        if speed >= UsbSpeed::High as u32 {
            1 << (interval.min(16) - 1)
        } else {
            interval.into()
        }
    }
}

/// Bytes of the descriptors that start with `head`, for reading them from
/// memory the kernel points to. `head` holds at least four bytes.
pub(super) fn descriptors_length(head: [u8; 4]) -> usize {
    const CONFIGURATION: u8 = 2;
    if head[1] == CONFIGURATION {
        u16::from_le_bytes([head[2], head[3]]).into()
    } else {
        head[0].into()
    }
}

/// The USB frame, of one millisecond, at `elapsed` ticks after the controller
/// started, and the tick at which it began. `numer` / `denom` is the duration
/// of a tick in nanoseconds.
pub(super) fn frame_at(elapsed: u64, numer: u32, denom: u32) -> (u64, u64) {
    const FRAME_NS: u128 = 1_000_000;
    let (numer, denom) = (u128::from(numer), u128::from(denom));
    let frame = u128::from(elapsed) * numer / denom / FRAME_NS;
    (frame as u64, (frame * FRAME_NS * denom).div_ceil(numer) as u64)
}

/// Whether a transfer is small enough for USB/IP.
pub(super) fn fits(length: u32) -> bool {
    length as usize <= MAX_TRANSFER_SIZE
}

#[cfg(test)]
mod tests {
    use super::*;
    use usbip_core::urb::ECONNRESET;

    fn message(kind: u32, data0: u32, data1: u64) -> Message {
        Message { control: kind | VALID, data0, data1 }
    }

    #[test]
    fn transfers_are_decoded() {
        let setup = message(kind::SETUP_TRANSFER, 0, 0x0012_0000_0100_0680);
        assert_eq!(setup.transfer(), Some(Transfer::Setup([0x80, 6, 0, 1, 0, 0, 0x12, 0])));
        // The upper four bits are not part of the length.
        let data = message(kind::NORMAL_TRANSFER, 0xF000_0200, 0x1_0000_0000);
        assert_eq!(data.transfer(), Some(Transfer::Data { buffer: 0x1_0000_0000, length: 0x200 }));
        assert_eq!(message(kind::STATUS_TRANSFER, 0, 0).transfer(), Some(Transfer::Status));
        let iso = message(kind::ISOCHRONOUS_TRANSFER, 8, 1);
        assert_eq!(iso.transfer(), Some(Transfer::Unsupported(kind::ISOCHRONOUS_TRANSFER)));
        let mut link = message(kind::LINK, 0, 64);
        assert_eq!(link.transfer(), Some(Transfer::Link { respond: true }));
        link.control |= NO_RESPONSE;
        assert_eq!(link.transfer(), Some(Transfer::Link { respond: false }));
        link.control &= !VALID;
        assert_eq!(link.transfer(), None);
    }

    #[test]
    fn targets_are_decoded() {
        assert_eq!(message(kind::ENDPOINT_RESET, 0x8105, 0).target(), (5, 0x81));
        let refused = message(kind::ENDPOINT_RESET, 5, 9).response(Status::Offline);
        assert_eq!((refused.control, refused.data0, refused.data1), (0xC22D, 5, 9));
        assert_eq!(doorbell_target(0x0007_8105), (5, 0x81));
    }

    #[test]
    fn capabilities_describe_one_port() {
        let [controller, port] = capabilities();
        assert_eq!((controller.control, controller.data0), (0x0001_C000, 0x23));
        assert_eq!((port.control, port.data0), (0x0001_C001, 112));
    }

    #[test]
    fn urb_status_is_translated() {
        for (urb, status) in [
            (0, Status::Success),
            (EREMOTEIO, Status::Success),
            (EPIPE, Status::StallError),
            (EOVERFLOW, Status::OverrunError),
            (ENODEV, Status::Offline),
            (EPROTO, Status::TransactionError),
            (ECONNRESET, Status::TransactionError),
        ] {
            assert_eq!(Status::from_urb(urb), status);
        }
    }

    #[test]
    fn speeds_are_translated() {
        let speeds = [1, 2, 3, 5, 6, 0].map(device_speed);
        assert_eq!(speeds, [2, 1, 3, 4, 5, 1]);
    }

    #[test]
    fn endpoint_descriptors_are_found() {
        let endpoint = [7, 5, 0x81, 3, 8, 0, 4];
        let expected = Some(EndpointInfo { kind: EndpointKind::Interrupt, b_interval: 4 });
        assert_eq!(EndpointInfo::parse(&endpoint), expected);
        let mut config = vec![9, 2, 25, 0, 1, 1, 0, 0x80, 50, 9, 4, 0, 0, 1, 3, 0, 0, 0];
        config.extend(endpoint);
        assert_eq!(EndpointInfo::parse(&config), expected);
        assert_eq!(EndpointInfo::parse(&config[..20]), None, "truncated");
        assert_eq!(EndpointInfo::parse(&[0, 5, 0, 0, 0, 0, 0]), None, "no endless loop");
        assert_eq!(EndpointInfo::parse(&[]), None);
    }

    #[test]
    fn descriptor_lengths() {
        assert_eq!(descriptors_length([7, 5, 0x81, 3]), 7);
        assert_eq!(descriptors_length([9, 2, 0x02, 0x01]), 0x102);
    }

    #[test]
    fn frames_last_a_millisecond() {
        assert_eq!(frame_at(2_999_999, 1, 1), (2, 2_000_000));
        // Apple silicon: 24 ticks per microsecond.
        assert_eq!(frame_at(24_000 * 7 + 5, 125, 3), (7, 24_000 * 7));
        // Months of uptime do not overflow.
        assert_eq!(frame_at(1 << 50, 125, 3).0, (1 << 50) / 24_000);
    }

    #[test]
    fn intervals_follow_linux() {
        let interrupt = |b_interval| EndpointInfo { kind: EndpointKind::Interrupt, b_interval };
        assert_eq!(interrupt(10).urb_interval(UsbSpeed::Full as u32), 10);
        assert_eq!(interrupt(4).urb_interval(UsbSpeed::High as u32), 8);
        assert_eq!(interrupt(0).urb_interval(UsbSpeed::High as u32), 1);
        assert_eq!(interrupt(255).urb_interval(UsbSpeed::High as u32), 1 << 15);
        let bulk = EndpointInfo { kind: EndpointKind::Bulk, b_interval: 1 };
        assert_eq!(bulk.urb_interval(UsbSpeed::High as u32), 0);
    }
}
