//! USB TMC (Test & Measurement Class) protocol implementation.
//!
//! This module implements the USBTMC and USB488 protocols for communicating
//! with test and measurement instruments over USB.

pub mod constants;
pub mod discovery;
pub mod transfer;
pub mod btag;
pub mod error;

use async_trait::async_trait;
use nusb::transfer::RequestBuffer;

use crate::error::Result;
use crate::interface::DeviceConnection;
use crate::resource::types::UsbAddress;

pub use constants::*;
pub use discovery::discover_devices;
pub use error::TmcError;

/// USB TMC device connection.
pub struct TmcDevice {
    /// nusb device handle.
    #[allow(dead_code)]
    device: nusb::Device,
    /// Claimed interface.
    interface: nusb::Interface,
    /// Bulk-out endpoint address.
    bulk_out_ep: u8,
    /// Bulk-in endpoint address.
    bulk_in_ep: u8,
    /// bTag generator.
    btag: btag::BTagGenerator,
    /// Device capabilities.
    #[allow(dead_code)]
    capabilities: Option<Capabilities>,
    /// Maximum transfer size.
    #[allow(dead_code)]
    max_transfer_size: usize,
}

impl TmcDevice {
    /// Open a USB TMC device.
    pub async fn open(address: &UsbAddress) -> Result<Self> {
        let device_info = discovery::find_device(address)?;
        let device = device_info.open()?;

        // Find the USBTMC interface
        let config = device.active_configuration()?;
        let (interface_num, bulk_out_ep, bulk_in_ep) = find_tmc_interface(&config)?;

        // Detach kernel driver if attached (e.g., Linux usbtmc driver) and claim interface.
        // This is necessary on Linux where the kernel's usbtmc module may claim the device.
        let interface = device.detach_and_claim_interface(interface_num)?;

        let mut tmc = Self {
            device,
            interface,
            bulk_out_ep,
            bulk_in_ep,
            btag: btag::BTagGenerator::new(),
            capabilities: None,
            max_transfer_size: 64 * 1024, // 64KB default
        };

        // Get device capabilities
        tmc.capabilities = tmc.get_capabilities().await.ok();

        Ok(tmc)
    }

    /// Get device capabilities via GET_CAPABILITIES request.
    async fn get_capabilities(&self) -> Result<Capabilities> {
        let completion = self.interface.control_in(nusb::transfer::ControlIn {
            control_type: nusb::transfer::ControlType::Class,
            recipient: nusb::transfer::Recipient::Interface,
            request: ControlRequest::GetCapabilities as u8,
            value: 0,
            index: self.interface.interface_number() as u16,
            length: 24,
        }).await;

        completion.status?;
        Ok(Capabilities::parse(&completion.data))
    }

    /// Write data using DEV_DEP_MSG_OUT.
    async fn write_bulk(&mut self, data: &[u8]) -> Result<usize> {
        let btag = self.btag.next();
        let packet = transfer::build_dev_dep_msg_out(btag, data, true);

        let mut queue = self.interface.bulk_out_queue(self.bulk_out_ep);
        queue.submit(packet);
        let completion = queue.next_complete().await;
        completion.status?;

        Ok(data.len())
    }

    /// Read data using REQUEST_DEV_DEP_MSG_IN.
    async fn read_bulk(&mut self, max_len: usize) -> Result<Vec<u8>> {
        let btag = self.btag.next();
        let request = transfer::build_request_dev_dep_msg_in(btag, max_len as u32);

        // Send the request
        let mut out_queue = self.interface.bulk_out_queue(self.bulk_out_ep);
        out_queue.submit(request);
        let out_completion = out_queue.next_complete().await;
        out_completion.status?;

        // Read the response
        let mut in_queue = self.interface.bulk_in_queue(self.bulk_in_ep);
        let buf = RequestBuffer::new(max_len + transfer::HEADER_SIZE);
        in_queue.submit(buf);
        let in_completion = in_queue.next_complete().await;
        in_completion.status?;

        transfer::parse_dev_dep_msg_in(&in_completion.data)
    }

