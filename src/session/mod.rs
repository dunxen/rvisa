//! Session management for VISA resources.
//!
//! A session represents an open connection to a VISA resource.

use std::time::Duration;

use tokio::sync::Mutex;

use crate::attribute::Timeout;
use crate::error::{Error, Result};
use crate::interface::{DeviceConnection, SessionId};
use crate::resource::types::ResourceAddress;
use crate::types::StatusCode;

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

/// Run a future under the session's configured timeout, if any.
async fn with_timeout<F, T>(timeout_ms: u32, fut: F) -> Result<T>
where
    F: std::future::Future<Output = Result<T>>,
{
    match Timeout::from_millis(timeout_ms).as_duration() {
        // Infinite timeout: don't wrap.
        None => fut.await,
        Some(d) if d.is_zero() => {
            // Immediate — give the op a single poll, then time out.
            match tokio::time::timeout(Duration::from_millis(1), fut).await {
                Ok(r) => r,
                Err(_) => Err(Error::new(StatusCode::ERROR_TMO)
                    .with_context("I/O timed out (immediate)")),
            }
        }
        Some(d) => match tokio::time::timeout(d, fut).await {
            Ok(r) => r,
            Err(_) => Err(Error::new(StatusCode::ERROR_TMO)
                .with_context("I/O timed out")),
        },
    }
}

impl Session {
    /// Create a new session.
    #[cfg_attr(
        not(any(feature = "usb", feature = "tcpip")),
        allow(dead_code)
    )]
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

    async fn timeout_ms(&self) -> u32 {
        self.attributes.lock().await.timeout_ms
    }

    /// Write data to the device.
    pub async fn write(&self, data: &[u8]) -> Result<usize> {
        let timeout_ms = self.timeout_ms().await;
        with_timeout(timeout_ms, async {
            let mut conn = self.connection.lock().await;
            conn.write(data).await
        })
        .await
    }

    /// Read data from the device.
    pub async fn read(&self, buffer: &mut [u8]) -> Result<usize> {
        let (timeout_ms, term_char) = {
            let attrs = self.attributes.lock().await;
            (
                attrs.timeout_ms,
                attrs.term_char_enabled.then_some(attrs.term_char),
            )
        };
        with_timeout(timeout_ms, async {
            let mut conn = self.connection.lock().await;
            conn.read_with_term_char(buffer, term_char).await
        })
        .await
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
            Error::new(StatusCode::ERROR_IO)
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
        self.attributes.lock().await.timeout_ms = timeout_ms;
    }

    /// Set timeout using the typed `Timeout` enum.
    pub async fn set_timeout_value(&self, timeout: Timeout) {
        self.set_timeout(timeout.as_millis()).await;
    }

    /// Enable/disable the termination character and set its value.
    ///
    /// Returns an error if the caller tries to enable TermChar on a transport
    /// that doesn't support it (e.g. a USBTMC device whose GET_CAPABILITIES
    /// reported no TermChar support).
    pub async fn set_term_char(&self, term_char: u8, enabled: bool) -> Result<()> {
        if enabled {
            let conn = self.connection.lock().await;
            if !conn.supports_term_char() {
                return Err(Error::new(StatusCode::ERROR_NSUP_ATTR)
                    .with_context("device does not support termination character"));
            }
        }
        let mut attrs = self.attributes.lock().await;
        attrs.term_char = term_char;
        attrs.term_char_enabled = enabled;
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::time::Duration;

    use crate::interface::SessionId;
    use crate::resource::types::{ResourceAddress, ResourceClass, UsbAddress};

    struct BlockingConnection;

    #[async_trait]
    impl DeviceConnection for BlockingConnection {
        async fn write(&mut self, _data: &[u8]) -> Result<usize> {
            std::future::pending::<()>().await;
            unreachable!()
        }
        async fn read(&mut self, _buffer: &mut [u8]) -> Result<usize> {
            std::future::pending::<()>().await;
            unreachable!()
        }
        async fn close(&mut self) -> Result<()> {
            Ok(())
        }
    }

    fn make_session() -> Session {
        let addr = ResourceAddress::Usb(UsbAddress {
            board: 0,
            manufacturer_id: 0x1234,
            model_code: 0x5678,
            serial_number: "T".into(),
            interface_number: None,
            resource_class: ResourceClass::Instr,
        });
        Session::new(SessionId::new(1), addr, Box::new(BlockingConnection))
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn write_times_out() {
        let session = make_session();
        session.set_timeout(50).await;
        let start = tokio::time::Instant::now();
        let err = session.write(b"hello").await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_TMO);
        assert!(start.elapsed() >= Duration::from_millis(50));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn read_times_out() {
        let session = make_session();
        session.set_timeout(50).await;
        let mut buf = [0u8; 8];
        let err = session.read(&mut buf).await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_TMO);
    }

    #[tokio::test]
    async fn set_term_char_requires_support() {
        let session = make_session();
        let err = session.set_term_char(b'\n', true).await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_NSUP_ATTR);
        // Disabling is always allowed.
        session.set_term_char(b'\n', false).await.unwrap();
    }
}
