//! USB TMC (Test & Measurement Class) protocol implementation.
//!
//! This module implements the USBTMC and USB488 protocols for communicating
//! with test and measurement instruments over USB.

pub mod btag;
pub mod constants;
pub mod discovery;
pub mod error;
pub mod transfer;

use async_trait::async_trait;
use nusb::transfer::RequestBuffer;

use crate::error::{Error, Result};
use crate::interface::{DeviceConnection, ReadOutcome, ReadStatus};
use crate::resource::types::UsbAddress;
use crate::types::StatusCode;

pub use constants::*;
pub use discovery::discover_devices;
pub use error::TmcError;

/// USB TMC device connection.
pub struct TmcDevice {
    /// Claimed interface.
    interface: nusb::Interface,
    /// Bulk-out endpoint address.
    bulk_out_ep: u8,
    /// Bulk-in endpoint address.
    bulk_in_ep: u8,
    /// bTag generator.
    btag: btag::BTagGenerator,
    /// Device capabilities from GET_CAPABILITIES (`None` if the device didn't answer).
    capabilities: Option<Capabilities>,
    /// Maximum bytes per REQUEST_DEV_DEP_MSG_IN transfer.
    max_transfer_size: usize,
}

/// Upper bound on CHECK_ABORT_*_STATUS polls before giving up.
const ABORT_POLL_LIMIT: usize = 50;
/// Delay between abort status polls.
const ABORT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(10);

impl TmcDevice {
    /// Open a USB TMC device.
    pub async fn open(address: &UsbAddress) -> Result<Self> {
        let device_info = discovery::find_device(address)?;
        let device = device_info.open()?;

        let config = device.active_configuration()?;
        let (interface_num, bulk_out_ep, bulk_in_ep) = find_tmc_interface(&config)?;

        // Detach kernel driver if attached (e.g., Linux usbtmc module) and claim interface.
        let interface = device.detach_and_claim_interface(interface_num)?;

        let mut tmc = Self {
            interface,
            bulk_out_ep,
            bulk_in_ep,
            btag: btag::BTagGenerator::new(),
            capabilities: None,
            max_transfer_size: 64 * 1024,
        };

        tmc.capabilities = tmc.get_capabilities().await.ok();

        Ok(tmc)
    }

    /// Device capabilities as reported by GET_CAPABILITIES, if available.
    pub fn capabilities(&self) -> Option<&Capabilities> {
        self.capabilities.as_ref()
    }

    async fn get_capabilities(&self) -> Result<Capabilities> {
        let completion = self
            .interface
            .control_in(nusb::transfer::ControlIn {
                control_type: nusb::transfer::ControlType::Class,
                recipient: nusb::transfer::Recipient::Interface,
                request: ControlRequest::GetCapabilities as u8,
                value: 0,
                index: self.interface.interface_number() as u16,
                length: 24,
            })
            .await;

        completion.status?;
        Ok(Capabilities::parse(&completion.data))
    }

    async fn write_bulk(&mut self, data: &[u8], eom: bool) -> Result<usize> {
        let btag = self.btag.next();
        let packet = transfer::build_dev_dep_msg_out(btag, data, eom);

        let mut queue = self.interface.bulk_out_queue(self.bulk_out_ep);
        queue.submit(packet);
        let completion = queue.next_complete().await;

        if let Err(err) = completion.status {
            // Endpoint may be halted or out-of-sync; run the spec-mandated
            // abort sequence so the next transfer starts from a clean state.
            let _ = self.abort_bulk_out(btag).await;
            return Err(err.into());
        }

        Ok(data.len())
    }

