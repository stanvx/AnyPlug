//! The identity of this installation and the computers it is paired with.
//!
//! Everything is read from disk when it is needed, which is only while a
//! connection is being set up. A revocation or a new pairing code therefore
//! applies to a running server at once, whichever process made it.

use std::fmt;
use std::path::Path;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ring::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};

use crate::device_id::DeviceId;
use crate::error::{ErrorKind, UsbIpError, UsbIpResult};
use crate::pairing_code::{PairingCode, PSK_SIZE};
use crate::secure;
use crate::state::{ServerLock, StateDir};

/// How long a pairing code can be used unless the user asks for another time.
pub const DEFAULT_CODE_LIFETIME: Duration = Duration::from_secs(5 * 60);
pub const MAX_CODE_LIFETIME: Duration = Duration::from_secs(60 * 60);
/// Wrong codes after which the right one stops working.
pub const MAX_PAIRING_FAILURES: u32 = 5;
/// Longest name of a computer, in characters.
const MAX_NAME: usize = 64;
const MAX_ADDRESSES: usize = 16;

const IDENTITY_FILE: &str = "identity.json";
const PEERS_FILE: &str = "peers.json";
const PAIRING_FILE: &str = "pairing.json";

pub const KEY_SIZE: usize = 32;

// ─── Keys ────────────────────────────────────────────────────────

/// X25519 public key that identifies an installation.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PublicKey([u8; KEY_SIZE]);

impl PublicKey {
    pub fn as_bytes(&self) -> &[u8; KEY_SIZE] {
        &self.0
    }

    /// Short form for people to tell keys apart: the start of its SHA-256.
    pub fn fingerprint(&self) -> String {
        to_hex(&digest(&SHA256, &self.0).as_ref()[..8])
    }
}

impl TryFrom<&[u8]> for PublicKey {
    type Error = UsbIpError;
    fn try_from(bytes: &[u8]) -> UsbIpResult<Self> {
        bytes.try_into().map(Self).map_err(|_| damaged("a key has the wrong size"))
    }
}

impl TryFrom<String> for PublicKey {
    type Error = UsbIpError;
    fn try_from(text: String) -> UsbIpResult<Self> {
        from_hex(&text).map(Self)
    }
}

impl From<PublicKey> for String {
    fn from(key: PublicKey) -> Self {
        to_hex(&key.0)
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({})", self.fingerprint())
    }
}

#[derive(Serialize, Deserialize)]
struct StoredIdentity {
    private: String,
    public: PublicKey,
}

/// The key pair of this installation. The private half never leaves it.
#[derive(Clone)]
pub struct Identity {
    private: [u8; KEY_SIZE],
    public: PublicKey,
}

impl Identity {
    pub fn generate() -> UsbIpResult<Self> {
        let (private, public) = secure::generate_keypair()?;
        Ok(Self { private, public })
    }

    pub fn public(&self) -> PublicKey {
        self.public
    }

    pub(crate) fn private(&self) -> &[u8; KEY_SIZE] {
        &self.private
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Identity({})", self.public.fingerprint())
    }
}

// ─── Paired computers ────────────────────────────────────────────

/// A computer paired with this one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub name: String,
    pub key: PublicKey,
    /// Seconds since 1970.
    pub paired_at: u64,
    /// Only for servers: where it was reached, as `host:port`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
    /// Only for clients: the devices it may use. Missing means all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devices: Option<Vec<DeviceId>>,
}

impl Peer {
    fn is_called(&self, name_or_fingerprint: &str) -> bool {
        self.name.eq_ignore_ascii_case(name_or_fingerprint)
            || self.key.fingerprint().eq_ignore_ascii_case(name_or_fingerprint)
    }

