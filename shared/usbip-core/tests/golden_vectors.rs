//! Golden byte vectors for every message, written out by hand from
//! `Documentation/usb/usbip_protocol.rst`. The URB examples reuse the captures
//! printed at the end of that document.

use usbip_core::protocol::*;
use usbip_core::urb::*;
use usbip_core::wire::{
    encode_ret_submit, encode_submit, read_command, Command, Reply, ReplyReader,
};
use usbip_core::{Direction, UsbSpeed};
use zerocopy::{FromBytes, IntoBytes};

/// Turn `00000001 00000d05 ...` into bytes.
fn hex(text: &str) -> Vec<u8> {
    let digits: String = text.split_whitespace().collect();
    assert_eq!(digits.len() % 2, 0);
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).unwrap())
        .collect()
}

fn header(text: &str) -> [u8; URB_HEADER_SIZE] {
    hex(text).try_into().expect("48-byte header")
}

fn entry() -> UsbIpDeviceEntry {
    let mut entry = UsbIpDeviceEntry::read_from_bytes(&[0u8; UsbIpDeviceEntry::SIZE]).unwrap();
    entry.set_path("/sys/devices/pci0000:00/usb3/3-2");
    entry.set_busid("3-2");
    entry.busnum = U32BE::new(3);
    entry.devnum = U32BE::new(15);
    entry.speed = U32BE::new(UsbSpeed::High as u32);
    entry.id_vendor = U16BE::new(0x046d);
    entry.id_product = U16BE::new(0xc261);
    entry.bcd_device = U16BE::new(0x9601);
    entry.b_device_class = 0xef;
    entry.b_device_sub_class = 0x02;
    entry.b_device_protocol = 0x01;
    entry.b_configuration_value = 1;
    entry.b_num_configurations = 1;
    entry.b_num_interfaces = 2;
    entry
}

fn entry_bytes() -> Vec<u8> {
    let mut bytes = b"/sys/devices/pci0000:00/usb3/3-2".to_vec();
    bytes.resize(256, 0);
    bytes.extend_from_slice(b"3-2");
    bytes.resize(288, 0);
    bytes.extend(hex("00000003 0000000f 00000003 046d c261 9601 ef 02 01 01 01 02"));
    assert_eq!(bytes.len(), 312);
    bytes
}

// ─── Operation phase ─────────────────────────────────────────────

#[test]
fn op_req_devlist() {
    assert_eq!(OpCommon::new(OP_REQ_DEVLIST).as_bytes(), hex("0111 8005 00000000"));
}

#[test]
fn op_rep_devlist_has_interface_records() {
    let device = ExportedDevice {
        entry: entry(),
        interfaces: vec![UsbIpInterface::new(3, 1, 2), UsbIpInterface::new(3, 0, 0)],
    };
    let expected =
        [hex("0111 0005 00000000 00000001"), entry_bytes(), hex("03 01 02 00  03 00 00 00")]
            .concat();
    assert_eq!(encode_devlist_reply(&[device]), expected);
    assert_eq!(encode_devlist_reply(&[]), hex("0111 0005 00000000 00000000"));
}

#[test]
fn op_req_import() {
    let mut expected = hex("0111 8003 00000000");
    expected.extend_from_slice(b"3-2");
    expected.resize(40, 0);
    assert_eq!(encode_import_request("3-2").unwrap(), expected);

    assert!(encode_import_request("").is_err());
    assert!(encode_import_request(&"9".repeat(32)).is_err());
    assert!(encode_import_request(&"9".repeat(31)).is_ok());
}

#[test]
fn op_rep_import_is_header_and_record_only() {
    let expected = [hex("0111 0003 00000000"), entry_bytes()].concat();
    assert_eq!(expected.len(), 320);
    assert_eq!(encode_import_reply(&entry()), expected);
    assert_eq!(entry().devid(), 0x0003_000f);
}

#[test]
fn op_rep_import_failure_is_header_only() {
    assert_eq!(
        OpCommon::with_status(OP_REP_IMPORT, STATUS_ST_DEV_BUSY).as_bytes(),
        hex("0111 0003 00000002")
    );
    assert_eq!(
        OpCommon::with_status(OP_REP_IMPORT, STATUS_ST_NODEV).as_bytes(),
        hex("0111 0003 00000004")
    );
}