    /// Read into `buffer` with as many REQUEST_DEV_DEP_MSG_IN transfers as
    /// needed, until EOM, the termination character, or a full buffer.
    async fn read_bulk(&mut self, buffer: &mut [u8], term_char: Option<u8>) -> Result<ReadOutcome> {
        // Only ask the device to stop on a TermChar if it said it can.
        let term_char = term_char.filter(|_| self.supports_term_char());
        let mut filled = 0;

        while filled < buffer.len() {
            let chunk = (buffer.len() - filled).min(self.max_transfer_size);
            let btag = self.btag.next();
            let request = transfer::build_request_dev_dep_msg_in(btag, chunk as u32, term_char);

            let mut out_queue = self.interface.bulk_out_queue(self.bulk_out_ep);
            out_queue.submit(request);
            let out_completion = out_queue.next_complete().await;
            if let Err(err) = out_completion.status {
                let _ = self.abort_bulk_out(btag).await;
                return Err(err.into());
            }

            let mut in_queue = self.interface.bulk_in_queue(self.bulk_in_ep);
            let buf = RequestBuffer::new(chunk + transfer::HEADER_SIZE);
            in_queue.submit(buf);
            let in_completion = in_queue.next_complete().await;
            if let Err(err) = in_completion.status {
                let _ = self.abort_bulk_in(btag).await;
                return Err(err.into());
            }

            let parsed = transfer::parse_dev_dep_msg_in(&in_completion.data)?;
            if parsed.btag != btag {
                // A response to an earlier request: the device and host are
                // out of step, and this data belongs to another message.
                return Err(TmcError::BTagMismatch {
                    expected: btag,
                    received: parsed.btag,
                }
                .into());
            }
            if parsed.data.len() > chunk {
                return Err(TmcError::InvalidResponse.into());
            }
            buffer[filled..filled + parsed.data.len()].copy_from_slice(&parsed.data);
            filled += parsed.data.len();

            if parsed.term_char {
                return Ok(ReadOutcome::new(filled, ReadStatus::TermChar));
            }
            if parsed.eom {
                return Ok(ReadOutcome::new(filled, ReadStatus::End));
            }
        }

        Ok(ReadOutcome::new(filled, ReadStatus::MaxCount))
    }

    /// Clear the device.
    pub async fn clear(&mut self) -> Result<()> {
        let completion = self
            .interface
            .control_in(nusb::transfer::ControlIn {
                control_type: nusb::transfer::ControlType::Class,
                recipient: nusb::transfer::Recipient::Interface,
                request: ControlRequest::InitiateClear as u8,
                value: 0,
                index: self.interface.interface_number() as u16,
                length: 1,
            })
            .await;
        completion.status?;

        for _ in 0..ABORT_POLL_LIMIT {
            let check = self
                .interface
                .control_in(nusb::transfer::ControlIn {
                    control_type: nusb::transfer::ControlType::Class,
                    recipient: nusb::transfer::Recipient::Interface,
                    request: ControlRequest::CheckClearStatus as u8,
                    value: 0,
                    index: self.interface.interface_number() as u16,
                    length: 2,
                })
                .await;
            check.status?;

            match check.data.first().copied() {
                Some(s) if s == TmcStatus::Success as u8 => return Ok(()),
                Some(s) if s == TmcStatus::Pending as u8 => {}
                _ => return Err(TmcError::ClearFailed.into()),
            }
            tokio::time::sleep(ABORT_POLL_INTERVAL).await;
        }
        Err(TmcError::ClearFailed.into())
    }

    /// Initiate abort-bulk-in on the given bTag, then poll until the endpoint
    /// has drained. Called after a failed/cancelled bulk-IN transfer.
    async fn abort_bulk_in(&self, btag: u8) -> Result<()> {
        self.abort_bulk(
            ControlRequest::InitiateAbortBulkIn,
            ControlRequest::CheckAbortBulkInStatus,
            btag,
            self.bulk_in_ep,
        )
        .await
    }

    /// Initiate abort-bulk-out on the given bTag, then poll until the endpoint
    /// has drained. Called after a failed/cancelled bulk-OUT transfer.
    async fn abort_bulk_out(&self, btag: u8) -> Result<()> {
        self.abort_bulk(
            ControlRequest::InitiateAbortBulkOut,
            ControlRequest::CheckAbortBulkOutStatus,
            btag,
            self.bulk_out_ep,
        )
        .await
    }

    async fn abort_bulk(
        &self,
        initiate: ControlRequest,
        check: ControlRequest,
        btag: u8,
        endpoint: u8,
    ) -> Result<()> {
        let initiate_resp = self
            .interface
            .control_in(nusb::transfer::ControlIn {
                control_type: nusb::transfer::ControlType::Class,
                recipient: nusb::transfer::Recipient::Endpoint,
                request: initiate as u8,
                value: btag as u16,
                index: endpoint as u16,
                length: 2,
            })
            .await;
        // If the device already reports no transfer in progress, the endpoint
        // is already clean — treat as success rather than an error.
        if let Err(err) = initiate_resp.status {
            return Err(err.into());
        }
        match initiate_resp.data.first().copied() {
            Some(s) if s == TmcStatus::Success as u8 => {}
            Some(s) if s == TmcStatus::TransferNotInProgress as u8 => return Ok(()),
            _ => return Err(TmcError::AbortFailed.into()),
        }

        for _ in 0..ABORT_POLL_LIMIT {
            let status = self
                .interface
                .control_in(nusb::transfer::ControlIn {
                    control_type: nusb::transfer::ControlType::Class,
                    recipient: nusb::transfer::Recipient::Endpoint,
                    request: check as u8,
                    value: 0,
                    index: endpoint as u16,
                    length: 8,
                })
                .await;
            status.status?;

            match status.data.first().copied() {
                Some(s) if s == TmcStatus::Success as u8 => return Ok(()),
                Some(s) if s == TmcStatus::Pending as u8 => {}
                _ => return Err(TmcError::AbortFailed.into()),
            }
            tokio::time::sleep(ABORT_POLL_INTERVAL).await;
        }
        Err(TmcError::AbortFailed.into())
    }

