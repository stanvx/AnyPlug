pub mod api;
pub mod api_access;
pub mod bandwidth;
pub mod discovery;
pub mod exports;
mod fake_backend;
pub mod hotplug;
mod importer;
mod libusb_backend;
mod libusb_hotplug;
mod libusb_transfer;
// Free of macOS calls, so that its tests run everywhere.
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macos_capture;
pub mod metrics;
mod outbox;
pub mod pairing_cli;
pub mod server;
pub mod session;
pub mod usb;
pub mod usb_backend;

pub use api::AppState;
pub use bandwidth::BandwidthLimit;
pub use exports::ExportRegistry;
pub use fake_backend::{FakeBackend, FakeBus, FakeDevice};
pub use hotplug::{HotplugEvent, HotplugMonitor, HotplugPoll, HotplugSource};
pub use libusb_backend::LibusbBackend;
pub use outbox::WireSink;
pub use server::{Server, ServerConfig};
pub use usb::UsbDeviceManager;
pub use usb_backend::{UsbBackend, UsbSession};