// ─── URB phase ───────────────────────────────────────────────────

/// "CmdIntrIN" from the kernel documentation.
const CMD_INTR_IN: &str = "00000001 00000d05 0001000f 00000001 00000001 00000200 00000040 \
                           ffffffff 00000000 00000004 00000000 00000000";
/// "RetIntrOut" from the kernel documentation.
const RET_INTR_OUT: &str = "00000003 00000d06 00000000 00000000 00000000 00000000 00000040 \
                            ffffffff 00000000 00000000 00000000 00000000";

fn intr_in() -> CmdSubmit {
    CmdSubmit {
        seqnum: 0xd05,
        devid: 0x0001_000f,
        direction: Direction::In,
        ep: 1,
        transfer_flags: URB_DIR_IN,
        transfer_buffer_length: 0x40,
        start_frame: -1,
        number_of_packets: 0,
        interval: 4,
        setup: [0; 8],
    }
}

fn check(parsed: UrbHeader, golden: &str) {
    let bytes = header(golden);
    assert_eq!(UrbHeader::parse(&bytes).unwrap(), parsed);
    assert_eq!(parsed.to_bytes(), bytes);
}

#[test]
fn cmd_submit_interrupt_in() {
    check(UrbHeader::CmdSubmit(intr_in()), CMD_INTR_IN);
    assert_eq!(intr_in().ep_address(), 0x81);
}

#[test]
fn cmd_submit_control_in_carries_setup() {
    // GET_DESCRIPTOR(device), 18 bytes; the setup packet stays little-endian.
    let cmd = CmdSubmit {
        seqnum: 1,
        devid: 0x0003_0002,
        ep: 0,
        transfer_buffer_length: 18,
        start_frame: 0,
        number_of_packets: -1,
        interval: 0,
        setup: [0x80, 6, 0, 1, 0, 0, 18, 0],
        ..intr_in()
    };
    check(
        UrbHeader::CmdSubmit(cmd),
        "00000001 00000001 00030002 00000001 00000000 00000200 00000012 \
         00000000 ffffffff 00000000 80060001 00001200",
    );
}

#[test]
fn cmd_unlink() {
    let cmd = CmdUnlink {
        seqnum: 0xd07,
        devid: 0x0001_000f,
        direction: Direction::In,
        ep: 1,
        unlink_seqnum: 0xd05,
    };
    check(
        UrbHeader::CmdUnlink(cmd),
        "00000002 00000d07 0001000f 00000001 00000001 00000d05 00000000 \
         00000000 00000000 00000000 00000000 00000000",
    );
}

#[test]
fn ret_submit() {
    let ret = RetSubmit {
        seqnum: 0xd06,
        status: 0,
        actual_length: 0x40,
        start_frame: -1,
        number_of_packets: 0,
        error_count: 0,
    };
    check(UrbHeader::RetSubmit(ret), RET_INTR_OUT);
    let stalled = RetSubmit {
        seqnum: 2,
        status: EPIPE,
        actual_length: 0,
        start_frame: 0,
        number_of_packets: 0,
        error_count: 0,
    };
    check(
        UrbHeader::RetSubmit(stalled),
        "00000003 00000002 00000000 00000000 00000000 ffffffe0 00000000 \
         00000000 00000000 00000000 00000000 00000000",
    );
}

#[test]
fn ret_unlink() {
    check(
        UrbHeader::RetUnlink(RetUnlink { seqnum: 0xd07, status: ECONNRESET }),
        "00000004 00000d07 00000000 00000000 00000000 ffffff98 00000000 \
         00000000 00000000 00000000 00000000 00000000",
    );
}

#[test]
fn iso_packet_descriptor() {
    let packet = IsoPacket { offset: 0xc0, length: 0xc0, actual_length: 0x80, status: EOVERFLOW };
    let bytes = hex("000000c0 000000c0 00000080 ffffffb5");
    assert_eq!(packet.to_bytes().as_slice(), bytes);
    assert_eq!(IsoPacket::parse(&bytes.try_into().unwrap()), packet);
}