    /// USB488 trigger message (MsgID 128 on bulk-OUT).
    pub async fn trigger(&mut self) -> Result<()> {
        let usb488 = self
            .capabilities
            .as_ref()
            .map(|c| c.usb488_trigger)
            .unwrap_or(false);
        if !usb488 {
            return Err(Error::new(StatusCode::ERROR_NSUP_OPER)
                .with_context("device does not report USB488 trigger support"));
        }

        let btag = self.btag.next();
        let mut packet = vec![0u8; transfer::HEADER_SIZE];
        packet[0] = MsgId::Trigger as u8;
        packet[1] = btag;
        packet[2] = !btag;
        // bytes 3..12 are reserved/zero per USB488 §3.2.2

        let mut queue = self.interface.bulk_out_queue(self.bulk_out_ep);
        queue.submit(packet);
        let completion = queue.next_complete().await;
        if let Err(err) = completion.status {
            let _ = self.abort_bulk_out(btag).await;
            return Err(err.into());
        }
        Ok(())
    }

    /// USB488 read status byte (class control request 128).
    pub async fn read_stb(&mut self) -> Result<u8> {
        let is_usb488 = self
            .capabilities
            .as_ref()
            .map(|c| c.is_usb488)
            .unwrap_or(false);
        if !is_usb488 {
            return Err(Error::new(StatusCode::ERROR_NSUP_OPER)
                .with_context("device is not USB488-compliant"));
        }

        // USB488 §4.3.1: READ_STATUS_BYTE returns a 3-byte response where
        // byte 0 is USBTMC status, byte 1 is the tag echoed, and byte 2 is
        // the status byte. We use the synchronous (no-interrupt-endpoint)
        // mode: bTag in wValue, response contains STB in byte 2.
        let btag = self.btag.next() & 0x7F; // USB488 requires bTag in 2..=127
        let btag = if btag < 2 { 2 } else { btag };
        let completion = self
            .interface
            .control_in(nusb::transfer::ControlIn {
                control_type: nusb::transfer::ControlType::Class,
                recipient: nusb::transfer::Recipient::Interface,
                request: ControlRequest::ReadStatusByte as u8,
                value: btag as u16,
                index: self.interface.interface_number() as u16,
                length: 3,
            })
            .await;
        completion.status?;

        if completion.data.len() < 3 {
            return Err(
                Error::new(StatusCode::ERROR_IO).with_context("short READ_STATUS_BYTE response")
            );
        }
        if completion.data[0] != TmcStatus::Success as u8 {
            return Err(Error::new(StatusCode::ERROR_IO)
                .with_context("READ_STATUS_BYTE returned non-success"));
        }
        Ok(completion.data[2])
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
    async fn write(&mut self, data: &[u8], end: bool) -> Result<usize> {
        self.write_bulk(data, end).await
    }

    async fn read(&mut self, buffer: &mut [u8], term_char: Option<u8>) -> Result<ReadOutcome> {
        self.read_bulk(buffer, term_char).await
    }

    fn supports_term_char(&self) -> bool {
        self.capabilities
            .as_ref()
            .map(|c| c.term_char)
            .unwrap_or(false)
    }

    async fn close(&mut self) -> Result<()> {
        Ok(())
    }

    async fn clear(&mut self) -> Result<()> {
        TmcDevice::clear(self).await
    }

    async fn trigger(&mut self) -> Result<()> {
        TmcDevice::trigger(self).await
    }

    async fn read_stb(&mut self) -> Result<u8> {
        TmcDevice::read_stb(self).await
    }
}

/// Find the USBTMC interface and endpoints in the device configuration.
fn find_tmc_interface(config: &nusb::descriptors::Configuration<'_>) -> Result<(u8, u8, u8)> {
    for interface in config.interfaces() {
        for alt in interface.alt_settings() {
            if alt.class() == USB_CLASS_APPLICATION_SPECIFIC && alt.subclass() == USBTMC_SUBCLASS {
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

        if data.len() >= 16 {
            caps.is_usb488 = true;
            caps.usb488_is_488_2 = (data[14] & 0x04) != 0;
            caps.usb488_ren_control = (data[14] & 0x02) != 0;
            caps.usb488_trigger = (data[14] & 0x01) != 0;
        }

        caps
    }
}
