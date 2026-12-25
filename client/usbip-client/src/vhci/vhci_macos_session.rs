//! The URB phase of a connection, for a driver that lives in this process.
//!
//! The Linux and Windows drivers take over the connection and speak USB/IP in
//! the kernel. The macOS controller is a set of callbacks in our process, so
//! here one thread writes commands and another one reads replies.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};

use tracing::debug;

use usbip_core::error::{ErrorKind, UsbIpError, UsbIpResult};
use usbip_core::urb::{IsoPacket, UrbHeader, URB_HEADER_SIZE};
use usbip_core::wire::{encode_submit, Command, Reply};
use usbip_core::Direction;

use super::AttachStream;

/// What the server sent.
#[derive(Debug)]
pub(super) enum Event {
    Reply(Reply),
    /// The connection has ended. Nothing follows.
    Closed,
}

/// Room for the reply to each URB under way. A `RET_SUBMIT` does not say
/// whether data follows, so the reader has to know what was asked for.
#[derive(Clone, Default)]
struct Expected(Arc<Mutex<HashMap<u32, (Direction, u32)>>>);

impl Expected {
    fn lock(&self) -> MutexGuard<'_, HashMap<u32, (Direction, u32)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A running connection. Dropping it closes the connection.
pub(super) struct Session {
    commands: mpsc::Sender<Command>,
    stream: AttachStream,
}

impl Session {
    /// Start exchanging messages. `on_event` runs on the reading thread and
    /// must not block for long.
    pub fn start(
        stream: AttachStream,
        mut on_event: impl FnMut(Event) + Send + 'static,
    ) -> io::Result<Self> {
        let expected = Expected::default();
        let (commands, queue) = mpsc::channel::<Command>();

        let (mut writer, writer_expected) = (stream.try_clone()?, expected.clone());
        std::thread::Builder::new().name("usbip-send".into()).spawn(move || {
            for command in queue {
                if let Err(e) = send(&mut writer, &writer_expected, &command) {
                    debug!("sending failed: {e}");
                    break;
                }
            }
            // Wakes up the reader, which reports the end.
            writer.close();
        })?;

        let mut reader = io::BufReader::with_capacity(16 * 1024, stream.try_clone()?);
        std::thread::Builder::new().name("usbip-receive".into()).spawn(move || {
            loop {
                match receive(&mut reader, &expected) {
                    Ok(Some(reply)) => on_event(Event::Reply(reply)),
                    Ok(None) => break,
                    Err(e) => {
                        debug!("receiving failed: {e}");
                        break;
                    },
                }
            }
            reader.get_ref().close();
            on_event(Event::Closed);
        })?;
        Ok(Self { commands, stream })
    }

    /// Send a command. Does not block, and does nothing after the end.
    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stream.close();
    }
}

fn send(stream: &mut impl Write, expected: &Expected, command: &Command) -> io::Result<()> {
    match command {
        Command::Submit { cmd, data, iso } => {
            // Before sending, since the reply may arrive at once.
            expected.lock().insert(cmd.seqnum, (cmd.direction, cmd.transfer_buffer_length));
            stream.write_all(&encode_submit(cmd, data, iso))
        },
        Command::Unlink(cmd) => stream.write_all(&UrbHeader::CmdUnlink(cmd.clone()).to_bytes()),
    }
}

/// Read one reply, or `None` if the server closed the connection.
fn receive(stream: &mut impl Read, expected: &Expected) -> UsbIpResult<Option<Reply>> {
    let mut header = [0u8; URB_HEADER_SIZE];
    match stream.read(&mut header)? {
        0 => return Ok(None),
        n => stream.read_exact(&mut header[n..])?,
    }
    match UrbHeader::parse(&header)? {
        UrbHeader::RetSubmit(ret) => {
            let (direction, room) = expected
                .lock()
                .remove(&ret.seqnum)
                .ok_or_else(|| protocol_error(format!("reply to unknown URB {}", ret.seqnum)))?;
            if ret.actual_length > room {
                return Err(protocol_error(format!(
                    "{} bytes for a transfer of {room}",
                    ret.actual_length
                )));
            }
            let length = if direction == Direction::In { ret.actual_length } else { 0 };
            // `room` was chosen by this computer, so it is a sane size.
            let mut data = vec![0; length as usize];
            stream.read_exact(&mut data)?;
            let mut iso = Vec::new();
            for _ in 0..ret.number_of_packets.max(0) {
                let mut packet = [0u8; IsoPacket::SIZE];
                stream.read_exact(&mut packet)?;
                iso.push(IsoPacket::parse(&packet));
            }
            Ok(Some(Reply::Submit { ret, data, iso }))
        },
        UrbHeader::RetUnlink(ret) => Ok(Some(Reply::Unlink(ret))),
        UrbHeader::CmdSubmit(_) | UrbHeader::CmdUnlink(_) => {
            Err(protocol_error("the server sent a command".into()))
        },
    }
}

fn protocol_error(message: String) -> UsbIpError {
    ErrorKind::Protocol(message).into()
}

impl AttachStream {
    fn try_clone(&self) -> io::Result<Self> {
        Ok(match self {
            Self::Tcp(stream) => Self::Tcp(stream.try_clone()?),
            Self::Unix(stream) => Self::Unix(stream.try_clone()?),
        })
    }

