//! Remembers which ports this program attached, on disk.
//!
//! The kernel owns the connection of an unencrypted device, so the device stays
//! attached if this process is killed, and the server considers it in use. The
//! next start therefore detaches what dead processes left behind.
//!
//! There is one file per attached device, locked by its process. The kernel
//! releases the lock however the process ends, which tells the dead from the
//! living without process ids.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const EXTENSION: &str = "port";
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

/// What identifies an attached device in the status files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Attached {
    pub port: u32,
    pub devid: u32,
    /// Number of the descriptor in the process that attached it.
    pub sockfd: u32,
}

/// A device this process has attached. Dropping it forgets the device.
#[derive(Debug)]
pub(super) struct Record {
    path: PathBuf,
    devid: u32,
    _locked: File,
}

impl Record {
    pub(super) fn devid(&self) -> u32 {
        self.devid
    }
}

impl Drop for Record {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Write down that a device is about to be attached.
pub(super) fn record(directory: &Path, attached: Attached) -> io::Result<Record> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(directory)?;
    let path = directory.join(format!("{}.{EXTENSION}", rand::random::<u64>()));
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
    file.lock()?;
    let Attached { port, devid, sockfd } = attached;
    write!(file, "{} {port} {devid} {sockfd}", boot_id())?;
    Ok(Record { path, devid, _locked: file })
}

/// Forget the devices of processes that no longer exist, and return those that
/// may still be attached.
pub(super) fn take_abandoned(directory: &Path) -> io::Result<Vec<Attached>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut abandoned = Vec::new();
    for path in entries.filter_map(|entry| entry.ok().map(|entry| entry.path())) {
        if path.extension().is_none_or(|extension| extension != EXTENSION) {
            continue;
        }
        let Ok(mut file) = File::open(&path) else { continue };
        let mut text = String::new();
        match file.try_lock() {
            Ok(()) => {},
            Err(TryLockError::WouldBlock) => continue,
            Err(TryLockError::Error(e)) => return Err(e),
        }
        file.read_to_string(&mut text)?;
        if text.is_empty() {
            // Another process has created it and is about to lock it.
            continue;
        }
        abandoned.extend(parse(&text));
        fs::remove_file(&path)?;
    }
    Ok(abandoned)
}

/// Nothing if the record is from before a restart of the computer.
fn parse(text: &str) -> Option<Attached> {
    let mut fields = text.split(' ');
    if fields.next()? != boot_id() {
        return None;
    }
    let mut number = || fields.next()?.parse().ok();
    Some(Attached { port: number()?, devid: number()?, sockfd: number()? })
}

fn boot_id() -> String {
    fs::read_to_string(BOOT_ID).unwrap_or_default().trim().to_string()
}
