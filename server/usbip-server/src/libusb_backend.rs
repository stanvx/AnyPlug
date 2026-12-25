//! USB backend using libusb: enumeration, claiming, and URB translation.
//!
//! Transfers themselves are in [`crate::libusb_transfer`]; nothing here is
//! unsafe.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use rusb::constants::{
    LIBUSB_TRANSFER_CANCELLED, LIBUSB_TRANSFER_COMPLETED, LIBUSB_TRANSFER_NO_DEVICE,
    LIBUSB_TRANSFER_OVERFLOW, LIBUSB_TRANSFER_STALL, LIBUSB_TRANSFER_TIMED_OUT,
};
use rusb::{ConfigDescriptor, Context, Device, DeviceHandle, Speed, TransferType, UsbContext};
use tracing::{debug, info, warn};

use usbip_core::error::{usb_error_to_urb_status, ErrorKind, UsbIpError, UsbIpResult};
use usbip_core::protocol::{ExportedDevice, UsbIpDeviceEntry, UsbIpInterface, U16BE, U32BE};
use usbip_core::urb::{
    CmdSubmit, IsoPacket, ECONNRESET, EINVAL, ENODEV, ENOENT, EOVERFLOW, EPIPE, EPROTO, EREMOTEIO,
    ESHUTDOWN, ETIMEDOUT, URB_SHORT_NOT_OK, URB_ZERO_PACKET,
};
use usbip_core::UsbSpeed;

use crate::hotplug::HotplugSource;
use crate::libusb_transfer::{
    raw_device_descriptor, AsyncHandle, EventLoop, TransferRequest, TransferResult,
};
use crate::usb_backend::{
    device_not_found, map_usb_err, usb_error_code, Completion, Urb, UrbCompletion, UsbBackend,
    UsbSession,
};

const CLASS_HUB: u8 = 0x09;
const SETUP_SIZE: usize = 8;

/// Default backend using libusb.
pub struct LibusbBackend {
    context: Context,
    events: Arc<EventLoop>,
}

impl LibusbBackend {
    pub fn new() -> UsbIpResult<Self> {
        let context = Context::new().map_err(|e| {
            warn!("libusb does not start: {e}");
            UsbIpError::from(ErrorKind::NotSupported(
                "cannot access the USB ports of this computer. A virtual machine or container needs \
                 them passed through, such as /dev/bus/usb"
                    .into(),
            ))
        })?;
        let events = Arc::new(EventLoop::spawn(context.clone())?);
        #[cfg(target_os = "linux")]
        if !crate::usb_backend::is_root() {
            warn!("not running as root: devices are listed, but most cannot be shared");
        }
        #[cfg(target_os = "macos")]
        if !crate::usb_backend::is_root() {
            warn!(
                "not running as root: only devices without a macOS driver can be shared, \
                 which excludes keyboards, mice, game controllers and disks"
            );
        }
        Ok(Self { context, events })
    }

    fn try_open(&self, busid: &str) -> UsbIpResult<Arc<dyn UsbSession>> {
        let device = self
            .context
            .devices()
            .map_err(map_usb_err)?
            .iter()
            .find(|d| busid_of(d) == busid)
            .ok_or_else(|| device_not_found(busid))?;
        let handle = device.open().map_err(map_usb_err)?;
        Ok(Arc::new(LibusbSession::new(busid, handle, self.events.clone())?))
    }
}

impl UsbBackend for LibusbBackend {
    fn list_devices(&self) -> Vec<ExportedDevice> {
        match self.context.devices() {
            Ok(devices) => devices.iter().filter_map(|d| describe(&d)).collect(),
            Err(e) => {
                warn!("Failed to enumerate USB devices: {e}");
                Vec::new()
            },
        }
    }

    fn open(&self, busid: &str) -> UsbIpResult<Arc<dyn UsbSession>> {
        #[cfg(target_os = "macos")]
        return crate::macos_capture::open_with_retry(|| self.try_open(busid));
        #[cfg(not(target_os = "macos"))]
        self.try_open(busid)
    }

