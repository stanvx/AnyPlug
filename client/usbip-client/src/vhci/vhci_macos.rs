//! Attaches devices on macOS through `IOUSBHostControllerInterface`.
//!
//! The framework lets a process play the hardware of a USB host controller.
//! Every imported device gets a controller with a single port. This file only
//! connects the framework to [`Engine`], which does the translation, and to
//! [`Session`], which talks to the server.
//!
//! Creating a controller needs an entitlement that Apple grants to a developer
//! account, see `docs/adr/004-macos-driverkit-vhci.md`. This code has been
//! type-checked against the framework bindings, but never run on a Mac.
//!
//! ## Threads
//!
//! The framework runs our handlers on the serial queue we give it, and wants
//! its state machines used from there only. Whatever comes from elsewhere is
//! therefore moved onto the queue first.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_core_foundation::{CFBoolean, CFRetained, CFString, CFType};
use objc2_foundation::{NSData, NSError};
use objc2_io_usb_host::{
    IOUSBHostCIDeviceSpeed, IOUSBHostCIDeviceStateMachine, IOUSBHostCIDoorbell,
    IOUSBHostCIEndpointState, IOUSBHostCIEndpointStateMachine, IOUSBHostCILinkState,
    IOUSBHostCIMessage, IOUSBHostCIMessageStatus, IOUSBHostCIPortStateMachine,
    IOUSBHostControllerInterface,
};
use tracing::{debug, error, info, warn};

use usbip_core::error::{ErrorKind, UsbIpResult};
use usbip_core::protocol::UsbIpDeviceEntry;

use super::vhci_macos_ci::{
    self as ci, kind, EndpointInfo, EndpointKind, Message, Status, Transfer, ROOT_PORT,
};
use super::vhci_macos_engine::{EndpointKey, Engine, Ring};
use super::vhci_macos_session::{Event, Session};
use super::{AttachStream, VhciBackend, VhciPort};

const ENTITLEMENT: &str = "com.apple.developer.usb.host-controller-interface";

/// How often completions are passed to the kernel. The framework also accepts
/// zero for "at once"; this is the value of Apple's example.
const INTERRUPT_RATE_HZ: usize = 1000;

type NsResult = Result<(), Retained<NSError>>;

// ─── Backend ─────────────────────────────────────────────────────

#[derive(Default)]
pub(super) struct MacVhci {
    last_port: AtomicU32,
    attached: Mutex<HashMap<u32, Arc<Controller>>>,
}

