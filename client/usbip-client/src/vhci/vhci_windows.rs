//! Windows backend slot. Not implemented yet.
//!
//! The intended driver is usbip-win2. Notes for the implementation: its attach
//! request takes a host, port and busid, and the driver then connects and
//! imports by itself instead of accepting an existing socket. To fit
//! [`VhciBackend`](super::VhciBackend), listen on a loopback port, let the
//! driver connect there, answer its `OP_REQ_IMPORT` from the device entry, and
//! relay the rest to the [`AttachStream`](super::AttachStream).

use usbip_core::error::{ErrorKind, UsbIpResult};

use super::VhciBackend;

pub(super) fn detect() -> UsbIpResult<Box<dyn VhciBackend>> {
    Err(ErrorKind::NotSupported(
        "importing devices is not implemented on Windows yet. This version can share devices \
         and list remote ones; to import, use the usbip-win2 client \
         (https://github.com/vadimgrn/usbip-win2), which can connect to this server"
            .into(),
    )
    .into())
}