    fn hotplug_source(&self) -> Option<Box<dyn HotplugSource>> {
        Some(crate::libusb_hotplug::source(&self.context, self.events.clone()))
    }
}

// ─── Enumeration ─────────────────────────────────────────────────

/// Bus ID as used by the kernel: `bus-port.port...`.
///
/// This names the socket rather than the device, so it survives a replug. When
/// libusb does not know the topology the device address is used instead.
pub(crate) fn busid_of(device: &Device<Context>) -> String {
    format_busid(device.bus_number(), &device.port_numbers().unwrap_or_default(), device.address())
}

fn format_busid(bus: u8, ports: &[u8], address: u8) -> String {
    if ports.is_empty() {
        return format!("{bus}-{address}");
    }
    let ports: Vec<String> = ports.iter().map(u8::to_string).collect();
    format!("{bus}-{}", ports.join("."))
}

/// Kernel speed number. libusb numbers SuperSpeed differently.
fn kernel_speed(speed: Speed) -> UsbSpeed {
    match speed {
        Speed::Low => UsbSpeed::Low,
        Speed::Full => UsbSpeed::Full,
        Speed::High => UsbSpeed::High,
        Speed::Super => UsbSpeed::Super,
        Speed::SuperPlus => UsbSpeed::SuperPlus,
        _ => UsbSpeed::Unknown,
    }
}

/// Describe an exportable device, or `None` for hubs and for devices that this
/// machine itself imported over USB/IP.
fn describe(device: &Device<Context>) -> Option<ExportedDevice> {
    let desc = raw_device_descriptor(device).ok()?;
    if desc.bDeviceClass == CLASS_HUB {
        return None;
    }
    let busid = busid_of(device);
    let link = format!("/sys/bus/usb/devices/{busid}");
    let path = std::fs::canonicalize(&link)
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok())
        .unwrap_or(link);
    if path.contains("/vhci_hcd") {
        return None;
    }

    let config = device.active_config_descriptor().ok();
    let interfaces: Vec<UsbIpInterface> = config
        .iter()
        .flat_map(ConfigDescriptor::interfaces)
        .filter_map(|i| i.descriptors().next())
        .map(|d| UsbIpInterface::new(d.class_code(), d.sub_class_code(), d.protocol_code()))
        .collect();

    let mut entry = UsbIpDeviceEntry {
        path: [0; 256],
        busid: [0; 32],
        busnum: U32BE::new(device.bus_number().into()),
        devnum: U32BE::new(device.address().into()),
        speed: U32BE::new(kernel_speed(device.speed()) as u32),
        id_vendor: U16BE::new(desc.idVendor),
        id_product: U16BE::new(desc.idProduct),
        bcd_device: U16BE::new(desc.bcdDevice),
        b_device_class: desc.bDeviceClass,
        b_device_sub_class: desc.bDeviceSubClass,
        b_device_protocol: desc.bDeviceProtocol,
        b_configuration_value: config.as_ref().map_or(0, ConfigDescriptor::number),
        b_num_configurations: desc.bNumConfigurations,
        b_num_interfaces: interfaces.len() as u8,
    };
    entry.set_busid(&busid);
    entry.set_path(&path);
    Some(ExportedDevice { entry, interfaces })
}

// ─── Claiming and configuration ──────────────────────────────────

/// What is claimed and which endpoints exist, tracked across configuration and
/// alternate setting changes made by the remote host.
#[derive(Default)]
struct Layout {
    /// Configuration that was active before the import.
    original_config: u8,
    config: u8,
    claimed: Vec<u8>,
    /// Interfaces whose kernel driver we detached and must reattach.
    detached: BTreeSet<u8>,
    /// Current alternate setting per interface, where not zero.
    alt_settings: HashMap<u8, u8>,
    /// Transfer type per endpoint address in the current settings.
    endpoints: HashMap<u8, TransferType>,
    released: bool,
}