#[tokio::test]
async fn iso_out_is_header_then_data_then_descriptors() {
    let cmd = CmdSubmit {
        seqnum: 9,
        direction: Direction::Out,
        ep: 2,
        transfer_flags: URB_ISO_ASAP,
        transfer_buffer_length: 6,
        start_frame: 0,
        number_of_packets: 2,
        interval: 1,
        ..intr_in()
    };
    let iso = vec![
        IsoPacket { offset: 0, length: 4, actual_length: 0, status: 0 },
        IsoPacket { offset: 4, length: 2, actual_length: 0, status: 0 },
    ];
    let bytes = hex("00000001 00000009 0001000f 00000000 00000002 00000002 00000006 \
                     00000000 00000002 00000001 00000000 00000000 \
                     aabbccddeeff \
                     00000000 00000004 00000000 00000000 \
                     00000004 00000002 00000000 00000000");
    let data = hex("aabbccddeeff");
    assert_eq!(encode_submit(&cmd, &data, &iso), bytes);
    let got = read_command(&mut bytes.as_slice()).await.unwrap().unwrap();
    assert_eq!(got, Command::Submit { cmd, data, iso });
}

// ─── Framing ─────────────────────────────────────────────────────

#[tokio::test]
async fn reply_reader_frames_by_tracked_direction() {
    // The same actual_length means 64 bytes follow for IN and none for OUT.
    let cmd_in = intr_in();
    let cmd_out = CmdSubmit { seqnum: 0xd06, direction: Direction::Out, ..intr_in() };
    let ret_in = RetSubmit {
        seqnum: 0xd05,
        status: 0,
        actual_length: 0x40,
        start_frame: -1,
        number_of_packets: 0,
        error_count: 0,
    };
    let payload = vec![0x5a; 0x40];
    let stream = [hex(RET_INTR_OUT), encode_ret_submit(&ret_in, &payload, &[])].concat();

    let mut reader = ReplyReader::new();
    reader.track_submit(&cmd_in);
    reader.track_submit(&cmd_out);
    let mut stream = stream.as_slice();
    match reader.read(&mut stream).await.unwrap().unwrap() {
        Reply::Submit { ret, data, .. } => {
            assert_eq!((ret.seqnum, ret.actual_length, data.len()), (0xd06, 0x40, 0));
        },
        other => panic!("unexpected {other:?}"),
    }
    match reader.read(&mut stream).await.unwrap().unwrap() {
        Reply::Submit { ret, data, .. } => assert_eq!((ret, data), (ret_in, payload)),
        other => panic!("unexpected {other:?}"),
    }
    assert!(reader.read(&mut stream).await.unwrap().is_none());
}

#[test]
fn hostile_headers_are_rejected() {
    let with_word = |index: usize, value: u32| {
        let mut bytes = header(CMD_INTR_IN);
        bytes[index * 4..index * 4 + 4].copy_from_slice(&value.to_be_bytes());
        UrbHeader::parse(&bytes)
    };
    assert!(with_word(0, 0x0111_8005).is_err(), "unknown command");
    assert!(with_word(3, 2).is_err(), "direction");
    assert!(with_word(4, 0x81).is_err(), "endpoint with direction bit");
    assert!(with_word(6, MAX_TRANSFER_SIZE as u32 + 1).is_err(), "oversize");
    assert!(with_word(6, u32::MAX).is_err(), "negative length");
    assert!(with_word(8, MAX_ISO_PACKETS as u32 + 1).is_err(), "too many packets");
    assert!(with_word(8, 0x8000_0000).is_err(), "negative packet count");
    assert!(with_word(6, MAX_TRANSFER_SIZE as u32).is_ok());
}

#[tokio::test]
async fn truncated_messages_error_instead_of_ending_cleanly() {
    let bytes = header(CMD_INTR_IN);
    assert!(read_command(&mut &bytes[..0]).await.unwrap().is_none());
    assert!(read_command(&mut &bytes[..20]).await.is_err());
    let cmd = CmdSubmit { direction: Direction::Out, ..intr_in() };
    let out = encode_submit(&cmd, &[1, 2, 3], &[]);
    assert!(read_command(&mut out.as_slice()).await.is_err());
}

#[test]
fn speed_uses_kernel_numbering() {
    use UsbSpeed::*;
    let expected = [(Low, 1), (Full, 2), (High, 3), (Super, 5), (SuperPlus, 6)];
    for (speed, wire) in expected {
        assert_eq!(speed as u32, wire);
        assert_eq!(UsbSpeed::from_u32(wire), speed);
    }
}
