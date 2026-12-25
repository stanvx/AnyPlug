//! USB/IP operation messages: constants, the 8-byte `op_common` header, and
//! the device records exchanged before a device is attached.
//!
//! Layouts follow `Documentation/usb/usbip_protocol.rst`. Messages of the URB
//! phase (`USBIP_CMD_SUBMIT` and friends) have a different, 48-byte header and
//! live in [`crate::urb`].

use zerocopy::byteorder::{BigEndian, U16, U32};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::error::{ErrorKind, UsbIpError, UsbIpResult};

/// Re-export big-endian types for convenience.
pub type U16BE = U16<BigEndian>;
pub type U32BE = U32<BigEndian>;

// ─── Operation codes ─────────────────────────────────────────────

/// Request device list (client to server).
pub const OP_REQ_DEVLIST: u16 = 0x8005;
/// Reply with device list (server to client).
pub const OP_REP_DEVLIST: u16 = 0x0005;
/// Request to import a device (client to server).
pub const OP_REQ_IMPORT: u16 = 0x8003;
/// Reply to import request (server to client).
pub const OP_REP_IMPORT: u16 = 0x0003;

/// Encrypted tunnel without authentication, of AnyPlug up to 0.5. Always
/// refused, because it would let anybody in.
pub const OP_REQ_LEGACY_SECURE: u16 = 0x8F01;
/// Reply to [`OP_REQ_LEGACY_SECURE`].
pub const OP_REP_LEGACY_SECURE: u16 = 0x0F01;
/// AnyPlug extension: start an authenticated session (client to server).
/// Not part of kernel USB/IP; see [`crate::secure`].
pub const OP_REQ_SESSION: u16 = 0x8F02;
/// AnyPlug extension: reply to [`OP_REQ_SESSION`].
pub const OP_REP_SESSION: u16 = 0x0F02;
/// AnyPlug extension: exchange identity keys with the help of a pairing code.
pub const OP_REQ_PAIR: u16 = 0x8F03;
/// AnyPlug extension: reply to [`OP_REQ_PAIR`].
pub const OP_REP_PAIR: u16 = 0x0F03;

// ─── Operation status codes (usbip-utils `ST_*`) ─────────────────

pub const STATUS_SUCCESS: u32 = 0;
/// Device requested for import is not available.
pub const STATUS_ST_NA: u32 = 1;
/// Device is already exported to another client.
pub const STATUS_ST_DEV_BUSY: u32 = 2;
/// Device is in an error state.
pub const STATUS_ST_DEV_ERR: u32 = 3;
/// Device is not present.
pub const STATUS_ST_NODEV: u32 = 4;
/// Any other error.
pub const STATUS_ST_ERROR: u32 = 5;

/// Size of the NUL-padded busid field.
pub const BUSID_SIZE: usize = 32;

// ─── Wire structs ────────────────────────────────────────────────

/// `op_common`: the 8-byte header of every `OP_*` message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoBytes, FromBytes, KnownLayout, Immutable)]
#[repr(C, packed)]
pub struct OpCommon {
    pub version: U16BE,
    pub code: U16BE,
    pub status: U32BE,
}

impl OpCommon {
    pub const SIZE: usize = 8;

    pub fn new(code: u16) -> Self {
        Self::with_status(code, STATUS_SUCCESS)
    }

    pub fn with_status(code: u16, status: u32) -> Self {
        Self {
            version: U16BE::new(crate::USBIP_VERSION),
            code: U16BE::new(code),
            status: U32BE::new(status),
        }
    }
}

/// The 312-byte device record used by `OP_REP_DEVLIST` and `OP_REP_IMPORT`.
#[derive(Debug, Clone, IntoBytes, FromBytes, KnownLayout, Immutable)]
#[repr(C, packed)]
pub struct UsbIpDeviceEntry {
    pub path: [u8; 256],
    pub busid: [u8; BUSID_SIZE],
    pub busnum: U32BE,
    pub devnum: U32BE,
    /// Kernel `enum usb_device_speed`; see [`crate::UsbSpeed`].
    pub speed: U32BE,
    pub id_vendor: U16BE,
    pub id_product: U16BE,
    pub bcd_device: U16BE,
    pub b_device_class: u8,
    pub b_device_sub_class: u8,
    pub b_device_protocol: u8,
    pub b_configuration_value: u8,
    pub b_num_configurations: u8,
    pub b_num_interfaces: u8,
}

impl UsbIpDeviceEntry {
    pub const SIZE: usize = 312;

    /// Read the busid as a string (NUL-terminated or full buffer).
    pub fn busid_str(&self) -> &str {
        nul_terminated(&self.busid).unwrap_or("???")
    }