impl Layout {
    fn claim(handle: &DeviceHandle<Context>) -> rusb::Result<Self> {
        let config = handle.active_configuration().unwrap_or(0);
        let mut layout = Self { original_config: config, config, ..Self::default() };
        if let Err(e) = layout.claim_interfaces(handle) {
            layout.release(handle);
            return Err(e);
        }
        Ok(layout)
    }

    /// Claim every interface of the active configuration, detaching drivers.
    fn claim_interfaces(&mut self, handle: &DeviceHandle<Context>) -> rusb::Result<()> {
        self.alt_settings.clear();
        let config = match handle.device().active_config_descriptor() {
            Ok(config) => config,
            // An unconfigured device has nothing to claim.
            Err(rusb::Error::NotFound) => {
                self.endpoints.clear();
                return Ok(());
            },
            Err(e) => return Err(e),
        };
        let numbers: Vec<u8> = config.interfaces().map(|i| i.number()).collect();
        self.claim_each(handle, &numbers)?;
        self.refresh_endpoints(&config);
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    fn claim_each(&mut self, handle: &DeviceHandle<Context>, numbers: &[u8]) -> rusb::Result<()> {
        for &number in numbers {
            if matches!(handle.kernel_driver_active(number), Ok(true)) {
                handle.detach_kernel_driver(number)?;
                self.detached.insert(number);
            }
            handle.claim_interface(number)?;
            self.claimed.push(number);
        }
        Ok(())
    }

    /// macOS detaches the drivers of all interfaces at once, and wants them
    /// reattached once.
    #[cfg(target_os = "macos")]
    fn claim_each(&mut self, handle: &DeviceHandle<Context>, numbers: &[u8]) -> rusb::Result<()> {
        let mut captured = !self.detached.is_empty();
        let result = crate::macos_capture::claim_all(handle, numbers, &mut captured);
        if captured && self.detached.is_empty() {
            self.detached.insert(0);
        }
        result?;
        self.claimed.extend_from_slice(numbers);
        Ok(())
    }

    fn refresh_endpoints(&mut self, config: &ConfigDescriptor) {
        self.endpoints.clear();
        for descriptor in config.interfaces().flat_map(|i| i.descriptors()) {
            let current = self.alt_settings.get(&descriptor.interface_number()).copied();
            if descriptor.setting_number() == current.unwrap_or(0) {
                for ep in descriptor.endpoint_descriptors() {
                    self.endpoints.insert(ep.address(), ep.transfer_type());
                }
            }
        }
    }

    fn release_interfaces(&mut self, handle: &DeviceHandle<Context>) {
        for number in self.claimed.drain(..) {
            if let Err(e) = handle.release_interface(number) {
                debug!(interface = number, "release failed: {e}");
            }
        }
    }

    /// Undo everything: configuration, claims, detached drivers.
    fn release(&mut self, handle: &DeviceHandle<Context>) {
        if std::mem::replace(&mut self.released, true) {
            return;
        }
        self.release_interfaces(handle);
        if self.config != self.original_config && self.original_config != 0 {
            // Selecting a configuration also makes the kernel probe drivers.
            if let Err(e) = handle.set_active_configuration(self.original_config) {
                debug!("restoring configuration failed: {e}");
            }
        }
        for number in std::mem::take(&mut self.detached) {
            if let Err(e) = handle.attach_kernel_driver(number) {
                debug!(interface = number, "reattaching kernel driver failed: {e}");
            }
        }
    }

    fn set_configuration(&mut self, handle: &DeviceHandle<Context>, value: u8) -> rusb::Result<()> {
        if value == self.config && value != 0 {
            // Every importing host selects the configuration that is already
            // active. Some devices misbehave when it is selected twice, so
            // only do the visible part: return to alternate setting zero.
            for number in self.alt_settings.keys().copied().collect::<Vec<_>>() {
                handle.set_alternate_setting(number, 0)?;
                self.alt_settings.remove(&number);
            }
            if let Ok(config) = handle.device().active_config_descriptor() {
                self.refresh_endpoints(&config);
            }
            return Ok(());
        }
        self.release_interfaces(handle);
        let result =
            if value == 0 { handle.unconfigure() } else { handle.set_active_configuration(value) };
        if result.is_ok() {
            self.config = value;
        }
        // Reclaim whatever is active now, also after a failure.
        self.claim_interfaces(handle).and(result)
    }

    fn set_interface(
        &mut self,
        handle: &DeviceHandle<Context>,
        interface: u8,
        alternate: u8,
    ) -> rusb::Result<()> {
        handle.set_alternate_setting(interface, alternate)?;
        if alternate == 0 {
            self.alt_settings.remove(&interface);
        } else {
            self.alt_settings.insert(interface, alternate);
        }
        self.refresh_endpoints(&handle.device().active_config_descriptor()?);
        Ok(())
    }
}

#[cfg(target_os = "macos")]
impl crate::macos_capture::Capturable for DeviceHandle<Context> {
    fn driver_active(&self, interface: u8) -> rusb::Result<bool> {
        self.kernel_driver_active(interface)
    }
    fn capture(&self) -> rusb::Result<()> {
        // libusb ignores the interface number here.
        self.detach_kernel_driver(0)
    }
    fn claim(&self, interface: u8) -> rusb::Result<()> {
        self.claim_interface(interface)
    }
    fn release(&self, interface: u8) {
        let _ = self.release_interface(interface);
    }
}

/// The error for a device that could not be claimed.
fn claim_error(e: rusb::Error, busid: &str) -> UsbIpError {
    let error = UsbIpError::from(usb_error_code(e)).with_context("busid", busid);
    #[cfg(target_os = "macos")]
    if let Some(hint) = crate::macos_capture::hint(e, crate::usb_backend::is_root()) {
        return error.with_context("hint", hint);
    }
    error
}

/// Control requests that change host-side state. Sending them as ordinary
/// transfers would leave the local kernel and libusb out of step with the
/// device, so the matching libusb call is used instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StateRequest {
    SetAddress,
    SetConfiguration(u8),
    SetInterface { interface: u8, alternate: u8 },
    ClearHalt(u8),
}

