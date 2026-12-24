//! The C interface, used the way the app uses it, with a real client.

use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyplug_ios::*;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use usbip_core::keyring::Identity;
use usbip_core::protocol::{encode_import_request, OpCommon, UsbIpDeviceEntry};
use usbip_core::secure::{client_pair, client_session, Mode, SecureReader, SecureWriter};
use usbip_core::urb::CmdSubmit;
use usbip_core::wire::{encode_submit, Reply, ReplyReader};
use usbip_core::Direction;

fn take(text: *mut c_char) -> String {
    assert!(!text.is_null());
    // SAFETY: returned by the library, and freed once.
    unsafe {
        let copy = CStr::from_ptr(text).to_str().unwrap().to_string();
        anyplug_string_free(text);
        copy
    }
}

extern "C" fn count(context: *mut c_void) {
    // SAFETY: the test passes a counter that outlives the handle.
    unsafe { &*context.cast::<AtomicUsize>() }.fetch_add(1, Ordering::SeqCst);
}

fn eventually(what: &str, condition: impl Fn() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(5), "never happened: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

type Session =
    (SecureReader<tokio::net::tcp::OwnedReadHalf>, SecureWriter<tokio::net::tcp::OwnedWriteHalf>);

async fn import(port: u16, identity: &Identity) -> Session {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let keys = client_session(&mut stream, identity, Mode::Encrypted, |_| Ok(())).await.unwrap();
    let (read, write) = stream.into_split();
    let (mut reader, mut writer) = keys.wrap(read, write);
    writer.write_all(&encode_import_request("1-1").unwrap()).await.unwrap();
    let mut reply = [0u8; OpCommon::SIZE + UsbIpDeviceEntry::SIZE];
    reader.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[4..8], [0; 4]);
    (reader, writer)
}

async fn poll((reader, writer): &mut Session, replies: &mut ReplyReader, seqnum: u32) -> Vec<u8> {
    let cmd = CmdSubmit {
        seqnum,
        devid: 0x0001_0001,
        direction: Direction::In,
        ep: 1,
        transfer_flags: 0,
        transfer_buffer_length: 16,
        start_frame: 0,
        number_of_packets: 0,
        interval: 1,
        setup: [0; 8],
    };
    replies.track_submit(&cmd);
    writer.write_all(&encode_submit(&cmd, &[], &[])).await.unwrap();
    match replies.read(reader).await.unwrap() {
        Some(Reply::Submit { data, .. }) => data,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_computer_pairs_and_receives_the_input() {
    let directory = tempfile::tempdir().unwrap();
    let path = CString::new(directory.path().join("keys").to_str().unwrap()).unwrap();
    let changes = AtomicUsize::new(0);
    let context = (&raw const changes).cast_mut().cast();
    // SAFETY: all pointers are valid, and `changes` outlives the handle.
    let raw =
        unsafe { anyplug_open(path.as_ptr(), c"phone".as_ptr(), Some(count), context, null_mut()) };
    // SAFETY: not freed before the end of the test.
    let handle = unsafe { raw.as_ref() }.unwrap();
    // SAFETY: the error may be null.
    let port = unsafe { anyplug_start(handle, 0, null_mut()) };
    assert_ne!(port, 0);
    // SAFETY: as above.
    assert_eq!(unsafe { anyplug_start(handle, 0, null_mut()) }, port, "it is already running");
    anyplug_set_connected(handle, 0, true);
    anyplug_set_connected(handle, 200, true);
    eventually("a status change", || changes.load(Ordering::SeqCst) > 0);

    let identity = Identity::generate().unwrap();
    // SAFETY: the error may be null.
    let code = take(unsafe { anyplug_open_pairing(handle, 5, null_mut()) });
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut replies = ReplyReader::new();
    let mut session = runtime.block_on(async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let code = code.parse().unwrap();
        let (_, name) = client_pair(&mut stream, &identity, &code, "desk").await.unwrap();
        assert_eq!(name, "phone");
        import(port, &identity).await
    });
    let fingerprint = identity.public().fingerprint();
    assert_eq!(
        take(anyplug_status(handle)),
        format!(
            r#"{{"sharing":true,"pairing":false,"computers":[{{"name":"desk","fingerprint":"{fingerprint}"}}],"controllers":[{{"controller":0,"fingerprint":"{fingerprint}"}}]}}"#
        )
    );

    assert_eq!(runtime.block_on(poll(&mut session, &mut replies, 1))[..2], [0x00, 0x80]);
    anyplug_set_state(handle, 0, &AnyPlugState { buttons: 1, left_y: 1.0, ..Default::default() });
    let report = runtime.block_on(poll(&mut session, &mut replies, 2));
    assert_eq!(report[..6], [0x01, 0x80, 0x00, 0x00, 0x00, 0x80]);

    // Off and on again, as when the app goes to the background and returns.
    anyplug_stop(handle);
    let after_stop = changes.load(Ordering::SeqCst);
    assert!(take(anyplug_status(handle)).starts_with(r#"{"sharing":false"#));
    // SAFETY: the error may be null.
    assert_eq!(unsafe { anyplug_start(handle, port, null_mut()) }, port);
    drop(session);
    let mut session = runtime.block_on(import(port, &identity));
    let mut replies = ReplyReader::new();
    assert_eq!(runtime.block_on(poll(&mut session, &mut replies, 1))[0], 0x01);
    eventually("a status change", || changes.load(Ordering::SeqCst) > after_stop);

    let fingerprint = CString::new(fingerprint).unwrap();
    // SAFETY: valid string, the error may be null.
    assert!(unsafe { anyplug_forget(handle, fingerprint.as_ptr(), null_mut()) });
    let ended = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), session.0.read_u8()).await
    });
    assert!(ended.expect("the session goes on").is_err());
    // SAFETY: the handle is not used after this.
    unsafe { anyplug_close(raw) };
}

#[test]
fn failures_are_explained() {
    let mut error = null_mut();
    // SAFETY: a null name is an error, not undefined behaviour.
    let handle = unsafe {
        anyplug_open(c"/dev/null/x".as_ptr(), c"phone".as_ptr(), None, null_mut(), &mut error)
    };
    assert!(handle.is_null());
    assert!(take(error).contains("/dev/null/x"));
}
