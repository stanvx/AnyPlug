//! What the gamepad tells the host about itself, and the layout of its report.
//!
//! The usages are chosen for Linux, whose generic HID driver turns them into
//! the same axes and buttons as those of a wired Xbox controller, following
//! <https://docs.kernel.org/input/gamepad.html>. That is why some button
//! numbers are left out: 3, 6, 9 and 10 stand for buttons it does not have.

use super::input::{Buttons, GamepadState};

/// Vendor ID of <https://pid.codes>, and a product ID that it reserves for
/// tests. It must not be used for a released product: get an own one first.
pub const VENDOR_ID: u16 = 0x1209;
pub const PRODUCT_ID: u16 = 0x0001;
pub(super) const DEVICE_VERSION: u16 = 0x0100;

pub(super) const REPORT_SIZE: usize = 14;
pub(super) const ENDPOINT: u8 = 1;
const ENDPOINT_IN: u8 = 0x80 | ENDPOINT;
const NO_DIRECTION: u8 = 8;

#[rustfmt::skip]
pub(super) const REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01,             // Usage Page (Generic Desktop)
    0x09, 0x05,             // Usage (Game Pad)
    0xA1, 0x01,             // Collection (Application)
    0x05, 0x09,             //   Usage Page (Button)
    0x09, 1, 0x09, 2,       //   A, B
    0x09, 4, 0x09, 5,       //   X, Y
    0x09, 7, 0x09, 8,       //   shoulders
    0x09, 11, 0x09, 12,     //   select, start
    0x09, 13,               //   home
    0x09, 14, 0x09, 15,     //   sticks
    0x15, 0x00,             //   Logical Minimum (0)
    0x25, 0x01,             //   Logical Maximum (1)
    0x75, 0x01,             //   Report Size (1)
    0x95, 11,               //   Report Count (11)
    0x81, 0x02,             //   Input (Data, Variable, Absolute)
    0x95, 0x01,             //   Report Count (1)
    0x81, 0x03,             //   Input (Constant)
    0x05, 0x01,             //   Usage Page (Generic Desktop)
    0x09, 0x39,             //   Usage (Hat Switch)
    0x25, 0x07,             //   Logical Maximum (7)
    0x46, 0x3B, 0x01,       //   Physical Maximum (315)
    0x65, 0x14,             //   Unit (Degrees)
    0x75, 0x04,             //   Report Size (4)
    0x81, 0x42,             //   Input (Data, Variable, Absolute, Null State)
    0x45, 0x00,             //   Physical Maximum (0)
    0x65, 0x00,             //   Unit (None)
    0x09, 0x30, 0x09, 0x31, //   X, Y: left stick
    0x09, 0x33, 0x09, 0x34, //   Rx, Ry: right stick
    0x16, 0x00, 0x80,       //   Logical Minimum (-32768)
    0x26, 0xFF, 0x7F,       //   Logical Maximum (32767)
    0x75, 0x10,             //   Report Size (16)
    0x95, 0x04,             //   Report Count (4)
    0x81, 0x02,             //   Input (Data, Variable, Absolute)
    0x09, 0x32, 0x09, 0x35, //   Z, Rz: triggers
    0x15, 0x00,             //   Logical Minimum (0)
    0x26, 0xFF, 0x03,       //   Logical Maximum (1023)
    0x95, 0x02,             //   Report Count (2)
    0x81, 0x02,             //   Input (Data, Variable, Absolute)
    0xC0,                   // End Collection
];

const HID_DESCRIPTOR: [u8; 9] = [9, 0x21, 0x11, 0x01, 0, 1, 0x22, REPORT_DESCRIPTOR.len() as u8, 0];

#[rustfmt::skip]
const DEVICE_DESCRIPTOR: [u8; 18] = [
    18, 1,
    0x10, 0x01, // USB 1.1, so that nobody asks for a high-speed mode
    0, 0, 0,    // the class is that of the interface
    64,         // packet size of endpoint 0
    VENDOR_ID as u8, (VENDOR_ID >> 8) as u8,
    PRODUCT_ID as u8, (PRODUCT_ID >> 8) as u8,
    DEVICE_VERSION as u8, (DEVICE_VERSION >> 8) as u8,
    1, 2, 3,    // manufacturer, product, serial number
    1,          // configurations
];

