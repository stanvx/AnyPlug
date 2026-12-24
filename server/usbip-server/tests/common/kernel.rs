//! The importing side: a stand-in for the kernel, and clients that use it.

use std::io::{Read, Write};
use std::net::Shutdown;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use super::{submit_control_in, submit_in, DESCRIPTOR, GET_DEVICE_DESCRIPTOR};
use usbip_client::{AttachStream, Client, ClientConfig, ReconnectConfig, VhciBackend, VhciPort};
use usbip_core::error::UsbIpResult;
use usbip_core::protocol::UsbIpDeviceEntry;
use usbip_core::urb::{CmdSubmit, UrbHeader};
use usbip_core::wire::encode_submit;

/// Stands in for `vhci_hcd`: owns the socket once it is attached and notices
/// by itself when the connection ends.
#[derive(Default)]
pub struct FakeKernel {
    ports: Mutex<Vec<Port>>,
}

/// Sequence number and data of a reply.
type ReplyData = (u32, Vec<u8>);

struct Port {
    stream: AttachStream,
    devid: u32,
    attached: Arc<AtomicBool>,
    replies: Arc<Mutex<mpsc::Receiver<ReplyData>>>,
}

impl FakeKernel {
    pub fn attached(&self) -> usize {
        let ports = self.ports.lock().unwrap();
        ports.iter().filter(|p| p.attached.load(Ordering::SeqCst)).count()
    }

    pub fn attach_count(&self) -> usize {
        self.ports.lock().unwrap().len()
    }

    pub fn is_unix(&self, port: usize) -> bool {
        matches!(self.ports.lock().unwrap()[port].stream, AttachStream::Unix(_))
    }

    /// Submit an IN transfer on the most recent port.
    pub fn submit(&self, cmd: &CmdSubmit) {
        let ports = self.ports.lock().unwrap();
        writer(&ports.last().unwrap().stream).write_all(&encode_submit(cmd, &[], &[])).unwrap();
    }

    pub fn reply(&self) -> (u32, Vec<u8>) {
        // Not while holding `ports`, for which the client's monitor would wait
        // on a thread that may have to relay the reply.
        let replies = self.ports.lock().unwrap().last().unwrap().replies.clone();
        let replies = replies.lock().unwrap();
        replies.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    /// Cut the connection of the most recent port.
    pub fn cut(&self) {
        shutdown(&self.ports.lock().unwrap().last().unwrap().stream);
    }
}

fn writer(stream: &AttachStream) -> Box<dyn Write + '_> {
    match stream {
        AttachStream::Tcp(s) => Box::new(s),
        AttachStream::Unix(s) => Box::new(s),
    }
}

fn shutdown(stream: &AttachStream) {
    let _ = match stream {
        AttachStream::Tcp(s) => s.shutdown(Shutdown::Both),
        AttachStream::Unix(s) => s.shutdown(Shutdown::Both),
    };
}

impl VhciBackend for FakeKernel {
    fn attach(&self, stream: AttachStream, entry: &UsbIpDeviceEntry) -> UsbIpResult<VhciPort> {
        let mut reader: Box<dyn Read + Send> = match &stream {
            AttachStream::Tcp(s) => Box::new(s.try_clone()?),
            AttachStream::Unix(s) => Box::new(s.try_clone()?),
        };
        let attached = Arc::new(AtomicBool::new(true));
        let (tx, replies) = mpsc::channel();
        let flag = attached.clone();
        std::thread::spawn(move || {
            let mut header = [0u8; 48];
            // Blocking reads: this fails at once if the socket was left in
            // non-blocking mode.
            while reader.read_exact(&mut header).is_ok() {
                let Ok(UrbHeader::RetSubmit(ret)) = UrbHeader::parse(&header) else { break };
                let mut data = vec![0u8; ret.actual_length as usize];
                if reader.read_exact(&mut data).is_err() || tx.send((ret.seqnum, data)).is_err() {
                    break;
                }
            }
            flag.store(false, Ordering::SeqCst);
        });
        let mut ports = self.ports.lock().unwrap();
        let devid = entry.devid();
        ports.push(Port { stream, devid, attached, replies: Arc::new(Mutex::new(replies)) });
        Ok(VhciPort { port: ports.len() as u32 - 1, devid })
    }

    fn is_attached(&self, port: &VhciPort) -> UsbIpResult<bool> {
        let ports = self.ports.lock().unwrap();
        let p = &ports[port.port as usize];
        Ok(p.devid == port.devid && p.attached.load(Ordering::SeqCst))
    }

    fn detach(&self, port: &VhciPort) -> UsbIpResult<()> {
        let ports = self.ports.lock().unwrap();
        let port = &ports[port.port as usize];
        shutdown(&port.stream);
        port.attached.store(false, Ordering::SeqCst);
        Ok(())
    }
}

/// A client that keeps its keys in `state`.
pub fn client(kernel: &Arc<FakeKernel>, state: &Path, config: ClientConfig) -> Client {
    let reconnect = ReconnectConfig { initial_delay_secs: 0, ..ReconnectConfig::default() };
    Client::new_with_vhci(
        ClientConfig { reconnect, state_dir: Some(state.into()), ..config },
        kernel.clone(),
    )
    .unwrap()
}

pub async fn exchange(kernel: &Arc<FakeKernel>, dev: &usbip_server::FakeDevice) {
    let kernel = kernel.clone();
    let dev = dev.clone();
    tokio::task::spawn_blocking(move || {
        kernel.submit(&submit_in(1, 1, 100_000));
        kernel.submit(&submit_control_in(2, GET_DEVICE_DESCRIPTOR));
        assert_eq!(kernel.reply(), (2, DESCRIPTOR.to_vec()));
        // Larger than one record of the encrypted tunnel.
        let report: Vec<u8> = (0..100_000u32).map(|i| i as u8).collect();
        dev.push_in(1, &report);
        assert_eq!(kernel.reply(), (1, report));
    })
    .await
    .unwrap();
}