    /// Clear the device.
    pub async fn clear(&mut self) -> Result<()> {
        // INITIATE_CLEAR
        let completion = self.interface.control_in(nusb::transfer::ControlIn {
            control_type: nusb::transfer::ControlType::Class,
            recipient: nusb::transfer::Recipient::Interface,
            request: ControlRequest::InitiateClear as u8,
            value: 0,
            index: self.interface.interface_number() as u16,
            length: 1,
        }).await;
        completion.status?;

        // Poll CHECK_CLEAR_STATUS until complete
        loop {
            let check_completion = self.interface.control_in(nusb::transfer::ControlIn {
                control_type: nusb::transfer::ControlType::Class,
                recipient: nusb::transfer::Recipient::Interface,
                request: ControlRequest::CheckClearStatus as u8,
                value: 0,
                index: self.interface.interface_number() as u16,
                length: 2,
            }).await;
            check_completion.status?;

            let check = &check_completion.data;
            if check.first().copied() == Some(TmcStatus::Success as u8) {
                break;
            }
            if check.first().copied() != Some(TmcStatus::Pending as u8) {
                return Err(TmcError::ClearFailed.into());
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        Ok(())
    }
}

impl std::fmt::Debug for TmcDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TmcDevice")
            .field("bulk_out_ep", &self.bulk_out_ep)
            .field("bulk_in_ep", &self.bulk_in_ep)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl DeviceConnection for TmcDevice {
    async fn write(&mut self, data: &[u8]) -> Result<usize> {
        self.write_bulk(data).await
    }

    async fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
        let data = self.read_bulk(buffer.len()).await?;
        let len = data.len().min(buffer.len());
        buffer[..len].copy_from_slice(&data[..len]);
        Ok(len)
    }

    async fn close(&mut self) -> Result<()> {
        // Interface is automatically released when dropped
        Ok(())
    }

    async fn clear(&mut self) -> Result<()> {
        TmcDevice::clear(self).await
    }
}

/// Find the USBTMC interface and endpoints in the device configuration.
fn find_tmc_interface(
    config: &nusb::descriptors::Configuration<'_>,
) -> Result<(u8, u8, u8)> {
    for interface in config.interfaces() {
        for alt in interface.alt_settings() {
            if alt.class() == USB_CLASS_APPLICATION_SPECIFIC
                && alt.subclass() == USBTMC_SUBCLASS
            {
                let mut bulk_out = None;
                let mut bulk_in = None;

                for ep in alt.endpoints() {
                    use nusb::transfer::{Direction, EndpointType};
                    if ep.transfer_type() == EndpointType::Bulk {
                        match ep.direction() {
                            Direction::Out => bulk_out = Some(ep.address()),
                            Direction::In => bulk_in = Some(ep.address()),
                        }
                    }
                }

                if let (Some(out), Some(inp)) = (bulk_out, bulk_in) {
                    return Ok((interface.interface_number(), out, inp));
                }
            }
        }
    }

    Err(TmcError::NoTmcInterface.into())
}

/// Device capabilities from GET_CAPABILITIES.
#[derive(Debug, Clone, Default)]
pub struct Capabilities {
    /// USBTMC version (BCD).
    pub usbtmc_version: u16,
    /// Supports indicator pulse.
    pub indicator_pulse: bool,
    /// Supports talk-only mode.
    pub talk_only: bool,
    /// Supports listen-only mode.
    pub listen_only: bool,
    /// Supports termination character.
    pub term_char: bool,
    /// Is USB488 compliant.
    pub is_usb488: bool,
    /// USB488: Supports trigger.
    pub usb488_trigger: bool,
    /// USB488: Supports REN control.
    pub usb488_ren_control: bool,
    /// USB488: Is 488.2 compliant.
    pub usb488_is_488_2: bool,
}

impl Capabilities {
    fn parse(data: &[u8]) -> Self {
        if data.len() < 8 {
            return Self::default();
        }

        let mut caps = Self {
            usbtmc_version: u16::from_le_bytes([data[2], data[3]]),
            indicator_pulse: (data[4] & 0x04) != 0,
            talk_only: (data[4] & 0x02) != 0,
            listen_only: (data[4] & 0x01) != 0,
            term_char: (data[5] & 0x01) != 0,
            ..Default::default()
        };

        // USB488 capabilities
        if data.len() >= 16 {
            caps.is_usb488 = true;
            caps.usb488_is_488_2 = (data[14] & 0x04) != 0;
            caps.usb488_ren_control = (data[14] & 0x02) != 0;
            caps.usb488_trigger = (data[14] & 0x01) != 0;
        }

        caps
    }
}
