//! Being asked to end, on Windows.

use tokio::signal::windows;

/// Completes on Ctrl-C, Ctrl-Break, when the console window is closed, and
/// when the user logs off or shuts down. Except for the first two, Windows ends
/// the process about five seconds later.
///
/// Handling these matters more than elsewhere: the driver keeps devices
/// attached when the process ends without detaching them.
pub fn termination_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    let mut ctrl_c = windows::ctrl_c()?;
    let mut ctrl_break = windows::ctrl_break()?;
    let mut close = windows::ctrl_close()?;
    let mut logoff = windows::ctrl_logoff()?;
    let mut shutdown = windows::ctrl_shutdown()?;
    Ok(async move {
        tokio::select! {
            _ = ctrl_c.recv() => {},
            _ = ctrl_break.recv() => {},
            _ = close.recv() => {},
            _ = logoff.recv() => {},
            _ = shutdown.recv() => {},
        }
    })
}