    /// Read the path as a string.
    pub fn path_str(&self) -> &str {
        nul_terminated(&self.path).unwrap_or("???")
    }

    /// Set the busid, truncating so that a NUL terminator always remains.
    pub fn set_busid(&mut self, busid: &str) {
        fill_nul_padded(&mut self.busid, busid);
    }

    /// Set the path, truncating so that a NUL terminator always remains.
    pub fn set_path(&mut self, path: &str) {
        fill_nul_padded(&mut self.path, path);
    }

    pub fn vid(&self) -> u16 {
        self.id_vendor.get()
    }
    pub fn pid(&self) -> u16 {
        self.id_product.get()
    }
    pub fn speed_val(&self) -> u32 {
        self.speed.get()
    }

    /// The `devid` used in every URB header: `busnum << 16 | devnum`.
    pub fn devid(&self) -> u32 {
        (self.busnum.get() << 16) | (self.devnum.get() & 0xffff)
    }
}

/// The 4-byte interface record that follows each device in `OP_REP_DEVLIST`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoBytes, FromBytes, KnownLayout, Immutable)]
#[repr(C, packed)]
pub struct UsbIpInterface {
    pub class: u8,
    pub sub_class: u8,
    pub protocol: u8,
    pub padding: u8,
}

impl UsbIpInterface {
    pub const SIZE: usize = 4;

    pub fn new(class: u8, sub_class: u8, protocol: u8) -> Self {
        Self { class, sub_class, protocol, padding: 0 }
    }
}

/// A device together with its interface records.
#[derive(Debug, Clone)]
pub struct ExportedDevice {
    pub entry: UsbIpDeviceEntry,
    pub interfaces: Vec<UsbIpInterface>,
}

// ─── Encoding and parsing ────────────────────────────────────────

/// Encode `OP_REP_DEVLIST`.
///
/// `bNumInterfaces` is taken from the interface list, so the record count and
/// the header can never disagree.
pub fn encode_devlist_reply(devices: &[ExportedDevice]) -> Vec<u8> {
    let mut out = Vec::with_capacity(
        OpCommon::SIZE + 4 + devices.len() * (UsbIpDeviceEntry::SIZE + UsbIpInterface::SIZE),
    );
    out.extend_from_slice(OpCommon::new(OP_REP_DEVLIST).as_bytes());
    out.extend_from_slice(&(devices.len() as u32).to_be_bytes());
    for dev in devices {
        let interfaces = &dev.interfaces[..dev.interfaces.len().min(u8::MAX as usize)];
        let mut entry = dev.entry.clone();
        entry.b_num_interfaces = interfaces.len() as u8;
        out.extend_from_slice(entry.as_bytes());
        out.extend_from_slice(interfaces.as_bytes());
    }
    out
}

/// Encode `OP_REQ_IMPORT` for `busid`.
pub fn encode_import_request(busid: &str) -> UsbIpResult<Vec<u8>> {
    if busid.is_empty() || busid.len() >= BUSID_SIZE || busid.contains('\0') {
        return Err(UsbIpError::from(ErrorKind::InvalidMessage(format!(
            "busid must be 1 to {} bytes, got {busid:?}",
            BUSID_SIZE - 1
        ))));
    }
    let mut field = [0u8; BUSID_SIZE];
    fill_nul_padded(&mut field, busid);
    let mut out = Vec::with_capacity(OpCommon::SIZE + BUSID_SIZE);
    out.extend_from_slice(OpCommon::new(OP_REQ_IMPORT).as_bytes());
    out.extend_from_slice(&field);
    Ok(out)
}

/// Encode a successful `OP_REP_IMPORT`: header and device record, nothing else.
///
/// The importing kernel reads descriptors itself with control transfers, so
/// any trailing byte here would be misread as the start of a URB reply.
pub fn encode_import_reply(entry: &UsbIpDeviceEntry) -> Vec<u8> {
    let mut out = Vec::with_capacity(OpCommon::SIZE + UsbIpDeviceEntry::SIZE);
    out.extend_from_slice(OpCommon::new(OP_REP_IMPORT).as_bytes());
    out.extend_from_slice(entry.as_bytes());
    out
}

/// Parse a NUL-padded busid field.
pub fn parse_busid_field(field: &[u8; BUSID_SIZE]) -> Option<&str> {
    nul_terminated(field).filter(|s| !s.is_empty())
}

fn nul_terminated(field: &[u8]) -> Option<&str> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    core::str::from_utf8(&field[..end]).ok()
}

fn fill_nul_padded(field: &mut [u8], value: &str) {
    let len = value.len().min(field.len() - 1);
    field.fill(0);
    field[..len].copy_from_slice(&value.as_bytes()[..len]);
}