impl StateRequest {
    fn from_setup(setup: &[u8; SETUP_SIZE]) -> Option<Self> {
        let [request_type, request, value, _, index, ..] = *setup;
        match (request_type, request) {
            (0x00, 0x05) => Some(Self::SetAddress),
            (0x00, 0x09) => Some(Self::SetConfiguration(value)),
            (0x01, 0x0B) => Some(Self::SetInterface { interface: index, alternate: value }),
            // CLEAR_FEATURE(ENDPOINT_HALT); endpoint zero has no toggle.
            (0x02, 0x01) if value == 0 && index & 0x0F != 0 => Some(Self::ClearHalt(index)),
            _ => None,
        }
    }
}

// ─── Session ─────────────────────────────────────────────────────

struct OpenDevice {
    io: AsyncHandle,
    layout: Mutex<Layout>,
}

impl OpenDevice {
    fn layout(&self) -> MutexGuard<'_, Layout> {
        self.layout.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn apply(&self, request: StateRequest) -> i32 {
        let handle = self.io.handle();
        let result = match request {
            // The importing kernel answers this itself; changing the address
            // behind the local kernel's back would lose the device.
            StateRequest::SetAddress => Ok(()),
            StateRequest::SetConfiguration(value) => self.layout().set_configuration(handle, value),
            StateRequest::SetInterface { interface, alternate } => {
                self.layout().set_interface(handle, interface, alternate)
            },
            StateRequest::ClearHalt(endpoint) => handle.clear_halt(endpoint),
        };
        match result {
            Ok(()) => 0,
            Err(e) => {
                debug!(?request, "failed: {e}");
                urb_status(e)
            },
        }
    }
}

