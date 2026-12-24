//! Windows USB device enumeration via Win32 SetupAPI.
//!
//! Uses the Windows SetupAPI (`setupapi.dll`) to enumerate all USB devices
//! present on the system, together with the driver each one uses.

use std::mem;
use std::ptr;

use winapi::shared::minwindef::{DWORD, FALSE};
use winapi::shared::ntdef::HANDLE;
use winapi::shared::usbiodef::GUID_DEVINTERFACE_USB_DEVICE;
use winapi::um::handleapi::INVALID_HANDLE_VALUE;
use winapi::um::setupapi::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceRegistryPropertyW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SPDRP_DEVICEDESC,
    SPDRP_HARDWAREID, SPDRP_SERVICE, SP_DEVINFO_DATA,
};

use winapi::um::winnt::{REG_MULTI_SZ, REG_SZ};

use usbip_core::error::*;

use crate::share_state::ShareState;

// ---------------------------------------------------------------------------
// Device Info
// ---------------------------------------------------------------------------

/// Information about a single USB device discovered via SetupAPI.
#[derive(Debug, Clone)]
pub struct UsbDeviceInfo {
    /// Whether the server can open it.
    pub share: ShareState,
    /// USB vendor ID
    pub vendor_id: u16,
    /// USB product ID
    pub product_id: u16,
    /// Device description string (from registry)
    pub description: String,
}

impl UsbDeviceInfo {
    pub fn label(&self) -> String {
        format!("{:04x}:{:04x}  {}", self.vendor_id, self.product_id, self.description)
    }
}

// ---------------------------------------------------------------------------
// Main enumeration function
// ---------------------------------------------------------------------------

/// Enumerate all USB devices present on the system using SetupAPI.
///
/// Returns a vector of [`UsbDeviceInfo`] structs representing every
/// connected USB device. Callers can filter by VID/PID as needed.
pub fn enumerate_usb_devices() -> UsbIpResult<Vec<UsbDeviceInfo>> {
    let mut devices: Vec<UsbDeviceInfo> = Vec::new();

    // SAFETY: Win32 SetupAPI is unsafe; we pass valid pointers and check return values.
    let dev_info_set = unsafe {
        SetupDiGetClassDevsW(
            &GUID_DEVINTERFACE_USB_DEVICE as *const _ as *mut _,
            ptr::null_mut(),
            ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };

    if dev_info_set == INVALID_HANDLE_VALUE {
        return Err(UsbIpError::from(ErrorKind::NotSupported(
            "SetupDiGetClassDevsW failed: no USB device info set".to_string(),
        )));
    }

    // Enumerate devices
    let mut device_index: DWORD = 0;
    loop {
        let mut dev_info_data: SP_DEVINFO_DATA = unsafe { mem::zeroed() };
        dev_info_data.cbSize = mem::size_of::<SP_DEVINFO_DATA>() as DWORD;

        let found =
            unsafe { SetupDiEnumDeviceInfo(dev_info_set, device_index, &mut dev_info_data) };

        if found == FALSE {
            // No more devices
            break;
        }

        let property = |id| get_device_registry_string(dev_info_set, &dev_info_data, id).ok();
        let (vendor_id, product_id) =
            property(SPDRP_HARDWAREID).map_or((0, 0), |id| parse_vid_pid(&id));
        let info = UsbDeviceInfo {
            share: ShareState::of_driver(property(SPDRP_SERVICE).as_deref()),
            vendor_id,
            product_id,
            description: property(SPDRP_DEVICEDESC).unwrap_or_default(),
        };

        // Skip devices with no VID/PID (root hubs, etc.)
        if info.vendor_id != 0 || info.product_id != 0 {
            devices.push(info);
        }

        device_index += 1;
    }

    // SAFETY: Deallocate the device info set we created above.
    unsafe {
        SetupDiDestroyDeviceInfoList(dev_info_set);
    }

    Ok(devices)
}

// ---------------------------------------------------------------------------
// SetupAPI helpers
// ---------------------------------------------------------------------------

/// Get a registry string property for a device.
fn get_device_registry_string(
    dev_info_set: HANDLE,
    dev_info_data: &SP_DEVINFO_DATA,
    property: DWORD,
) -> UsbIpResult<String> {
    let mut required_size: DWORD = 0;
    let mut data_type: DWORD = 0;

    // First call to get required buffer size (Expected to fail with ERROR_INSUFFICIENT_BUFFER)
    unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            dev_info_set,
            dev_info_data as *const SP_DEVINFO_DATA as *mut SP_DEVINFO_DATA,
            property,
            &mut data_type,
            ptr::null_mut(),
            0,
            &mut required_size,
        )
    };

    let mut buffer = vec![0u8; required_size as usize];
    let result = unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            dev_info_set,
            dev_info_data as *const SP_DEVINFO_DATA as *mut SP_DEVINFO_DATA,
            property,
            &mut data_type,
            buffer.as_mut_ptr(),
            required_size as DWORD,
            &mut required_size,
        )
    };

    if result == FALSE {
        return Err(UsbIpError::from(ErrorKind::InvalidMessage(
            "SetupDiGetDeviceRegistryPropertyW failed".to_string(),
        )));
    }

    // Hardware IDs are lists (REG_MULTI_SZ), of which the first entry is the
    // most specific.
    if !matches!(data_type, REG_SZ | REG_MULTI_SZ) {
        return Err(ErrorKind::InvalidMessage(format!("unexpected value type {data_type}")).into());
    }
    let text: Vec<u16> = buffer
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&c| c != 0)
        .collect();
    Ok(String::from_utf16_lossy(&text))
}

/// Parse a hardware ID such as `USB\\VID_046D&PID_C261&REV_0100`. Missing parts
/// are 0.
fn parse_vid_pid(hw_id: &str) -> (u16, u16) {
    let number = |prefix: &str| {
        let start = hw_id.find(prefix)? + prefix.len();
        u16::from_str_radix(hw_id.get(start..start + 4)?, 16).ok()
    };
    (number("VID_").unwrap_or(0), number("PID_").unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_ids() {
        assert_eq!(parse_vid_pid("USB\\VID_046D&PID_C261&REV_0100"), (0x046D, 0xC261));
        assert_eq!(parse_vid_pid("USB\\PID_C261&VID_046D"), (0x046D, 0xC261));
        assert_eq!(parse_vid_pid("USB\\ROOT_HUB30"), (0, 0));
        assert_eq!(parse_vid_pid("USB\\VID_04"), (0, 0));
    }

    #[test]
    fn enumerates_without_failing() {
        assert!(enumerate_usb_devices().is_ok());
    }
}
