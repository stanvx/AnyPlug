//! USB/IP Server — CLI entry point.

use std::io::IsTerminal;
use std::time::Duration;

use clap::{Parser, Subcommand};
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

use usbip_core::address::listen;
use usbip_core::device_id::DeviceId;
use usbip_core::error::UsbIpResult;
use usbip_core::keyring::{Keyring, Role};
use usbip_core::{state, tailscale};
use usbip_server::api_access::{self, ApiOptions};
use usbip_server::usb_backend::{make_test_entry, FakeBackend};
use usbip_server::virtual_gamepad::{run_script, Gamepad, GamepadBackend};
use usbip_server::{metrics, pairing_cli, BandwidthLimit, Server, ServerConfig};

#[derive(Parser, Debug, Clone, PartialEq)]
#[command(name = "usbip-server", version)]
#[command(about = "USB/IP Server — Export USB devices over the network")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// IP address or host name to listen on. The default `::` is every address,
    /// IPv4 and IPv6; `0.0.0.0` is every IPv4 address
    #[arg(short, long, default_value = "::")]
    pub bind: String,

    /// Bind to the IP address of the named network interface (e.g. `en0`).
    /// If set, the interface is resolved to a single IPv4 address at
    /// startup. Falls back to `--bind` if the interface cannot be resolved
    /// (e.g. interface is down).
    #[arg(long, value_name = "IFACE")]
    pub bind_iface: Option<String>,

    /// Listen only on this machine's Tailscale address, so that nobody outside
    /// the tailnet can connect. Fails if Tailscale is not connected. Clients
    /// still have to be paired
    #[arg(long, conflicts_with_all = ["bind", "bind_iface"])]
    pub tailscale: bool,

    /// TCP port (default: 3240)
    #[arg(short, long, default_value_t = 3240)]
    pub port: u16,

    /// REST API + WebSocket port. When set, the server runs the USB/IP
    /// wire listener and the axum API in parallel. Omit for wire-only.
    #[arg(long, default_missing_value = "3241", num_args = 0..=1)]
    pub api_port: Option<u16>,

    /// Only allow these VID:PID pairs (can be specified multiple times)
    #[arg(long, value_parser = parse_vid_pid)]
    pub allow: Vec<(u16, u16)>,

    /// Let anybody who can reach the port use the devices, without pairing and
    /// without encryption. Needed for clients that cannot pair, such as the
    /// kernel's own usbip tool
    #[arg(long)]
    pub allow_unpaired: bool,

    /// Old name of --allow-unpaired
    #[arg(long, hide = true)]
    pub no_confirm: bool,

    /// Let paired clients leave the USB data unencrypted if they ask for it
    /// (`usbip-client --plaintext`), which saves a little latency. Only for
    /// networks that protect the traffic themselves, such as Tailscale
    #[arg(long, conflicts_with = "encrypt")]
    pub allow_plaintext: bool,

    /// Refuse every client that is not paired and encrypted, whatever the other
    /// options say
    #[arg(long)]
    pub encrypt: bool,

    /// Address for the REST API. Whoever has its token can control this
    /// server, and the connection is not encrypted, so put a TLS proxy in front
    /// before opening it to a network
    #[arg(long, value_name = "ADDRESS", default_value = "127.0.0.1")]
    pub api_bind: String,

    /// Host name under which browsers may use the REST API, besides localhost,
    /// the name of this computer, and IP addresses (repeatable)
    #[arg(long, value_name = "NAME")]
    pub api_allow_host: Vec<String>,

    /// Web site that may use the REST API, such as the web console at
    /// http://localhost:3000 (repeatable)
    #[arg(long, value_name = "ORIGIN")]
    pub api_allow_origin: Vec<String>,

    /// Prometheus metrics port (if set, serves /metrics on this port)
    #[arg(long)]
    pub metrics_port: Option<u16>,

    /// Use a fake USB backend with the given `busid:vid:pid` entries
    /// (repeatable). For local development on machines without real
    /// USB devices. Example: `--fake-devices 1-1:046d:c261 --fake-devices 1-2:8087:0024`.
    #[arg(long = "fake-devices", value_parser = parse_fake_device, value_name = "BUSID:VID:PID")]
    pub fake_devices: Vec<(String, u16, u16)>,

    /// Export only a virtual gamepad, whose input is read from this file or
    /// named pipe. For tests; `virtual_gamepad/script.rs` has the format
    #[arg(long, value_name = "SCRIPT", conflicts_with = "fake_devices")]
    pub virtual_gamepad: Option<std::path::PathBuf>,
}

