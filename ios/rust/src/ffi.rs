//! The C interface. `include/anyplug.h` has the rules for callers.
//!
//! No panic crosses it: each function catches them and reports a failure. The
//! engine takes `&self` everywhere and guards its own state, so a handle can be
//! used by several threads.

use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::Arc;

use usbip_core::error::UsbIpResult;
use usbip_server::virtual_gamepad::{Buttons, GamepadState, TRIGGER_MAX};

use crate::engine::Engine;

/// Opaque to C.
pub struct AnyPlug(Engine);

pub type AnyPlugStatusChanged = Option<extern "C" fn(context: *mut c_void)>;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct AnyPlugState {
    pub buttons: u16,
    pub left_x: f32,
    pub left_y: f32,
    pub right_x: f32,
    pub right_y: f32,
    pub left_trigger: f32,
    pub right_trigger: f32,
}

/// Passed back to the app and never looked at here.
struct Context(*mut c_void);
// SAFETY: the pointer is only handed to the callback, and the header demands
// that the callback can run on any thread.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

impl Context {
    fn get(&self) -> *mut c_void {
        self.0
    }
}

/// Full scale is reached at 1 and at -1, and NaN is the center.
fn stick(value: f32) -> i16 {
    let value = value.clamp(-1.0, 1.0);
    (if value < 0.0 { value * 32768.0 } else { value * 32767.0 }).round() as i16
}

fn trigger(value: f32) -> u16 {
    (value.clamp(0.0, 1.0) * f32::from(TRIGGER_MAX)).round() as u16
}

impl From<AnyPlugState> for GamepadState {
    fn from(state: AnyPlugState) -> Self {
        Self {
            buttons: Buttons(state.buttons),
            left_x: stick(state.left_x),
            // Up is positive in GameController and negative in USB.
            left_y: stick(-state.left_y),
            right_x: stick(state.right_x),
            right_y: stick(-state.right_y),
            left_trigger: trigger(state.left_trigger),
            right_trigger: trigger(state.right_trigger),
        }
    }
}

fn to_c(text: String) -> *mut c_char {
    // A NUL inside cannot be expressed in C and has no place in these texts.
    CString::new(text.replace('\0', "")).map_or(std::ptr::null_mut(), CString::into_raw)
}

/// Run `f`; on failure store the reason in `error` and return nothing.
///
/// # Safety
/// `error` is null or valid for writing a pointer.
unsafe fn guard<T>(error: *mut *mut c_char, f: impl FnOnce() -> UsbIpResult<T>) -> Option<T> {
    let failure = match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(value)) => return Some(value),
        Ok(Err(e)) => e.kind().to_string(),
        Err(_) => "internal error".to_string(),
    };
    if !error.is_null() {
        // SAFETY: valid by the contract of this function.
        unsafe { error.write(to_c(failure)) };
    }
    None
}

/// Like [`guard`], for functions that cannot report a reason.
fn quietly<T>(f: impl FnOnce() -> UsbIpResult<T>) -> Option<T> {
    // SAFETY: null is allowed.
    unsafe { guard(std::ptr::null_mut(), f) }
}

/// # Safety
/// `text` is a NUL-terminated string that lives for `'a`.
unsafe fn text<'a>(text: *const c_char) -> UsbIpResult<&'a str> {
    if text.is_null() {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput).into());
    }
    // SAFETY: not null, the rest is the contract of this function.
    let text = unsafe { CStr::from_ptr(text) }.to_str();
    text.map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput).into())
}

/// # Safety
/// See `anyplug.h`: the strings are NUL-terminated, `error` is null or valid,
/// and `context` can be used by `changed` on any thread.
#[no_mangle]
pub unsafe extern "C" fn anyplug_open(
    state_directory: *const c_char,
    name: *const c_char,
    changed: AnyPlugStatusChanged,
    context: *mut c_void,
    error: *mut *mut c_char,
) -> *mut AnyPlug {
    // A program with a Rust `main` has this from the start, an app does not.
    // Otherwise writing to a connection that the computer closed would end it.
    #[cfg(unix)]
    // SAFETY: SIG_IGN is a valid disposition, and nothing here needs SIGPIPE.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let context = Context(context);
    let open = || {
        // SAFETY: by the contract of this function.
        let (directory, name) = unsafe { (text(state_directory)?, text(name)?) };
        let notify = move || {
            if let Some(changed) = changed {
                changed(context.get());
            }
        };
        Engine::new(Path::new(directory), name, Arc::new(notify))
    };
    // SAFETY: by the contract of this function.
    unsafe { guard(error, open) }
        .map_or(std::ptr::null_mut(), |engine| Box::into_raw(Box::new(AnyPlug(engine))))
}