    fn close(&self) {
        // Fails if it is closed already.
        let _ = match self {
            Self::Tcp(stream) => stream.shutdown(Shutdown::Both),
            Self::Unix(stream) => stream.shutdown(Shutdown::Both),
        };
    }
}

impl Read for AttachStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.read(buf),
            Self::Unix(stream) => stream.read(buf),
        }
    }
}

impl Write for AttachStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.write(buf),
            Self::Unix(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;
    use usbip_core::urb::{CmdSubmit, CmdUnlink, RetSubmit, RetUnlink, ECONNRESET};
    use usbip_core::wire::encode_ret_submit;

    fn start() -> (Session, UnixStream, mpsc::Receiver<Event>) {
        let (ours, server) = UnixStream::pair().unwrap();
        server.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (tx, events) = mpsc::channel();
        let on_event = move |event| drop(tx.send(event));
        (Session::start(AttachStream::Unix(ours), on_event).unwrap(), server, events)
    }

    fn next(events: &mpsc::Receiver<Event>) -> Event {
        events.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    fn submit(seqnum: u32, direction: Direction, data: &[u8], length: u32) -> Command {
        let cmd = CmdSubmit {
            seqnum,
            devid: 1,
            direction,
            ep: 1,
            transfer_flags: 0,
            transfer_buffer_length: length,
            start_frame: 0,
            number_of_packets: 0,
            interval: 0,
            setup: [0; 8],
        };
        Command::Submit { cmd, data: data.to_vec(), iso: vec![] }
    }

    fn ret(seqnum: u32, actual_length: u32) -> RetSubmit {
        RetSubmit { seqnum, actual_length, ..RetSubmit::default() }
    }

    fn read_header(server: &mut UnixStream) -> UrbHeader {
        let mut header = [0; URB_HEADER_SIZE];
        server.read_exact(&mut header).unwrap();
        UrbHeader::parse(&header).unwrap()
    }

    #[test]
    fn commands_and_replies_cross() {
        let (session, mut server, events) = start();
        session.send(submit(1, Direction::Out, &[1, 2, 3], 3));
        session.send(submit(2, Direction::In, &[], 8));
        assert!(matches!(read_header(&mut server), UrbHeader::CmdSubmit(c) if c.seqnum == 1));
        let mut data = [0; 3];
        server.read_exact(&mut data).unwrap();
        assert_eq!(data, [1, 2, 3]);
        assert!(matches!(read_header(&mut server), UrbHeader::CmdSubmit(c) if c.is_in()));

        // Out of order, and without data for the OUT transfer.
        server.write_all(&encode_ret_submit(&ret(2, 2), &[8, 9], &[])).unwrap();
        server.write_all(&encode_ret_submit(&ret(1, 3), &[], &[])).unwrap();
        let Event::Reply(Reply::Submit { ret, data, .. }) = next(&events) else { panic!() };
        assert_eq!((ret.seqnum, data), (2, vec![8, 9]));
        let Event::Reply(Reply::Submit { ret, data, .. }) = next(&events) else { panic!() };
        assert_eq!((ret.seqnum, ret.actual_length, data), (1, 3, vec![]));
    }

    #[test]
    fn unlinks_pass_through() {
        let (session, mut server, events) = start();
        let cmd =
            CmdUnlink { seqnum: 5, devid: 1, direction: Direction::Out, ep: 0, unlink_seqnum: 4 };
        session.send(Command::Unlink(cmd.clone()));
        assert_eq!(read_header(&mut server), UrbHeader::CmdUnlink(cmd));
        let reply = RetUnlink { seqnum: 5, status: ECONNRESET };
        server.write_all(&UrbHeader::RetUnlink(reply.clone()).to_bytes()).unwrap();
        assert!(matches!(next(&events), Event::Reply(Reply::Unlink(r)) if r == reply));
    }

    #[test]
    fn the_end_is_reported_once_whoever_causes_it() {
        let (session, server, events) = start();
        drop(server);
        assert!(matches!(next(&events), Event::Closed));
        session.send(submit(1, Direction::In, &[], 8));
        assert!(events.recv_timeout(Duration::from_secs(5)).is_err());

        let (session, mut server, events) = start();
        drop(session);
        assert!(matches!(next(&events), Event::Closed));
        assert_eq!(server.read(&mut [0; 1]).unwrap(), 0);
    }

    #[test]
    fn replies_that_make_no_sense_end_the_connection() {
        // Unknown URB, more data than asked for, a command, and garbage.
        let command = UrbHeader::CmdUnlink(CmdUnlink {
            seqnum: 1,
            devid: 1,
            direction: Direction::Out,
            ep: 0,
            unlink_seqnum: 1,
        });
        for reply in [
            encode_ret_submit(&ret(9, 0), &[], &[]),
            encode_ret_submit(&ret(1, 9), &[0; 9], &[]),
            command.to_bytes().to_vec(),
            vec![0xFF; URB_HEADER_SIZE],
        ] {
            let (session, mut server, events) = start();
            session.send(submit(1, Direction::In, &[], 8));
            read_header(&mut server);
            server.write_all(&reply).unwrap();
            assert!(matches!(next(&events), Event::Closed));
        }
    }
}
