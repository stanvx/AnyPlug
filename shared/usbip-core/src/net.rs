//! TCP socket settings shared by both ends of a connection.
//!
//! The reasons for each value, and what was measured, are in
//! `docs/PERFORMANCE.md`.

use std::io;
use std::time::Duration;

use socket2::{SockRef, TcpKeepalive};
#[cfg(unix)]
use tracing::debug;

/// Idle time before the peer is asked whether it is still there, and the time
/// between two such probes.
const KEEPALIVE_IDLE: Duration = Duration::from_secs(4);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(2);
/// Time after which data the peer has not acknowledged fails the connection.
/// Long enough to survive roaming between access points.
#[cfg(any(target_os = "linux", target_os = "android"))]
const USER_TIMEOUT: Duration = Duration::from_secs(8);

/// DSCP "expedited forwarding" in the upper six bits of the TOS byte. Linux
/// maps it to the voice queue of Wi-Fi (`cfg80211_classify8021d`).
#[cfg(unix)]
const TOS_LOW_LATENCY: u32 = 46 << 2;
/// `TC_PRIO_INTERACTIVE`: the first band of the default queueing disciplines,
/// and the highest priority that needs no privileges.
#[cfg(any(target_os = "linux", target_os = "android"))]
const PRIORITY_INTERACTIVE: u32 = 6;

/// Set to `1` to send packets without a priority mark.
pub const NO_QOS_VARIABLE: &str = "ANYPLUG_NO_QOS";
/// Microseconds to busy-wait for network packets, see `SO_BUSY_POLL` in
/// `socket(7)`. Off by default: it trades CPU time for latency, and only does
/// anything with network drivers that support it.
pub const BUSY_POLL_VARIABLE: &str = "ANYPLUG_BUSY_POLL_US";

/// Tune a TCP stream for USB/IP.
///
/// Disables Nagle's algorithm if `nodelay` is set, asks the network for low
/// latency, and makes a peer that vanished silently fail the connection within
/// about 8 seconds. Without that an idle device would stay attached, and
/// reserved on the server, forever.
pub fn configure_tcp<'s, S>(stream: &'s S, nodelay: bool) -> io::Result<()>
where
    SockRef<'s>: From<&'s S>,
{
    let socket = SockRef::from(stream);
    socket.set_tcp_nodelay(nodelay)?;
    let keepalive = TcpKeepalive::new().with_time(KEEPALIVE_IDLE).with_interval(KEEPALIVE_INTERVAL);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let keepalive = keepalive.with_retries(2);
    socket.set_tcp_keepalive(&keepalive)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        socket.set_tcp_user_timeout(Some(USER_TIMEOUT))?;
        // Retransmit at a steady pace instead of doubling the delay each time.
        optional("TCP_THIN_LINEAR_TIMEOUTS", socket.set_tcp_thin_linear_timeouts(true));
        if let Some(us) = std::env::var(BUSY_POLL_VARIABLE).ok().and_then(|v| v.parse().ok()) {
            optional("SO_BUSY_POLL", socket.set_busy_poll(us));
        }
    }
    if !std::env::var(NO_QOS_VARIABLE).is_ok_and(|v| v == "1") {
        set_low_latency(&socket, true);
    }
    Ok(())
}

/// Give up the priority mark, for devices that move bulk data.
pub fn clear_low_latency<'s, S>(stream: &'s S)
where
    SockRef<'s>: From<&'s S>,
{
    set_low_latency(&SockRef::from(stream), false);
}

fn set_low_latency(socket: &SockRef<'_>, enable: bool) {
    #[cfg(unix)]
    {
        let tos = if enable { TOS_LOW_LATENCY } else { 0 };
        // An IPv6 socket may carry an IPv4 connection, so set both.
        let v4 = socket.set_tos_v4(tos);
        let v6 = set_traffic_class(socket, tos);
        optional("IP_TOS", v4.or(v6));
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    optional("SO_PRIORITY", socket.set_priority(if enable { PRIORITY_INTERACTIVE } else { 0 }));
    #[cfg(not(unix))]
    let _ = (socket, enable);
}

#[cfg(all(unix, not(target_os = "ios")))]
fn set_traffic_class(socket: &SockRef<'_>, class: u32) -> io::Result<()> {
    socket.set_tclass_v6(class)
}

/// `socket2` leaves this option out on iOS, which has it nevertheless.
#[cfg(target_os = "ios")]
fn set_traffic_class(socket: &SockRef<'_>, class: u32) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let class = class as libc::c_int;
    // SAFETY: the descriptor is open, and the pointer and size are those of
    // `class`.
    let result = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IPV6,
            libc::IPV6_TCLASS,
            (&raw const class).cast(),
            size_of_val(&class) as libc::socklen_t,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// These settings help where they are available and are never required.
#[cfg(unix)]
fn optional(name: &str, result: io::Result<()>) {
    if let Err(e) = result {
        debug!("cannot set {name}: {e}");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn options_reach_the_socket() {
        for address in ["127.0.0.1:0", "[::1]:0"] {
            let Ok(listener) = TcpListener::bind(address) else {
                eprintln!("{address} is not available here; skipping");
                continue;
            };
            let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            configure_tcp(&stream, true).unwrap();
            let socket = SockRef::from(&stream);
            let tos = |s: &SockRef| {
                if address.starts_with('[') { s.tclass_v6() } else { s.tos_v4() }.unwrap()
            };
            assert!(socket.tcp_nodelay().unwrap());
            assert_eq!(socket.tcp_user_timeout().unwrap(), Some(USER_TIMEOUT));
            assert!(socket.tcp_thin_linear_timeouts().unwrap());
            assert_eq!((tos(&socket), socket.priority().unwrap()), (0xb8, 6));
            clear_low_latency(&stream);
            assert_eq!((tos(&socket), socket.priority().unwrap()), (0, 0));
        }
    }
}
