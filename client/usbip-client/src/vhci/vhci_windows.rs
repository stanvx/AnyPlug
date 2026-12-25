//! Talks to the usbip-win2 driver. See `vhci_windows_abi.rs` for the requests
//! and `vhci_windows_driver.rs` for the behaviour.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::os::windows::io::AsRawHandle;
use std::ptr;

use usbip_core::error::UsbIpResult;
use winapi::shared::guiddef::GUID;
use winapi::um::cfgmgr32::{
    CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW,
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CR_BUFFER_SMALL, CR_SUCCESS,
};
use winapi::um::ioapiset::DeviceIoControl;

use super::vhci_windows_abi::{code, INTERFACE_GUID};
use super::vhci_windows_driver::{Driver, UsbipWin2};
use super::{DriverStatus, VhciBackend};

pub(super) fn detect() -> UsbIpResult<Box<dyn VhciBackend>> {
    Ok(Box::new(UsbipWin2::new(DeviceInterface)?))
}

pub(super) fn status() -> DriverStatus {
    match UsbipWin2::new(DeviceInterface) {
        Ok(_) => DriverStatus::Ready,
        Err(status) => status,
    }
}

/// The device interface of the virtual host controller.
///
/// Opened anew for every request: Windows serializes the requests of one
/// handle, so an attach that waits for the network would block everything else.
/// It also survives the driver being reinstalled.
struct DeviceInterface;

impl Driver for DeviceInterface {
    fn call(&self, code: u32, request: &[u8], reply_size: usize) -> Result<Vec<u8>, u32> {
        let device = open()?;
        let mut request = request.to_vec();
        let mut reply = vec![0u8; reply_size];
        let mut returned = 0;
        // SAFETY: both buffers live through the synchronous call and are
        // passed with their exact sizes; the handle is open.
        let ok = unsafe {
            DeviceIoControl(
                device.as_raw_handle().cast(),
                code,
                request.as_mut_ptr().cast::<c_void>().cast(),
                request.len() as u32,
                reply.as_mut_ptr().cast::<c_void>().cast(),
                reply.len() as u32,
                &mut returned,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(last_error(&std::io::Error::last_os_error()));
        }
        reply.truncate(returned as usize);
        Ok(reply)
    }
}

/// Open the driver, sharing it with other programs.
fn open() -> Result<File, u32> {
    let path = interface_path()?;
    OpenOptions::new().read(true).write(true).open(path).map_err(|e| last_error(&e))
}

/// The path of the first present device interface.
fn interface_path() -> Result<String, u32> {
    let (data1, data2, data3, data4) = INTERFACE_GUID;
    let mut guid = GUID { Data1: data1, Data2: data2, Data3: data3, Data4: data4 };
    loop {
        let mut len = 0;
        // SAFETY: the pointers are valid, and no device filter is given.
        let result = unsafe {
            CM_Get_Device_Interface_List_SizeW(
                &mut len,
                &mut guid,
                ptr::null_mut(),
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if result != CR_SUCCESS {
            return Err(code::FILE_NOT_FOUND);
        }
        let mut list = vec![0u16; len as usize];
        // SAFETY: as above, and the buffer has the given length.
        let result = unsafe {
            CM_Get_Device_Interface_ListW(
                &mut guid,
                ptr::null_mut(),
                list.as_mut_ptr(),
                len,
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        match result {
            // The list grew in between.
            CR_BUFFER_SMALL => continue,
            CR_SUCCESS => {},
            _ => return Err(code::FILE_NOT_FOUND),
        }
        // NUL separated paths; empty if there is no such device.
        return match list.split(|&c| c == 0).next() {
            Some(path) if !path.is_empty() => {
                String::from_utf16(path).map_err(|_| code::PATH_NOT_FOUND)
            },
            _ => Err(code::FILE_NOT_FOUND),
        };
    }
}

fn last_error(e: &std::io::Error) -> u32 {
    e.raw_os_error().map_or(0, |code| code as u32)
}
