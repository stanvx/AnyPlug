//! URB-phase messages: the 48-byte `usbip_header` and isochronous descriptors.
//!
//! Once a device is imported, both directions of the connection carry only
//! these messages. Every one starts with a 48-byte big-endian header made of a
//! 20-byte basic part (`command`, `seqnum`, `devid`, `direction`, `ep`) and a
//! 28-byte command-specific part. Layouts follow
//! `Documentation/usb/usbip_protocol.rst`.

use crate::error::{ErrorKind, UsbIpError, UsbIpResult};
use crate::Direction;

/// Submit a URB (client to server).
pub const USBIP_CMD_SUBMIT: u32 = 1;
/// Unlink a previously submitted URB (client to server).
pub const USBIP_CMD_UNLINK: u32 = 2;
/// Result of a URB (server to client).
pub const USBIP_RET_SUBMIT: u32 = 3;
/// Result of an unlink (server to client).
pub const USBIP_RET_UNLINK: u32 = 4;

/// Size of the header of every URB-phase message.
pub const URB_HEADER_SIZE: usize = 48;

/// Largest transfer buffer accepted from a peer.
///
/// Matches the default usbfs memory limit; no in-kernel driver submits more in
/// a single URB.
pub const MAX_TRANSFER_SIZE: usize = 16 * 1024 * 1024;

/// Largest isochronous packet count, as enforced by the kernel
/// (`USBIP_MAX_ISO_PACKETS`).
pub const MAX_ISO_PACKETS: usize = 1024;

// ─── transfer_flags bits (include/linux/usb.h) ───────────────────

pub const URB_SHORT_NOT_OK: u32 = 0x0001;
pub const URB_ISO_ASAP: u32 = 0x0002;
pub const URB_NO_TRANSFER_DMA_MAP: u32 = 0x0004;
pub const URB_ZERO_PACKET: u32 = 0x0040;
pub const URB_NO_INTERRUPT: u32 = 0x0080;
pub const URB_FREE_BUFFER: u32 = 0x0100;
pub const URB_DIR_IN: u32 = 0x0200;

// ─── URB status codes (negated Linux errno) ──────────────────────

pub const ENOENT: i32 = -2;
pub const EIO: i32 = -5;
pub const ENOMEM: i32 = -12;
pub const ENODEV: i32 = -19;
pub const EINVAL: i32 = -22;
pub const EPIPE: i32 = -32;
pub const EPROTO: i32 = -71;
pub const EOVERFLOW: i32 = -75;
pub const ECONNRESET: i32 = -104;
pub const ESHUTDOWN: i32 = -108;
pub const ETIMEDOUT: i32 = -110;
pub const EREMOTEIO: i32 = -121;

/// `USBIP_CMD_SUBMIT`: request a transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdSubmit {
    pub seqnum: u32,
    pub devid: u32,
    pub direction: Direction,
    /// Endpoint number, 0 to 15, without the 0x80 direction bit.
    pub ep: u8,
    pub transfer_flags: u32,
    pub transfer_buffer_length: u32,
    pub start_frame: i32,
    /// Isochronous packet count. Zero or -1 for all other transfer types.
    pub number_of_packets: i32,
    pub interval: i32,
    pub setup: [u8; 8],
}

impl CmdSubmit {
    pub fn is_in(&self) -> bool {
        self.direction == Direction::In
    }

    /// Endpoint address including the direction bit.
    pub fn ep_address(&self) -> u8 {
        self.ep | if self.is_in() { 0x80 } else { 0 }
    }

    /// Number of isochronous descriptors that follow the message.
    pub fn iso_packet_count(&self) -> usize {
        self.number_of_packets.max(0) as usize
    }

    /// Number of payload bytes that follow the header.
    pub fn out_data_len(&self) -> usize {
        if self.is_in() {
            0
        } else {
            self.transfer_buffer_length as usize
        }
    }
}

/// `USBIP_CMD_UNLINK`: cancel the URB submitted as `unlink_seqnum`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdUnlink {
    pub seqnum: u32,
    pub devid: u32,
    pub direction: Direction,
    pub ep: u8,
    pub unlink_seqnum: u32,
}

/// `USBIP_RET_SUBMIT`: result of a transfer.
///
/// The message does not say whether data follows: the receiver has to remember
/// the direction it submitted under `seqnum`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RetSubmit {
    pub seqnum: u32,
    pub status: i32,
    pub actual_length: u32,
    pub start_frame: i32,
    pub number_of_packets: i32,
    pub error_count: i32,
}

/// `USBIP_RET_UNLINK`: result of an unlink.
///
/// `seqnum` is that of the `CMD_UNLINK`, not of the unlinked URB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetUnlink {
    pub seqnum: u32,
    pub status: i32,
}

/// Any URB-phase header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrbHeader {
    CmdSubmit(CmdSubmit),
    CmdUnlink(CmdUnlink),
    RetSubmit(RetSubmit),
    RetUnlink(RetUnlink),
}