    pub fn may_use(&self, vid: u16, pid: u16) -> bool {
        self.devices.as_ref().is_none_or(|devices| devices.contains(&DeviceId { vid, pid }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// May use the devices of this computer.
    Client,
    /// Is known to be the server it claims to be.
    Server,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Peers {
    #[serde(default)]
    clients: Vec<Peer>,
    #[serde(default)]
    servers: Vec<Peer>,
}

impl Peers {
    fn of(&mut self, role: Role) -> &mut Vec<Peer> {
        match role {
            Role::Client => &mut self.clients,
            Role::Server => &mut self.servers,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Pairing {
    /// Derived from the code, which itself is not kept.
    psk: String,
    expires_at: u64,
    lifetime: u64,
    failures: u32,
    /// What the client may use. If missing, a client that was limited before
    /// remains so.
    #[serde(default)]
    devices: Option<Vec<DeviceId>>,
}

impl Pairing {
    fn is_valid(&self, now: u64) -> bool {
        // The second condition catches a clock that was set back.
        now < self.expires_at && self.expires_at <= now + self.lifetime
    }
}

/// Why a client that tried to pair was turned away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingRefusal {
    /// There is no code, or it has expired or been used.
    NotOpen,
    WrongCode {
        attempts_left: u32,
    },
}

/// Identity, paired computers and the current pairing code.
#[derive(Debug, Clone)]
pub struct Keyring {
    state: StateDir,
    identity: Identity,
}

impl Keyring {
    /// Open the keyring in `path`, or in the default directory. Creates the
    /// identity the first time.
    pub fn open(path: Option<&Path>) -> UsbIpResult<Self> {
        let state = StateDir::open(path)?;
        // Files are replaced as a whole, so reading needs no lock, and works
        // where the lock cannot be taken, such as on a read-only disk.
        if let Some(identity) = read_identity(&state)? {
            return Ok(Self { state, identity });
        }
        let _lock = state.lock()?;
        let identity = match read_identity(&state)? {
            Some(identity) => identity,
            None => {
                let identity = Identity::generate()?;
                let stored =
                    StoredIdentity { private: to_hex(&identity.private), public: identity.public };
                state.write(IDENTITY_FILE, &to_json(&stored)?)?;
                identity
            },
        };
        Ok(Self { state, identity })
    }

    /// Whether there are keys in `path`, or in the default directory. True also
    /// if that cannot be determined, for example without permission.
    pub fn may_exist(path: Option<&Path>) -> bool {
        let path = match path {
            Some(path) => path.to_path_buf(),
            None => match crate::state::default_path() {
                Ok(path) => path,
                Err(_) => return false,
            },
        };
        [IDENTITY_FILE, PEERS_FILE].iter().any(|file| path.join(file).try_exists().unwrap_or(true))
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn state(&self) -> &StateDir {
        &self.state
    }

    pub fn announce_server(&self) -> UsbIpResult<ServerLock> {
        self.state.announce_server()
    }

    pub fn peers(&self, role: Role) -> UsbIpResult<Vec<Peer>> {
        Ok(std::mem::take(self.read_peers()?.of(role)))
    }

    pub fn find(&self, role: Role, key: &PublicKey) -> UsbIpResult<Option<Peer>> {
        Ok(self.peers(role)?.into_iter().find(|peer| peer.key == *key))
    }

    /// The paired server that was last reached at `address`.
    pub fn server_at(&self, address: &str) -> UsbIpResult<Option<Peer>> {
        let servers = self.peers(Role::Server)?;
        Ok(servers
            .into_iter()
            .find(|s| s.addresses.iter().any(|a| a.eq_ignore_ascii_case(address))))
    }

    /// Remember that the server with `key` answers at `address`, and that no
    /// other one does.
    pub fn record_address(&self, key: &PublicKey, address: &str) -> UsbIpResult<()> {
        let _lock = self.state.lock()?;
        let mut peers = self.read_peers()?;
        assign_address(&mut peers.servers, key, address);
        self.write_peers(&peers)
    }

    pub fn add_server(&self, key: PublicKey, name: &str, address: &str) -> UsbIpResult<()> {
        let _lock = self.state.lock()?;
        let mut peers = self.read_peers()?;
        add(&mut peers.servers, key, name);
        assign_address(&mut peers.servers, &key, address);
        self.write_peers(&peers)
    }

    pub fn add_client(&self, key: PublicKey, name: &str) -> UsbIpResult<()> {
        let _lock = self.state.lock()?;
        let mut peers = self.read_peers()?;
        add(&mut peers.clients, key, name);
        self.write_peers(&peers)
    }

    /// Forget all computers whose name, address or fingerprint is `which`, and
    /// return them.
    pub fn revoke(&self, role: Role, which: &str) -> UsbIpResult<Vec<Peer>> {
        let _lock = self.state.lock()?;
        let mut peers = self.read_peers()?;
        let matches = |peer: &Peer| {
            peer.is_called(which) || peer.addresses.iter().any(|a| a.eq_ignore_ascii_case(which))
        };
        let (removed, kept) = peers.of(role).drain(..).partition(matches);
        *peers.of(role) = kept;
        self.write_peers(&peers)?;
        Ok(removed)
    }

    /// Let the clients whose name or fingerprint is `which` use only `devices`,
    /// or all if that is missing. Returns these clients.
    pub fn limit(&self, which: &str, devices: Option<Vec<DeviceId>>) -> UsbIpResult<Vec<Peer>> {
        let _lock = self.state.lock()?;
        let mut peers = self.read_peers()?;
        let mut changed = Vec::new();
        for client in peers.clients.iter_mut().filter(|client| client.is_called(which)) {
            client.devices.clone_from(&devices);
            changed.push(client.clone());
        }
        self.write_peers(&peers)?;
        Ok(changed)
    }

    fn read_peers(&self) -> UsbIpResult<Peers> {
        self.state.read(PEERS_FILE)?.map_or_else(|| Ok(Peers::default()), |t| parse(&t, PEERS_FILE))
    }

    fn write_peers(&self, peers: &Peers) -> UsbIpResult<()> {
        self.state.write(PEERS_FILE, &to_json(peers)?)
    }
}

fn read_identity(state: &StateDir) -> UsbIpResult<Option<Identity>> {
    let Some(text) = state.read(IDENTITY_FILE)? else { return Ok(None) };
    let stored: StoredIdentity = parse(&text, IDENTITY_FILE)?;
    Ok(Some(Identity { private: from_hex(&stored.private)?, public: stored.public }))
}

// Pairing, server side.
impl Keyring {
    /// Create a pairing code. An earlier one stops working.
    pub fn open_pairing(&self, lifetime: Duration) -> UsbIpResult<PairingCode> {
        self.open_limited_pairing(lifetime, None)
    }

    /// Like [`Self::open_pairing`], for a client that may only use `devices`.
    pub fn open_limited_pairing(
        &self,
        lifetime: Duration,
        devices: Option<Vec<DeviceId>>,
    ) -> UsbIpResult<PairingCode> {
        let code = PairingCode::generate()?;
        let lifetime = lifetime.min(MAX_CODE_LIFETIME).as_secs().max(1);
        let pairing = Pairing {
            psk: to_hex(&code.derive_psk()),
            expires_at: now() + lifetime,
            lifetime,
            failures: 0,
            devices,
        };
        let _lock = self.state.lock()?;
        self.state.write(PAIRING_FILE, &to_json(&pairing)?)?;
        Ok(code)
    }

    pub fn close_pairing(&self) -> UsbIpResult<()> {
        let _lock = self.state.lock()?;
        self.state.remove(PAIRING_FILE)
    }

    /// Whether there is a code that can still be used.
    pub fn is_pairing_open(&self) -> UsbIpResult<bool> {
        Ok(self.read_pairing()?.is_some())
    }

    /// Check one attempt to pair. `verify` gets the key derived from the code
    /// and returns the client's key and name if the client knows the code too.
    ///
    /// Attempts are checked one at a time. Success uses up the code, and so do
    /// [`MAX_PAIRING_FAILURES`] failures.
    pub(crate) fn check_pairing(
        &self,
        verify: impl FnOnce(&[u8; PSK_SIZE]) -> UsbIpResult<(PublicKey, String)>,
    ) -> UsbIpResult<Result<Peer, PairingRefusal>> {
        let _lock = self.state.lock()?;
        let Some(mut pairing) = self.read_pairing()? else {
            return Ok(Err(PairingRefusal::NotOpen));
        };
        match verify(&from_hex(&pairing.psk)?) {
            Ok((key, name)) => {
                // First, so that no failure below can leave the code usable.
                self.state.remove(PAIRING_FILE)?;
                let mut peers = self.read_peers()?;
                let mut peer = add(&mut peers.clients, key, &name);
                if pairing.devices.is_some() {
                    set_devices(&mut peers.clients, &key, &pairing.devices);
                    peer.devices = pairing.devices;
                }
                self.write_peers(&peers)?;
                Ok(Ok(peer))
            },
            Err(_) => {
                pairing.failures += 1;
                let attempts_left = MAX_PAIRING_FAILURES.saturating_sub(pairing.failures);
                if attempts_left == 0 {
                    self.state.remove(PAIRING_FILE)?;
                } else {
                    self.state.write(PAIRING_FILE, &to_json(&pairing)?)?;
                }
                Ok(Err(PairingRefusal::WrongCode { attempts_left }))
            },
        }
    }

    fn read_pairing(&self) -> UsbIpResult<Option<Pairing>> {
        let Some(text) = self.state.read(PAIRING_FILE)? else { return Ok(None) };
        let pairing: Pairing = parse(&text, PAIRING_FILE)?;
        Ok(pairing.is_valid(now()).then_some(pairing))
    }
}

/// Add a computer, or rename it if it is known already.
fn add(peers: &mut Vec<Peer>, key: PublicKey, name: &str) -> Peer {
    let known = peers.iter().find(|p| p.key == key).cloned();
    let (addresses, devices) = known.map(|p| (p.addresses, p.devices)).unwrap_or_default();
    peers.retain(|p| p.key != key);
    let peer = Peer { name: clean_name(name), key, paired_at: now(), addresses, devices };
    peers.push(peer.clone());
    peer
}

fn set_devices(clients: &mut [Peer], key: &PublicKey, devices: &Option<Vec<DeviceId>>) {
    for client in clients.iter_mut().filter(|client| client.key == *key) {
        client.devices.clone_from(devices);
    }
}

fn assign_address(servers: &mut [Peer], key: &PublicKey, address: &str) {
    for server in servers {
        server.addresses.retain(|a| !a.eq_ignore_ascii_case(address));
        if server.key == *key {
            server.addresses.insert(0, address.to_string());
            server.addresses.truncate(MAX_ADDRESSES);
        }
    }
}

/// The other side chose this name, and it ends up in terminals and logs.
pub fn clean_name(name: &str) -> String {
    let allowed = |c: &char| c.is_alphanumeric() || " -_.,()'+#".contains(*c);
    let name: String = name.trim().chars().filter(allowed).take(MAX_NAME).collect();
    if name.is_empty() {
        "unnamed".into()
    } else {
        name
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn to_json(value: &impl Serialize) -> UsbIpResult<String> {
    serde_json::to_string_pretty(value).map_err(|e| ErrorKind::Serialization(e.to_string()).into())
}

fn parse<'a, T: Deserialize<'a>>(text: &'a str, name: &str) -> UsbIpResult<T> {
    // Only the position; the message itself could quote a key.
    serde_json::from_str(text)
        .map_err(|e| damaged(&format!("{name}, line {} column {}", e.line(), e.column())))
}

fn damaged(what: &str) -> UsbIpError {
    ErrorKind::InvalidMessage(format!("damaged key file: {what}")).into()
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex<const N: usize>(text: &str) -> UsbIpResult<[u8; N]> {
    let mut out = [0u8; N];
    if text.len() != 2 * N || !text.is_ascii() {
        return Err(damaged("a key has the wrong size"));
    }
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16)
            .map_err(|_| damaged("a key is not hexadecimal"))?;
    }
    Ok(out)
}

impl FromStr for PublicKey {
    type Err = UsbIpError;
    fn from_str(text: &str) -> UsbIpResult<Self> {
        from_hex(text).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyring() -> (tempfile::TempDir, Keyring) {
        let dir = tempfile::tempdir().unwrap();
        let keyring = Keyring::open(Some(dir.path())).unwrap();
        (dir, keyring)
    }

    fn key() -> PublicKey {
        Identity::generate().unwrap().public()
    }

    #[test]
    fn the_identity_is_permanent_and_not_printed() {
        let (dir, first) = keyring();
        let second = Keyring::open(Some(dir.path())).unwrap();
        assert_eq!(first.identity().public(), second.identity().public());
        assert_eq!(first.identity().private, second.identity().private);
        assert!(!format!("{second:?}").contains(&to_hex(&first.identity().private)));
    }

    #[test]
    fn existing_keys_need_no_lock() {
        let (dir, first) = keyring();
        // Cannot be opened for writing, as on a read-only disk.
        std::fs::remove_file(dir.path().join("lock")).unwrap();
        std::fs::create_dir(dir.path().join("lock")).unwrap();
        let second = Keyring::open(Some(dir.path())).unwrap();
        assert_eq!(first.identity().public(), second.identity().public());
        assert!(second.peers(Role::Server).unwrap().is_empty());
        assert!(second.add_client(key(), "x").is_err());

        assert!(Keyring::may_exist(Some(dir.path())));
        assert!(!Keyring::may_exist(Some(&dir.path().join("missing"))));
    }

    #[test]
    fn limits_last_until_they_are_changed() {
        let (_dir, ring) = keyring();
        let key = key();
        ring.add_client(key, "Laptop").unwrap();
        let client = || ring.find(Role::Client, &key).unwrap().unwrap();
        assert!(client().may_use(1, 2));

        let id = DeviceId { vid: 1, pid: 2 };
        assert_eq!(ring.limit("laptop", Some(vec![id])).unwrap(), [client()]);
        assert!(client().may_use(1, 2) && !client().may_use(1, 3));
        // Pairing again is no way around it.
        ring.add_client(key, "Other name").unwrap();
        assert!(!client().may_use(1, 3));

        ring.limit(&key.fingerprint(), Some(Vec::new())).unwrap();
        assert!(!client().may_use(1, 2));
        ring.limit("other name", None).unwrap();
        assert!(client().may_use(1, 3));
        assert!(ring.limit("Laptop", None).unwrap().is_empty());
    }

    #[test]
    fn clients_can_be_revoked_by_name_and_fingerprint() {
        let (_dir, ring) = keyring();
        let (a, b) = (key(), key());
        ring.add_client(a, "Living room").unwrap();
        ring.add_client(b, "laptop\u{1b}[31m\n").unwrap();
        ring.add_client(a, "Den").unwrap();
        let names: Vec<_> = ring.peers(Role::Client).unwrap().into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["laptop31m", "Den"]);
        assert!(ring.revoke(Role::Client, "nobody").unwrap().is_empty());
        assert_eq!(ring.revoke(Role::Client, "den").unwrap()[0].key, a);
        assert_eq!(ring.revoke(Role::Client, &b.fingerprint()).unwrap().len(), 1);
        assert_eq!(ring.find(Role::Client, &b).unwrap(), None);
    }

    #[test]
    fn an_address_belongs_to_one_server() {
        let (_dir, ring) = keyring();
        let (a, b) = (key(), key());
        ring.add_server(a, "a", "pi:3240").unwrap();
        ring.add_server(b, "b", "10.0.0.2:3240").unwrap();
        assert_eq!(ring.server_at("PI:3240").unwrap().unwrap().key, a);
        ring.record_address(&b, "pi:3240").unwrap();
        assert_eq!(ring.server_at("pi:3240").unwrap().unwrap().key, b);
        assert_eq!(ring.server_at("pi:3241").unwrap(), None);
    }

    #[test]
    fn a_code_works_once() {
        let (_dir, ring) = keyring();
        let client = key();
        assert!(!ring.is_pairing_open().unwrap());
        let code = ring.open_pairing(DEFAULT_CODE_LIFETIME).unwrap();
        assert!(ring.is_pairing_open().unwrap());
        let verify = |psk: &[u8; PSK_SIZE]| {
            assert_eq!(*psk, code.derive_psk());
            Ok((client, "tv".to_string()))
        };
        assert_eq!(ring.check_pairing(verify).unwrap().unwrap().name, "tv");
        assert!(ring.find(Role::Client, &client).unwrap().is_some());
        let again = ring.check_pairing(|_| panic!("the code is used up")).unwrap();
        assert_eq!(again, Err(PairingRefusal::NotOpen));
    }

    #[test]
    fn wrong_codes_use_up_the_code() {
        let (_dir, ring) = keyring();
        ring.open_pairing(DEFAULT_CODE_LIFETIME).unwrap();
        for attempts_left in (0..MAX_PAIRING_FAILURES).rev() {
            let refused = ring.check_pairing(|_| Err(damaged("wrong"))).unwrap();
            assert_eq!(refused, Err(PairingRefusal::WrongCode { attempts_left }));
        }
        assert!(!ring.is_pairing_open().unwrap());
    }

    #[test]
    fn codes_expire_even_if_the_clock_is_set_back() {
        let pairing = Pairing {
            psk: String::new(),
            expires_at: 1300,
            lifetime: 300,
            failures: 0,
            devices: None,
        };
        assert!(pairing.is_valid(1000) && pairing.is_valid(1299));
        assert!(!pairing.is_valid(1300) && !pairing.is_valid(900));
    }
}
