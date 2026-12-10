//! USB TMC (Test & Measurement Class) protocol implementation.
//!
//! This module implements the USBTMC and USB488 protocols for communicating
//! with test and measurement instruments over USB.
//!
//! # Interrupted transfers
//!
//! When a session operation times out, its transfer is abandoned midway and
//! the device may still be sending (or expecting) data for it. The device
//! records this, and before its next operation runs the abort sequence the
//! USBTMC specification requires (INITIATE_ABORT_BULK_IN/OUT, draining the
//! bulk-IN endpoint, clearing halts), so stale data can't be mistaken for the
//! next response.

pub mod btag;
pub mod constants;
pub mod discovery;
pub mod error;
pub(crate) mod pipe;
pub mod transfer;

#[cfg(test)]
pub(crate) mod sim;
#[cfg(test)]
mod tests;

use std::time::Duration;

use async_trait::async_trait;

use crate::attribute::{self, AttrValue, attrs};
use crate::error::{Error, Result};
use crate::interface::{DeviceConnection, ReadOutcome, ReadStatus};
use crate::resource::types::{ResourceClass, UsbAddress};
use crate::types::{StatusCode, ViAttr};

pub use constants::*;
pub use discovery::discover_devices;
pub use error::TmcError;

use pipe::{BulkEndpoint, NusbPipe, Pipe, Recipient};

/// Largest message chunk per DEV_DEP_MSG_OUT / REQUEST_DEV_DEP_MSG_IN.
const MAX_TRANSFER_SIZE: usize = 64 * 1024;
// Session::read_block relies on each of its reads being a single transfer.
const _: () = assert!(crate::session::READ_CHUNK <= MAX_TRANSFER_SIZE);
/// Upper bound on CHECK_*_STATUS polls before giving up.
const STATUS_POLL_LIMIT: usize = 50;
/// Delay between status polls.
const STATUS_POLL_INTERVAL: Duration = Duration::from_millis(10);
/// How long to wait for the device's closing short packet when draining.
const DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
/// Most data to discard while draining before giving up.
const DRAIN_LIMIT: usize = 16 * 1024 * 1024;
/// Most interrupt-IN notifications to skip while waiting for a status byte.
const NOTIFICATION_LIMIT: usize = 16;

/// An operation whose future was dropped before it finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Interrupted {
    /// A bulk-OUT transfer with this bTag may be incomplete.
    BulkOut(u8),
    /// The response to the request with this bTag may still be arriving.
    BulkIn(u8),
    /// Something else (e.g. waiting for an interrupt notification) was cut
    /// short: only pending transfers need cancelling.
    Other,
}

/// USB TMC device connection.
#[derive(Debug)]
pub struct TmcDevice(Tmc<NusbPipe>);

/// The USBTMC protocol over any [`Pipe`].
pub(crate) struct Tmc<P> {
    pipe: P,
    /// bTag generator for bulk messages.
    btag: btag::BTagGenerator,
    /// Last bTag used for READ_STATUS_BYTE (2..=127).
    stb_tag: u8,
    /// Whether the interface uses the USB488 subclass protocol.
    usb488: bool,
    /// Device capabilities from GET_CAPABILITIES (`None` if the device didn't answer).
    capabilities: Option<Capabilities>,
    /// Maximum bytes per message chunk.
    max_transfer_size: usize,
    /// Set while a transfer is in flight; still set at the next operation if
    /// that transfer's future was dropped.
    interrupted: Option<Interrupted>,
}

impl TmcDevice {
    /// Open a USB TMC device.
    pub async fn open(address: &UsbAddress) -> Result<Self> {
        if address.resource_class != ResourceClass::Instr {
            return Err(Error::new(StatusCode::ERROR_NSUP_OPER)
                .with_context("only USB INSTR resources are supported"));
        }

        let device_info = discovery::find_device(address).await?;
        let device = device_info.open().await?;
        let config = device.active_configuration()?;
        let tmc = find_tmc_interface(&config, address.interface_number)?;

        // Detach kernel driver if attached (e.g., Linux usbtmc module) and claim interface.
        let interface = device.detach_and_claim_interface(tmc.number).await?;
        if tmc.alt_setting != 0 {
            interface.set_alt_setting(tmc.alt_setting).await?;
        }
        let pipe = NusbPipe::new(interface, tmc.bulk_out, tmc.bulk_in, tmc.interrupt_in)?;

        Ok(Self(
            Tmc::with_pipe(pipe, tmc.protocol == USB488_PROTOCOL).await,
        ))
    }

