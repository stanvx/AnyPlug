//! Sharing devices as a Windows service.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{mpsc, OnceLock};
use std::time::Duration;

use anyhow::Context;
use usbip_server::ServerConfig;
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

use crate::sharing::Sharing;

/// Must match the name in `installer/windows/anyplug.nsi`.
const SERVICE_NAME: &str = "AnyPlug";
/// The server gives sessions a few seconds to end.
const STOP_HINT: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// The entry point of a service cannot take arguments.
static CONFIG: OnceLock<ServerConfig> = OnceLock::new();

/// Keys of the service, which runs as LocalSystem. Only administrators can open
/// that account's folders, unlike `%ProgramData%`.
pub fn state_dir() -> anyhow::Result<PathBuf> {
    let windows = std::env::var_os("SystemRoot").context("%SystemRoot% is not set")?;
    Ok(PathBuf::from(windows).join(r"System32\config\systemprofile\AppData\Roaming\AnyPlug"))
}

/// Run under the service manager. Fails when started from a console.
pub fn run(config: ServerConfig) -> anyhow::Result<()> {
    let _ = CONFIG.set(config);
    service_dispatcher::start(SERVICE_NAME, service_entry)
        .context("--service only works when Windows starts AnyPlug as a service (sc start AnyPlug)")
}

define_windows_service!(service_entry, service_main);

fn service_main(_: Vec<OsString>) {
    if let Err(e) = serve() {
        tracing::error!("the service failed: {e:#}");
    }
}

fn serve() -> anyhow::Result<()> {
    let (stop_tx, stop) = mpsc::channel();
    let manager = service_control_handler::register(SERVICE_NAME, move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop_tx.send(());
            ServiceControlHandlerResult::NoError
        },
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })?;
    let report = |state, exit_code, wait_hint| {
        manager.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: if state == ServiceState::Running {
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
            } else {
                ServiceControlAccept::empty()
            },
            exit_code: ServiceExitCode::Win32(exit_code),
            checkpoint: 0,
            wait_hint,
            process_id: None,
        })
    };

    report(ServiceState::StartPending, 0, STOP_HINT)?;
    let result = (|| {
        let config = CONFIG.get().context("no configuration")?.clone();
        let runtime = tokio::runtime::Runtime::new()?;
        let mut sharing = Sharing::new(runtime.handle().clone());
        sharing.start(config)?;
        report(ServiceState::Running, 0, Duration::ZERO)?;
        tracing::info!("the service is running");

        // Ends on a request, or when the server failed, such as on a used port.
        while stop.recv_timeout(POLL_INTERVAL) == Err(mpsc::RecvTimeoutError::Timeout) {
            if let Some(failure) = sharing.last_failure() {
                anyhow::bail!(failure);
            }
        }
        report(ServiceState::StopPending, 0, STOP_HINT)?;
        sharing.stop();
        tracing::info!("the service has stopped");
        anyhow::Ok(())
    })();
    const ERROR_EXCEPTION_IN_SERVICE: u32 = 1064;
    let exit_code = if result.is_ok() { 0 } else { ERROR_EXCEPTION_IN_SERVICE };
    report(ServiceState::Stopped, exit_code, Duration::ZERO)?;
    result
}
