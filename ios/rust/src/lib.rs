//! Sharing engine of the iOS app. The app uses it through the C functions in
//! `ffi`, which `include/anyplug.h` describes.

mod engine;
mod ffi;

pub use engine::{Engine, CONTROLLERS};
pub use ffi::*;