    /// Device capabilities as reported by GET_CAPABILITIES, if available.
    pub fn capabilities(&self) -> Option<&Capabilities> {
        self.0.capabilities()
    }

    /// Whether the device implements the USB488 subclass.
    pub fn is_usb488(&self) -> bool {
        self.0.is_usb488()
    }

    /// Clear the device (USBTMC INITIATE_CLEAR sequence).
    pub async fn clear(&mut self) -> Result<()> {
        self.0.clear().await
    }

    /// Send a USB488 trigger.
    pub async fn trigger(&mut self) -> Result<()> {
        self.0.trigger().await
    }

    /// Read the status byte (USB488 READ_STATUS_BYTE).
    pub async fn read_stb(&mut self) -> Result<u8> {
        self.0.read_stb().await
    }
}

#[async_trait]
impl DeviceConnection for TmcDevice {
    async fn write(&mut self, data: &[u8], end: bool) -> Result<usize> {
        self.0.write(data, end).await
    }

    async fn read(&mut self, buffer: &mut [u8], term_char: Option<u8>) -> Result<ReadOutcome> {
        self.0.read(buffer, term_char).await
    }

    fn supports_term_char(&self) -> bool {
        self.0.supports_term_char()
    }

    async fn close(&mut self) -> Result<()> {
        self.0.close().await
    }

    async fn clear(&mut self) -> Result<()> {
        self.0.clear().await
    }

    async fn trigger(&mut self) -> Result<()> {
        self.0.trigger().await
    }

    async fn read_stb(&mut self) -> Result<u8> {
        self.0.read_stb().await
    }

    async fn get_attribute(&mut self, attr: ViAttr) -> Result<AttrValue> {
        self.0.usb_attribute(attr)
    }
}

impl<P: Pipe> Tmc<P> {
    /// The USB-specific attributes (`VI_ATTR_USB_*`, `VI_ATTR_4882_COMPLIANT`).
    fn usb_attribute(&self, attr: ViAttr) -> Result<AttrValue> {
        match attr {
            attrs::USB_PROTOCOL => Ok(AttrValue::U16(if self.usb488 { 1 } else { 0 })),
            attrs::USB_INTFC_NUM => Ok(AttrValue::U16(self.pipe.interface_number().into())),
            attrs::IS_4882_COMPLIANT => Ok(AttrValue::Bool(self.usb488)),
            _ => Err(attribute::not_supported(attr)),
        }
    }

    /// Wrap an opened pipe and query the device's capabilities.
    pub(crate) async fn with_pipe(pipe: P, usb488: bool) -> Self {
        let mut tmc = Self {
            pipe,
            btag: btag::BTagGenerator::new(),
            stb_tag: 1,
            usb488,
            capabilities: None,
            max_transfer_size: MAX_TRANSFER_SIZE,
            interrupted: None,
        };
        tmc.capabilities = tmc.get_capabilities().await.ok();
        tmc
    }

    /// Device capabilities as reported by GET_CAPABILITIES, if available.
    pub fn capabilities(&self) -> Option<&Capabilities> {
        self.capabilities.as_ref()
    }

    /// Whether the device implements the USB488 subclass.
    pub fn is_usb488(&self) -> bool {
        self.usb488
    }

    async fn get_capabilities(&mut self) -> Result<Capabilities> {
        let iface = self.pipe.interface_number() as u16;
        let data = self
            .pipe
            .control_in(
                Recipient::Interface,
                ControlRequest::GetCapabilities as u8,
                0,
                iface,
                0x18,
            )
            .await?;
        Capabilities::parse(&data, self.usb488)
    }

