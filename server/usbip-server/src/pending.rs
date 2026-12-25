//! Counts the connections of each computer that nobody has vouched for yet.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex, PoisonError};

/// Unfinished connections by origin. Clones share the counts.
#[derive(Debug, Clone)]
pub(crate) struct PendingClients {
    counts: Arc<Mutex<HashMap<IpAddr, usize>>>,
    limit: usize,
}

/// One unfinished connection. Dropping it makes room for another.
#[derive(Debug)]
pub(crate) struct PendingGuard {
    clients: PendingClients,
    origin: IpAddr,
}

impl PendingClients {
    pub fn new(limit: usize) -> Self {
        Self { counts: Arc::default(), limit }
    }

    /// Count a new connection, unless its origin has too many already.
    pub fn enter(&self, address: IpAddr) -> Option<PendingGuard> {
        let origin = origin(address);
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        let count = counts.entry(origin).or_default();
        if *count >= self.limit {
            return None;
        }
        *count += 1;
        Some(PendingGuard { clients: self.clone(), origin })
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        let mut counts = self.clients.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = counts.get_mut(&self.origin) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.origin);
            }
        }
    }
}

/// A computer can use any address of its IPv6 network, so those count as one.
/// Link-local addresses all share a prefix and say nothing about the origin.
fn origin(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V6(v6) if !v6.is_unicast_link_local() => {
            Ipv6Addr::from_bits(v6.to_bits() & (u128::MAX << 64)).into()
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_origin_does_not_use_up_the_room_of_others() {
        let clients = PendingClients::new(2);
        let enter = |address: &str| clients.enter(address.parse().unwrap());
        let first = enter("192.0.2.1").unwrap();
        let _second = enter("192.0.2.1").unwrap();
        assert!(enter("192.0.2.1").is_none());
        assert!(enter("192.0.2.2").is_some());
        drop(first);
        let _third = enter("192.0.2.1").unwrap();
        assert!(enter("192.0.2.1").is_none());

        let _one = enter("2001:db8::1").unwrap();
        let _two = enter("2001:db8::2").unwrap();
        assert!(enter("2001:db8::3").is_none());
        assert!(enter("2001:db8:0:1::1").is_some());

        let _one = enter("fe80::1").unwrap();
        let _two = enter("fe80::1").unwrap();
        assert!(enter("fe80::1").is_none());
        assert!(enter("fe80::2").is_some());
    }
}