impl Drop for OpenDevice {
    fn drop(&mut self) {
        // Transfers must be gone before interfaces are released.
        self.io.shutdown();
        let layout = self.layout.get_mut().unwrap_or_else(PoisonError::into_inner);
        layout.release(self.io.handle());
    }
}

type StateJob = (StateRequest, Completion);

struct LibusbSession {
    busid: String,
    device: Arc<OpenDevice>,
    /// Set by `close`, so that requests still queued are not carried out.
    closing: Arc<AtomicBool>,
    /// Queue for [`StateRequest`]s, which block. Closed on `close`.
    jobs: Mutex<Option<mpsc::Sender<StateJob>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl LibusbSession {
    fn new(
        busid: &str,
        handle: DeviceHandle<Context>,
        events: Arc<EventLoop>,
    ) -> UsbIpResult<Self> {
        let layout = Layout::claim(&handle).map_err(|e| claim_error(e, busid))?;
        let device = Arc::new(OpenDevice {
            io: AsyncHandle::new(handle, events),
            layout: Mutex::new(layout),
        });
        let (jobs, queue) = mpsc::channel::<StateJob>();
        let worker_device = device.clone();
        let closing = Arc::new(AtomicBool::new(false));
        let worker_closing = closing.clone();
        let worker = std::thread::Builder::new().name("usb-config".into()).spawn(move || {
            for (request, done) in queue {
                let closing = worker_closing.load(Ordering::Acquire);
                let status = if closing { ESHUTDOWN } else { worker_device.apply(request) };
                done.complete(UrbCompletion::error(status));
            }
        })?;
        info!(%busid, "claimed device");
        Ok(Self {
            busid: busid.into(),
            device,
            closing,
            jobs: Mutex::new(Some(jobs)),
            worker: Mutex::new(Some(worker)),
        })
    }
}

impl UsbSession for LibusbSession {
    fn submit(&self, urb: Urb, done: Completion) {
        if urb.cmd.ep == 0 {
            if let Some(request) = StateRequest::from_setup(&urb.cmd.setup) {
                let jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
                match jobs.as_ref() {
                    // If the worker is gone the dropped completion reports it.
                    Some(jobs) => drop(jobs.send((request, done))),
                    None => done.complete(UrbCompletion::error(ESHUTDOWN)),
                }
                return;
            }
        }
        let kind = if urb.cmd.ep == 0 {
            Some(TransferType::Control)
        } else {
            self.device.layout().endpoints.get(&urb.cmd.ep_address()).copied()
        };
        let Urb { cmd, data, iso } = urb;
        match kind.ok_or(ENOENT).and_then(|kind| build_transfer(&cmd, data, &iso, kind)) {
            Ok(request) => self.device.io.submit(request, move |result| {
                done.complete(match result {
                    Ok(result) => finish_transfer(&cmd, iso, result),
                    Err(e) => UrbCompletion::error(urb_status(e)),
                });
            }),
            Err(status) => done.complete(UrbCompletion::error(status)),
        }
    }

    fn cancel(&self, seqnum: u32) {
        self.device.io.cancel(seqnum);
    }

    fn close(&self) {
        let jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner).take();
        if jobs.is_none() {
            return;
        }
        self.closing.store(true, Ordering::Release);
        drop(jobs);
        self.device.io.shutdown();
        if let Some(worker) = self.worker.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = worker.join();
        }
        self.device.layout().release(self.device.io.handle());
        info!(busid = %self.busid, "released device");
    }
}

impl Drop for LibusbSession {
    fn drop(&mut self) {
        self.close();
    }
}

// ─── URB translation ─────────────────────────────────────────────