impl Default for Cli {
    fn default() -> Self {
        Self::parse_from(["usbip-server"])
    }
}

#[derive(Subcommand, Debug, Clone, PartialEq)]
pub enum Commands {
    /// List exportable USB devices
    List,
    /// Show a code with which another computer can pair with this server
    Pair {
        /// Time until the code expires
        #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u64).range(1..=60))]
        minutes: u64,

        /// Let the new client use only this device, such as 046d:c261
        /// (repeatable). Default: all that the server shares
        #[arg(long, value_name = "VID:PID")]
        allow: Vec<DeviceId>,
    },
    /// List the paired clients
    Clients,
    /// Choose which devices a paired client may use
    Limit {
        /// Name or fingerprint from the list
        client: String,

        /// Let it use only this device, such as 046d:c261 (repeatable)
        #[arg(long, value_name = "VID:PID", required_unless_present = "all")]
        allow: Vec<DeviceId>,

        /// Let it use every device that the server shares
        #[arg(long, conflicts_with = "allow")]
        all: bool,
    },
    /// Remove a paired client and end its sessions
    Revoke {
        /// Name or fingerprint from the list
        client: String,
    },
    /// Print the token for the REST API and the web console
    Token {
        /// Replace the token, so that the old one stops working
        #[arg(long)]
        renew: bool,
    },
}

fn parse_vid_pid(s: &str) -> Result<(u16, u16), String> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 2 {
        return Err("format: VID:PID (e.g., 046d:c261)".to_string());
    }
    let vid = u16::from_str_radix(parts[0], 16).map_err(|e| e.to_string())?;
    let pid = u16::from_str_radix(parts[1], 16).map_err(|e| e.to_string())?;
    Ok((vid, pid))
}

fn parse_fake_device(s: &str) -> Result<(String, u16, u16), String> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 3 {
        return Err("format: BUSID:VID:PID (e.g., 1-1:046d:c261)".to_string());
    }
    let busid = parts[0].to_string();
    if !busid.contains('-') {
        return Err("busid must be of the form BUSNUM-DEVNUM (e.g. 1-1)".to_string());
    }
    let vid = u16::from_str_radix(parts[1], 16).map_err(|e| e.to_string())?;
    let pid = u16::from_str_radix(parts[2], 16).map_err(|e| e.to_string())?;
    Ok((busid, vid, pid))
}

