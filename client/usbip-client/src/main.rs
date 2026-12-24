//! USB/IP Client — CLI entry point.
//!
//! Supports both foreground connection mode and a persistent daemon mode
//! with Unix domain socket control.

use clap::{Parser, Subcommand};
use std::io::IsTerminal;
#[cfg(unix)]
use std::path::PathBuf;
use std::str::FromStr;
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

#[cfg(unix)]
use usbip_client::daemon::{termination_signal, DaemonCommand, DaemonConfig, DaemonManager};
use usbip_client::{Client, ClientConfig, Security};
use usbip_core::address::ServerAddr;
use usbip_core::error::{ErrorKind, UsbIpError, UsbIpResult};
use usbip_core::keyring::Role;
use usbip_core::pairing_code::PairingCode;
use usbip_core::tailscale::TailscaleServer;
use usbip_core::USBIP_PORT;

#[derive(Parser)]
#[command(name = "usbip-client", version)]
#[command(about = "USB/IP Client — Import USB devices over the network")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

/// Paired servers are always authenticated and encrypted. A server that was
/// never paired is used without protection, unless one of these is given.
#[derive(clap::Args, Clone, Copy)]
struct SecurityArgs {
    /// Fail if the server is not paired
    #[arg(long)]
    encrypt: bool,
    /// Authenticate a paired server, but do not encrypt the USB data. Somebody
    /// on the way could then read it or take over the connection. Only for
    /// networks that protect the traffic themselves, such as Tailscale. The
    /// server needs --allow-plaintext
    #[arg(long, conflicts_with = "encrypt")]
    plaintext: bool,
}

impl SecurityArgs {
    fn get(self) -> Security {
        Security::from_flags(self.encrypt, self.plaintext)
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Pair with a server, so that it lets this computer use its devices
    Pair {
        /// Server: host name or IP address, optionally with :port
        #[arg(value_parser = parse::<ServerAddr>)]
        server: ServerAddr,
        /// Code shown by `usbip-server pair` on the server; asked for if left
        /// out
        #[arg(value_parser = parse::<PairingCode>)]
        code: Option<PairingCode>,
        /// Name of this computer in the list of the server
        #[arg(long)]
        name: Option<String>,
    },
    /// List the paired servers
    Servers,
    /// Forget a paired server
    Unpair {
        /// Name, address or fingerprint from the list
        server: String,
    },
    /// Discover USB/IP servers on the local network (mDNS) or in a tailnet
    Discover {
        /// Ask the online peers of the local Tailscale client instead
        #[arg(long)]
        tailscale: bool,
        /// Port to try on Tailscale peers
        #[arg(long, default_value_t = USBIP_PORT, requires = "tailscale")]
        port: u16,
    },
    /// List devices exported by a server
    List {
        /// Server: host name or IP address, optionally with :port
        #[arg(value_parser = parse::<ServerAddr>)]
        server: ServerAddr,
        #[command(flatten)]
        security: SecurityArgs,
    },
    /// Import a USB device from a server (foreground mode)
    Connect {
        /// Server: host name or IP address, optionally with :port
        #[arg(value_parser = parse::<ServerAddr>)]
        server: ServerAddr,
        /// Device bus ID to import
        busid: String,
        /// Don't auto-reconnect on disconnect
        #[arg(long)]
        no_reconnect: bool,
        #[command(flatten)]
        security: SecurityArgs,
    },
    /// Run as persistent background daemon
    #[cfg(unix)]
    Daemon {
        /// Path to config file (default: /etc/usbip-client/config.toml)
        #[arg(long, short)]
        config: Option<PathBuf>,
    },
    /// Control a running daemon via its Unix socket
    #[cfg(unix)]
    #[command(name = "daemon-ctl")]
    DaemonCtl {
        /// Path to the daemon's Unix socket (default: auto-detect)
        #[arg(long, short)]
        socket: Option<PathBuf>,
        #[command(subcommand)]
        action: DaemonCtlAction,
    },
}

#[cfg(unix)]
#[derive(Subcommand)]
enum DaemonCtlAction {
    /// Tell the daemon to connect and import a device
    Connect {
        /// Server: host name or IP address, optionally with :port
        #[arg(value_parser = parse::<ServerAddr>)]
        server: ServerAddr,
        /// Device bus ID to import
        busid: String,
        #[command(flatten)]
        security: SecurityArgs,
    },
    /// Tell the daemon to disconnect a device
    Disconnect {
        /// Device bus ID to disconnect
        busid: String,
    },
    /// Query daemon status
    Status,
    /// Shut down the daemon gracefully
    Shutdown,
}

/// Parse an argument. Errors come without the ID and category they have in logs.
fn parse<T: FromStr<Err = UsbIpError>>(text: &str) -> Result<T, String> {
    text.parse().map_err(|e: UsbIpError| match e.kind() {
        ErrorKind::InvalidMessage(message) => message.clone(),
        other => other.to_string(),
    })
}

/// Linux lets only root attach devices, and root has its own keys. Find that
/// out before a pairing code is used up.
#[cfg(target_os = "linux")]
fn stop_without_sudo(command: &Commands) {
    use usbip_core::state::uses_own_keys;
    const ATTACH: &str = "/sys/devices/platform/vhci_hcd.0/attach";
    let needs_root = matches!(command, Commands::Pair { .. } | Commands::Connect { .. });
    if needs_root
        && uses_own_keys()
        && std::fs::OpenOptions::new().write(true).open(ATTACH).is_err()
    {
        eprintln!("Error: using USB devices needs root on Linux, and root has its own pairings:");
        let arguments: Vec<_> = std::env::args().skip(1).collect();
        eprintln!("  sudo usbip-client {}", arguments.join(" "));
        std::process::exit(1);
    }
}

/// Keeps the code out of the process list and the shell history.
fn ask_code() -> UsbIpResult<PairingCode> {
    eprint!("Pairing code: ");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    line.parse()
}

fn computer_name() -> String {
    gethostname::gethostname().to_string_lossy().into_owned()
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        tracing::debug!(correlation_id = %e.correlation_id(), category = %e.category(), "failed");
        eprintln!("Error: {}", e.kind());
        std::process::exit(1);
    }
}

