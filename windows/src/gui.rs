//! The AnyPlug window.

use std::collections::BTreeSet;
use std::sync::OnceLock;
use std::time::Duration;

use eframe::egui::{self, Color32, RichText, Ui};
use usbip_client::vhci::RELEASES_URL;
use usbip_client::DriverStatus;
use usbip_server::ServerConfig;

use crate::remote::{ConnectionState, DeviceKey, Listing, Remote, Snapshot};
use crate::share_state::{WINUSB_ADVICE, ZADIG_URL};
use crate::sharing::Sharing;
use crate::windows_usb::{self, UsbDeviceInfo};

/// Upper bound for noticing changes of the local server.
const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

pub fn run() -> anyhow::Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let handle = runtime.handle().clone();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([560.0, 520.0])
            .with_min_inner_size([420.0, 320.0]),
        ..Default::default()
    };
    // Background tasks start before the window exists.
    let window = std::sync::Arc::new(OnceLock::<egui::Context>::new());
    let wake = window.clone();
    let remote = Remote::new(handle.clone(), move || {
        if let Some(ctx) = wake.get() {
            ctx.request_repaint();
        }
    })?;
    let app = App::new(remote, Sharing::new(handle));
    eframe::run_native(
        "AnyPlug",
        options,
        Box::new(move |cc| {
            let _ = window.set(cc.egui_ctx.clone());
            Box::new(app)
        }),
    )
    .map_err(|e| anyhow::anyhow!("cannot open the window: {e}"))
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    Use,
    Share,
}

struct App {
    tab: Tab,
    remote: Remote,
    server: String,
    encrypt: bool,

    sharing: Sharing,
    share_error: Option<String>,
    local_devices: Vec<UsbDeviceInfo>,
    /// VID:PID pairs ticked for sharing. The server cannot tell two identical
    /// devices apart either.
    selected: BTreeSet<(u16, u16)>,
    require_encryption: bool,
}

impl App {
    fn new(remote: Remote, sharing: Sharing) -> Self {
        let mut app = Self {
            tab: Tab::Use,
            remote,
            server: String::new(),
            encrypt: false,
            sharing,
            share_error: None,
            local_devices: Vec::new(),
            selected: BTreeSet::new(),
            require_encryption: false,
        };
        app.refresh_local();
        app
    }

    fn refresh_local(&mut self) {
        match windows_usb::enumerate_usb_devices() {
            Ok(devices) => {
                self.selected.retain(|id| {
                    devices.iter().any(|d| d.share.is_ready() && (d.vendor_id, d.product_id) == *id)
                });
                self.local_devices = devices;
                self.share_error = None;
            },
            Err(e) => self.share_error = Some(format!("Cannot list the USB devices: {e}")),
        }
    }

    fn start_sharing(&mut self) {
        let config = ServerConfig {
            allowed_vid_pid: self.selected.iter().copied().collect(),
            // The user has just chosen the devices.
            require_confirmation: false,
            encryption_enabled: self.require_encryption,
            ..ServerConfig::default()
        };
        self.share_error =
            self.sharing.start(config).err().map(|e| format!("Cannot start sharing: {}", e.kind()));
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let snapshot = self.remote.snapshot();
        egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Use, "Use remote devices");
                ui.selectable_value(&mut self.tab, Tab::Share, "Share devices of this PC");
            });
            ui.add_space(4.0);
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match self.tab {
                Tab::Use => self.use_tab(ui, &snapshot),
                Tab::Share => self.share_tab(ui),
            });
        });
        ctx.request_repaint_after(REFRESH_INTERVAL);
    }

    /// The driver would keep the devices after the window is closed.
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.remote.disconnect_all();
        self.sharing.stop();
    }
}