    /// If the previous operation was interrupted, put the device back in a
    /// known state before starting a new one.
    async fn recover(&mut self) -> Result<()> {
        let Some(interrupted) = self.interrupted.take() else {
            return Ok(());
        };
        tracing::debug!(?interrupted, "aborting interrupted USBTMC transfer");
        self.pipe.cancel_pending().await;
        let result = match interrupted {
            Interrupted::BulkOut(btag) => self.abort_bulk_out(btag).await,
            Interrupted::BulkIn(btag) => self.abort_bulk_in(btag).await,
            Interrupted::Other => Ok(()),
        };
        result.map_err(|e| {
            Error::new(e.code()).with_context(format!(
                "could not recover from an interrupted transfer ({}); try clearing the device",
                e.context().unwrap_or("abort failed")
            ))
        })
    }

    /// Send one bulk-OUT message, aborting it if the transfer fails.
    async fn send_bulk_out(&mut self, btag: u8, packet: Vec<u8>) -> Result<()> {
        self.interrupted = Some(Interrupted::BulkOut(btag));
        let result = self.pipe.bulk_out(packet).await;
        self.interrupted = None;
        if let Err(err) = result {
            // The endpoint may be halted or out of step: run the abort
            // sequence so the next transfer starts from a clean state.
            let _ = self.abort_bulk_out(btag).await;
            return Err(err);
        }
        Ok(())
    }

    async fn write_bulk(&mut self, data: &[u8], eom: bool) -> Result<usize> {
        self.recover().await?;

        let chunks: Vec<&[u8]> = if data.is_empty() {
            vec![data]
        } else {
            data.chunks(self.max_transfer_size).collect()
        };
        let last = chunks.len() - 1;
        for (i, chunk) in chunks.into_iter().enumerate() {
            let btag = self.btag.next();
            let packet = transfer::build_dev_dep_msg_out(btag, chunk, eom && i == last);
            self.send_bulk_out(btag, packet).await?;
        }

        Ok(data.len())
    }

    /// Bulk-IN request length for a response of up to `transfer_size` bytes:
    /// header, data and up to 3 alignment bytes, rounded up to whole packets.
    fn bulk_in_len(&self, transfer_size: usize) -> usize {
        let packet = self.pipe.bulk_in_max_packet_size().max(1);
        (transfer::HEADER_SIZE + transfer_size + 3).div_ceil(packet) * packet
    }

    /// Receive one DEV_DEP_MSG_IN response to the request tagged `btag`.
    async fn receive_msg_in(&mut self, btag: u8, transfer_size: usize) -> Result<Vec<u8>> {
        let len = self.bulk_in_len(transfer_size);
        let mut data = Vec::new();
        // Skip stray zero-length packets.
        while data.is_empty() {
            data = self.pipe.bulk_in(len).await?;
        }

        let header = transfer::parse_dev_dep_msg_in_header(&data)?;
        if header.btag != btag {
            // A response to an earlier request: this data belongs to another
            // message.
            return Err(TmcError::BTagMismatch {
                expected: btag,
                received: header.btag,
            }
            .into());
        }
        if header.transfer_size > transfer_size {
            return Err(TmcError::InvalidResponse.into());
        }
        // Some devices split one response over several USB transfers.
        while data.len() < header.message_len() {
            let more = self
                .pipe
                .bulk_in(self.bulk_in_len(header.message_len() - data.len()))
                .await?;
            if more.is_empty() {
                return Err(
                    Error::new(StatusCode::ERROR_IO).with_context("response data truncated")
                );
            }
            data.extend_from_slice(&more);
        }
        Ok(data)
    }