/// Translate a URB into a libusb transfer, or an errno if it is malformed.
fn build_transfer(
    cmd: &CmdSubmit,
    data: Vec<u8>,
    iso: &[IsoPacket],
    kind: TransferType,
) -> Result<TransferRequest, i32> {
    let requested = cmd.transfer_buffer_length as usize;
    let mut packet_lengths = Vec::new();
    let buffer = match kind {
        TransferType::Control => {
            let setup_in = cmd.setup[0] & 0x80 != 0;
            let length = usize::from(u16::from_le_bytes([cmd.setup[6], cmd.setup[7]]));
            if length > 0 && (setup_in != cmd.is_in() || length != requested) {
                return Err(EINVAL);
            }
            let mut buffer = Vec::with_capacity(SETUP_SIZE + length);
            buffer.extend_from_slice(&cmd.setup);
            if !cmd.is_in() {
                buffer.extend_from_slice(&data[..length.min(data.len())]);
            }
            buffer.resize(SETUP_SIZE + length, 0);
            buffer
        },
        TransferType::Isochronous => {
            if iso.is_empty() {
                return Err(EINVAL);
            }
            // libusb wants packets back to back, URBs give explicit offsets.
            let mut total = 0usize;
            for packet in iso {
                let end = u64::from(packet.offset) + u64::from(packet.length);
                total += packet.length as usize;
                if end > requested as u64 || total > requested {
                    return Err(EINVAL);
                }
                packet_lengths.push(packet.length);
            }
            if cmd.is_in() {
                vec![0; total]
            } else {
                let mut buffer = Vec::with_capacity(total);
                for packet in iso {
                    let start = packet.offset as usize;
                    buffer.extend_from_slice(&data[start..start + packet.length as usize]);
                }
                buffer
            }
        },
        TransferType::Bulk | TransferType::Interrupt if cmd.is_in() => vec![0; requested],
        TransferType::Bulk | TransferType::Interrupt => data,
    };
    Ok(TransferRequest {
        id: cmd.seqnum,
        kind,
        endpoint: cmd.ep_address(),
        buffer,
        packet_lengths,
        // Only the Linux backend of libusb implements the flag; elsewhere
        // setting it would make the submission fail.
        zero_packet: cfg!(target_os = "linux")
            && kind == TransferType::Bulk
            && !cmd.is_in()
            && cmd.transfer_flags & URB_ZERO_PACKET != 0,
    })
}

/// Translate a finished libusb transfer into a URB result.
fn finish_transfer(cmd: &CmdSubmit, iso: Vec<IsoPacket>, result: TransferResult) -> UrbCompletion {
    let mut status = transfer_status(result.status);
    if !result.packets.is_empty() {
        return finish_iso(cmd, iso, result, status);
    }

    let actual = result.actual_length.min(cmd.transfer_buffer_length as usize);
    let data = if cmd.is_in() {
        let mut data = result.buffer;
        if cmd.ep == 0 {
            data.drain(..SETUP_SIZE.min(data.len()));
        }
        data.truncate(actual);
        if status == 0
            && cmd.transfer_flags & URB_SHORT_NOT_OK != 0
            && actual < cmd.transfer_buffer_length as usize
        {
            status = EREMOTEIO;
        }
        data
    } else {
        Vec::new()
    };
    UrbCompletion { status, actual_length: actual as u32, data, iso: Vec::new() }
}

fn finish_iso(
    cmd: &CmdSubmit,
    mut iso: Vec<IsoPacket>,
    result: TransferResult,
    status: i32,
) -> UrbCompletion {
    // On the wire only the bytes actually received are sent, back to back; the
    // descriptors tell the importer where they belong.
    let mut data = Vec::new();
    let mut start = 0usize;
    let mut total = 0u32;
    for (packet, (packet_status, actual)) in iso.iter_mut().zip(result.packets) {
        let actual = actual.min(packet.length);
        packet.status = transfer_status(packet_status);
        packet.actual_length = actual;
        total += actual;
        if cmd.is_in() {
            data.extend_from_slice(&result.buffer[start..start + actual as usize]);
        }
        start += packet.length as usize;
    }
    UrbCompletion { status, actual_length: total, data, iso }
}

