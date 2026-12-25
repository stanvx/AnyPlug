//! USB/IP server.
//!
//! The feature `desktop`, on by default, adds libusb, the REST API, mDNS and
//! the command line. Without it only [`Server::with_backend`] is left, for
//! devices that do not come from the operating system.

#[cfg(feature = "desktop")]
pub mod api;
#[cfg(feature = "desktop")]
pub mod api_access;
pub mod bandwidth;
#[cfg(feature = "desktop")]
pub mod discovery;
pub mod exports;
mod fake_backend;
pub mod hotplug;
#[cfg(feature = "desktop")]
mod importer;
#[cfg(feature = "desktop")]
mod libusb_backend;
#[cfg(feature = "desktop")]
mod libusb_hotplug;
#[cfg(feature = "desktop")]
mod libusb_transfer;
// Free of macOS calls, so that its tests run everywhere.
#[cfg(all(feature = "desktop", any(target_os = "macos", test)))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macos_capture;
pub mod metrics;
mod outbox;
#[cfg(feature = "desktop")]
pub mod pairing_cli;
mod pending;
pub mod server;
pub mod session;
pub mod usb;
pub mod usb_backend;
pub mod virtual_gamepad;

#[cfg(feature = "desktop")]
pub use api::AppState;
pub use bandwidth::BandwidthLimit;
pub use exports::ExportRegistry;
pub use fake_backend::{FakeBackend, FakeBus, FakeDevice};
pub use hotplug::{HotplugEvent, HotplugMonitor, HotplugPoll, HotplugSource};
#[cfg(feature = "desktop")]
pub use libusb_backend::LibusbBackend;
pub use outbox::WireSink;
pub use server::{Server, ServerConfig};
pub use usb::UsbDeviceManager;
pub use usb_backend::{UsbBackend, UsbSession};