    /// Read into `buffer` with as many REQUEST_DEV_DEP_MSG_IN transfers as
    /// needed, until EOM, the termination character, or a full buffer.
    async fn read_bulk(&mut self, buffer: &mut [u8], term_char: Option<u8>) -> Result<ReadOutcome> {
        self.recover().await?;
        if buffer.is_empty() {
            return Ok(ReadOutcome::new(0, ReadStatus::MaxCount));
        }
        // Only ask the device to stop on a TermChar if it said it can.
        let term_char = term_char.filter(|_| self.supports_term_char());
        let mut filled = 0;

        while filled < buffer.len() {
            let chunk = (buffer.len() - filled).min(self.max_transfer_size);
            let btag = self.btag.next();
            let request = transfer::build_request_dev_dep_msg_in(btag, chunk as u32, term_char);
            self.send_bulk_out(btag, request).await?;

            self.interrupted = Some(Interrupted::BulkIn(btag));
            let result = self.receive_msg_in(btag, chunk).await;
            self.interrupted = None;
            let data = match result {
                Ok(data) => data,
                Err(err) => {
                    let _ = self.abort_bulk_in(btag).await;
                    return Err(err);
                }
            };

            let parsed = transfer::parse_dev_dep_msg_in(&data)?;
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

    /// Read from bulk-IN until a short packet, discarding the data.
    async fn drain_bulk_in(&mut self) -> Result<()> {
        let len = self.bulk_in_len(self.max_transfer_size);
        let mut discarded = 0;
        while discarded < DRAIN_LIMIT {
            match tokio::time::timeout(DRAIN_TIMEOUT, self.pipe.bulk_in(len)).await {
                Ok(Ok(data)) if data.len() == len => discarded += data.len(),
                Ok(Ok(_)) => return Ok(()),
                Ok(Err(err)) => return Err(err),
                Err(_) => {
                    // Nothing more is coming.
                    self.pipe.cancel_pending().await;
                    return Ok(());
                }
            }
        }
        Err(TmcError::AbortFailed.into())
    }

    /// INITIATE_ABORT_BULK_IN for `btag`, drain the endpoint, and poll
    /// CHECK_ABORT_BULK_IN_STATUS (USBTMC 4.2.1.4-5).
    async fn abort_bulk_in(&mut self, btag: u8) -> Result<()> {
        self.pipe.cancel_pending().await;
        let ep = self.pipe.endpoint_address(BulkEndpoint::In) as u16;
        let resp = self
            .pipe
            .control_in(
                Recipient::Endpoint,
                ControlRequest::InitiateAbortBulkIn as u8,
                btag as u16,
                ep,
                2,
            )
            .await?;
        match tmc_status(&resp) {
            Some(TmcStatus::Success) => {}
            // No transfer in progress, or it already finished: nothing to abort.
            Some(TmcStatus::Failed | TmcStatus::TransferNotInProgress) => return Ok(()),
            _ => return Err(TmcError::AbortFailed.into()),
        }

        self.drain_bulk_in().await?;
        for _ in 0..STATUS_POLL_LIMIT {
            let status = self
                .pipe
                .control_in(
                    Recipient::Endpoint,
                    ControlRequest::CheckAbortBulkInStatus as u8,
                    0,
                    ep,
                    8,
                )
                .await?;
            match tmc_status(&status) {
                Some(TmcStatus::Success) => return Ok(()),
                Some(TmcStatus::Pending) => {
                    // bmAbortBulkIn bit 0: data still waiting in the FIFO.
                    if status.get(1).is_some_and(|b| b & 0x01 != 0) {
                        self.drain_bulk_in().await?;
                    }
                }
                _ => return Err(TmcError::AbortFailed.into()),
            }
            tokio::time::sleep(STATUS_POLL_INTERVAL).await;
        }
        Err(TmcError::AbortFailed.into())
    }

    /// INITIATE_ABORT_BULK_OUT for `btag`, poll CHECK_ABORT_BULK_OUT_STATUS,
    /// then clear the endpoint halt (USBTMC 4.2.1.2-3).
    async fn abort_bulk_out(&mut self, btag: u8) -> Result<()> {
        self.pipe.cancel_pending().await;
        let ep = self.pipe.endpoint_address(BulkEndpoint::Out) as u16;
        let resp = self
            .pipe
            .control_in(
                Recipient::Endpoint,
                ControlRequest::InitiateAbortBulkOut as u8,
                btag as u16,
                ep,
                2,
            )
            .await?;
        match tmc_status(&resp) {
            Some(TmcStatus::Success) => {}
            Some(TmcStatus::Failed | TmcStatus::TransferNotInProgress) => {
                // Nothing to abort, but a failed transfer may have left the
                // endpoint halted.
                let _ = self.pipe.clear_halt(BulkEndpoint::Out).await;
                return Ok(());
            }
            _ => return Err(TmcError::AbortFailed.into()),
        }

        for _ in 0..STATUS_POLL_LIMIT {
            let status = self
                .pipe
                .control_in(
                    Recipient::Endpoint,
                    ControlRequest::CheckAbortBulkOutStatus as u8,
                    0,
                    ep,
                    8,
                )
                .await?;
            match tmc_status(&status) {
                Some(TmcStatus::Success) => return self.pipe.clear_halt(BulkEndpoint::Out).await,
                Some(TmcStatus::Pending) => {}
                _ => return Err(TmcError::AbortFailed.into()),
            }
            tokio::time::sleep(STATUS_POLL_INTERVAL).await;
        }
        Err(TmcError::AbortFailed.into())
    }

    /// Clear the device: INITIATE_CLEAR, poll CHECK_CLEAR_STATUS (draining
    /// bulk-IN while the device asks for it), then clear the bulk-OUT halt
    /// (USBTMC 4.2.1.6-7).
    pub async fn clear(&mut self) -> Result<()> {
        // A clear supersedes any abort that was owed.
        self.interrupted = None;
        self.pipe.cancel_pending().await;
        let iface = self.pipe.interface_number() as u16;

        self.interrupted = Some(Interrupted::Other);
        let resp = self
            .pipe
            .control_in(
                Recipient::Interface,
                ControlRequest::InitiateClear as u8,
                0,
                iface,
                1,
            )
            .await?;
        if tmc_status(&resp) != Some(TmcStatus::Success) {
            self.interrupted = None;
            return Err(TmcError::ClearFailed.into());
        }

        for _ in 0..STATUS_POLL_LIMIT {
            let status = self
                .pipe
                .control_in(
                    Recipient::Interface,
                    ControlRequest::CheckClearStatus as u8,
                    0,
                    iface,
                    2,
                )
                .await?;
            match tmc_status(&status) {
                Some(TmcStatus::Success) => {
                    self.pipe.clear_halt(BulkEndpoint::Out).await?;
                    self.interrupted = None;
                    return Ok(());
                }
                Some(TmcStatus::Pending) => {
                    // bmClear bit 0: the device wants bulk-IN read.
                    if status.get(1).is_some_and(|b| b & 0x01 != 0) {
                        self.drain_bulk_in().await?;
                    }
                }
                _ => break,
            }
            tokio::time::sleep(STATUS_POLL_INTERVAL).await;
        }
        self.interrupted = None;
        Err(TmcError::ClearFailed.into())
    }

    /// USB488 trigger message (MsgID 128 on bulk-OUT).
    pub async fn trigger(&mut self) -> Result<()> {
        let supported = self.usb488 && self.capabilities.as_ref().is_some_and(|c| c.usb488_trigger);
        if !supported {
            return Err(Error::new(StatusCode::ERROR_NSUP_OPER)
                .with_context("device does not report USB488 trigger support"));
        }
        self.recover().await?;

        let btag = self.btag.next();
        let mut packet = vec![0u8; transfer::HEADER_SIZE];
        packet[0] = MsgId::Trigger as u8;
        packet[1] = btag;
        packet[2] = !btag;
        // bytes 3..12 are reserved/zero per USB488 §3.2.1.1
        self.send_bulk_out(btag, packet).await
    }

    /// The next READ_STATUS_BYTE bTag. USB488 requires 2..=127, so that an
    /// interrupt-IN response (0x80 | bTag) can't be confused with an SRQ
    /// notification (0x81).
    fn next_stb_tag(&mut self) -> u8 {
        self.stb_tag = if self.stb_tag >= 127 {
            2
        } else {
            self.stb_tag.max(1) + 1
        };
        self.stb_tag
    }

    /// USB488 READ_STATUS_BYTE (USB488 4.3.1).
    ///
    /// Devices with an interrupt-IN endpoint deliver the status byte there
    /// rather than in the control response.
    pub async fn read_stb(&mut self) -> Result<u8> {
        if !self.usb488 {
            return Err(Error::new(StatusCode::ERROR_NSUP_OPER)
                .with_context("device is not USB488-compliant"));
        }
        self.recover().await?;

        let tag = self.next_stb_tag();
        let iface = self.pipe.interface_number() as u16;
        let resp = self
            .pipe
            .control_in(
                Recipient::Interface,
                ControlRequest::ReadStatusByte as u8,
                tag as u16,
                iface,
                3,
            )
            .await?;
        if resp.len() < 3 {
            return Err(
                Error::new(StatusCode::ERROR_IO).with_context("short READ_STATUS_BYTE response")
            );
        }
        if tmc_status(&resp) != Some(TmcStatus::Success) {
            return Err(Error::new(StatusCode::ERROR_IO)
                .with_context("READ_STATUS_BYTE returned non-success"));
        }
        if resp[1] != tag {
            return Err(TmcError::BTagMismatch {
                expected: tag,
                received: resp[1],
            }
            .into());
        }
        if !self.pipe.has_interrupt_in() {
            return Ok(resp[2]);
        }

        self.interrupted = Some(Interrupted::Other);
        for _ in 0..NOTIFICATION_LIMIT {
            let notification = match self.pipe.interrupt_in().await {
                Ok(n) => n,
                Err(err) => {
                    self.interrupted = None;
                    return Err(err);
                }
            };
            // bNotify1 = 0x80 | bTag for our response; 0x81 is an SRQ
            // notification, which we skip.
            if notification.len() >= 2 && notification[0] == 0x80 | tag {
                self.interrupted = None;
                return Ok(notification[1]);
            }
        }
        self.interrupted = None;
        Err(Error::new(StatusCode::ERROR_IO)
            .with_context("no status byte notification on the interrupt-IN endpoint"))
    }
}

fn tmc_status(resp: &[u8]) -> Option<TmcStatus> {
    use TmcStatus::*;
    let status = *resp.first()?;
    [
        Success,
        Pending,
        InterruptInBusy,
        Failed,
        TransferNotInProgress,
        SplitNotInProgress,
        SplitInProgress,
    ]
    .into_iter()
    .find(|s| *s as u8 == status)
}

impl<P> std::fmt::Debug for Tmc<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tmc")
            .field("usb488", &self.usb488)
            .field("capabilities", &self.capabilities)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl<P: Pipe> DeviceConnection for Tmc<P> {
    async fn write(&mut self, data: &[u8], end: bool) -> Result<usize> {
        self.write_bulk(data, end).await
    }

    async fn read(&mut self, buffer: &mut [u8], term_char: Option<u8>) -> Result<ReadOutcome> {
        self.read_bulk(buffer, term_char).await
    }

    fn supports_term_char(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|c| c.term_char)
    }

    async fn close(&mut self) -> Result<()> {
        self.pipe.cancel_pending().await;
        Ok(())
    }

    async fn clear(&mut self) -> Result<()> {
        Tmc::clear(self).await
    }

    async fn trigger(&mut self) -> Result<()> {
        Tmc::trigger(self).await
    }

    async fn read_stb(&mut self) -> Result<u8> {
        Tmc::read_stb(self).await
    }

    async fn get_attribute(&mut self, attr: ViAttr) -> Result<AttrValue> {
        self.usb_attribute(attr)
    }
}

/// The USBTMC interface chosen on a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TmcInterface {
    pub number: u8,
    pub alt_setting: u8,
    pub protocol: u8,
    pub bulk_out: u8,
    pub bulk_in: u8,
    pub interrupt_in: Option<u8>,
}

