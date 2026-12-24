//! The code a user copies from one computer to the other to pair them.
//!
//! It becomes a pre-shared key of the Noise handshake. Somebody who pretends
//! to be the server can test guesses offline, so the code has 60 random bits,
//! and each guess costs a PBKDF2 run. Such a guess is worthless once the client
//! has given up, after seconds, or the code has expired, after minutes.

use std::fmt;
use std::num::NonZeroU32;
use std::str::FromStr;

use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};

use crate::error::{ErrorKind, UsbIpError, UsbIpResult};

pub const PSK_SIZE: usize = 32;

const LENGTH: usize = 12;
const GROUP: usize = 4;
/// Crockford's base 32: no I, L, O or U.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const SALT: &[u8] = b"AnyPlug pairing 1";
const ITERATIONS: NonZeroU32 = NonZeroU32::new(100_000).unwrap();

/// A code such as `7K2M-Q9XD-4HVT`.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingCode([u8; LENGTH]);

impl PairingCode {
    pub(crate) fn generate() -> UsbIpResult<Self> {
        let mut code = [0u8; LENGTH];
        SystemRandom::new()
            .fill(&mut code)
            .map_err(|_| ErrorKind::Encryption("no random numbers".into()))?;
        // 256 is a multiple of 32, so every symbol is equally likely.
        Ok(Self(code.map(|byte| ALPHABET[usize::from(byte % 32)])))
    }

    pub(crate) fn derive_psk(&self) -> [u8; PSK_SIZE] {
        let mut psk = [0u8; PSK_SIZE];
        pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, ITERATIONS, SALT, &self.0, &mut psk);
        psk
    }
}

impl fmt::Display for PairingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, symbol) in self.0.iter().enumerate() {
            if i > 0 && i % GROUP == 0 {
                f.write_str("-")?;
            }
            write!(f, "{}", char::from(*symbol))?;
        }
        Ok(())
    }
}

impl fmt::Debug for PairingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairingCode(..)")
    }
}

impl FromStr for PairingCode {
    type Err = UsbIpError;

    /// Accepts lower case, any grouping, and the usual misreadings.
    fn from_str(text: &str) -> UsbIpResult<Self> {
        let symbols: Option<Vec<u8>> = text
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .map(|c| match c.to_ascii_uppercase() {
                'O' => Some(b'0'),
                'I' | 'L' => Some(b'1'),
                c => u8::try_from(c).ok().filter(|c| ALPHABET.contains(c)),
            })
            .collect();
        symbols.and_then(|s| s.try_into().ok()).map(Self).ok_or_else(|| {
            let message = "a pairing code looks like 7K2M-Q9XD-4HVT, twelve letters and digits";
            ErrorKind::InvalidMessage(message.into()).into()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_survive_being_typed() {
        let code = PairingCode::generate().unwrap();
        assert_ne!(code, PairingCode::generate().unwrap());
        let text = code.to_string();
        assert_eq!(text.len(), 14);
        assert_eq!(text.parse::<PairingCode>().unwrap(), code);
        let sloppy = text.replace('-', " ").replace('0', "o").replace('1', "l").to_lowercase();
        assert_eq!(sloppy.parse::<PairingCode>().unwrap(), code);
        for bad in ["", "7K2M-Q9XD", "7K2M-Q9XD-4HVT-0", "7K2M-Q9XD-4HU!"] {
            assert!(bad.parse::<PairingCode>().is_err(), "{bad}");
        }
    }

    /// Other implementations have to derive the same key, see PROTOCOL.md.
    #[test]
    fn known_psk() {
        let code: PairingCode = "7K2M-Q9XD-4HVT".parse().unwrap();
        let hex: String = code.derive_psk().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "449e5ee70aa8eb1a707b07e082e27ad33e6360d39f13ddbf03a2e162ff15354d");
    }
}