/// Map a `LIBUSB_TRANSFER_*` status to a URB status.
fn transfer_status(status: i32) -> i32 {
    match status {
        LIBUSB_TRANSFER_COMPLETED => 0,
        LIBUSB_TRANSFER_TIMED_OUT => ETIMEDOUT,
        LIBUSB_TRANSFER_CANCELLED => ECONNRESET,
        LIBUSB_TRANSFER_STALL => EPIPE,
        LIBUSB_TRANSFER_NO_DEVICE => ENODEV,
        LIBUSB_TRANSFER_OVERFLOW => EOVERFLOW,
        _ => EPROTO,
    }
}

fn urb_status(e: rusb::Error) -> i32 {
    usb_error_to_urb_status(&usb_error_code(e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusb::constants::LIBUSB_TRANSFER_ERROR;
    use usbip_core::Direction;

    fn cmd(direction: Direction, ep: u8, len: u32, setup: [u8; 8]) -> CmdSubmit {
        CmdSubmit {
            seqnum: 7,
            devid: 0,
            direction,
            ep,
            transfer_flags: 0,
            transfer_buffer_length: len,
            start_frame: 0,
            number_of_packets: 0,
            interval: 0,
            setup,
        }
    }

    fn result(status: i32, actual_length: usize, buffer: &[u8]) -> TransferResult {
        TransferResult { status, actual_length, buffer: buffer.to_vec(), packets: vec![] }
    }

    #[test]
    fn busid_is_topological_with_address_fallback() {
        assert_eq!(format_busid(1, &[4], 9), "1-4");
        assert_eq!(format_busid(3, &[2, 1, 4], 9), "3-2.1.4");
        assert_eq!(format_busid(3, &[], 9), "3-9");
    }

    #[test]
    fn super_speed_maps_to_kernel_numbers() {
        assert_eq!(kernel_speed(Speed::Super) as u32, 5);
        assert_eq!(kernel_speed(Speed::SuperPlus) as u32, 6);
        assert_eq!(kernel_speed(Speed::High) as u32, 3);
        assert_eq!(kernel_speed(Speed::Low) as u32, 1);
    }

    #[test]
    fn state_changing_requests_are_recognised() {
        let parse = StateRequest::from_setup;
        assert_eq!(parse(&[0, 9, 2, 0, 0, 0, 0, 0]), Some(StateRequest::SetConfiguration(2)));
        assert_eq!(
            parse(&[1, 11, 3, 0, 1, 0, 0, 0]),
            Some(StateRequest::SetInterface { interface: 1, alternate: 3 })
        );
        assert_eq!(parse(&[2, 1, 0, 0, 0x81, 0, 0, 0]), Some(StateRequest::ClearHalt(0x81)));
        assert_eq!(parse(&[0, 5, 9, 0, 0, 0, 0, 0]), Some(StateRequest::SetAddress));
        // Clearing endpoint zero, GET_DESCRIPTOR and HID SET_REPORT (same
        // bRequest as SET_CONFIGURATION, but a class request) pass through.
        assert_eq!(parse(&[2, 1, 0, 0, 0x80, 0, 0, 0]), None);
        assert_eq!(parse(&[0x80, 6, 0, 1, 0, 0, 18, 0]), None);
        assert_eq!(parse(&[0x21, 9, 0, 2, 0, 0, 1, 0]), None);
    }

    #[test]
    fn control_transfers_carry_setup_and_strip_it_from_the_result() {
        let setup = [0x80, 6, 0, 1, 0, 0, 4, 0];
        let get = cmd(Direction::In, 0, 4, setup);
        let request = build_transfer(&get, vec![], &[], TransferType::Control).unwrap();
        assert_eq!(request.buffer, [0x80, 6, 0, 1, 0, 0, 4, 0, 0, 0, 0, 0]);
        let buffer = [0x80, 6, 0, 1, 0, 0, 4, 0, 0x12, 1, 0, 0];
        let done = finish_transfer(&get, vec![], result(LIBUSB_TRANSFER_COMPLETED, 2, &buffer));
        assert_eq!((done.status, done.actual_length, done.data), (0, 2, vec![0x12, 1]));

        let set = cmd(Direction::Out, 0, 1, [0x21, 9, 0, 2, 0, 0, 1, 0]);
        let request = build_transfer(&set, vec![0xAA], &[], TransferType::Control).unwrap();
        assert_eq!(request.buffer, [0x21, 9, 0, 2, 0, 0, 1, 0, 0xAA]);
    }

    #[test]
    fn inconsistent_control_transfers_are_refused() {
        // wLength of 64 with a 4-byte URB buffer must not read past it.
        let short = cmd(Direction::Out, 0, 4, [0x21, 9, 0, 2, 0, 0, 64, 0]);
        let built = build_transfer(&short, vec![0; 4], &[], TransferType::Control);
        assert_eq!(built.err(), Some(EINVAL));
        let flipped = cmd(Direction::In, 0, 4, [0x21, 9, 0, 2, 0, 0, 4, 0]);
        let built = build_transfer(&flipped, vec![], &[], TransferType::Control);
        assert_eq!(built.err(), Some(EINVAL));
    }

    #[test]
    fn stall_and_short_reads_map_to_kernel_errors() {
        let read = cmd(Direction::In, 1, 8, [0; 8]);
        let stalled = finish_transfer(&read, vec![], result(LIBUSB_TRANSFER_STALL, 0, &[0; 8]));
        assert_eq!((stalled.status, stalled.data.len()), (EPIPE, 0));

        let strict = CmdSubmit { transfer_flags: URB_SHORT_NOT_OK, ..read };
        let short = finish_transfer(&strict, vec![], result(LIBUSB_TRANSFER_COMPLETED, 3, &[5; 8]));
        assert_eq!((short.status, short.data), (EREMOTEIO, vec![5; 3]));
        assert_eq!(transfer_status(LIBUSB_TRANSFER_ERROR), EPROTO);
    }

    fn packet(offset: u32, length: u32) -> IsoPacket {
        IsoPacket { offset, length, actual_length: 0, status: 0 }
    }

    #[test]
    fn iso_in_compacts_received_data() {
        let read = cmd(Direction::In, 1, 12, [0; 8]);
        let iso = vec![packet(0, 4), packet(8, 4)];
        let request = build_transfer(&read, vec![], &iso, TransferType::Isochronous).unwrap();
        assert_eq!((request.buffer.len(), request.packet_lengths), (8, vec![4, 4]));
        let raw = TransferResult {
            status: LIBUSB_TRANSFER_COMPLETED,
            actual_length: 0,
            buffer: vec![1, 2, 3, 4, 5, 6, 7, 8],
            packets: vec![(LIBUSB_TRANSFER_COMPLETED, 2), (LIBUSB_TRANSFER_ERROR, 1)],
        };
        let done = finish_transfer(&read, iso, raw);
        assert_eq!((done.actual_length, done.data), (3, vec![1, 2, 5]));
        assert_eq!((done.iso[0].actual_length, done.iso[0].status), (2, 0));
        assert_eq!((done.iso[1].offset, done.iso[1].status), (8, EPROTO));
    }

    #[test]
    fn iso_packets_outside_the_buffer_are_refused() {
        let write = cmd(Direction::Out, 1, 8, [0; 8]);
        for iso in [vec![packet(6, 4)], vec![packet(0, 8), packet(0, 8)], vec![packet(!0, !0)]] {
            let built = build_transfer(&write, vec![0; 8], &iso, TransferType::Isochronous);
            assert_eq!(built.err(), Some(EINVAL));
        }
        let ok = build_transfer(
            &write,
            vec![1, 2, 3, 4, 5, 6, 7, 8],
            &[packet(4, 2), packet(0, 1)],
            TransferType::Isochronous,
        );
        assert_eq!(ok.unwrap().buffer, [5, 6, 1]);
    }
}
