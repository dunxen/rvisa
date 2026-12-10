//! USB TMC interface implementation.

use async_trait::async_trait;

use crate::error::{Error, Result};
use crate::resource::types::{InterfaceType, ResourceAddress};
use crate::session::Session;
use crate::types::StatusCode;
use crate::usbtmc;

use super::{Interface, InterfaceCapabilities, SessionId};

/// USB TMC Interface implementation.
///
/// Uses nusb for USB communication on Linux.
#[derive(Debug)]
pub struct UsbInterface;

impl UsbInterface {
    /// Create a new USB interface.
    pub fn new() -> Self {
        Self
    }
}

impl Default for UsbInterface {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Interface for UsbInterface {
    fn interface_type(&self) -> InterfaceType {
        InterfaceType::Usb
    }

    async fn enumerate_resources(&self) -> Result<Vec<ResourceAddress>> {
        usbtmc::discovery::discover_devices().await
    }

    async fn open_session(
        &self,
        session_id: SessionId,
        address: ResourceAddress,
    ) -> Result<Session> {
        let usb_addr = match address {
            ResourceAddress::Usb(ref addr) => addr,
            _ => {
                return Err(Error::new(StatusCode::ERROR_INV_RSRC_NAME)
                    .with_context("Expected USB address"));
            }
        };

        let connection = usbtmc::TmcDevice::open(usb_addr).await?;
        Ok(Session::new(session_id, address, Box::new(connection)))
    }

    fn name(&self) -> &'static str {
        "USB TMC"
    }

    fn capabilities(&self) -> InterfaceCapabilities {
        InterfaceCapabilities {
            async_io: true,
            srq: true,
            trigger: true,
            clear: true,
            max_transfer_size: 0,
        }
    }
}
