//! AnyPlug for Windows: the window, the command line, and the service.
//!
//! Started without a command it opens the window.

// A console program on purpose. Shells do not wait for a windowed one, and
// Ctrl-C would not reach it, so devices could not be detached. The window hides
// the console instead, see `hide_own_console`.

use std::time::Duration;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;
use usbip_core::device_id::DeviceId;
use usbip_core::error::UsbIpError;
use usbip_core::keyring::{Keyring, Role};
use usbip_core::pairing_code::PairingCode;
use usbip_server::{pairing_cli, ServerConfig};

mod connect;
mod gui;
mod remote;
mod service;
mod share_state;
mod sharing;
mod windows_usb;

#[derive(Parser)]
#[command(name = "anyplug", version, about = "Share or use USB devices over the network")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Share USB devices of this computer
    #[command(alias = "s")]
    Serve {
        /// Address to listen on
        #[arg(short, long, default_value = "::")]
        bind: String,

        #[arg(short, long, default_value_t = 3240)]
        port: u16,

        /// Only share these devices (e.g. 046d:c261); all if not given
        #[arg(long = "allow", value_name = "VID:PID", value_parser = parse_vid_pid)]
        allowed: Vec<(u16, u16)>,

        /// Let computers in that are not paired, without encryption. Needed
        /// for the usbip tool of Linux
        #[arg(long)]
        allow_unpaired: bool,

        /// Old name of --allow-unpaired
        #[arg(long, hide = true)]
        no_confirm: bool,

        /// Let paired computers leave the USB data unencrypted. Only for
        /// networks that protect the traffic themselves, such as Tailscale
        #[arg(long, conflicts_with = "encrypt")]
        allow_plaintext: bool,

        /// Only paired computers and encrypted connections, whatever the other
        /// options say
        #[arg(long)]
        encrypt: bool,

        /// Used by the Windows service
        #[arg(long)]
        service: bool,
    },

    /// Use a device of another computer; needs the usbip-win2 driver
    #[command(alias = "c")]
    Connect {
        /// Host name or address, with an optional port
        #[arg(required_unless_present = "discover")]
        server: Option<String>,

        /// The device, such as 1-2.3; optional if the server has only one
        #[arg(short, long)]
        busid: Option<String>,

        /// End when the connection is lost instead of restoring it
        #[arg(long)]
        no_reconnect: bool,

        /// Fail if the server is not paired; paired ones are always encrypted
        #[arg(long)]
        encrypt: bool,

        /// Use the first server found on the network
        #[arg(long, conflicts_with = "server")]
        discover: bool,

        /// Has no effect, reconnecting is the default
        #[arg(long, hide = true)]
        auto_reconnect: bool,
    },

    /// List the devices of another computer
    List {
        server: String,

        #[arg(long)]
        encrypt: bool,
    },

    /// Show a code with which another computer can use the devices of this one
    Pair {
        #[command(flatten)]
        of: Installation,

        /// Minutes until the code expires
        #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u64).range(1..=60))]
        minutes: u64,

        /// Let the new client use only this device, such as 046d:c261
        /// (repeatable). Default: all that the server shares
        #[arg(long, value_name = "VID:PID")]
        allow: Vec<DeviceId>,
    },

    /// Pair with a server that shows a code
    PairWith {
        server: String,

        /// Such as 7K2M-Q9XD-4HVT
        code: PairingCode,
    },

    /// List the computers that are paired with this one
    Paired {
        #[command(flatten)]
        of: Installation,
    },

    /// Choose which devices a paired client may use
    Limit {
        #[command(flatten)]
        of: Installation,

        /// Name or fingerprint from the list
        client: String,

        /// Let it use only this device, such as 046d:c261 (repeatable)
        #[arg(long, value_name = "VID:PID", required_unless_present = "all")]
        allow: Vec<DeviceId>,

        /// Let it use every device that the server shares
        #[arg(long, conflicts_with = "allow")]
        all: bool,
    },
    /// Remove a paired computer
    Unpair {
        #[command(flatten)]
        of: Installation,

        /// Name or fingerprint from the list
        computer: String,
    },

    /// Search the local network for servers
    Discover,

    /// List the USB devices of this computer, and whether they can be shared
    Devices,

    /// Check whether the driver for using remote devices is ready
    Driver,

    /// Open the window
    #[command(alias = "g")]
    Gui,
}

#[derive(clap::Args)]
struct Installation {
    /// Use the keys of the AnyPlug service instead of those of your account.
    /// Needs an administrator prompt
    #[arg(long)]
    service: bool,
}

impl Installation {
    fn keyring(&self) -> anyhow::Result<Keyring> {
        let path = self.service.then(service::state_dir).transpose()?;
        Ok(Keyring::open(path.as_deref())?)
    }
}

fn parse_vid_pid(s: &str) -> Result<(u16, u16), String> {
    let (vid, pid) = s.split_once(':').ok_or("expected VID:PID, such as 046d:c261")?;
    let parse = |id| u16::from_str_radix(id, 16).map_err(|e| format!("{id:?}: {e}"));
    Ok((parse(vid)?, parse(pid)?))
}

fn main() {
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Commands::Gui);
    init_logging(matches!(command, Commands::Serve { service: true, .. }));

    if let Err(e) = run(command) {
        match e.downcast_ref::<UsbIpError>() {
            Some(e) => {
                tracing::debug!(correlation_id = %e.correlation_id(), category = %e.category(), "failed");
                eprintln!("Error: {}", e.kind());
            },
            None => eprintln!("Error: {e:#}"),
        }
        std::process::exit(1);
    }
}

