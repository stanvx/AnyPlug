//! TCP socket settings shared by both ends of a connection.

use std::io;
use std::time::Duration;

use socket2::{SockRef, TcpKeepalive};

/// Time after which data the peer has not acknowledged fails the connection.
#[cfg(any(target_os = "linux", target_os = "android"))]
const USER_TIMEOUT: Duration = Duration::from_secs(20);

/// Tune a TCP stream for USB/IP.
///
/// Disables Nagle's algorithm if `nodelay` is set, and makes a peer that
/// vanished silently fail the connection within about 20 seconds. Without that
/// an idle device would stay attached, and reserved on the server, forever.
pub fn configure_tcp<'s, S>(stream: &'s S, nodelay: bool) -> io::Result<()>
where
    SockRef<'s>: From<&'s S>,
{
    let socket = SockRef::from(stream);
    socket.set_tcp_nodelay(nodelay)?;
    let keepalive = TcpKeepalive::new()
        .with_time(Duration::from_secs(10))
        .with_interval(Duration::from_secs(5));
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let keepalive = keepalive.with_retries(2);
    socket.set_tcp_keepalive(&keepalive)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    socket.set_tcp_user_timeout(Some(USER_TIMEOUT))?;
    Ok(())
}