// Using remote devices.
impl App {
    fn use_tab(&mut self, ui: &mut Ui, snapshot: &Snapshot) {
        self.driver_notice(ui, snapshot);
        if !snapshot.connections.is_empty() {
            ui.heading("Connections");
            self.connections(ui, snapshot);
            ui.add_space(12.0);
        }

        ui.heading("Find a device");
        ui.horizontal(|ui| {
            let label = ui.label("Server address");
            let input = ui
                .add(egui::TextEdit::singleline(&mut self.server).hint_text("192.168.1.10"))
                .labelled_by(label.id);
            let enter = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("List devices").clicked() || enter {
                self.remote.list(self.server.clone(), self.encrypt);
            }
        });
        ui.checkbox(&mut self.encrypt, "Encrypt the connection (AnyPlug servers only)")
            .on_hover_text(
                "Traffic then passes through AnyPlug instead of going straight to the driver, \
                 which adds a little latency. Keep AnyPlug running while it is connected.",
            );
        self.servers(ui, snapshot);
        ui.add_space(8.0);
        self.listing(ui, snapshot);
    }

    fn driver_notice(&mut self, ui: &mut Ui, snapshot: &Snapshot) {
        let Some(status) = &snapshot.driver else { return };
        let Some(problem) = status.problem() else { return };
        ui.group(|ui| {
            ui.label(
                RichText::new(match status {
                    DriverStatus::AccessDenied(_) => "The USB driver cannot be used",
                    DriverStatus::Incompatible(_) => "The USB driver needs another version",
                    _ => "One more thing to install",
                })
                .strong(),
            );
            ui.label(capitalized(problem));
            ui.horizontal(|ui| {
                if !matches!(status, DriverStatus::AccessDenied(_))
                    && ui.button("Open the driver download page").clicked()
                {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(RELEASES_URL));
                }
                if ui.button("Check again").clicked() {
                    self.remote.check_driver();
                }
            });
        });
        ui.add_space(12.0);
    }

    fn connections(&mut self, ui: &mut Ui, snapshot: &Snapshot) {
        for (key, connection) in &snapshot.connections {
            ui.horizontal(|ui| {
                let (color, text) = match &connection.state {
                    ConnectionState::Connecting => (Color32::GRAY, "Connecting"),
                    ConnectionState::Connected => (Color32::from_rgb(0, 150, 80), "Connected"),
                    ConnectionState::Reconnecting(_) => {
                        (Color32::from_rgb(200, 120, 0), "Reconnecting")
                    },
                    ConnectionState::Disconnecting => (Color32::GRAY, "Disconnecting"),
                    ConnectionState::Failed(_) => (ui.visuals().error_fg_color, "Not connected"),
                };
                ui.colored_label(color, text);
                ui.label(format!("{}  {} on {}", connection.name, key.busid, key.server));
                let action = match connection.state {
                    ConnectionState::Disconnecting => None,
                    ConnectionState::Failed(_) => Some("Dismiss"),
                    ConnectionState::Connecting => Some("Cancel"),
                    _ => Some("Disconnect"),
                };
                if action.is_some_and(|text| ui.button(text).clicked()) {
                    self.remote.disconnect(key);
                }
            });
            match &connection.state {
                ConnectionState::Reconnecting(reason) => {
                    ui.weak(format!("Trying again: {reason}"));
                },
                ConnectionState::Failed(reason) => {
                    ui.colored_label(ui.visuals().error_fg_color, capitalized(reason));
                },
                _ => {},
            }
        }
    }

    fn servers(&mut self, ui: &mut Ui, snapshot: &Snapshot) {
        ui.horizontal(|ui| {
            let search = egui::Button::new("Search the network");
            if ui.add_enabled(!snapshot.discovering, search).clicked() {
                self.remote.discover();
            }
            if snapshot.discovering {
                ui.spinner();
            }
        });
        if snapshot.discovering {
            return;
        }
        if let Some(error) = &snapshot.discovery_error {
            ui.colored_label(ui.visuals().error_fg_color, format!("Search failed: {error}"));
        }
        let Some(servers) = &snapshot.servers else { return };
        if servers.is_empty() {
            ui.weak(
                "No server answered. Search only covers the local network; for others, and over \
                 a VPN such as Tailscale, enter the address.",
            );
        }
        for server in servers {
            if ui.link(server).clicked() {
                self.server.clone_from(server);
                self.remote.list(server.clone(), self.encrypt);
            }
        }
    }

    fn listing(&mut self, ui: &mut Ui, snapshot: &Snapshot) {
        match &snapshot.listing {
            Listing::None => {},
            Listing::Loading => {
                ui.spinner();
            },
            Listing::Failed(error) => {
                ui.colored_label(ui.visuals().error_fg_color, capitalized(error));
            },
            Listing::Devices { server, devices, .. } if devices.is_empty() => {
                ui.label(format!("{server} has no device to offer."));
            },
            Listing::Devices { server, encrypt, devices } => {
                ui.label(RichText::new(format!("Devices on {server}")).strong());
                let ready = snapshot.driver == Some(DriverStatus::Ready);
                for device in devices {
                    let key = DeviceKey { server: server.clone(), busid: device.busid.clone() };
                    let active = snapshot
                        .connections
                        .get(&key)
                        .is_some_and(|c| !matches!(c.state, ConnectionState::Failed(_)));
                    ui.horizontal(|ui| {
                        let connect = egui::Button::new("Connect");
                        if ui.add_enabled(ready && !active, connect).clicked() {
                            self.remote.connect(key, device.name.clone(), *encrypt);
                        }
                        ui.label(format!("{}  {}", device.name, device.busid));
                    });
                }
            },
        }
    }
}