/// # Safety
/// `handle` is null or came from [`anyplug_open`], and is not used any more.
#[no_mangle]
pub unsafe extern "C" fn anyplug_close(handle: *mut AnyPlug) {
    if !handle.is_null() {
        // SAFETY: created by Box::into_raw, and given up by the caller.
        let engine = unsafe { Box::from_raw(handle) };
        quietly(|| {
            drop(engine);
            Ok(())
        });
    }
}

/// # Safety
/// `handle` came from [`anyplug_open`]; `error` is null or valid.
#[no_mangle]
pub unsafe extern "C" fn anyplug_start(
    handle: &AnyPlug,
    port: u16,
    error: *mut *mut c_char,
) -> u16 {
    // SAFETY: by the contract of this function.
    unsafe { guard(error, || handle.0.start(port)) }.unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn anyplug_stop(handle: &AnyPlug) {
    quietly(|| {
        handle.0.stop();
        Ok(())
    });
}

#[no_mangle]
pub extern "C" fn anyplug_set_connected(handle: &AnyPlug, controller: u8, connected: bool) {
    quietly(|| {
        handle.0.set_connected(controller.into(), connected);
        Ok(())
    });
}

#[no_mangle]
pub extern "C" fn anyplug_set_state(handle: &AnyPlug, controller: u8, state: &AnyPlugState) {
    quietly(|| {
        handle.0.set_state(controller.into(), (*state).into());
        Ok(())
    });
}

/// # Safety
/// `handle` came from [`anyplug_open`]; `error` is null or valid.
#[no_mangle]
pub unsafe extern "C" fn anyplug_open_pairing(
    handle: &AnyPlug,
    minutes: u32,
    error: *mut *mut c_char,
) -> *mut c_char {
    // SAFETY: by the contract of this function.
    unsafe { guard(error, || handle.0.open_pairing(minutes)) }.map_or(std::ptr::null_mut(), to_c)
}

#[no_mangle]
pub extern "C" fn anyplug_close_pairing(handle: &AnyPlug) {
    quietly(|| handle.0.close_pairing());
}

/// # Safety
/// `handle` came from [`anyplug_open`], `fingerprint` is NUL-terminated, and
/// `error` is null or valid.
#[no_mangle]
pub unsafe extern "C" fn anyplug_forget(
    handle: &AnyPlug,
    fingerprint: *const c_char,
    error: *mut *mut c_char,
) -> bool {
    // SAFETY: by the contract of this function.
    unsafe { guard(error, || handle.0.forget(text(fingerprint)?)) }.is_some()
}

#[no_mangle]
pub extern "C" fn anyplug_status(handle: &AnyPlug) -> *mut c_char {
    quietly(|| handle.0.status()).map_or(std::ptr::null_mut(), to_c)
}

/// # Safety
/// `string` is null or was returned by this library, and is not used any more.
#[no_mangle]
pub unsafe extern "C" fn anyplug_string_free(string: *mut c_char) {
    if !string.is_null() {
        // SAFETY: created by CString::into_raw.
        drop(unsafe { CString::from_raw(string) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_are_converted() {
        let state = AnyPlugState {
            left_x: 1.0,
            left_y: 1.0,
            right_x: -7.0,
            right_y: f32::NAN,
            left_trigger: 0.5,
            right_trigger: 1.0,
            ..AnyPlugState::default()
        };
        let state = GamepadState::from(state);
        assert_eq!((state.left_x, state.left_y), (32767, -32768));
        assert_eq!((state.right_x, state.right_y), (-32768, 0));
        assert_eq!((state.left_trigger, state.right_trigger), (512, 1023));
    }
}
