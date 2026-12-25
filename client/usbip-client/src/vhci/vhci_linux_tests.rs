//! Tests against a directory that imitates the sysfs files.

use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;

use usbip_core::protocol::UsbIpDeviceEntry;
use zerocopy::FromZeros;

use super::*;

const HEADER: &str = "hub port sta spd dev      sockfd local_busid\n";

struct FakeSysfs {
    dir: tempfile::TempDir,
    backend: LinuxVhciBackend,
}

impl FakeSysfs {
    fn new(status: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let backend = LinuxVhciBackend {
            sysfs: dir.path().into(),
            records: Some(dir.path().join("attached")),
            attached: Mutex::default(),
        };
        let fake = Self { dir, backend };
        fake.set("status", &format!("{HEADER}{status}"));
        fake.set("attach", "");
        fake.set("detach", "");
        fake
    }

    fn set(&self, file: &str, content: &str) {
        fs::write(self.dir.path().join(file), content).unwrap();
    }

    fn get(&self, file: &str) -> String {
        fs::read_to_string(self.dir.path().join(file)).unwrap()
    }
}

fn entry(speed: u32) -> UsbIpDeviceEntry {
    let mut entry = UsbIpDeviceEntry::new_zeroed();
    entry.set_busid("3-2");
    entry.busnum = 3.into();
    entry.devnum = 2.into();
    entry.speed = speed.into();
    entry
}

fn unix_stream() -> AttachStream {
    AttachStream::Unix(UnixStream::pair().unwrap().0)
}

#[test]
fn parses_kernel_status() {
    let text = format!(
        "{HEADER}hs  0000 006 003 00030002 000005 1-1\n\
         hs  0001 004 000 00000000 000000 0-0\n\
         ss  0008 004 000 00000000 000000 0-0\n"
    );
    let ports = parse_status(&text).unwrap();
    assert_eq!(
        ports,
        [
            PortStatus {
                hub: Hub::High,
                number: 0,
                state: PORT_USED,
                devid: 0x0003_0002,
                sockfd: 5
            },
            PortStatus { hub: Hub::High, number: 1, state: PORT_FREE, devid: 0, sockfd: 0 },
            PortStatus { hub: Hub::Super, number: 8, state: PORT_FREE, devid: 0, sockfd: 0 },
        ]
    );
}

#[test]
fn rejects_unknown_status_format() {
    assert!(parse_status("prt sta spd\n000 004 000\n").is_err());
}

#[test]
fn attaches_to_first_free_port_of_matching_hub() {
    let fake = FakeSysfs::new(
        "hs  0000 006 003 00010002 000003 1-1\n\
         hs  0001 004 000 00000000 000000 0-0\n\
         ss  0008 004 000 00000000 000000 0-0\n",
    );
    for (speed, port, written_speed) in [(1, 1, 1), (3, 1, 3), (5, 8, 5), (6, 8, 5)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let fd = stream.as_raw_fd();
        fake.set("attach", "");
        let attached = fake.backend.attach(AttachStream::Tcp(stream), &entry(speed)).unwrap();
        assert_eq!(attached, VhciPort { port, devid: 0x0003_0002 });
        assert_eq!(fake.get("attach"), format!("{port} {fd} {} {written_speed}", 0x0003_0002));
    }
}

#[test]
fn uses_ports_of_further_controllers() {
    let fake = FakeSysfs::new("hs  0000 006 003 00010002 000003 1-1\n");
    fake.set("status.1", &format!("{HEADER}hs  0016 004 000 00000000 000000 0-0\n"));
    assert_eq!(fake.backend.attach(unix_stream(), &entry(3)).unwrap().port, 16);
}

#[test]
fn reports_exhausted_ports_and_unknown_speed() {
    let fake = FakeSysfs::new("hs  0000 006 003 00010002 000003 1-1\n");
    let error = fake.backend.attach(unix_stream(), &entry(3)).unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::DeviceBusy(_)));
    let error = fake.backend.attach(unix_stream(), &entry(0)).unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::NotSupported(_)));
}