fn configuration() -> Vec<u8> {
    #[rustfmt::skip]
    let head = [
        9, 2, 34, 0, 1, 1, 0, 0x80, 50,  // one interface, bus powered, 100 mA
        9, 4, 0, 0, 1, 3, 0, 0, 0,       // interface 0: HID, no boot protocol
    ];
    // Interrupt IN, 16 bytes, polled every millisecond.
    let endpoint = [7, 5, ENDPOINT_IN, 3, 16, 0, 1];
    [&head[..], &HID_DESCRIPTOR, &endpoint].concat()
}

fn string(text: &str) -> Vec<u8> {
    let units: Vec<u8> = text.encode_utf16().take(126).flat_map(u16::to_le_bytes).collect();
    [&[units.len() as u8 + 2, 3], units.as_slice()].concat()
}

/// Answer to GET_DESCRIPTOR, or nothing if there is no such descriptor.
pub(super) fn descriptor(kind: u8, index: u8, serial: &str) -> Option<Vec<u8>> {
    match (kind, index) {
        (1, 0) => Some(DEVICE_DESCRIPTOR.to_vec()),
        (2, 0) => Some(configuration()),
        (3, 0) => Some(vec![4, 3, 0x09, 0x04]), // US English
        (3, 1) => Some(string("AnyPlug")),
        (3, 2) => Some(string("AnyPlug Gamepad")),
        (3, 3) => Some(string(serial)),
        (0x21, 0) => Some(HID_DESCRIPTOR.to_vec()),
        (0x22, 0) => Some(REPORT_DESCRIPTOR.to_vec()),
        _ => None,
    }
}

/// Encode the only input report.
pub(super) fn report(state: &GamepadState) -> [u8; REPORT_SIZE] {
    let buttons = state.buttons.0 & 0x07FF | u16::from(direction(state.buttons)) << 12;
    let mut report = [0u8; REPORT_SIZE];
    let fields = [
        buttons,
        state.left_x as u16,
        state.left_y as u16,
        state.right_x as u16,
        state.right_y as u16,
        state.left_trigger.min(super::TRIGGER_MAX),
        state.right_trigger.min(super::TRIGGER_MAX),
    ];
    for (bytes, field) in report.chunks_exact_mut(2).zip(fields) {
        bytes.copy_from_slice(&field.to_le_bytes());
    }
    report
}

/// Hat switch value: clockwise from the top. Opposite directions cancel out.
fn direction(buttons: Buttons) -> u8 {
    let pressed = |button| i8::from(buttons.contains(button));
    let right = pressed(Buttons::RIGHT) - pressed(Buttons::LEFT);
    let down = pressed(Buttons::DOWN) - pressed(Buttons::UP);
    match (right, down) {
        (0, -1) => 0,
        (1, -1) => 1,
        (1, 0) => 2,
        (1, 1) => 3,
        (0, 1) => 4,
        (-1, 1) => 5,
        (-1, 0) => 6,
        (-1, -1) => 7,
        _ => NO_DIRECTION,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_in_the_descriptors_are_right() {
        let configuration = configuration();
        assert_eq!(usize::from(configuration[2]), configuration.len());
        let mut rest = configuration.as_slice();
        while !rest.is_empty() {
            rest = &rest[usize::from(rest[0])..];
        }
        assert_eq!(descriptor(3, 3, "ab"), Some(vec![6, 3, b'a', 0, b'b', 0]));
        assert_eq!(descriptor(6, 0, ""), None);
    }

    #[test]
    fn report_layout() {
        let state = GamepadState {
            buttons: Buttons::A | Buttons::RIGHT_STICK | Buttons::LEFT | Buttons::DOWN,
            left_x: -32768,
            left_y: 32767,
            right_x: 1,
            right_y: -1,
            left_trigger: 1023,
            right_trigger: 5000,
        };
        assert_eq!(
            report(&state),
            [0x01, 0x54, 0x00, 0x80, 0xFF, 0x7F, 0x01, 0x00, 0xFF, 0xFF, 0xFF, 0x03, 0xFF, 0x03]
        );
        let neutral =
            GamepadState { buttons: Buttons::LEFT | Buttons::RIGHT, ..Default::default() };
        assert_eq!(report(&neutral)[..2], [0x00, 0x80]);
    }
}