async fn run() -> UsbIpResult<()> {
    tracing_subscriber::registry()
        .with(fmt::layer().with_ansi(std::io::stdout().is_terminal()))
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let cli = Cli::parse();
    #[cfg(target_os = "linux")]
    stop_without_sudo(&cli.command);

    match cli.command {
        Commands::Discover { tailscale: true, port } => {
            let client = Client::new(ClientConfig::default())?;
            print_tailscale_servers(&client.discover_tailscale(port).await?);
        },

        Commands::Discover { .. } => {
            let config = ClientConfig { use_mdns: true, ..Default::default() };
            let client = Client::new(config)?;
            let servers = client.discover_servers()?;

            if servers.is_empty() {
                println!("No USB/IP servers found on the network.");
            } else {
                println!("USB/IP servers found:");
                for addr in servers {
                    println!("  {}", addr);
                }
            }
        },

        Commands::Pair { server, code, name } => {
            let code = match code {
                Some(code) => code,
                None => ask_code()?,
            };
            let name = name.unwrap_or_else(computer_name);
            let client = Client::new(ClientConfig::default())?;
            let paired = client.pair(server.clone(), &code, &name).await?;
            println!("Paired with {} ({}).", paired.name, paired.key.fingerprint());
            let sudo = if cfg!(target_os = "linux") { "sudo " } else { "" };
            println!("Its devices: {sudo}usbip-client list {server}");
        },

        Commands::Servers => {
            let servers = Client::new(ClientConfig::default())?.keyring()?.peers(Role::Server)?;
            if servers.is_empty() {
                println!("Not paired with any server.");
                if usbip_core::state::root_has_other_keys() {
                    println!("root has its own list: sudo usbip-client servers");
                }
            }
            for server in servers {
                let addresses = server.addresses.join(", ");
                println!("  {}  {}  {addresses}", server.name, server.key.fingerprint());
            }
        },

        Commands::Unpair { server } => {
            let keyring = Client::new(ClientConfig::default())?.keyring()?;
            let removed = keyring.revoke(Role::Server, &server)?;
            if removed.is_empty() {
                let message = format!("no paired server is called {server:?}");
                return Err(ErrorKind::NotPaired(message).into());
            }
            removed.iter().for_each(|s| println!("Forgot {} ({})", s.name, s.key.fingerprint()));
        },

        Commands::List { server, security } => {
            let security = security.get();
            let config = ClientConfig { use_mdns: false, security, ..Default::default() };
            let client = Client::new(config)?;
            let devices = client.list_remote_devices(server.clone()).await?;

            if devices.is_empty() {
                println!("No exportable devices on {}", server);
            } else {
                println!("Devices on {}:", server);
                for dev in devices {
                    println!(
                        "  {:04x}:{:04x}  {}  {}",
                        dev.vid(),
                        dev.pid(),
                        dev.busid_str(),
                        dev.path_str(),
                    );
                }
                let sudo = if cfg!(target_os = "linux") { "sudo " } else { "" };
                println!("Use one: {sudo}usbip-client connect {server} BUS-ID");
            }
        },

        Commands::Connect { server, busid, no_reconnect, security } => {
            let config = ClientConfig {
                use_mdns: false,
                auto_reconnect: !no_reconnect,
                security: security.get(),
                ..Default::default()
            };
            connect(Client::new(config)?, server, &busid).await?;
        },

        #[cfg(unix)]
        Commands::Daemon { config } => {
            // Determine config path
            let config_path = match config {
                Some(path) => path,
                None => {
                    // Try default paths, falling back to first writable candidate
                    match DaemonConfig::find_config() {
                        Some(path) => path,
                        None => PathBuf::from("/etc/usbip-client/config.toml"),
                    }
                },
            };

            let daemon_config = DaemonConfig::load(&config_path)?;
            let manager = DaemonManager::new(daemon_config)?;
            println!("Starting USB/IP client daemon...");
            manager.run().await?;
        },
        #[cfg(unix)]
        Commands::DaemonCtl { socket, action } => {
            // Determine socket path
            let socket_path = match socket {
                Some(path) => path,
                None => {
                    // Try to auto-detect from config
                    match DaemonConfig::find_config() {
                        Some(cfg_path) => {
                            DaemonConfig::load(&cfg_path).map(|cfg| cfg.socket_path).unwrap_or_else(
                                |_| PathBuf::from("/var/run/usbip-client/usbip-client.sock"),
                            )
                        },
                        None => PathBuf::from("/var/run/usbip-client/usbip-client.sock"),
                    }
                },
            };

            if !socket_path.exists() {
                eprintln!(
                    "Error: the client service is not running (there is no {}). \
                     Start it with: sudo systemctl start usbip-client",
                    socket_path.display()
                );
                std::process::exit(1);
            }

            let cmd = match action {
                DaemonCtlAction::Connect { server, busid, security } => {
                    let SecurityArgs { encrypt, plaintext } = security;
                    DaemonCommand::Connect { server, busid, encrypt, plaintext }
                },
                DaemonCtlAction::Disconnect { busid } => DaemonCommand::Disconnect { busid },
                DaemonCtlAction::Status => DaemonCommand::Status,
                DaemonCtlAction::Shutdown => DaemonCommand::Shutdown,
            };

            let response = usbip_client::daemon::send_daemon_command(&socket_path, &cmd).await?;

            if response.status == "ok" {
                println!(
                    "{}",
                    response.message.as_deref().unwrap_or("The client service is running.")
                );
                if let Some(connections) = &response.connections {
                    if connections.is_empty() {
                        println!("  No active connections.");
                    } else {
                        println!("  Connections:");
                        for conn in connections {
                            let state_icon = match conn.state.as_str() {
                                "connected" => "\u{2713}",
                                "connecting" => "...",
                                _ => "!",
                            };
                            println!(
                                "  {} {} ({}) — {}",
                                state_icon, conn.busid, conn.server, conn.state
                            );
                        }
                    }
                }
            } else {
                eprintln!("Error: {}", response.message.as_deref().unwrap_or("unknown error"));
                std::process::exit(1);
            }
        },
    }

    Ok(())
}