#[test]
fn port_state_follows_status_file() {
    let fake = FakeSysfs::new("");
    let port = VhciPort { port: 0, devid: 0x0003_0002 };
    for (line, attached) in [
        ("hs  0000 004 000 00000000 000000 0-0\n", false),
        ("hs  0000 005 000 00000000 000000 0-0\n", true),
        ("hs  0000 006 003 00030002 000005 1-1\n", true),
        // Reused for another device.
        ("hs  0000 006 003 00090009 000005 1-1\n", false),
        ("hs  0000 007 000 00000000 000000 0-0\n", false),
    ] {
        fake.set("status", &format!("{HEADER}{line}"));
        assert_eq!(fake.backend.is_attached(&port).unwrap(), attached, "{line}");
    }
}

#[test]
fn detach_leaves_foreign_devices_alone() {
    let fake = FakeSysfs::new("hs  0000 006 003 00090009 000005 1-1\n");
    fake.backend.detach(&VhciPort { port: 0, devid: 0x0003_0002 }).unwrap();
    assert_eq!(fake.get("detach"), "");
}

#[test]
fn detach_writes_port_and_waits_for_release() {
    let fake = FakeSysfs::new("hs  0003 006 003 00030002 000005 1-1\n");
    let port = VhciPort { port: 3, devid: 0x0003_0002 };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while fake.get("detach").is_empty() {
                std::thread::sleep(Duration::from_millis(5));
            }
            fake.set("status", &format!("{HEADER}hs  0003 004 000 00000000 000000 0-0\n"));
        });
        fake.backend.detach(&port).unwrap();
    });
    assert_eq!(fake.get("detach"), "3");
}

fn tcp_stream() -> AttachStream {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    AttachStream::Tcp(TcpStream::connect(listener.local_addr().unwrap()).unwrap())
}

const FREE: &str = "hs  0000 004 000 00000000 000000 0-0\n";

#[test]
fn only_devices_of_dead_processes_are_abandoned() {
    let fake = FakeSysfs::new(FREE);
    let directory = fake.dir.path().join("attached");
    let files = || fs::read_dir(&directory).unwrap().count();

    // A relay ends with the process, so nothing needs to be written down.
    fake.backend.attach(unix_stream(), &entry(3)).unwrap();
    assert!(!directory.exists());

    let port = fake.backend.attach(tcp_stream(), &entry(3)).unwrap();
    assert_eq!(files(), 1);
    assert_eq!(records::take_abandoned(&directory).unwrap(), []);

    // Being killed releases the lock but leaves the file.
    let path = fs::read_dir(&directory).unwrap().next().unwrap().unwrap().path();
    let text = fs::read_to_string(&path).unwrap();
    fake.backend.detach(&port).unwrap();
    assert_eq!(files(), 0);
    fs::write(&path, &text).unwrap();
    let abandoned = records::take_abandoned(&directory).unwrap();
    assert_eq!((abandoned[0].port, abandoned[0].devid), (0, 0x0003_0002));
    assert_eq!(files(), 0);

    // From before a restart of the computer.
    fs::write(&path, "another-boot 0 1 2").unwrap();
    assert_eq!(records::take_abandoned(&directory).unwrap(), []);
    assert_eq!(files(), 0);
}

#[test]
fn abandoned_devices_are_detached_unless_the_port_was_reused() {
    let abandoned = Attached { port: 0, devid: 0x0003_0002, sockfd: 9 };
    for (line, detached) in [
        ("hs  0000 006 003 00030002 000009 1-1\n", "0"),
        ("hs  0000 006 003 00030002 000003 1-1\n", ""),
        ("hs  0000 006 003 00090009 000009 1-1\n", ""),
        (FREE, ""),
    ] {
        let fake = FakeSysfs::new(line);
        let directory = fake.dir.path().join("attached");
        let record = records::record(&directory, abandoned).unwrap();
        let path = fs::read_dir(&directory).unwrap().next().unwrap().unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        drop(record);
        fs::write(&path, text).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let start = Instant::now();
                while fake.get("detach").is_empty() && start.elapsed() < Duration::from_millis(200)
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                fake.set("status", &format!("{HEADER}{FREE}"));
            });
            fake.backend.detach_abandoned();
        });
        assert_eq!(fake.get("detach"), detached, "{line}");
    }
}