fn run(command: Commands) -> anyhow::Result<()> {
    match command {
        Commands::Serve {
            bind,
            port,
            allowed,
            allow_unpaired,
            no_confirm,
            allow_plaintext,
            encrypt,
            service,
        } => {
            if no_confirm {
                tracing::warn!("--no-confirm is deprecated, use --allow-unpaired");
            }
            let config = ServerConfig {
                bind_address: bind,
                port,
                allowed_vid_pid: allowed,
                require_pairing: !(allow_unpaired || no_confirm),
                allow_plaintext,
                encryption_enabled: encrypt,
                state_dir: service.then(service::state_dir).transpose()?,
                ..ServerConfig::default()
            };
            if service {
                service::run(config)
            } else {
                runtime()?.block_on(serve(config))
            }
        },
        Commands::Connect { server, busid, no_reconnect, encrypt, .. } => {
            let options =
                connect::ConnectOptions { server, busid, reconnect: !no_reconnect, encrypt };
            runtime()?.block_on(connect::connect(options))
        },
        Commands::List { server, encrypt } => runtime()?.block_on(connect::list(&server, encrypt)),
        Commands::Pair { of, minutes, allow } => {
            let keyring = of.keyring()?;
            runtime()?.block_on(async {
                let signal = usbip_client::console::termination_signal()?;
                tokio::select! {
                    paired = pairing_cli::pair(&keyring, Duration::from_secs(minutes * 60), &allow) => {
                        Ok(paired?)
                    },
                    _ = signal => Ok(()),
                }
            })
        },
        Commands::PairWith { server, code } => runtime()?.block_on(connect::pair(&server, &code)),
        Commands::Paired { of } => {
            let keyring = of.keyring()?;
            pairing_cli::list(&keyring, Role::Client)?;
            Ok(pairing_cli::list(&keyring, Role::Server)?)
        },
        Commands::Limit { of, client, allow, all } => {
            Ok(pairing_cli::limit(&of.keyring()?, &client, (!all).then_some(allow))?)
        },
        Commands::Unpair { of, computer } => {
            let keyring = of.keyring()?;
            let client = pairing_cli::revoke(&keyring, Role::Client, &computer);
            let server = pairing_cli::revoke(&keyring, Role::Server, &computer);
            Ok(client.or(server)?)
        },
        Commands::Discover => {
            let servers = runtime()?.block_on(connect::discover())?;
            if servers.is_empty() {
                println!("No server found on the network.");
            }
            servers.iter().for_each(|server| println!("{server}"));
            Ok(())
        },
        Commands::Devices => list_local(),
        Commands::Driver => check_driver(),
        Commands::Gui => {
            hide_own_console();
            gui::run()
        },
    }
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Runtime::new()
}

/// Share devices until the process is asked to end.
async fn serve(config: ServerConfig) -> anyhow::Result<()> {
    let signal = usbip_client::console::termination_signal()?;
    let server = usbip_server::Server::new(config).await?;
    let run = server.run();
    tokio::pin!(run);
    tokio::select! {
        result = &mut run => return Ok(result?),
        _ = signal => {},
    }
    // Returns once all devices are given back.
    server.shutdown();
    Ok(run.await?)
}

fn list_local() -> anyhow::Result<()> {
    let devices = windows_usb::enumerate_usb_devices()?;
    for device in &devices {
        println!("{}\n    {}", device.label(), device.share.summary());
    }
    if devices.iter().any(|d| !d.share.is_ready()) {
        println!("\n{} ({})", share_state::WINUSB_ADVICE, share_state::ZADIG_URL);
    }
    Ok(())
}

fn check_driver() -> anyhow::Result<()> {
    match usbip_client::DriverStatus::detect().problem() {
        Some(problem) => anyhow::bail!("{problem}"),
        None => {
            println!("The usbip-win2 driver is ready.");
            Ok(())
        },
    }
}

/// A service has no console, so it logs to
/// `service.log` next to its keys, which starts over with each run. In
/// `%ProgramData%` any user could prepare a folder that redirects the file.
fn init_logging(service: bool) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    let file = service.then(|| {
        let folder = service::state_dir().ok()?;
        std::fs::create_dir_all(&folder).ok()?;
        std::fs::File::create(folder.join("service.log")).ok()
    });
    match file.flatten() {
        Some(file) => builder.with_ansi(false).with_writer(std::sync::Mutex::new(file)).init(),
        None => builder.with_writer(std::io::stderr).init(),
    }
}

/// Close the console window if Windows opened it just for this process, that
/// is, unless the program was started from a shell.
fn hide_own_console() {
    use winapi::um::wincon::{FreeConsole, GetConsoleProcessList};
    let mut processes = [0u32; 2];
    // SAFETY: the buffer has the given length, and nothing else refers to the
    // console.
    unsafe {
        if GetConsoleProcessList(processes.as_mut_ptr(), processes.len() as u32) == 1 {
            FreeConsole();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn device_ids() {
        assert_eq!(parse_vid_pid("046d:C261"), Ok((0x046d, 0xc261)));
        assert!(parse_vid_pid("046d").is_err());
        assert!(parse_vid_pid("046d:xyz").is_err());
    }
}