fn print_tailscale_servers(servers: &[TailscaleServer]) {
    if servers.is_empty() {
        println!("No online Tailscale peer answers USB/IP requests.");
        return;
    }
    println!("USB/IP servers in the tailnet:");
    for server in servers {
        let devices = match server.devices {
            Some(1) => "1 device".to_string(),
            Some(count) => format!("{count} devices"),
            None => "only for paired computers".to_string(),
        };
        let address = ServerAddr::new(server.host.as_str(), server.port);
        println!("  {address}  {}  {devices}  {}", server.address, server.path);
    }
    if servers.iter().any(|s| s.path.is_relayed()) {
        println!();
        println!("Warning: relayed connections take a detour and add latency to every input.");
        println!("New connections often start relayed; check again in a few seconds, and see");
        println!("docs/TAILSCALE.md if the path does not become direct.");
    }
}

/// Import a device and keep it attached until a signal or a final failure.
async fn connect(client: Client, server: ServerAddr, busid: &str) -> UsbIpResult<()> {
    // Installed first, so a signal during the import cannot leave the device
    // attached.
    let signal = termination_signal()?;
    tokio::pin!(signal);

    println!("Importing device {busid} from {server}...");
    let mut device = tokio::select! {
        imported = client.import_device(server.clone(), busid) => imported?,
        _ = &mut signal => return Ok(()),
    };
    println!(
        "Device imported: {:04x}:{:04x}",
        device.device_entry.vid(),
        device.device_entry.pid(),
    );
    println!("Press Ctrl+C to detach.");

    tokio::select! {
        closed = device.wait_closed() => return closed,
        _ = &mut signal => {},
    }
    println!("Detaching device...");
    device.detach().await;
    Ok(())
}

#[cfg(windows)]
use usbip_client::console::termination_signal;