impl UrbHeader {
    /// Parse and validate a header.
    ///
    /// All lengths are range-checked here, so callers may size buffers from
    /// the returned values.
    pub fn parse(buf: &[u8; URB_HEADER_SIZE]) -> UsbIpResult<Self> {
        let word = |i: usize| {
            u32::from_be_bytes([buf[i * 4], buf[i * 4 + 1], buf[i * 4 + 2], buf[i * 4 + 3]])
        };
        let (command, seqnum, devid) = (word(0), word(1), word(2));

        match command {
            USBIP_CMD_SUBMIT => {
                let (direction, ep) = parse_target(word(3), word(4))?;
                let transfer_buffer_length = checked_length(word(6))?;
                let number_of_packets = checked_packets(word(8))?;
                let mut setup = [0u8; 8];
                setup.copy_from_slice(&buf[40..48]);
                Ok(Self::CmdSubmit(CmdSubmit {
                    seqnum,
                    devid,
                    direction,
                    ep,
                    transfer_flags: word(5),
                    transfer_buffer_length,
                    start_frame: word(7) as i32,
                    number_of_packets,
                    interval: word(9) as i32,
                    setup,
                }))
            },
            USBIP_CMD_UNLINK => {
                let (direction, ep) = parse_target(word(3), word(4))?;
                Ok(Self::CmdUnlink(CmdUnlink {
                    seqnum,
                    devid,
                    direction,
                    ep,
                    unlink_seqnum: word(5),
                }))
            },
            USBIP_RET_SUBMIT => Ok(Self::RetSubmit(RetSubmit {
                seqnum,
                status: word(5) as i32,
                actual_length: checked_length(word(6))?,
                start_frame: word(7) as i32,
                number_of_packets: checked_packets(word(8))?,
                error_count: word(9) as i32,
            })),
            USBIP_RET_UNLINK => Ok(Self::RetUnlink(RetUnlink { seqnum, status: word(5) as i32 })),
            other => Err(protocol_error(format!("unknown URB command 0x{other:08x}"))),
        }
    }

    /// Encode the header. Replies carry zero in `devid`, `direction` and `ep`.
    pub fn to_bytes(&self) -> [u8; URB_HEADER_SIZE] {
        let mut buf = [0u8; URB_HEADER_SIZE];
        let mut put = |i: usize, v: u32| buf[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
        match self {
            Self::CmdSubmit(c) => {
                put(0, USBIP_CMD_SUBMIT);
                put(1, c.seqnum);
                put(2, c.devid);
                put(3, c.direction as u32);
                put(4, c.ep.into());
                put(5, c.transfer_flags);
                put(6, c.transfer_buffer_length);
                put(7, c.start_frame as u32);
                put(8, c.number_of_packets as u32);
                put(9, c.interval as u32);
                buf[40..48].copy_from_slice(&c.setup);
            },
            Self::CmdUnlink(c) => {
                put(0, USBIP_CMD_UNLINK);
                put(1, c.seqnum);
                put(2, c.devid);
                put(3, c.direction as u32);
                put(4, c.ep.into());
                put(5, c.unlink_seqnum);
            },
            Self::RetSubmit(r) => {
                put(0, USBIP_RET_SUBMIT);
                put(1, r.seqnum);
                put(5, r.status as u32);
                put(6, r.actual_length);
                put(7, r.start_frame as u32);
                put(8, r.number_of_packets as u32);
                put(9, r.error_count as u32);
            },
            Self::RetUnlink(r) => {
                put(0, USBIP_RET_UNLINK);
                put(1, r.seqnum);
                put(5, r.status as u32);
            },
        }
        buf
    }
}

/// One `usbip_iso_packet_descriptor` (16 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsoPacket {
    pub offset: u32,
    pub length: u32,
    pub actual_length: u32,
    pub status: i32,
}

impl IsoPacket {
    pub const SIZE: usize = 16;

    pub fn parse(buf: &[u8; Self::SIZE]) -> Self {
        let word = |i: usize| {
            u32::from_be_bytes([buf[i * 4], buf[i * 4 + 1], buf[i * 4 + 2], buf[i * 4 + 3]])
        };
        Self { offset: word(0), length: word(1), actual_length: word(2), status: word(3) as i32 }
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut buf = [0u8; Self::SIZE];
        buf[0..4].copy_from_slice(&self.offset.to_be_bytes());
        buf[4..8].copy_from_slice(&self.length.to_be_bytes());
        buf[8..12].copy_from_slice(&self.actual_length.to_be_bytes());
        buf[12..16].copy_from_slice(&self.status.to_be_bytes());
        buf
    }
}

fn parse_target(direction: u32, ep: u32) -> UsbIpResult<(Direction, u8)> {
    let direction = match direction {
        0 => Direction::Out,
        1 => Direction::In,
        other => return Err(protocol_error(format!("invalid direction {other}"))),
    };
    if ep > 15 {
        return Err(protocol_error(format!("invalid endpoint number {ep}")));
    }
    Ok((direction, ep as u8))
}

fn checked_length(len: u32) -> UsbIpResult<u32> {
    // Negative values of the wire's i32 land here as huge u32s.
    if len as usize > MAX_TRANSFER_SIZE {
        return Err(protocol_error(format!(
            "transfer length {} outside 0..={MAX_TRANSFER_SIZE}",
            len as i32
        )));
    }
    Ok(len)
}

fn checked_packets(count: u32) -> UsbIpResult<i32> {
    let count = count as i32;
    if count < -1 || count > MAX_ISO_PACKETS as i32 {
        return Err(protocol_error(format!("invalid isochronous packet count {count}")));
    }
    Ok(count)
}

fn protocol_error(message: String) -> UsbIpError {
    UsbIpError::from(ErrorKind::Protocol(message))
}
