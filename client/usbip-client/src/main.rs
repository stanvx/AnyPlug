//! USB/IP Client — CLI entry point.
//!
//! Supports both foreground connection mode and a persistent daemon mode
//! with Unix domain socket control.

use clap::{Parser, Subcommand};
#[cfg(unix)]
use std::path::PathBuf;
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

#[cfg(unix)]
use usbip_client::daemon::{termination_signal, DaemonCommand, DaemonConfig, DaemonManager};
use usbip_client::{Client, ClientConfig};
use usbip_core::address::ServerAddr;
use usbip_core::error::UsbIpResult;
use usbip_core::tailscale::TailscaleServer;
use usbip_core::USBIP_PORT;

#[derive(Parser)]
#[command(name = "usbip-client")]
#[command(about = "USB/IP Client — Import USB devices over the network")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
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
        server: ServerAddr,
        /// Use an encrypted tunnel (AnyPlug servers only)
        #[arg(long)]
        encrypt: bool,
    },
    /// Import a USB device from a server (foreground mode)
    Connect {
        /// Server: host name or IP address, optionally with :port
        server: ServerAddr,
        /// Device bus ID to import
        busid: String,
        /// Don't auto-reconnect on disconnect
        #[arg(long)]
        no_reconnect: bool,
        /// Use an encrypted tunnel (AnyPlug servers only). Protects against
        /// eavesdropping, but does not verify the identity of the server
        #[arg(long)]
        encrypt: bool,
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
        server: ServerAddr,
        /// Device bus ID to import
        busid: String,
        /// Use an encrypted tunnel (AnyPlug servers only)
        #[arg(long)]
        encrypt: bool,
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

#[tokio::main]
async fn main() -> UsbIpResult<()> {
    tracing_subscriber::registry()
        .with(fmt::layer())
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let cli = Cli::parse();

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

        Commands::List { server, encrypt } => {
            let config = ClientConfig { use_mdns: false, encrypt, ..Default::default() };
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
            }
        },

        Commands::Connect { server, busid, no_reconnect, encrypt } => {
            let config = ClientConfig {
                use_mdns: false,
                auto_reconnect: !no_reconnect,
                encrypt,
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
                    "Error: daemon socket not found at {}. Is the daemon running?",
                    socket_path.display()
                );
                std::process::exit(1);
            }

            let cmd = match action {
                DaemonCtlAction::Connect { server, busid, encrypt } => {
                    DaemonCommand::Connect { server, busid, encrypt }
                },
                DaemonCtlAction::Disconnect { busid } => DaemonCommand::Disconnect { busid },
                DaemonCtlAction::Status => DaemonCommand::Status,
                DaemonCtlAction::Shutdown => DaemonCommand::Shutdown,
            };

            let response = usbip_client::daemon::send_daemon_command(&socket_path, &cmd).await?;

            if response.status == "ok" {
                println!("OK: {}", response.message.as_deref().unwrap_or(""));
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
            None => "needs --encrypt".to_string(),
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

#[cfg(not(unix))]
fn termination_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    Ok(async {
        let _ = tokio::signal::ctrl_c().await;
    })
}
