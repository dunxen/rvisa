//! USB TMC device discovery.

use crate::error::{Error, Result};
use crate::resource::types::{ResourceAddress, ResourceClass, UsbAddress};
use crate::types::StatusCode;

use super::constants::*;

/// Discover all connected USB TMC devices.
pub async fn discover_devices() -> Result<Vec<ResourceAddress>> {
    let mut devices = Vec::new();

    for info in nusb::list_devices()? {
        if let Some(addr) = check_tmc_device(&info) {
            devices.push(ResourceAddress::Usb(addr));
        }
    }

    Ok(devices)
}

/// Find a specific device by address.
pub fn find_device(address: &UsbAddress) -> Result<nusb::DeviceInfo> {
    for info in nusb::list_devices()? {
        if info.vendor_id() == address.manufacturer_id
            && info.product_id() == address.model_code
        {
            // Check serial number if specified
            if !address.serial_number.is_empty() && address.serial_number != "0" {
                if let Some(serial) = info.serial_number() {
                    if serial != address.serial_number {
                        continue;
                    }
                }
            }
            return Ok(info);
        }
    }

    Err(Error::new(StatusCode::ERROR_RSRC_NFOUND)
        .with_context(format!(
            "USB device {:04X}:{:04X} not found",
            address.manufacturer_id, address.model_code
        )))
}

/// Check if a device is a USBTMC device and extract address info.
fn check_tmc_device(info: &nusb::DeviceInfo) -> Option<UsbAddress> {
    // We need to open the device temporarily to check interface descriptors
    let device = info.open().ok()?;
    let config = device.active_configuration().ok()?;

    for interface in config.interfaces() {
        for alt in interface.alt_settings() {
            if alt.class() == USB_CLASS_APPLICATION_SPECIFIC
                && alt.subclass() == USBTMC_SUBCLASS
            {
                return Some(UsbAddress {
                    board: 0,
                    manufacturer_id: info.vendor_id(),
                    model_code: info.product_id(),
                    serial_number: info.serial_number().unwrap_or("0").to_string(),
                    interface_number: Some(interface.interface_number()),
                    resource_class: ResourceClass::Instr,
                });
            }
        }
    }

    None
}
