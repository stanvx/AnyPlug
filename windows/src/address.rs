//! Server addresses as people type them.

use std::net::SocketAddr;

const DEFAULT_PORT: u16 = 3240;

/// Resolve `host`, `host:port`, or an address, where the port defaults to 3240.
pub async fn resolve(text: &str) -> Result<SocketAddr, String> {
    let address = with_port(text)?;
    let mut found = tokio::net::lookup_host(&address)
        .await
        .map_err(|e| format!("Cannot find the server {address}: {e}"))?;
    found.next().ok_or_else(|| format!("Cannot find the server {address}"))
}

fn with_port(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Enter the address of the server, such as 192.168.1.10".into());
    }
    if let Ok(ip) = text.trim_matches(['[', ']']).parse() {
        return Ok(SocketAddr::new(ip, DEFAULT_PORT).to_string());
    }
    Ok(if text.contains(':') { text.into() } else { format!("{text}:{DEFAULT_PORT}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_port_is_optional() {
        for (text, expected) in [
            ("192.168.1.10", "192.168.1.10:3240"),
            (" 192.168.1.10:4000 ", "192.168.1.10:4000"),
            ("pi", "pi:3240"),
            ("pi.tail1234.ts.net:3241", "pi.tail1234.ts.net:3241"),
            ("fd7a::1", "[fd7a::1]:3240"),
            ("[fd7a::1]", "[fd7a::1]:3240"),
            ("[fd7a::1]:4000", "[fd7a::1]:4000"),
        ] {
            assert_eq!(with_port(text).as_deref(), Ok(expected));
        }
        assert!(with_port("  ").is_err());
    }
}
