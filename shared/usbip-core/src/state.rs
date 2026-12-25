//! The directory with this installation's keys, and files only its owner can
//! read.
//!
//! The command line tools and a running server share it. Being able to write
//! here is what allows somebody to pair or revoke computers, so there is no
//! other control channel that would need its own access checks.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::error::{ErrorKind, UsbIpResult};

/// Overrides [`default_path`].
pub const STATE_DIR_VARIABLE: &str = "ANYPLUG_STATE_DIR";

const LOCK_FILE: &str = "lock";
const SERVER_LOCK_FILE: &str = "server.lock";

/// `$ANYPLUG_STATE_DIR` if set, otherwise:
///
/// - root on Linux: `/var/lib/anyplug`, on macOS
///   `/Library/Application Support/AnyPlug`
/// - other Unix users: `$XDG_CONFIG_HOME/anyplug` or `~/.config/anyplug`
/// - Windows: `%APPDATA%\anyplug`, which other users cannot read
pub fn default_path() -> UsbIpResult<PathBuf> {
    if let Some(path) = variable(STATE_DIR_VARIABLE) {
        return Ok(path);
    }
    #[cfg(windows)]
    let base = variable("APPDATA");
    #[cfg(not(windows))]
    let base = {
        if is_root() {
            return Ok(PathBuf::from(SYSTEM_PATH));
        }
        variable("XDG_CONFIG_HOME").or_else(|| variable("HOME").map(|home| home.join(".config")))
    };
    base.map(|base| base.join("anyplug")).ok_or_else(|| {
        let message =
            format!("no directory for the keys of this computer; set {STATE_DIR_VARIABLE}");
        ErrorKind::Io(io::Error::new(io::ErrorKind::NotFound, message)).into()
    })
}

/// Keys of root, and so of services.
#[cfg(target_os = "macos")]
const SYSTEM_PATH: &str = "/Library/Application Support/AnyPlug";
#[cfg(all(unix, not(target_os = "macos")))]
const SYSTEM_PATH: &str = "/var/lib/anyplug";

/// Whether commands without `sudo` use other keys than those of root, and there
/// are some. This is the most common reason for "not paired" after pairing.
pub fn root_has_other_keys() -> bool {
    #[cfg(unix)]
    return uses_own_keys() && Path::new(SYSTEM_PATH).exists();
    #[cfg(not(unix))]
    false
}

/// Whether [`default_path`] is a folder of this user, who is not root.
#[cfg(unix)]
pub fn uses_own_keys() -> bool {
    variable(STATE_DIR_VARIABLE).is_none() && !is_root()
}

fn variable(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from)
}

#[cfg(unix)]
fn is_root() -> bool {
    // SAFETY: always succeeds and touches no memory.
    unsafe { libc::geteuid() == 0 }
}

/// A private directory. Clones refer to the same one.
#[derive(Debug, Clone)]
pub struct StateDir(PathBuf);

/// Held by a running server, see [`StateDir::server_is_running`].
#[derive(Debug)]
pub struct ServerLock(#[allow(dead_code)] File);

impl StateDir {
    /// Open `path`, or [`default_path`], creating it if necessary.
    pub fn open(path: Option<&Path>) -> UsbIpResult<Self> {
        let path = match path {
            Some(path) => path.to_path_buf(),
            None => default_path()?,
        };
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&path).map_err(|e| describe(e, &path))?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Read a file, or return `None` if there is none. Fails if other users
    /// can access it.
    pub fn read(&self, name: &str) -> UsbIpResult<Option<String>> {
        let path = self.0.join(name);
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(describe(e, &path)),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = file.metadata()?.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                return Err(ErrorKind::InvalidMessage(format!(
                    "other users can access {} (mode {mode:o}); chmod it to 600",
                    path.display()
                ))
                .into());
            }
        }
        let mut text = String::new();
        file.read_to_string(&mut text).map_err(|e| describe(e, &path))?;
        Ok(Some(text))
    }

    /// Replace a file as a whole, so that nobody sees half of it. The caller
    /// holds [`Self::lock`].
    pub fn write(&self, name: &str, text: &str) -> UsbIpResult<()> {
        let path = self.0.join(name);
        let temporary = self.0.join(format!("{name}.tmp"));
        let write = || -> io::Result<()> {
            // Left behind by a crash; it must not lend us its permissions.
            match fs::remove_file(&temporary) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {},
            }
            let mut file =
                private(OpenOptions::new().write(true).create_new(true)).open(&temporary)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temporary, &path)
        };
        write().map_err(|e| describe(e, &path))
    }

    pub fn remove(&self, name: &str) -> UsbIpResult<()> {
        let path = self.0.join(name);
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(describe(e, &path)),
            _ => Ok(()),
        }
    }

    /// Keep other processes and threads out until the result is dropped.
    /// Never wait for the network while holding it.
    pub fn lock(&self) -> UsbIpResult<File> {
        let file = self.lock_file(LOCK_FILE)?;
        file.lock().map_err(|e| describe(e, &self.0.join(LOCK_FILE)))?;
        Ok(file)
    }

    /// Tell [`Self::server_is_running`] that one is, while the result exists.
    pub fn announce_server(&self) -> UsbIpResult<ServerLock> {
        let file = self.lock_file(SERVER_LOCK_FILE)?;
        file.lock_shared().map_err(|e| describe(e, &self.0.join(SERVER_LOCK_FILE)))?;
        Ok(ServerLock(file))
    }

    /// Whether a server is running that uses this directory.
    pub fn server_is_running(&self) -> bool {
        let locked = self.lock_file(SERVER_LOCK_FILE).map(|file| file.try_lock());
        matches!(locked, Ok(Err(fs::TryLockError::WouldBlock)))
    }

    fn lock_file(&self, name: &str) -> UsbIpResult<File> {
        let path = self.0.join(name);
        private(OpenOptions::new().read(true).write(true).create(true))
            .open(&path)
            .map_err(|e| describe(e, &path))
    }
}

/// 256 random bits as text.
pub fn random_token() -> UsbIpResult<String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| ErrorKind::Encryption("no random numbers".into()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

fn describe(e: io::Error, path: &Path) -> crate::UsbIpError {
    ErrorKind::Io(io::Error::new(e.kind(), format!("{}: {e}", path.display()))).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_private_and_replaced_as_a_whole() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::open(Some(&dir.path().join("a/b"))).unwrap();
        assert_eq!(state.read("x").unwrap(), None);
        state.write("x", "one").unwrap();
        state.write("x", "two").unwrap();
        assert_eq!(state.read("x").unwrap().as_deref(), Some("two"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(state.path()), 0o700);
            assert_eq!(mode(&state.path().join("x")), 0o600);
            fs::set_permissions(state.path().join("x"), fs::Permissions::from_mode(0o644)).unwrap();
            assert!(state.read("x").unwrap_err().to_string().contains("other users"));
        }
        state.remove("x").unwrap();
        state.remove("x").unwrap();
    }

    #[test]
    fn a_running_server_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::open(Some(dir.path())).unwrap();
        assert!(!state.server_is_running());
        let first = state.announce_server().unwrap();
        let second = state.announce_server().unwrap();
        drop(first);
        assert!(state.server_is_running());
        drop(second);
        assert!(!state.server_is_running());
    }
}
