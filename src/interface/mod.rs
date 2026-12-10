//! Interface abstraction for different VISA communication backends.
//!
//! Each interface type (USB, TCP/IP, GPIB, Serial) implements the [`Interface`] trait
//! to provide device enumeration and session management.

#[cfg(feature = "usb")]
pub mod usb;

#[cfg(feature = "tcpip")]
pub mod tcpip;

#[cfg(feature = "serial")]
pub mod serial;

#[cfg(test)]
pub(crate) mod mock;

use std::time::Duration;

use async_trait::async_trait;

use crate::attribute::AttrValue;
use crate::error::{Error, Result};
use crate::resource::types::{InterfaceType, ResourceAddress};
use crate::session::Session;
use crate::types::{StatusCode, ViAttr};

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

/// Why a read stopped.
///
/// These mirror the completion codes of VISA's `viRead`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReadStatus {
    /// The device signalled the end of the message (USBTMC EOM, or for a raw
    /// socket without a termination character, the end of the data that was
    /// available). `VI_SUCCESS`.
    End,
    /// The termination character was received; it is the last byte read.
    /// `VI_SUCCESS_TERM_CHAR`.
    TermChar,
    /// The buffer filled up before the message ended. More data is still
    /// waiting to be read. `VI_SUCCESS_MAX_CNT`.
    MaxCount,
}

impl ReadStatus {
    /// The VISA status code for this outcome.
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::End => StatusCode::SUCCESS,
            Self::TermChar => StatusCode::SUCCESS_TERM_CHAR,
            Self::MaxCount => StatusCode::SUCCESS_MAX_CNT,
        }
    }

    /// Whether the message is complete, i.e. nothing is left to read.
    pub fn is_complete(&self) -> bool {
        !matches!(self, Self::MaxCount)
    }
}

/// The result of a single read: how many bytes arrived and why it stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReadOutcome {
    /// Number of bytes written into the buffer.
    pub count: usize,
    /// Why the read stopped.
    pub status: ReadStatus,
}

impl ReadOutcome {
    /// Create a read outcome.
    pub const fn new(count: usize, status: ReadStatus) -> Self {
        Self { count, status }
    }
}

/// Trait for actual device connections.
///
/// This is the low-level interface for I/O operations on a connected device.
/// Timeouts are applied by [`Session`], not by implementations.
#[async_trait]
pub trait DeviceConnection: Send + Sync {
    /// Write all of `data` to the device as one message.
    ///
    /// `end` asks the transport to mark the last byte with the END indicator
    /// (for USBTMC, the EOM bit). Transports without an END indicator ignore it.
    /// Returns the number of bytes written, which is `data.len()` on success.
    async fn write(&mut self, data: &[u8], end: bool) -> Result<usize>;

    /// Read until the end of the message, the termination character, or until
    /// `buffer` is full, whichever comes first.
    ///
    /// `term_char` is only passed when the session has the termination
    /// character enabled, which [`Session`] only allows when
    /// [`supports_term_char`](Self::supports_term_char) returns `true`.
    ///
    /// A read into an empty buffer returns immediately with
    /// [`ReadStatus::MaxCount`].
    async fn read(&mut self, buffer: &mut [u8], term_char: Option<u8>) -> Result<ReadOutcome>;

    /// Get a transport-specific attribute.
    ///
    /// The session handles its own attributes (timeout, termination
    /// character, ...) and those derived from the resource string; anything
    /// else is passed here. The default supports none.
    async fn get_attribute(&mut self, attr: ViAttr) -> Result<AttrValue> {
        Err(crate::attribute::not_supported(attr))
    }

    /// Tell the connection the session's I/O timeout before each read or
    /// write (`None` is infinite).
    ///
    /// Return `true` if the connection enforces the timeout itself (as
    /// VXI-11 and HiSLIP devices do, failing with `VI_ERROR_TMO`). The session
    /// then allows a grace period before cancelling the operation, so that
    /// the device's own timeout normally wins and the connection stays in
    /// step. The default returns `false`.
    fn set_io_timeout(&mut self, timeout: Option<Duration>) -> bool {
        let _ = timeout;
        false
    }

    /// Set a transport-specific attribute. The default supports none.
    async fn set_attribute(&mut self, attr: ViAttr, value: &AttrValue) -> Result<()> {
        let _ = value;
        Err(crate::attribute::not_supported(attr))
    }

    /// Whether [`ReadStatus::End`] from [`read`](Self::read) marks the end of
    /// a message sent by the device. A raw socket has no message boundaries
    /// and reports END whenever the data received so far runs out, so it
    /// returns `false`. Defaults to `true`.
    fn reports_message_end(&self) -> bool {
        true
    }

    /// Whether [`read`](Self::read) can stop on a termination character.
    /// Defaults to `false`.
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
        Err(Error::new(StatusCode::ERROR_NSUP_OPER).with_context("trigger not supported"))
    }

    /// Read the status byte (for IEEE 488.2 devices).
    async fn read_stb(&mut self) -> Result<u8> {
        Err(Error::new(StatusCode::ERROR_NSUP_OPER).with_context("read_stb not supported"))
    }
}