/// Find the USBTMC interface and its endpoints in a configuration.
///
/// With `wanted` set, only that interface number is considered.
pub(crate) fn find_tmc_interface(
    config: &nusb::descriptors::ConfigurationDescriptor<'_>,
    wanted: Option<u8>,
) -> Result<TmcInterface> {
    use nusb::descriptors::TransferType;
    use nusb::transfer::Direction;

    let mut missing_endpoint = None;
    for interface in config.interfaces() {
        if wanted.is_some_and(|n| n != interface.interface_number()) {
            continue;
        }
        for alt in interface.alt_settings() {
            if alt.class() != USB_CLASS_APPLICATION_SPECIFIC || alt.subclass() != USBTMC_SUBCLASS {
                continue;
            }
            let mut bulk_out = None;
            let mut bulk_in = None;
            let mut interrupt_in = None;
            for ep in alt.endpoints() {
                match (ep.transfer_type(), ep.direction()) {
                    (TransferType::Bulk, Direction::Out) => {
                        bulk_out.get_or_insert(ep.address());
                    }
                    (TransferType::Bulk, Direction::In) => {
                        bulk_in.get_or_insert(ep.address());
                    }
                    (TransferType::Interrupt, Direction::In) => {
                        interrupt_in.get_or_insert(ep.address());
                    }
                    _ => {}
                }
            }
            match (bulk_out, bulk_in) {
                (Some(bulk_out), Some(bulk_in)) => {
                    return Ok(TmcInterface {
                        number: interface.interface_number(),
                        alt_setting: alt.alternate_setting(),
                        protocol: alt.protocol(),
                        bulk_out,
                        bulk_in,
                        interrupt_in,
                    });
                }
                (None, _) => missing_endpoint = Some(TmcError::MissingBulkOutEndpoint),
                (_, None) => missing_endpoint = Some(TmcError::MissingBulkInEndpoint),
            }
        }
    }

    Err(missing_endpoint.unwrap_or(TmcError::NoTmcInterface).into())
}

