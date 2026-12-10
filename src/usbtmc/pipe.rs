//! The USB operations the USBTMC protocol needs, behind a trait.
//!
//! [`TmcDevice`](super::TmcDevice) speaks the protocol over a [`Pipe`]. The
//! real implementation, [`NusbPipe`], uses nusb; tests use a simulated device.

use std::future::Future;
use std::time::Duration;

use nusb::transfer::{Buffer, Bulk, ControlIn, ControlType, In, Interrupt, Out};

use crate::error::{Error, Result};
use crate::types::StatusCode;

/// Timeout for class-specific control requests.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// Recipient of a class-specific control request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Recipient {
    /// The USBTMC interface (`wIndex` = interface number).
    Interface,
    /// An endpoint (`wIndex` = endpoint address).
    Endpoint,
}

/// A bulk endpoint of the USBTMC interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BulkEndpoint {
    /// Host-to-device.
    Out,
    /// Device-to-host.
    In,
}

/// USB access for one claimed USBTMC interface.
///
/// Futures returned by these methods may be dropped before completion (when
/// a session operation times out). The transfer then stays pending in the
/// implementation until [`cancel_pending`](Pipe::cancel_pending) is called.
pub(crate) trait Pipe: Send + Sync {
    /// The USBTMC interface number.
    fn interface_number(&self) -> u8;

    /// Address of a bulk endpoint, for `wIndex` of endpoint requests.
    fn endpoint_address(&self, ep: BulkEndpoint) -> u8;

    /// Maximum packet size of the bulk-IN endpoint.
    fn bulk_in_max_packet_size(&self) -> usize;

    /// Whether the interface has an interrupt-IN endpoint (USB488 §3.4).
    fn has_interrupt_in(&self) -> bool;

    /// Send one bulk-OUT transfer.
    fn bulk_out(&mut self, data: Vec<u8>) -> impl Future<Output = Result<()>> + Send;

    /// Receive one bulk-IN transfer of at most `len` bytes, which must be a
    /// multiple of the maximum packet size. Completes on a short packet.
    fn bulk_in(&mut self, len: usize) -> impl Future<Output = Result<Vec<u8>>> + Send;

    /// Receive one interrupt-IN notification.
    fn interrupt_in(&mut self) -> impl Future<Output = Result<Vec<u8>>> + Send;

    /// Send a class-specific IN control request.
    fn control_in(
        &mut self,
        recipient: Recipient,
        request: u8,
        value: u16,
        index: u16,
        length: u16,
    ) -> impl Future<Output = Result<Vec<u8>>> + Send;

    /// Clear a halt (stall) on a bulk endpoint.
    fn clear_halt(&mut self, ep: BulkEndpoint) -> impl Future<Output = Result<()>> + Send;

    /// Cancel transfers left pending by an interrupted operation, and wait
    /// until they have been returned.
    fn cancel_pending(&mut self) -> impl Future<Output = ()> + Send;
}

/// [`Pipe`] over a claimed nusb interface.
pub(crate) struct NusbPipe {
    interface: nusb::Interface,
    bulk_out: nusb::Endpoint<Bulk, Out>,
    bulk_in: nusb::Endpoint<Bulk, In>,
    interrupt_in: Option<nusb::Endpoint<Interrupt, In>>,
}

impl NusbPipe {
    pub fn new(
        interface: nusb::Interface,
        bulk_out: u8,
        bulk_in: u8,
        interrupt_in: Option<u8>,
    ) -> Result<Self> {
        let bulk_out = interface.endpoint::<Bulk, Out>(bulk_out)?;
        let bulk_in = interface.endpoint::<Bulk, In>(bulk_in)?;
        let interrupt_in = interrupt_in
            .map(|addr| interface.endpoint::<Interrupt, In>(addr))
            .transpose()?;
        Ok(Self {
            interface,
            bulk_out,
            bulk_in,
            interrupt_in,
        })
    }
}

impl Pipe for NusbPipe {
    fn interface_number(&self) -> u8 {
        self.interface.interface_number()
    }

    fn endpoint_address(&self, ep: BulkEndpoint) -> u8 {
        match ep {
            BulkEndpoint::Out => self.bulk_out.endpoint_address(),
            BulkEndpoint::In => self.bulk_in.endpoint_address(),
        }
    }

    fn bulk_in_max_packet_size(&self) -> usize {
        self.bulk_in.max_packet_size()
    }

    fn has_interrupt_in(&self) -> bool {
        self.interrupt_in.is_some()
    }

    async fn bulk_out(&mut self, data: Vec<u8>) -> Result<()> {
        self.bulk_out.submit(Buffer::from(data));
        self.bulk_out.next_complete().await.status?;
        Ok(())
    }

    async fn bulk_in(&mut self, len: usize) -> Result<Vec<u8>> {
        self.bulk_in.submit(Buffer::new(len));
        let completion = self.bulk_in.next_complete().await;
        completion.status?;
        Ok(completion.buffer.into_vec())
    }

    async fn interrupt_in(&mut self) -> Result<Vec<u8>> {
        let ep = self.interrupt_in.as_mut().ok_or_else(|| {
            Error::new(StatusCode::ERROR_NSUP_OPER).with_context("no interrupt-IN endpoint")
        })?;
        let len = ep.max_packet_size();
        ep.submit(Buffer::new(len));
        let completion = ep.next_complete().await;
        completion.status?;
        Ok(completion.buffer.into_vec())
    }

    async fn control_in(
        &mut self,
        recipient: Recipient,
        request: u8,
        value: u16,
        index: u16,
        length: u16,
    ) -> Result<Vec<u8>> {
        let recipient = match recipient {
            Recipient::Interface => nusb::transfer::Recipient::Interface,
            Recipient::Endpoint => nusb::transfer::Recipient::Endpoint,
        };
        let data = self
            .interface
            .control_in(
                ControlIn {
                    control_type: ControlType::Class,
                    recipient,
                    request,
                    value,
                    index,
                    length,
                },
                CONTROL_TIMEOUT,
            )
            .await?;
        Ok(data)
    }

    async fn clear_halt(&mut self, ep: BulkEndpoint) -> Result<()> {
        match ep {
            BulkEndpoint::Out => self.bulk_out.clear_halt().await?,
            BulkEndpoint::In => self.bulk_in.clear_halt().await?,
        }
        Ok(())
    }

    async fn cancel_pending(&mut self) {
        if self.bulk_out.pending() > 0 {
            self.bulk_out.cancel_all();
            while self.bulk_out.pending() > 0 {
                self.bulk_out.next_complete().await;
            }
        }
        if self.bulk_in.pending() > 0 {
            self.bulk_in.cancel_all();
            while self.bulk_in.pending() > 0 {
                self.bulk_in.next_complete().await;
            }
        }
        if let Some(ep) = self.interrupt_in.as_mut()
            && ep.pending() > 0
        {
            ep.cancel_all();
            while ep.pending() > 0 {
                ep.next_complete().await;
            }
        }
    }
}
