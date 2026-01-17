//! Session management for VISA resources.
//!
//! A session represents an open connection to a VISA resource.

use tokio::sync::Mutex;

use crate::error::Result;
use crate::interface::{DeviceConnection, SessionId};
use crate::resource::types::ResourceAddress;

/// Represents an open session to a VISA resource.
pub struct Session {
    /// Unique session identifier.
    id: SessionId,
    /// The parsed resource address.
    address: ResourceAddress,
    /// The underlying device connection.
    connection: Mutex<Box<dyn DeviceConnection>>,
    /// Session attributes.
    attributes: Mutex<SessionAttributes>,
}

/// Session configuration attributes.
#[derive(Debug, Clone)]
pub struct SessionAttributes {
    /// Read/write timeout in milliseconds.
    pub timeout_ms: u32,
    /// Send end indicator (for message-based protocols).
    pub send_end_enabled: bool,
    /// Termination character.
    pub term_char: u8,
    /// Whether termination character is enabled.
    pub term_char_enabled: bool,
}

impl Default for SessionAttributes {
    fn default() -> Self {
        Self {
            timeout_ms: 2000,
            send_end_enabled: true,
            term_char: b'\n',
            term_char_enabled: false,
        }
    }
}

impl Session {
    /// Create a new session.
    pub(crate) fn new(
        id: SessionId,
        address: ResourceAddress,
        connection: Box<dyn DeviceConnection>,
    ) -> Self {
        Self {
            id,
            address,
            connection: Mutex::new(connection),
            attributes: Mutex::new(SessionAttributes::default()),
        }
    }

    /// Get the session ID.
    pub fn id(&self) -> SessionId {
        self.id
    }

    /// Get the resource address.
    pub fn address(&self) -> &ResourceAddress {
        &self.address
    }

    /// Get the resource string.
    pub fn resource_string(&self) -> String {
        self.address.to_resource_string()
    }

    /// Write data to the device.
    pub async fn write(&self, data: &[u8]) -> Result<usize> {
        let mut conn = self.connection.lock().await;
        conn.write(data).await
    }

    /// Read data from the device.
    pub async fn read(&self, buffer: &mut [u8]) -> Result<usize> {
        let mut conn = self.connection.lock().await;
        conn.read(buffer).await
    }

    /// Write a string with newline (convenience method).
    pub async fn write_string(&self, s: &str) -> Result<usize> {
        let attrs = self.attributes.lock().await;
        let data = if attrs.send_end_enabled {
            format!("{}\n", s)
        } else {
            s.to_string()
        };
        drop(attrs);
        self.write(data.as_bytes()).await
    }

    /// Read a string response (convenience method).
    pub async fn read_string(&self) -> Result<String> {
        let mut buffer = vec![0u8; 4096];
        let n = self.read(&mut buffer).await?;
        buffer.truncate(n);
        String::from_utf8(buffer).map_err(|e| {
            crate::error::Error::new(crate::types::StatusCode::ERROR_IO)
                .with_context("invalid UTF-8 in response")
                .with_source(e)
        })
    }

    /// Read raw bytes response (for binary data like waveforms).
    pub async fn read_bytes(&self, max_len: usize) -> Result<Vec<u8>> {
        let mut buffer = vec![0u8; max_len];
        let n = self.read(&mut buffer).await?;
        buffer.truncate(n);
        Ok(buffer)
    }

    /// Query: write then read (convenience method).
    pub async fn query(&self, command: &str) -> Result<String> {
        self.write_string(command).await?;
        self.read_string().await
    }

    /// Query returning raw bytes (for binary data like waveforms).
    pub async fn query_bytes(&self, command: &str, max_len: usize) -> Result<Vec<u8>> {
        self.write_string(command).await?;
        self.read_bytes(max_len).await
    }

    /// Get session attributes.
    pub async fn attributes(&self) -> SessionAttributes {
        self.attributes.lock().await.clone()
    }

    /// Set timeout in milliseconds.
    pub async fn set_timeout(&self, timeout_ms: u32) {
        let mut attrs = self.attributes.lock().await;
        attrs.timeout_ms = timeout_ms;
    }

    /// Set termination character.
    pub async fn set_term_char(&self, term_char: u8, enabled: bool) {
        let mut attrs = self.attributes.lock().await;
        attrs.term_char = term_char;
        attrs.term_char_enabled = enabled;
    }

    /// Close the session.
    pub async fn close(&self) -> Result<()> {
        let mut conn = self.connection.lock().await;
        conn.close().await
    }

    /// Clear the device (device-specific).
    pub async fn clear(&self) -> Result<()> {
        let mut conn = self.connection.lock().await;
        conn.clear().await
    }

    /// Trigger the device (device-specific).
    pub async fn trigger(&self) -> Result<()> {
        let mut conn = self.connection.lock().await;
        conn.trigger().await
    }

    /// Read status byte (for IEEE 488.2 devices).
    pub async fn read_stb(&self) -> Result<u8> {
        let mut conn = self.connection.lock().await;
        conn.read_stb().await
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.id)
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}
