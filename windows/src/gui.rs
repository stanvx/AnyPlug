//! The AnyPlug window.

use std::collections::BTreeSet;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Ui};
use usbip_client::vhci::RELEASES_URL;
use usbip_client::DriverStatus;
use usbip_core::keyring::{Peer, Role, DEFAULT_CODE_LIFETIME};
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
    pairing_code: String,

    sharing: Sharing,
    share_error: Option<String>,
    local_devices: Vec<UsbDeviceInfo>,
    /// VID:PID pairs ticked for sharing. The server cannot tell two identical
    /// devices apart either.
    selected: BTreeSet<(u16, u16)>,
    allow_unpaired: bool,
    /// The code on show, as text.
    shown_code: Option<String>,
    /// Computers that may use the devices, read once in a while.
    clients: Vec<Peer>,
    clients_read: Option<Instant>,
}

impl App {
    fn new(remote: Remote, sharing: Sharing) -> Self {
        let mut app = Self {
            tab: Tab::Use,
            remote,
            server: String::new(),
            pairing_code: String::new(),
            sharing,
            share_error: None,
            local_devices: Vec::new(),
            selected: BTreeSet::new(),
            allow_unpaired: false,
            shown_code: None,
            clients: Vec::new(),
            clients_read: None,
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
            require_pairing: !self.allow_unpaired,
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
                self.remote.list(self.server.clone());
            }
        });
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
                self.remote.list(server.clone());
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
            Listing::NotPaired { server, error } => {
                ui.label(RichText::new("Pair this PC with the server first").strong());
                ui.label(format!(
                    "{server} only lets paired computers use its devices. Get a pairing code \
                     there: with \"Pair another computer\" in AnyPlug, or with the command \
                     \"usbip-server pair\"."
                ));
                ui.horizontal(|ui| {
                    let label = ui.label("Pairing code");
                    let input = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.pairing_code)
                                .hint_text("7K2M-Q9XD-4HVT"),
                        )
                        .labelled_by(label.id);
                    let enter = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.button("Pair").clicked() || enter {
                        let code = std::mem::take(&mut self.pairing_code);
                        self.remote.pair(server.clone(), code);
                    }
                });
                if let Some(error) = error {
                    ui.colored_label(ui.visuals().error_fg_color, capitalized(error));
                }
            },
            Listing::Devices { server, devices } => {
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
                            self.remote.connect(key, device.name.clone());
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
    /// The computers that may connect, while sharing.
    fn pairing(&mut self, ui: &mut Ui) {
        let Some(keyring) = self.sharing.keyring().cloned() else { return };
        if self.clients_read.is_none_or(|read| read.elapsed() >= REFRESH_INTERVAL) {
            self.clients_read = Some(Instant::now());
            match keyring.peers(Role::Client) {
                Ok(clients) => self.clients = clients,
                Err(e) => self.share_error = Some(e.kind().to_string()),
            }
            if !keyring.is_pairing_open().unwrap_or(false) {
                self.shown_code = None;
            }
        }
        ui.add_space(8.0);
        ui.heading("Paired computers");
        if self.clients.is_empty() {
            ui.weak("No other computer is paired yet.");
        }
        let mut revoked = None;
        for client in &self.clients {
            ui.horizontal(|ui| {
                ui.label(&client.name);
                ui.weak(client.key.fingerprint());
                if ui.button("Remove").clicked() {
                    revoked = Some(client.key.fingerprint());
                }
            });
        }
        if let Some(fingerprint) = revoked {
            self.clients_read = None;
            if let Err(e) = keyring.revoke(Role::Client, &fingerprint) {
                self.share_error = Some(e.kind().to_string());
            }
        }
        match &self.shown_code {
            Some(code) => {
                ui.label("Enter this code on the other computer within 5 minutes:");
                ui.label(RichText::new(code).monospace().size(24.0));
                if ui.button("Cancel pairing").clicked() {
                    let _ = keyring.close_pairing();
                    self.shown_code = None;
                }
            },
            None => {
                if ui.button("Pair another computer").clicked() {
                    match keyring.open_pairing(DEFAULT_CODE_LIFETIME) {
                        Ok(code) => self.shown_code = Some(code.to_string()),
                        Err(e) => self.share_error = Some(e.kind().to_string()),
                    }
                }
            },
        }
    }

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
            egui::Checkbox::new(&mut self.allow_unpaired, "Let computers in without pairing"),
        )
        .on_hover_text(
            "Anybody on the network can then use the shared devices, and the traffic is not \
             encrypted. Only needed for programs that cannot pair, such as usbip on Linux.",
        );
        if !editable {
            self.pairing(ui);
        }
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