impl MacVhci {
    /// Check that macOS lets this program create controllers.
    pub fn detect() -> UsbIpResult<Self> {
        // An entitlement in the signature is only there if macOS accepted it.
        // Without one, it may still work with system integrity protection off.
        if !is_entitled() {
            let probe =
                create_interface(&DispatchQueue::new("anyplug.usb.probe", None), |_, _| {}, |_| {});
            match probe {
                // SAFETY: may be called at any time.
                Ok(interface) => unsafe { interface.destroy() },
                Err(e) => {
                    return Err(ErrorKind::NotSupported(format!(
                        "this build of AnyPlug cannot attach devices. macOS allows that only to \
                         programs signed with the entitlement {ENTITLEMENT}, which Apple has to \
                         grant to their developer, and this build has none ({}). Sharing the \
                         devices of this Mac works without it",
                        describe(&e)
                    ))
                    .into())
                },
            }
        }
        Ok(Self::default())
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<u32, Arc<Controller>>> {
        self.attached.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl VhciBackend for MacVhci {
    fn attach(&self, stream: AttachStream, entry: &UsbIpDeviceEntry) -> UsbIpResult<VhciPort> {
        let controller = Controller::start(stream, entry)?;
        let port = self.last_port.fetch_add(1, Ordering::Relaxed) + 1;
        self.lock().insert(port, controller);
        Ok(VhciPort { port, devid: entry.devid() })
    }

    fn is_attached(&self, port: &VhciPort) -> UsbIpResult<bool> {
        Ok(self.lock().get(&port.port).is_some_and(|c| c.online.load(Ordering::Acquire)))
    }

    fn detach(&self, port: &VhciPort) -> UsbIpResult<()> {
        let controller = self.lock().remove(&port.port);
        if let Some(controller) = controller {
            controller.stop();
        }
        Ok(())
    }
}

impl Drop for MacVhci {
    fn drop(&mut self) {
        let controllers: Vec<_> = self.lock().drain().collect();
        controllers.into_iter().for_each(|(_, controller)| controller.stop());
    }
}

// ─── Controller ──────────────────────────────────────────────────

/// A virtual controller with one device.
struct Controller {
    queue: DispatchRetained<DispatchQueue>,
    /// Whether the device is still attached.
    online: AtomicBool,
    speed: IOUSBHostCIDeviceSpeed,
    clock: Clock,
    /// Only locked on `queue` once the interface exists.
    state: Mutex<State>,
}

struct State {
    engine: Engine<EndpointRing>,
    devices: HashMap<u8, Retained<IOUSBHostCIDeviceStateMachine>>,
    endpoints: HashMap<EndpointKey, Retained<IOUSBHostCIEndpointStateMachine>>,
    session: Option<Session>,
    interface: Option<Retained<IOUSBHostControllerInterface>>,
}

// SAFETY: the framework objects in `state` are the only part that is not
// thread safe. They are used, and released, on the serial `queue` only.
unsafe impl Send for Controller {}
// SAFETY: as above.
unsafe impl Sync for Controller {}

/// Moves a framework object to the queue it belongs to.
struct ToQueue<T>(T);
// SAFETY: only used for that.
unsafe impl<T> Send for ToQueue<T> {}

impl Controller {
    fn start(stream: AttachStream, entry: &UsbIpDeviceEntry) -> UsbIpResult<Arc<Self>> {
        let speed = entry.speed.get();
        let controller = Arc::new(Self {
            queue: DispatchQueue::new("anyplug.usb.controller", None),
            online: AtomicBool::new(true),
            speed: IOUSBHostCIDeviceSpeed(ci::device_speed(speed)),
            clock: Clock::new(),
            state: Mutex::new(State {
                engine: Engine::new(entry.devid(), speed),
                devices: HashMap::new(),
                endpoints: HashMap::new(),
                session: None,
                interface: None,
            }),
        });

        let events = controller.clone();
        let session = Session::start(stream, move |event| {
            let controller = events.clone();
            events.queue.exec_async(move || controller.event(event));
        })?;
        // Before the interface exists, since macOS may use the device at once.
        controller.state().session = Some(session);

        // The interface owns the handlers, and the controller the interface.
        // Weak references keep that from being a cycle.
        let (commands, doorbells) = (Arc::downgrade(&controller), Arc::downgrade(&controller));
        let interface = create_interface(
            &controller.queue,
            move |interface, message| {
                if let Some(controller) = commands.upgrade() {
                    controller.command(interface, message);
                }
            },
            move |doorbell| {
                if let Some(controller) = doorbells.upgrade() {
                    controller.doorbell(doorbell);
                }
            },
        )
        .map_err(|e| {
            // Ends the reading thread, which refers to the controller.
            controller.state().session = None;
            ErrorKind::NotSupported(format!(
                "macOS refused to create a virtual USB controller: {}",
                describe(&e)
            ))
        })?;
        exceptions().push((Retained::as_ptr(&interface) as usize, Arc::downgrade(&controller)));

        let (setup, interface) = (controller.clone(), ToQueue(interface));
        controller.queue.exec_sync(move || {
            let ToQueue(interface) = { interface };
            if !setup.online.load(Ordering::Acquire) {
                // The server hung up before the interface was known.
                disconnect_port(&interface);
            }
            setup.state().interface = Some(interface);
        });
        Ok(controller)
    }

    /// Remove the device and the controller. Must not be called on the queue.
    fn stop(self: &Arc<Self>) {
        self.online.store(false, Ordering::Release);
        let controller = self.clone();
        self.queue.exec_sync(move || {
            let mut state = controller.state();
            let state = &mut *state;
            state.session = None;
            state.engine.disconnected();
            if let Some(interface) = state.interface.take() {
                disconnect_port(&interface);
                // SAFETY: may be called at any time. No handler runs, because
                // they use this queue.
                unsafe { interface.destroy() };
            }
            state.engine = Engine::new(0, 0);
            state.endpoints.clear();
            state.devices.clear();
        });
        exceptions().retain(|(_, c)| c.upgrade().is_some_and(|c| !Arc::ptr_eq(&c, self)));
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Something arrived from the server.
    fn event(&self, event: Event) {
        let mut state = self.state();
        match event {
            Event::Reply(reply) => state.engine.reply(reply),
            Event::Closed => {
                state.engine.disconnected();
                state.session = None;
                if let Some(interface) = &state.interface {
                    disconnect_port(interface);
                }
                self.online.store(false, Ordering::Release);
            },
        }
        state.flush();
    }

    /// macOS added transfers to a queue.
    fn doorbell(&self, doorbell: IOUSBHostCIDoorbell) {
        let key = ci::doorbell_target(doorbell);
        let mut state = self.state();
        let Some(machine) = state.endpoints.get(&key) else {
            return debug!(?key, "doorbell for an unknown endpoint");
        };
        // SAFETY: on the queue.
        if let Err(e) = unsafe { machine.processDoorbell_error(doorbell) } {
            return debug!(?key, "doorbell refused: {}", describe(&e));
        }
        state.engine.doorbell(key);
        state.flush();
    }

    /// macOS wants the controller to do something, and waits for the answer.
    fn command(&self, interface: &IOUSBHostControllerInterface, message: &IOUSBHostCIMessage) {
        let decoded = decode(message);
        let command = NonNull::from(message);
        debug!(kind = format_args!("{:#04x}", decoded.kind()), "command");
        let result = match decoded.kind() {
            kind::CONTROLLER_POWER_ON..=kind::CONTROLLER_FRAME_NUMBER => {
                self.controller_command(interface, command, decoded.kind())
            },
            kind::PORT_POWER_ON..=kind::PORT_STATUS => {
                self.port_command(interface, command, decoded.kind())
            },
            kind::DEVICE_CREATE => self.create_device(interface, command),
            kind::DEVICE_DESTROY..=kind::DEVICE_UPDATE => self
                .device_command(command, decoded)
                .unwrap_or_else(|| reject(interface, message, Status::Offline)),
            kind::ENDPOINT_CREATE => self.create_endpoint(interface, command, decoded),
            kind::ENDPOINT_DESTROY..=kind::ENDPOINT_SET_NEXT_TRANSFER => self
                .endpoint_command(command, decoded)
                .unwrap_or_else(|| reject(interface, message, Status::Offline)),
            other => {
                warn!("unknown command {other:#04x}");
                reject(interface, message, Status::Error)
            },
        };
        if let Err(e) = result {
            error!("command {:#04x} failed: {}", decoded.kind(), describe(&e));
            if let Err(e) = reject(interface, message, Status::NotPermitted) {
                error!("cannot answer the command: {}", describe(&e));
            }
        }
        self.state().flush();
    }

    fn controller_command(
        &self,
        interface: &IOUSBHostControllerInterface,
        command: NonNull<IOUSBHostCIMessage>,
        kind: u32,
    ) -> NsResult {
        // SAFETY: on the queue, and `command` is valid during the callback.
        unsafe {
            let machine = interface.controllerStateMachine();
            machine.inspectCommand_error(command)?;
            if kind == kind::CONTROLLER_FRAME_NUMBER {
                let (frame, start) = self.clock.next_frame();
                machine.respondToCommand_status_frame_timestamp_error(
                    command,
                    native(Status::Success),
                    frame,
                    start,
                )
            } else {
                machine.respondToCommand_status_error(command, native(Status::Success))
            }
        }
    }

    fn port_command(
        &self,
        interface: &IOUSBHostControllerInterface,
        command: NonNull<IOUSBHostCIMessage>,
        kind: u32,
    ) -> NsResult {
        // SAFETY: on the queue, and `command` is valid during the callback.
        unsafe {
            let port = interface.getPortStateMachineForCommand_error(command)?;
            port.inspectCommand_error(command)?;
            match kind {
                kind::PORT_POWER_ON => port.setPowered(true),
                kind::PORT_POWER_OFF => {
                    port.setConnected(false);
                    port.setPowered(false);
                },
                kind::PORT_RESET => self.set_link(&port, IOUSBHostCILinkState::U0)?,
                kind::PORT_RESUME => self.set_link(&port, IOUSBHostCILinkState::U0)?,
                kind::PORT_SUSPEND => self.set_link(&port, IOUSBHostCILinkState::U3)?,
                kind::PORT_DISABLE => self.set_link(&port, IOUSBHostCILinkState::Disabled)?,
                _ => {},
            }
            port.respondToCommand_status_error(command, native(Status::Success))?;
        }
        if kind == kind::PORT_POWER_ON {
            self.connect_port(interface);
        }
        Ok(())
    }

    fn set_link(
        &self,
        port: &IOUSBHostCIPortStateMachine,
        state: IOUSBHostCILinkState,
    ) -> NsResult {
        // SAFETY: on the queue.
        unsafe { port.updateLinkState_speed_inhibitLinkStateChange_error(state, self.speed, false) }
    }

    /// Plug the device in, if the port has power.
    fn connect_port(&self, interface: &IOUSBHostControllerInterface) {
        if !self.online.load(Ordering::Acquire) {
            return;
        }
        // SAFETY: on the queue.
        unsafe {
            match interface.getPortStateMachineForPort_error(ROOT_PORT as usize) {
                Ok(port) if port.powered() && !port.connected() => port.setConnected(true),
                Ok(_) => {},
                Err(e) => error!("no root port: {}", describe(&e)),
            }
        }
    }

    fn create_device(
        &self,
        interface: &IOUSBHostControllerInterface,
        command: NonNull<IOUSBHostCIMessage>,
    ) -> NsResult {
        let mut state = self.state();
        let address = (1..=127).find(|a| !state.devices.contains_key(a));
        // SAFETY: on the queue, and `command` is valid during the callback.
        unsafe {
            let machine = IOUSBHostCIDeviceStateMachine::initWithInterface_command_error(
                IOUSBHostCIDeviceStateMachine::alloc(),
                interface,
                command,
            )?;
            let Some(address) = address else {
                return machine.respondToCommand_status_error(command, native(Status::NoResources));
            };
            machine.respondToCommand_status_deviceAddress_error(
                command,
                native(Status::Success),
                address.into(),
            )?;
            state.devices.insert(address, machine);
        }
        Ok(())
    }

    /// Returns `None` if there is no such device.
    fn device_command(
        &self,
        command: NonNull<IOUSBHostCIMessage>,
        decoded: Message,
    ) -> Option<NsResult> {
        let mut state = self.state();
        let (address, _) = decoded.target();
        let machine = state.devices.get(&address)?.clone();
        // SAFETY: on the queue, and `command` is valid during the callback.
        unsafe {
            if let Err(e) = machine.inspectCommand_error(command) {
                return Some(Err(e));
            }
            if decoded.kind() == kind::DEVICE_DESTROY {
                state.engine.remove_device(address);
                state.endpoints.retain(|key, _| key.0 != address);
                state.devices.remove(&address);
            }
            Some(machine.respondToCommand_status_error(command, native(Status::Success)))
        }
    }

    fn create_endpoint(
        &self,
        interface: &IOUSBHostControllerInterface,
        command: NonNull<IOUSBHostCIMessage>,
        decoded: Message,
    ) -> NsResult {
        let mut state = self.state();
        // SAFETY: on the queue, and `command` and the descriptor it points to
        // are valid during the callback.
        unsafe {
            let machine = IOUSBHostCIEndpointStateMachine::initWithInterface_command_error(
                IOUSBHostCIEndpointStateMachine::alloc(),
                interface,
                command,
            )?;
            let key = (machine.deviceAddress() as u8, machine.endpointAddress() as u8);
            let info = endpoint_info(key, decoded.data1);
            let status = match info {
                Some(EndpointInfo { kind: EndpointKind::Isochronous, .. }) => {
                    info!(?key, "isochronous endpoints (audio, video) are not supported");
                    Status::NotPermitted
                },
                Some(_) => Status::Success,
                None => Status::BadArgument,
            };
            machine.respondToCommand_status_error(command, native(status))?;
            if let (Status::Success, Some(info)) = (status, info) {
                state.engine.add_endpoint(key, info, EndpointRing(machine.clone()));
                state.endpoints.insert(key, machine);
            }
        }
        Ok(())
    }

    /// Returns `None` if there is no such endpoint.
    fn endpoint_command(
        &self,
        command: NonNull<IOUSBHostCIMessage>,
        decoded: Message,
    ) -> Option<NsResult> {
        let mut state = self.state();
        let key = decoded.target();
        let machine = state.endpoints.get(&key)?.clone();
        // SAFETY: on the queue, and `command` and the descriptor it may point
        // to are valid during the callback.
        unsafe {
            if let Err(e) = machine.inspectCommand_error(command) {
                return Some(Err(e));
            }
            match decoded.kind() {
                kind::ENDPOINT_DESTROY => {
                    state.engine.remove_endpoint(key);
                    state.endpoints.remove(&key);
                },
                kind::ENDPOINT_PAUSE => state.engine.pause_endpoint(key),
                kind::ENDPOINT_RESET => state.engine.reset_endpoint(key),
                kind::ENDPOINT_UPDATE => {
                    if let Some(info) = endpoint_info(key, decoded.data1) {
                        state.engine.update_endpoint(key, info);
                    }
                },
                _ => {},
            }
            let result = machine.respondToCommand_status_error(command, native(Status::Success));
            if decoded.kind() == kind::ENDPOINT_SET_NEXT_TRANSFER {
                // The answer made the state machine move its queue.
                state.engine.queue_moved(key);
            }
            Some(result)
        }
    }
}

impl State {
    /// Send what the engine has produced.
    fn flush(&mut self) {
        for command in self.engine.take_commands() {
            if let Some(session) = &self.session {
                session.send(command);
            }
        }
    }
}

/// Unplug the device. Must be called on the queue.
fn disconnect_port(interface: &IOUSBHostControllerInterface) {
    // SAFETY: on the queue.
    unsafe {
        if let Ok(port) = interface.getPortStateMachineForPort_error(ROOT_PORT as usize) {
            if port.connected() {
                port.setConnected(false);
            }
        }
    }
}

// ─── Transfer queues ─────────────────────────────────────────────

struct EndpointRing(Retained<IOUSBHostCIEndpointStateMachine>);

impl EndpointRing {
    fn current(&self) -> NonNull<IOUSBHostCIMessage> {
        // SAFETY: on the queue.
        unsafe { self.0.currentTransferMessage() }
    }
}

impl Ring for EndpointRing {
    fn is_active(&self) -> bool {
        // SAFETY: on the queue.
        unsafe { self.0.endpointState() == IOUSBHostCIEndpointState::Active }
    }

    fn head(&self) -> u64 {
        self.current().as_ptr() as u64
    }

    fn peek(&self, ahead: usize) -> Option<(u64, Transfer)> {
        /// Links in a row we follow before giving up on a broken queue.
        const MAX_LINKS: u32 = 8;
        let (mut entry, mut passed, mut links) = (self.current(), 0, 0);
        loop {
            // SAFETY: while the endpoint is active its queue may be read. Each
            // entry is followed by another one, up to the first that is not
            // valid or a link, and neither is stepped over.
            let message = decode(unsafe { entry.as_ref() });
            let transfer = message.transfer()?;
            match transfer {
                Transfer::Link { .. } if passed > 0 => {
                    links += 1;
                    if links > MAX_LINKS {
                        return None;
                    }
                    entry = NonNull::new(message.data1 as *mut IOUSBHostCIMessage)?;
                },
                _ if passed == ahead => return Some((entry.as_ptr() as u64, transfer)),
                Transfer::Link { .. } => return None,
                _ => {
                    passed += 1;
                    // SAFETY: see above.
                    entry = unsafe { entry.add(1) };
                },
            }
        }
    }

    fn read(&self, buffer: u64, length: u32) -> Vec<u8> {
        if buffer == 0 || length == 0 {
            return Vec::new();
        }
        // SAFETY: macOS keeps the buffer of a queued transfer mapped until the
        // transfer is completed or cancelled, which pauses the endpoint first.
        unsafe { std::slice::from_raw_parts(buffer as *const u8, length as usize) }.to_vec()
    }

    fn complete(&mut self, status: Status, data: &[u8], length: u32) -> bool {
        let entry = self.current();
        // SAFETY: the engine completes only transfers of an active endpoint.
        let message = decode(unsafe { entry.as_ref() });
        if let Some(Transfer::Data { buffer, length: room }) = message.transfer() {
            let count = data.len().min(room as usize);
            if buffer != 0 && count > 0 {
                // SAFETY: as in `read`. macOS provides `room` writable bytes
                // for an IN transfer, and only those come with data.
                unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buffer as *mut u8, count) };
            }
        }
        // SAFETY: on the queue, and `entry` is the current entry.
        let result = unsafe {
            self.0.enqueueTransferCompletionForMessage_status_transferLength_error(
                entry,
                native(status),
                length as usize,
            )
        };
        if let Err(e) = &result {
            error!("completion refused: {}", describe(e));
        }
        result.is_ok()
    }
}

/// Read the descriptor an endpoint command points to.
///
/// # Safety
///
/// `address` must be zero or point to a descriptor, as macOS passes it.
unsafe fn endpoint_info(key: EndpointKey, address: u64) -> Option<EndpointInfo> {
    if key.1 & 0x0F == 0 {
        return Some(EndpointInfo::CONTROL);
    }
    let start = NonNull::new(address as *mut u8)?;
    // SAFETY: descriptors that matter here have at least seven bytes, and state
    // their length in the first four.
    let bytes = unsafe {
        let head = start.cast::<[u8; 4]>().read_unaligned();
        std::slice::from_raw_parts(start.as_ptr(), ci::descriptors_length(head))
    };
    EndpointInfo::parse(bytes)
}

// ─── Framework calls ─────────────────────────────────────────────

/// Create a controller. The handlers run on `queue`.
fn create_interface(
    queue: &DispatchQueue,
    on_command: impl Fn(&IOUSBHostControllerInterface, &IOUSBHostCIMessage) + 'static,
    on_doorbell: impl Fn(IOUSBHostCIDoorbell) + 'static,
) -> Result<Retained<IOUSBHostControllerInterface>, Option<Retained<NSError>>> {
    let command = RcBlock::new(
        move |interface: NonNull<IOUSBHostControllerInterface>, message: IOUSBHostCIMessage| {
            // SAFETY: the framework passes a valid object.
            on_command(unsafe { interface.as_ref() }, &message);
        },
    );
    let doorbell = RcBlock::new(
        move |_: NonNull<IOUSBHostControllerInterface>,
              doorbells: NonNull<IOUSBHostCIDoorbell>,
              count: u32| {
            // SAFETY: the framework passes an array of `count` doorbells.
            let doorbells =
                unsafe { std::slice::from_raw_parts(doorbells.as_ptr(), count as usize) };
            doorbells.iter().for_each(|&doorbell| on_doorbell(doorbell));
        },
    );
    let messages = ci::capabilities().map(|m| IOUSBHostCIMessage {
        control: m.control,
        data0: m.data0,
        data1: m.data1,
    });
    let mut error = None;
    // SAFETY: the capabilities are an array of messages, controller first. The
    // queue is serial. The framework copies the blocks.
    let interface = unsafe {
        let capabilities = NSData::dataWithBytes_length(
            messages.as_ptr().cast::<c_void>(),
            std::mem::size_of_val(&messages),
        );
        IOUSBHostControllerInterface::initWithCapabilities_queue_interruptRateHz_error_commandHandler_doorbellHandler_interestHandler(
            IOUSBHostControllerInterface::alloc(),
            &capabilities,
            Some(queue),
            INTERRUPT_RATE_HZ,
            Some(&mut error),
            RcBlock::as_ptr(&command),
            RcBlock::as_ptr(&doorbell),
            Some(on_interest),
        )
    };
    interface.ok_or(error)
}

/// Refuse a command for which there is no state machine to ask.
fn reject(
    interface: &IOUSBHostControllerInterface,
    command: &IOUSBHostCIMessage,
    status: Status,
) -> NsResult {
    let response = Message::from(*command).response(status);
    let response = IOUSBHostCIMessage {
        control: response.control,
        data0: response.data0,
        data1: response.data1,
    };
    // SAFETY: on the queue, and `response` outlives the call.
    unsafe { interface.enqueueInterrupt_error(NonNull::from(&response)) }
}

impl From<IOUSBHostCIMessage> for Message {
    fn from(message: IOUSBHostCIMessage) -> Self {
        // Copies, since the struct is packed.
        Self { control: message.control, data0: message.data0, data1: message.data1 }
    }
}

fn decode(message: &IOUSBHostCIMessage) -> Message {
    Message::from(*message)
}

fn native(status: Status) -> IOUSBHostCIMessageStatus {
    IOUSBHostCIMessageStatus(status as u32)
}

type Exceptions = Vec<(usize, Weak<Controller>)>;

/// Controllers by address, for [`on_interest`], which gets no context.
fn exceptions() -> MutexGuard<'static, Exceptions> {
    static CONTROLLERS: Mutex<Exceptions> = Mutex::new(Vec::new());
    CONTROLLERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Called by macOS, on a queue of its own, when it gives up on a controller.
unsafe extern "C-unwind" fn on_interest(
    context: *mut c_void,
    _service: u32,
    message: u32,
    argument: *mut c_void,
) {
    /// `kUSBHostMessageControllerException`
    const CONTROLLER_EXCEPTION: u32 = 0xE000_5002;
    if message != CONTROLLER_EXCEPTION {
        return;
    }
    error!("macOS stopped the virtual USB controller, exception {}", argument as usize);
    // The controller must be destroyed now. Whoever watches the attachment
    // does that when it is no longer online.
    let controllers = exceptions();
    let failed = controllers.iter().find(|(address, _)| *address == context as usize);
    if let Some(controller) = failed.and_then(|(_, controller)| controller.upgrade()) {
        controller.online.store(false, Ordering::Release);
    }
}

fn describe<'a>(error: impl Into<Option<&'a Retained<NSError>>>) -> String {
    match error.into() {
        Some(e) => format!("{}, code {:#x}", e.localizedDescription(), e.code() as u32),
        None => "no reason given".into(),
    }
}

/// Whether this program is signed with the entitlement.
fn is_entitled() -> bool {
    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecTaskCreateFromSelf(allocator: *const c_void) -> *mut CFType;
        fn SecTaskCopyValueForEntitlement(
            task: &CFType,
            entitlement: &CFString,
            error: *mut c_void,
        ) -> *mut CFType;
    }
    let name = CFString::from_str(ENTITLEMENT);
    // SAFETY: a null allocator is the default one and errors are not asked for.
    // Both functions return null or an object that we own.
    unsafe {
        let Some(task) = NonNull::new(SecTaskCreateFromSelf(std::ptr::null())) else {
            return false;
        };
        let task = CFRetained::from_raw(task);
        let value = SecTaskCopyValueForEntitlement(&task, &name, std::ptr::null_mut());
        NonNull::new(value)
            .map(|value| CFRetained::from_raw(value))
            .and_then(|value| value.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
            .unwrap_or(false)
    }
}

// ─── Time ────────────────────────────────────────────────────────

/// Counts USB frames, which macOS relates to its own clock.
struct Clock {
    start: u64,
    numer: u32,
    denom: u32,
    last: Mutex<Option<u64>>,
}

impl Clock {
    fn new() -> Self {
        let mut timebase = Timebase { numer: 1, denom: 1 };
        // SAFETY: fills in the struct, which it cannot fail to do.
        let start = unsafe {
            mach_timebase_info(&mut timebase);
            mach_absolute_time()
        };
        Self { start, numer: timebase.numer, denom: timebase.denom, last: Mutex::new(None) }
    }