/// Resolve the bind address to a single IP string.
///
/// Precedence: if `iface` is set, look up that interface's primary
/// IPv4 address and use it. If the lookup fails, fall back to the
/// explicit `bind` value (so the server can still come up on a host
/// that lacks the requested interface — e.g. a server that was
/// previously running on `en0` and is now on `eth0`).
///
/// `lookup` is injected so the resolver can be tested without touching
/// the host's real network interfaces.
pub fn resolve_bind_address(
    bind: &str,
    iface: Option<&str>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> UsbIpResult<String> {
    match iface {
        Some(name) => match lookup(name) {
            Some(ip) => Ok(ip),
            None => {
                tracing::warn!(
                    iface = %name,
                    "could not resolve --bind-iface; falling back to --bind"
                );
                Ok(bind.to_string())
            },
        },
        None => Ok(bind.to_string()),
    }
}

/// Look up the primary IPv4 address of a network interface by name.
///
/// Returns `None` if the interface has no IPv4 address, doesn't exist,
/// or the platform doesn't support the lookup API.
pub fn lookup_interface_ip(name: &str) -> Option<String> {
    interface_lookup::lookup(name)
}

#[cfg(unix)]
mod interface_lookup {
    /// Look up the primary IPv4 address of `name` via `getifaddrs`.
    pub fn lookup(name: &str) -> Option<String> {
        // SAFETY: `getifaddrs` returns a linked list of `ifaddrs` nodes
        // for every interface on the host. We free the head pointer with
        // `freeifaddrs` and only read `ifa_name` (C string) and `ifa_addr`
        // (sockaddr). The list is allocated by libc and remains valid
        // until `freeifaddrs` is called.
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: `head` is a valid out-pointer for `getifaddrs`.
        if unsafe { libc::getifaddrs(&mut head) } != 0 {
            return None;
        }

        let mut result: Option<String> = None;
        let mut cursor = head;
        while !cursor.is_null() {
            // SAFETY: `cursor` is a valid `ifaddrs` node until we walk past it.
            let ifa = unsafe { &*cursor };
            // SAFETY: `ifa_name` is a NUL-terminated C string owned by libc.
            let ifa_name = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) }.to_str().unwrap_or("");
            if ifa_name == name && !ifa.ifa_addr.is_null() {
                // SAFETY: `ifa_addr` is a `sockaddr` for the family the
                // node describes. We've already checked non-null.
                let sa_family = unsafe { (*ifa.ifa_addr).sa_family } as i32;
                if sa_family == libc::AF_INET {
                    // SAFETY: `AF_INET` guarantees the address is a
                    // `sockaddr_in`; cast and read the IPv4 byte.
                    let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                    let octets = sin.sin_addr.s_addr.to_ne_bytes();
                    result =
                        Some(format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3]));
                    break;
                }
            }
            cursor = ifa.ifa_next;
        }

        // SAFETY: `head` was returned by `getifaddrs` and is the only
        // pointer we need to free — `ifa_next` walks the list in place.
        unsafe { libc::freeifaddrs(head) };
        result
    }
}

#[cfg(not(unix))]
mod interface_lookup {
    /// Stub for non-Unix platforms (e.g. Windows). The CLI flag is
    /// accepted but the lookup always returns `None`; the operator
    /// can still use `--bind` directly.
    pub fn lookup(_name: &str) -> Option<String> {
        None
    }
}

/// Resolves on SIGINT or SIGTERM. The handlers are installed immediately.
#[cfg(unix)]
fn termination_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    use tokio::signal::unix::{signal, SignalKind};

    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {},
            _ = terminate.recv() => {},
        }
    })
}

#[cfg(not(unix))]
fn termination_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    Ok(async {
        let _ = tokio::signal::ctrl_c().await;
    })
}

/// A service runs as root, and pairing with the keys of another user has no
/// effect on it.
fn stop_without_sudo() {
    let own_server_runs =
        || Ok::<_, usbip_core::UsbIpError>(state::StateDir::open(None)?.server_is_running());
    if state::root_has_other_keys() && !own_server_runs().unwrap_or(false) {
        eprintln!("Error: the server of this computer runs as root, so this needs root too:");
        let arguments: Vec<_> = std::env::args().skip(1).collect();
        eprintln!("  sudo usbip-server {}", arguments.join(" "));
        std::process::exit(1);
    }
}

/// The commands that change who may connect.
async fn manage(command: &Commands) -> UsbIpResult<()> {
    stop_without_sudo();
    let keyring = Keyring::open(None)?;
    match command {
        Commands::Pair { minutes, allow } => {
            let signal = termination_signal()?;
            tokio::select! {
                paired = pairing_cli::pair(&keyring, Duration::from_secs(minutes * 60), allow) => paired,
                _ = signal => Ok(()),
            }
        },
        Commands::Clients => pairing_cli::list(&keyring, Role::Client),
        Commands::Limit { client, allow, all } => {
            pairing_cli::limit(&keyring, client, (!all).then(|| allow.clone()))
        },
        Commands::Revoke { client } => pairing_cli::revoke(&keyring, Role::Client, client),
        Commands::Token { renew } => {
            println!("{}", api_access::token(keyring.state(), *renew)?);
            Ok(())
        },
        Commands::List => Ok(()),
    }
}