// Sharing local devices.
impl App {
    fn share_tab(&mut self, ui: &mut Ui) {
        let status = self.sharing.status();
        ui.horizontal(|ui| {
            if status.is_some() {
                if ui.button("Stop sharing").clicked() {
                    self.sharing.stop();
                }
            } else {
                let start = egui::Button::new("Start sharing");
                if ui.add_enabled(!self.selected.is_empty(), start).clicked() {
                    self.start_sharing();
                }
            }
            if ui.button("Refresh").clicked() {
                self.refresh_local();
            }
        });
        match status {
            Some((port, in_use)) => {
                ui.label(format!("Sharing on port {port}, {in_use} in use by others"));
            },
            None if self.selected.is_empty() => {
                ui.weak("Select the devices to share.");
            },
            None => {},
        }
        let failure = self
            .share_error
            .clone()
            .or_else(|| self.sharing.last_failure().map(|e| format!("Sharing ended: {e}")));
        if let Some(error) = failure {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let editable = status.is_none();
        ui.add_enabled(
            editable,
            egui::Checkbox::new(&mut self.require_encryption, "Only accept encrypted connections"),
        );
        ui.add_space(8.0);

        let (ready, blocked): (Vec<_>, Vec<_>) =
            self.local_devices.iter().partition(|d| d.share.is_ready());
        ui.heading("Devices that can be shared");
        if ready.is_empty() {
            ui.label("None of the connected devices has the WinUSB driver that sharing needs.");
        }
        for device in ready {
            let id = (device.vendor_id, device.product_id);
            let mut selected = self.selected.contains(&id);
            let text = device.label();
            if ui.add_enabled(editable, egui::Checkbox::new(&mut selected, text)).changed() {
                if selected {
                    self.selected.insert(id);
                } else {
                    self.selected.remove(&id);
                }
            }
        }
        if blocked.is_empty() {
            return;
        }
        ui.add_space(8.0);
        ui.heading("Other devices");
        for device in blocked {
            ui.label(device.label());
            ui.weak(capitalized(&device.share.summary()));
        }
        ui.add_space(4.0);
        ui.label(WINUSB_ADVICE);
        ui.hyperlink_to("Open the Zadig website", ZADIG_URL);
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}