    /// The current frame and when it began. Never the same frame twice, which
    /// macOS would take for a clock that stands still.
    fn next_frame(&self) -> (u64, u64) {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            // SAFETY: has no preconditions.
            let elapsed = unsafe { mach_absolute_time() } - self.start;
            let (frame, start) = ci::frame_at(elapsed, self.numer, self.denom);
            if *last != Some(frame) {
                *last = Some(frame);
                return (frame, self.start + start);
            }
            std::thread::sleep(Duration::from_micros(100));
        }
    }
}

#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}

extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut Timebase) -> i32;
}

// ─── Layout checks ───────────────────────────────────────────────

/// The numbers in `vhci_macos_ci.rs` are those of the framework.
const _: () = {
    use objc2_io_usb_host as sdk;
    use sdk::IOUSBHostCIMessageType as Type;
    assert!(ci::TYPE_MASK == sdk::IOUSBHostCIMessageControlType);
    assert!(ci::NO_RESPONSE == sdk::IOUSBHostCIMessageControlNoResponse);
    assert!(ci::VALID == sdk::IOUSBHostCIMessageControlValid);
    assert!(ci::STATUS_MASK == sdk::IOUSBHostCIMessageControlStatus);
    assert!(ci::STATUS_SHIFT == sdk::IOUSBHostCIMessageControlStatusPhase);
    assert!(ci::LENGTH_MASK == sdk::IOUSBHostCINormalTransferData0Length);
    assert!(sdk::IOUSBHostCICapabilitiesMessageControlPortCountPhase == 16);
    assert!(sdk::IOUSBHostCICapabilitiesMessageData0ConnectionLatencyPhase == 4);
    assert!(sdk::IOUSBHostCIPortCapabilitiesMessageControlPortNumberPhase == 16);
    assert!(sdk::IOUSBHostCIDoorbellEndpointAddressPhase == 8);
    assert!(sdk::IOUSBHostCICommandMessageData0EndpointAddressPhase == 8);
    assert!(kind::CONTROLLER_CAPABILITIES == Type::ControllerCapabilities.0);
    assert!(kind::PORT_CAPABILITIES == Type::PortCapabilities.0);
    assert!(kind::CONTROLLER_POWER_ON == Type::ControllerPowerOn.0);
    assert!(kind::CONTROLLER_FRAME_NUMBER == Type::ControllerFrameNumber.0);
    assert!(kind::PORT_POWER_ON == Type::PortPowerOn.0);
    assert!(kind::PORT_POWER_OFF == Type::PortPowerOff.0);
    assert!(kind::PORT_RESUME == Type::PortResume.0);
    assert!(kind::PORT_SUSPEND == Type::PortSuspend.0);
    assert!(kind::PORT_RESET == Type::PortReset.0);
    assert!(kind::PORT_DISABLE == Type::PortDisable.0);
    assert!(kind::PORT_STATUS == Type::PortStatus.0);
    assert!(kind::DEVICE_CREATE == Type::DeviceCreate.0);
    assert!(kind::DEVICE_DESTROY == Type::DeviceDestroy.0);
    assert!(kind::DEVICE_UPDATE == Type::DeviceUpdate.0);
    assert!(kind::ENDPOINT_CREATE == Type::EndpointCreate.0);
    assert!(kind::ENDPOINT_DESTROY == Type::EndpointDestroy.0);
    assert!(kind::ENDPOINT_PAUSE == Type::EndpointPause.0);
    assert!(kind::ENDPOINT_UPDATE == Type::EndpointUpdate.0);
    assert!(kind::ENDPOINT_RESET == Type::EndpointReset.0);
    assert!(kind::ENDPOINT_SET_NEXT_TRANSFER == Type::EndpointSetNextTransfer.0);
    assert!(kind::SETUP_TRANSFER == Type::SetupTransfer.0);
    assert!(kind::NORMAL_TRANSFER == Type::NormalTransfer.0);
    assert!(kind::STATUS_TRANSFER == Type::StatusTransfer.0);
    assert!(kind::ISOCHRONOUS_TRANSFER == Type::IsochronousTransfer.0);
    assert!(kind::LINK == Type::Link.0);
    use IOUSBHostCIMessageStatus as Native;
    assert!(Status::Success as u32 == Native::Success.0);
    assert!(Status::Offline as u32 == Native::Offline.0);
    assert!(Status::NotPermitted as u32 == Native::NotPermitted.0);
    assert!(Status::BadArgument as u32 == Native::BadArgument.0);
    assert!(Status::Timeout as u32 == Native::Timeout.0);
    assert!(Status::NoResources as u32 == Native::NoResources.0);
    assert!(Status::ProtocolError as u32 == Native::ProtocolError.0);
    assert!(Status::TransactionError as u32 == Native::TransactionError.0);
    assert!(Status::OverrunError as u32 == Native::OverrunError.0);
    assert!(Status::StallError as u32 == Native::StallError.0);
    assert!(Status::Error as u32 == Native::Error.0);
    assert!(ci::device_speed(1) == IOUSBHostCIDeviceSpeed::Low.0);
    assert!(ci::device_speed(2) == IOUSBHostCIDeviceSpeed::Full.0);
    assert!(ci::device_speed(3) == IOUSBHostCIDeviceSpeed::High.0);
    assert!(ci::device_speed(5) == IOUSBHostCIDeviceSpeed::Super.0);
    assert!(ci::device_speed(6) == IOUSBHostCIDeviceSpeed::SuperPlus.0);
};
