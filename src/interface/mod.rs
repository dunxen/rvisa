//! Interface abstraction for different VISA communication backends.
//!
//! Each interface type (USB, TCP/IP, GPIB, Serial) implements the [`Interface`] trait
//! to provide device enumeration and session management.

#[cfg(feature = "usb")]
pub mod usb;

#[cfg(feature = "tcpip")]
pub mod tcpip;

use async_trait::async_trait;

use crate::error::Result;
use crate::resource::types::{InterfaceType, ResourceAddress};
use crate::session::Session;

/// Session ID type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(pub u32);

impl SessionId {
    /// Create a new session ID.
    pub const fn new(id: u32) -> Self {
        Self(id)
    }

    /// Get the raw ID value.
    pub const fn raw(&self) -> u32 {
        self.0
    }
}

/// Trait for VISA interface implementations.
///
/// Each interface type (USB, TCP/IP, GPIB, Serial) implements this trait
/// to provide device enumeration and session management.
#[async_trait]
pub trait Interface: Send + Sync + std::fmt::Debug {
    /// Get the interface type this implementation handles.
    fn interface_type(&self) -> InterfaceType;

    /// Enumerate all resources available through this interface.
    ///
    /// Returns a list of all discovered resource addresses.
    async fn enumerate_resources(&self) -> Result<Vec<ResourceAddress>>;

    /// Open a session to a specific resource.
    ///
    /// # Arguments
    /// * `session_id` - The session ID assigned by the resource manager
    /// * `address` - The parsed resource address
    ///
    /// # Returns
    /// A new Session connected to the resource
    async fn open_session(
        &self,
        session_id: SessionId,
        address: ResourceAddress,
    ) -> Result<Session>;

    /// Check if this interface can handle the given resource address.
    fn can_handle(&self, address: &ResourceAddress) -> bool {
        address.interface_type() == self.interface_type()
    }

    /// Get a human-readable name for this interface.
    fn name(&self) -> &'static str;

    /// Get interface-specific capabilities or information.
    fn capabilities(&self) -> InterfaceCapabilities {
        InterfaceCapabilities::default()
    }
}

/// Capabilities reported by an interface.
#[derive(Debug, Clone, Default)]
pub struct InterfaceCapabilities {
    /// Whether the interface supports asynchronous I/O.
    pub async_io: bool,
    /// Whether the interface supports interrupt/service requests.
    pub srq: bool,
    /// Whether the interface supports triggers.
    pub trigger: bool,
    /// Whether the interface supports clear operations.
    pub clear: bool,
    /// Maximum transfer size (0 = unlimited).
    pub max_transfer_size: usize,
}

/// Trait for actual device connections.
///
/// This is the low-level interface for I/O operations on a connected device.
#[async_trait]
pub trait DeviceConnection: Send + Sync {
    /// Write data to the device.
    async fn write(&mut self, data: &[u8]) -> Result<usize>;

    /// Read data from the device.
    async fn read(&mut self, buffer: &mut [u8]) -> Result<usize>;

    /// Read data, optionally terminating on a specific byte.
    ///
    /// For protocols that can ask the device to stop sending early when a
    /// termination character is encountered (e.g. USBTMC REQUEST_DEV_DEP_MSG_IN
    /// with bmTransferAttributes bit 1 set), the connection can honor the hint.
    /// Connections without native support should fall back to the plain `read`.
    async fn read_with_term_char(
        &mut self,
        buffer: &mut [u8],
        _term_char: Option<u8>,
    ) -> Result<usize> {
        self.read(buffer).await
    }

    /// Check whether the underlying protocol supports a specific termination
    /// character mode. Defaults to `false`; connections that support it
    /// (e.g. USBTMC devices whose GET_CAPABILITIES reports TermChar) override.
    fn supports_term_char(&self) -> bool {
        false
    }

    /// Close the connection.
    async fn close(&mut self) -> Result<()>;

    /// Clear the device (send device clear command).
    async fn clear(&mut self) -> Result<()> {
        Ok(())
    }

    /// Trigger the device.
    async fn trigger(&mut self) -> Result<()> {
        use crate::error::Error;
        use crate::types::StatusCode;
        Err(Error::new(StatusCode::ERROR_NSUP_OPER)
            .with_context("trigger not supported"))
    }

    /// Read the status byte (for IEEE 488.2 devices).
    async fn read_stb(&mut self) -> Result<u8> {
        use crate::error::Error;
        use crate::types::StatusCode;
        Err(Error::new(StatusCode::ERROR_NSUP_OPER)
            .with_context("read_stb not supported"))
    }
}
