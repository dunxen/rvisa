//! USB TMC device discovery.
//!
//! Discovery uses the descriptors the operating system has already cached,
//! so devices are never opened while listing them. That keeps listing fast,
//! and lists devices the current user doesn't have permission to open.

use crate::error::{Error, Result};
use crate::resource::types::{ResourceAddress, ResourceClass, UsbAddress};
use crate::types::StatusCode;

use super::constants::*;

/// Serial number reported for devices that don't have one.
pub const NO_SERIAL: &str = "0";

/// Discover all connected USB TMC devices.
///
/// The interface number is included in the resource string only for devices
/// with more than one USBTMC interface.
pub async fn discover_devices() -> Result<Vec<ResourceAddress>> {
    let mut devices = Vec::new();
    for info in nusb::list_devices().await? {
        let interfaces = tmc_interfaces(&info);
        let multiple = interfaces.len() > 1;
        for interface_number in interfaces {
            devices.push(ResourceAddress::Usb(UsbAddress {
                board: 0,
                manufacturer_id: info.vendor_id(),
                model_code: info.product_id(),
                serial_number: info.serial_number().unwrap_or(NO_SERIAL).to_string(),
                interface_number: multiple.then_some(interface_number),
                resource_class: ResourceClass::Instr,
            }));
        }
    }
    Ok(devices)
}

/// Find the device a USB resource address refers to.
///
/// Vendor ID, product ID and serial number must all match exactly. A device
/// without a serial number matches the serial number `"0"`. The board number
/// is not used: rvisa has a single logical USB board.
pub async fn find_device(address: &UsbAddress) -> Result<nusb::DeviceInfo> {
    for info in nusb::list_devices().await? {
        if info.vendor_id() != address.manufacturer_id
            || info.product_id() != address.model_code
            || !serial_matches(info.serial_number(), &address.serial_number)
        {
            continue;
        }
        let interfaces = tmc_interfaces(&info);
        let has_interface = match address.interface_number {
            Some(n) => interfaces.contains(&n),
            None => !interfaces.is_empty(),
        };
        // Some platforms don't report interfaces before the device is opened;
        // the interface is checked again when it is claimed.
        if has_interface || info.interfaces().next().is_none() {
            return Ok(info);
        }
    }

    Err(
        Error::new(StatusCode::ERROR_RSRC_NFOUND).with_context(format!(
            "USB device {:04X}:{:04X} with serial number '{}' not found",
            address.manufacturer_id, address.model_code, address.serial_number
        )),
    )
}

/// Whether a device's serial number matches the one in a resource string.
pub(crate) fn serial_matches(device: Option<&str>, wanted: &str) -> bool {
    match device {
        Some(serial) => serial == wanted,
        None => wanted == NO_SERIAL,
    }
}

/// Numbers of the USBTMC interfaces a device reports.
fn tmc_interfaces(info: &nusb::DeviceInfo) -> Vec<u8> {
    let mut numbers: Vec<u8> = info
        .interfaces()
        .filter(|i| i.class() == USB_CLASS_APPLICATION_SPECIFIC && i.subclass() == USBTMC_SUBCLASS)
        .map(|i| i.interface_number())
        .collect();
    numbers.sort_unstable();
    numbers.dedup();
    numbers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_numbers_match_exactly() {
        assert!(serial_matches(Some("C102912"), "C102912"));
        assert!(!serial_matches(Some("C102912"), "C10291"));
        assert!(!serial_matches(Some("C102912"), "c102912"));
        // "0" is not a wildcard for devices that have a serial number.
        assert!(!serial_matches(Some("C102912"), "0"));
        assert!(!serial_matches(Some("C102912"), ""));
        assert!(serial_matches(None, "0"));
        assert!(!serial_matches(None, "C102912"));
    }
}