/// Device capabilities from GET_CAPABILITIES.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
    /// Is USB488 compliant (from the interface protocol).
    pub is_usb488: bool,
    /// USB488 version (BCD), if USB488.
    pub usb488_version: u16,
    /// USB488: Supports trigger.
    pub usb488_trigger: bool,
    /// USB488: Supports REN control.
    pub usb488_ren_control: bool,
    /// USB488: Is 488.2 compliant.
    pub usb488_is_488_2: bool,
    /// USB488: Understands SCPI commands.
    pub scpi: bool,
    /// USB488: Service request capable (SR1).
    pub sr1: bool,
    /// USB488: Remote/local capable (RL1).
    pub rl1: bool,
    /// USB488: Device trigger capable (DT1).
    pub dt1: bool,
}

impl Capabilities {
    /// Parse a GET_CAPABILITIES response. `usb488` is whether the interface
    /// protocol is USB488; only then are the USB488 fields meaningful.
    fn parse(data: &[u8], usb488: bool) -> Result<Self> {
        if data.len() < 0x18 {
            return Err(
                Error::new(StatusCode::ERROR_IO).with_context("short GET_CAPABILITIES response")
            );
        }
        if tmc_status(data) != Some(TmcStatus::Success) {
            return Err(Error::new(StatusCode::ERROR_IO)
                .with_context("GET_CAPABILITIES returned non-success"));
        }

        let mut caps = Self {
            usbtmc_version: u16::from_le_bytes([data[2], data[3]]),
            indicator_pulse: (data[4] & 0x04) != 0,
            talk_only: (data[4] & 0x02) != 0,
            listen_only: (data[4] & 0x01) != 0,
            term_char: (data[5] & 0x01) != 0,
            is_usb488: usb488,
            ..Default::default()
        };

        if usb488 {
            caps.usb488_version = u16::from_le_bytes([data[12], data[13]]);
            caps.usb488_is_488_2 = (data[14] & 0x04) != 0;
            caps.usb488_ren_control = (data[14] & 0x02) != 0;
            caps.usb488_trigger = (data[14] & 0x01) != 0;
            caps.scpi = (data[15] & 0x08) != 0;
            caps.sr1 = (data[15] & 0x04) != 0;
            caps.rl1 = (data[15] & 0x02) != 0;
            caps.dt1 = (data[15] & 0x01) != 0;
        }

        Ok(caps)
    }
}
