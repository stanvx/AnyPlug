//! Async framing for URB-phase messages.
//!
//! There is no length prefix: the header says how much follows. The functions
//! here work on any `AsyncRead`, so the same code serves a plain TCP stream and
//! the encrypted tunnel in [`crate::secure`].

use std::collections::HashMap;

use tokio::io::{AsyncRead, AsyncReadExt};

use crate::error::{ErrorKind, UsbIpError, UsbIpResult};
use crate::urb::{
    CmdSubmit, CmdUnlink, IsoPacket, RetSubmit, RetUnlink, UrbHeader, ECONNRESET, URB_HEADER_SIZE,
};
use crate::Direction;

/// A complete message from client to server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Submit { cmd: CmdSubmit, data: Vec<u8>, iso: Vec<IsoPacket> },
    Unlink(CmdUnlink),
}

/// A complete message from server to client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Submit { ret: RetSubmit, data: Vec<u8>, iso: Vec<IsoPacket> },
    Unlink(RetUnlink),
}

/// Read one client-to-server message. Returns `None` on a clean disconnect at
/// a message boundary.
pub async fn read_command<R: AsyncRead + Unpin>(stream: &mut R) -> UsbIpResult<Option<Command>> {
    let Some(header) = read_header(stream).await? else {
        return Ok(None);
    };
    match header {
        UrbHeader::CmdSubmit(cmd) => {
            let data = read_payload(stream, cmd.out_data_len()).await?;
            let iso = read_iso(stream, cmd.iso_packet_count()).await?;
            Ok(Some(Command::Submit { cmd, data, iso }))
        },
        UrbHeader::CmdUnlink(cmd) => Ok(Some(Command::Unlink(cmd))),
        UrbHeader::RetSubmit(_) | UrbHeader::RetUnlink(_) => {
            Err(UsbIpError::from(ErrorKind::Protocol("peer sent a reply as a command".into())))
        },
    }
}

/// Encode a `CMD_SUBMIT` with its payload.
pub fn encode_submit(cmd: &CmdSubmit, data: &[u8], iso: &[IsoPacket]) -> Vec<u8> {
    encode(&UrbHeader::CmdSubmit(cmd.clone()), data, iso)
}

/// Encode a `RET_SUBMIT` with its payload. `data` must be empty for OUT URBs.
pub fn encode_ret_submit(ret: &RetSubmit, data: &[u8], iso: &[IsoPacket]) -> Vec<u8> {
    encode(&UrbHeader::RetSubmit(ret.clone()), data, iso)
}

fn encode(header: &UrbHeader, data: &[u8], iso: &[IsoPacket]) -> Vec<u8> {
    let mut out = Vec::with_capacity(URB_HEADER_SIZE + data.len() + iso.len() * IsoPacket::SIZE);
    out.extend_from_slice(&header.to_bytes());
    out.extend_from_slice(data);
    for packet in iso {
        out.extend_from_slice(&packet.to_bytes());
    }
    out
}

/// Reads server-to-client messages for a userspace importer.
///
/// `RET_SUBMIT` does not carry the direction of the transfer, so the reader
/// has to be told about every submitted URB before its reply can be framed.
#[derive(Debug, Default)]
pub struct ReplyReader {
    submitted: HashMap<u32, Direction>,
    unlinks: HashMap<u32, u32>,
}

impl ReplyReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a URB that is about to be submitted.
    pub fn track_submit(&mut self, cmd: &CmdSubmit) {
        self.submitted.insert(cmd.seqnum, cmd.direction);
    }

    /// Record an unlink that is about to be sent.
    pub fn track_unlink(&mut self, cmd: &CmdUnlink) {
        self.unlinks.insert(cmd.seqnum, cmd.unlink_seqnum);
    }

    /// Read one reply. Returns `None` on a clean disconnect.
    pub async fn read<R: AsyncRead + Unpin>(
        &mut self,
        stream: &mut R,
    ) -> UsbIpResult<Option<Reply>> {
        let Some(header) = read_header(stream).await? else {
            return Ok(None);
        };
        match header {
            UrbHeader::RetSubmit(ret) => {
                let direction = self.submitted.remove(&ret.seqnum).ok_or_else(|| {
                    UsbIpError::from(ErrorKind::Protocol(format!(
                        "RET_SUBMIT for unknown seqnum {}",
                        ret.seqnum
                    )))
                })?;
                let len = if direction == Direction::In { ret.actual_length as usize } else { 0 };
                let data = read_payload(stream, len).await?;
                let iso = read_iso(stream, ret.number_of_packets.max(0) as usize).await?;
                Ok(Some(Reply::Submit { ret, data, iso }))
            },
            UrbHeader::RetUnlink(ret) => {
                if let Some(urb) = self.unlinks.remove(&ret.seqnum) {
                    if ret.status == ECONNRESET {
                        self.submitted.remove(&urb);
                    }
                }
                Ok(Some(Reply::Unlink(ret)))
            },
            UrbHeader::CmdSubmit(_) | UrbHeader::CmdUnlink(_) => {
                Err(UsbIpError::from(ErrorKind::Protocol("peer sent a command as a reply".into())))
            },
        }
    }
}

async fn read_header<R: AsyncRead + Unpin>(stream: &mut R) -> UsbIpResult<Option<UrbHeader>> {
    let mut buf = [0u8; URB_HEADER_SIZE];
    let first = stream.read(&mut buf).await?;
    if first == 0 {
        return Ok(None);
    }
    stream.read_exact(&mut buf[first..]).await?;
    UrbHeader::parse(&buf).map(Some)
}

/// Read exactly `len` bytes, growing the buffer as data arrives so that a peer
/// announcing a large transfer has to send it before memory is committed.
async fn read_payload<R: AsyncRead + Unpin>(stream: &mut R, len: usize) -> UsbIpResult<Vec<u8>> {
    const EAGER: usize = 64 * 1024;
    let mut data = Vec::with_capacity(len.min(EAGER));
    if len > 0 {
        let read = stream.take(len as u64).read_to_end(&mut data).await?;
        if read != len {
            return Err(UsbIpError::from(std::io::Error::from(std::io::ErrorKind::UnexpectedEof)));
        }
    }
    Ok(data)
}

async fn read_iso<R: AsyncRead + Unpin>(
    stream: &mut R,
    count: usize,
) -> UsbIpResult<Vec<IsoPacket>> {
    let mut packets = Vec::with_capacity(count);
    let mut buf = [0u8; IsoPacket::SIZE];
    for _ in 0..count {
        stream.read_exact(&mut buf).await?;
        packets.push(IsoPacket::parse(&buf));
    }
    Ok(packets)
}