/// Name of a device according to Linux. Other systems tell it only for an open
/// device.
fn product_name(sysfs_path: &str) -> String {
    let read = |file| std::fs::read_to_string(format!("{sysfs_path}/{file}")).unwrap_or_default();
    format!("{} {}", read("manufacturer").trim(), read("product").trim()).trim().to_string()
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
    match &cli.command {
        None | Some(Commands::List) => {},
        Some(command) => return manage(command).await,
    }
    if cli.no_confirm {
        tracing::warn!("--no-confirm is deprecated, use --allow-unpaired");
    }

    // Resolve --bind-iface (if set) to a single IP.
    let bind_address = if cli.tailscale {
        // No fallback: listening elsewhere would expose the devices.
        tailscale::own_address().await?.to_string()
    } else {
        resolve_bind_address(&cli.bind, cli.bind_iface.as_deref(), &lookup_interface_ip)?
    };

    let config = ServerConfig {
        bind_address,
        port: cli.port,
        allowed_vid_pid: cli.allow,
        require_pairing: !(cli.allow_unpaired || cli.no_confirm),
        allow_plaintext: cli.allow_plaintext,
        encryption_enabled: cli.encrypt,
        name: None,
        state_dir: None,
        tcp_nodelay: true,
        max_bandwidth: BandwidthLimit::unlimited(),
        per_client_bandwidth: None,
    };

    let server = if let Some(script) = cli.virtual_gamepad {
        let (backend, bus) = GamepadBackend::new();
        let gamepad = Gamepad::new(0);
        bus.plug(gamepad.clone());
        std::thread::spawn(move || {
            let played = std::fs::File::open(&script)
                .map_err(|e| e.to_string())
                .and_then(|file| run_script(&gamepad, std::io::BufReader::new(file)));
            if let Err(e) = played {
                tracing::error!("{}: {e}", script.display());
            }
        });
        Server::with_backend(config.clone(), Box::new(backend)).await?
    } else if cli.fake_devices.is_empty() {
        Server::new(config.clone()).await?
    } else {
        let entries: Vec<_> = cli
            .fake_devices
            .iter()
            .map(|(busid, vid, pid)| make_test_entry(busid, *vid, *pid))
            .collect();
        let backend = Box::new(FakeBackend::new(entries));
        Server::with_backend(config.clone(), backend).await?
    };

    // Set encryption metric
    if cli.encrypt {
        metrics::ENCRYPTION_ENABLED.set(1);
    }

    // Start the Prometheus metrics server if a port was specified
    if let Some(metrics_port) = cli.metrics_port {
        let metrics_router = metrics::build_metrics_router();
        let metrics_listener = listen(&config.bind_address, metrics_port).await?;
        tracing::info!("Prometheus metrics listening on {}", metrics_listener.local_addr()?);
        tokio::spawn(async move {
            axum::serve(metrics_listener, metrics_router).await.unwrap_or_else(|e| {
                tracing::error!("Metrics server error: {}", e);
            });
        });
    }

    match cli.command {
        Some(_) => {
            let devices = server.exportable_devices().await;
            if devices.is_empty() {
                println!("No USB devices found.");
            } else {
                println!("  {:<10}  {:<9}  NAME", "BUS ID", "VID:PID");
            }
            for dev in devices {
                println!(
                    "  {:<10}  {:04x}:{:04x}  {}",
                    dev.busid_str(),
                    dev.vid(),
                    dev.pid(),
                    product_name(dev.path_str())
                );
            }
        },
        None => {
            let signal = termination_signal()?;
            let serve = async {
                match cli.api_port {
                    Some(port) => {
                        let options = ApiOptions {
                            bind_address: cli.api_bind,
                            port,
                            allowed_hosts: cli.api_allow_host,
                            allowed_origins: cli.api_allow_origin,
                        };
                        server.run_with_api(options).await
                    },
                    None => server.run().await,
                }
            };
            tokio::pin!(serve);
            tokio::select! {
                result = &mut serve => result?,
                _ = signal => {
                    tracing::info!("shutting down");
                    server.shutdown();
                    serve.await?;
                },
            }
        },
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_default_has_no_api_port() {
        // Omitting --api-port: wire-only behaviour (matches today's default).
        let cli = Cli::parse_from(["usbip-server"]);
        assert_eq!(cli.api_port, None, "no --api-port should mean None");
        assert_eq!(cli.port, 3240);
        assert_eq!(cli.bind, "::");
    }

    #[test]
    fn cli_api_port_with_value() {
        // `--api-port 5000` → Some(5000).
        let cli = Cli::parse_from(["usbip-server", "--api-port", "5000"]);
        assert_eq!(cli.api_port, Some(5000));
    }

    #[test]
    fn cli_api_port_without_value_defaults_to_3241() {
        // `--api-port` (no value) → Some(3241), per acceptance criteria.
        let cli = Cli::parse_from(["usbip-server", "--api-port"]);
        assert_eq!(cli.api_port, Some(3241));
    }

    #[test]
    fn cli_bind_iface_flag_accepted() {
        // `--bind-iface en0` → bind_iface is Some("en0"); bind stays at default.
        let cli = Cli::parse_from(["usbip-server", "--bind-iface", "en0"]);
        assert_eq!(cli.bind_iface.as_deref(), Some("en0"));
    }

    #[test]
    fn unpaired_clients_need_a_flag() {
        let cli = Cli::parse_from(["usbip-server"]);
        assert!(!cli.allow_unpaired && !cli.no_confirm && !cli.allow_plaintext);
        assert_eq!(cli.api_bind, "127.0.0.1");
        assert!(Cli::parse_from(["usbip-server", "--no-confirm"]).no_confirm);
        assert!(Cli::try_parse_from(["usbip-server", "--encrypt", "--allow-plaintext"]).is_err());
    }

    #[test]
    fn cli_tailscale_excludes_other_addresses() {
        assert!(Cli::parse_from(["usbip-server", "--tailscale"]).tailscale);
        let both = ["usbip-server", "--tailscale", "--bind", "0.0.0.0"];
        assert!(Cli::try_parse_from(both).is_err());
    }

    type LookupFn = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

    #[test]
    fn resolve_bind_address_uses_iface_ip() {
        // When --bind-iface is set, resolve_bind_address must use the
        // resolver to translate the interface name into an IP, not the
        // --bind default. The resolver is injected so the test does not
        // depend on the host's real network interfaces.
        let lookup: LookupFn = Box::new(|name| match name {
            "en0" => Some("192.168.1.21".to_string()),
            _ => None,
        });
        let got = resolve_bind_address("0.0.0.0", Some("en0"), &lookup).unwrap();
        assert_eq!(got, "192.168.1.21");
    }

    #[test]
    fn resolve_bind_address_falls_back_when_iface_missing() {
        // If the interface cannot be resolved, fall back to the --bind
        // value rather than crashing — the user may have brought the
        // interface up later, or be running on a host with no resolvable
        // interfaces.
        let lookup: LookupFn = Box::new(|_| None);
        let got = resolve_bind_address("10.0.0.5", Some("eth9"), &lookup).unwrap();
        assert_eq!(got, "10.0.0.5");
    }

    #[test]
    fn resolve_bind_address_passthrough_when_no_iface() {
        // No --bind-iface: the resolver is never consulted; --bind is
        // returned unchanged.
        let lookup: LookupFn =
            Box::new(|_| panic!("resolver must not be called without --bind-iface"));
        let got = resolve_bind_address("127.0.0.1", None, &lookup).unwrap();
        assert_eq!(got, "127.0.0.1");
    }

    #[tokio::test]
    async fn bind_address_from_iface_resolution_binds_only_to_that_ip() {
        // The audit's acceptance criterion: when --bind-iface resolves
        // to a specific IP, the listener must bind only to that IP,
        // not 0.0.0.0. We exercise the resolution + bind path on
        // 127.0.0.1 (loopback, always present) and verify the
        // resulting socket reports that address — not 0.0.0.0.
        let lookup: LookupFn =
            Box::new(|name| if name == "lo0" { Some("127.0.0.1".into()) } else { None });
        let resolved = resolve_bind_address("0.0.0.0", Some("lo0"), &lookup).unwrap();
        // Bind on an ephemeral port at the resolved address.
        let listener = tokio::net::TcpListener::bind(format!("{resolved}:0")).await.unwrap();
        let local = listener.local_addr().unwrap();
        assert_eq!(local.ip().to_string(), "127.0.0.1");
        assert_ne!(local.ip().to_string(), "0.0.0.0");
        drop(listener);
    }
}
