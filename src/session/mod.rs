//! Session management for VISA resources.
//!
//! A session represents an open connection to a VISA resource.
//!
//! # Reads
//!
//! A single [`Session::read`] behaves like VISA's `viRead`: it stops at the end
//! of the message (END), at the termination character if one is enabled, or
//! when the buffer is full, and says which in the returned [`ReadOutcome`].
//!
//! The convenience methods ([`read_bytes`](Session::read_bytes),
//! [`read_string`](Session::read_string), [`query`](Session::query), ...)
//! always read a *whole* response, however long, so a large response can't be
//! cut short and leave its tail behind to be mistaken for the next answer.
//!
//! # Concurrency
//!
//! A `Session` can be shared between tasks (for example as `Arc<Session>`).
//! Each method holds the connection for its whole duration, so the write and
//! the read of a [`query`](Session::query) can't interleave with another
//! task's.

mod lock;

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;

use crate::attribute::{self, AttrValue, Timeout, attrs};
use crate::error::{Error, Result};
use crate::ieee488::{self, BlockHeader};
use crate::interface::{DeviceConnection, ReadOutcome, SessionId};
use crate::resource::types::ResourceAddress;
use crate::types::{StatusCode, ViAttr};

pub(crate) use lock::LockTable;

/// Size of each read when collecting a whole response. No larger than the
/// USBTMC transfer size, so one read is one transfer (see `Io::read_block`).
pub(crate) const READ_CHUNK: usize = 64 * 1024;

/// Represents an open session to a VISA resource.
///
/// A session stays open until [`close`](Session::close) is called or the
/// last reference to it is dropped; either releases the device.
pub struct Session {
    /// Unique session identifier.
    id: SessionId,
    /// The parsed resource address.
    address: ResourceAddress,
    /// Canonical resource string, the key for locks.
    resource: String,
    /// The underlying device connection; `None` once closed.
    connection: Mutex<Option<Box<dyn DeviceConnection>>>,
    /// Session attributes.
    attributes: Mutex<SessionAttributes>,
    /// Exclusive locks, shared with the other sessions of the same
    /// resource manager.
    locks: Arc<LockTable>,
}

/// Session configuration attributes.
#[derive(Debug, Clone)]
pub struct SessionAttributes {
    /// I/O timeout in milliseconds, applied to each transfer
    /// (`VI_ATTR_TMO_VALUE`).
    pub timeout_ms: u32,
    /// Mark the last byte of each write with the END indicator
    /// (`VI_ATTR_SEND_END_EN`). For USBTMC this is the EOM bit.
    pub send_end_enabled: bool,
    /// Termination character (`VI_ATTR_TERMCHAR`).
    pub term_char: u8,
    /// Whether reads stop at the termination character (`VI_ATTR_TERMCHAR_EN`).
    pub term_char_enabled: bool,
    /// Appended to the command by [`Session::write_string`] and the `query*`
    /// methods. Defaults to `"\n"`.
    pub write_termination: String,
}

impl Default for SessionAttributes {
    fn default() -> Self {
        Self {
            timeout_ms: 2000,
            send_end_enabled: true,
            term_char: b'\n',
            term_char_enabled: false,
            write_termination: "\n".to_string(),
        }
    }
}

impl SessionAttributes {
    fn term_char(&self) -> Option<u8> {
        self.term_char_enabled.then_some(self.term_char)
    }
}

/// Extra time given to connections that enforce the I/O timeout themselves,
/// so the device's timeout fires first.
const DEVICE_TIMEOUT_GRACE: Duration = Duration::from_secs(1);

/// Run a future under a timeout, if any.
async fn with_timeout<F, T>(limit: Option<Duration>, fut: F) -> Result<T>
where
    F: std::future::Future<Output = Result<T>>,
{
    match limit {
        // Infinite timeout: don't wrap.
        None => fut.await,
        Some(d) if d.is_zero() => {
            // Immediate — give the op a single poll, then time out.
            match tokio::time::timeout(Duration::from_millis(1), fut).await {
                Ok(r) => r,
                Err(_) => {
                    Err(Error::new(StatusCode::ERROR_TMO).with_context("I/O timed out (immediate)"))
                }
            }
        }
        Some(d) => match tokio::time::timeout(d, fut).await {
            Ok(r) => r,
            Err(_) => Err(Error::new(StatusCode::ERROR_TMO).with_context("I/O timed out")),
        },
    }
}

/// The I/O steps behind the public methods. They run with the connection
/// already locked, so that a method can combine several of them atomically.
struct Io<'a> {
    conn: &'a mut dyn DeviceConnection,
    attrs: &'a SessionAttributes,
}

impl Io<'_> {
    /// Pass the session timeout to the connection and return the limit to
    /// apply on this side.
    fn timeout(&mut self) -> Option<Duration> {
        let timeout = Timeout::from_millis(self.attrs.timeout_ms).as_duration();
        if self.conn.set_io_timeout(timeout) {
            timeout.map(|d| d + DEVICE_TIMEOUT_GRACE)
        } else {
            timeout
        }
    }

    async fn write(&mut self, data: &[u8]) -> Result<usize> {
        let end = self.attrs.send_end_enabled;
        let limit = self.timeout();
        with_timeout(limit, self.conn.write(data, end)).await
    }

    async fn write_command(&mut self, command: &str) -> Result<usize> {
        let terminated = format!("{command}{}", self.attrs.write_termination);
        self.write(terminated.as_bytes()).await
    }

    async fn read(&mut self, buf: &mut [u8], term_char: Option<u8>) -> Result<ReadOutcome> {
        let limit = self.timeout();
        with_timeout(limit, self.conn.read(buf, term_char)).await
    }

    /// Read until END or the termination character, however long that takes.
    async fn read_message(&mut self, term_char: Option<u8>) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let start = out.len();
            out.resize(start + READ_CHUNK, 0);
            let outcome = self.read(&mut out[start..], term_char).await?;
            out.truncate(start + outcome.count);
            if outcome.status.is_complete() {
                return Ok(out);
            }
        }
    }

    /// Read up to `max` bytes onto the end of `buf`.
    async fn read_into(&mut self, buf: &mut Vec<u8>, max: usize) -> Result<BlockRead> {
        let start = buf.len();
        buf.resize(start + max, 0);
        let outcome = self.read(&mut buf[start..], None).await?;
        buf.truncate(start + outcome.count);
        let complete = outcome.status.is_complete();
        Ok(BlockRead {
            complete,
            ended: complete && outcome.count < max && self.conn.reports_message_end(),
        })
    }

    /// Read an IEEE 488.2 arbitrary block and return its data.
    ///
    /// The termination character is ignored inside the block, since binary
    /// data can contain any byte. Whatever follows a definite-length block
    /// (normally the response terminator) is read and discarded.
    ///
    /// The first read asks for a whole chunk, so the header never needs a
    /// small transfer of its own. END on a read that filled its whole buffer
    /// doesn't end a definite-length block: some USBTMC devices (OWON VDS6000
    /// series) set EOM on every DEV_DEP_MSG_IN transfer, even when the
    /// request's TransferSize cut the message short and the rest is still
    /// queued. USBTMC 1.0 only allows EOM on the transfer holding the
    /// message's last byte, and a device that ends a message early sends a
    /// short transfer, which still ends the block with an error.
    ///
    /// Each read asks for at most [`READ_CHUNK`] bytes, the same as the
    /// largest USBTMC transfer, so that one read is one transfer.
    ///
    /// On a connection whose END doesn't mark the end of a message (a raw
    /// socket), only the block length says where the data ends, and the
    /// response is over once the termination character has followed it.
    async fn read_block(&mut self) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        let mut last = self.read_into(&mut buf, READ_CHUNK).await?;

        let (header_len, data_len) = loop {
            match ieee488::parse_block_header(&buf)? {
                BlockHeader::Incomplete { .. } => {
                    if last.ended {
                        return Err(block_error("response ended inside the block header"));
                    }
                    last = self.read_into(&mut buf, READ_CHUNK).await?;
                }
                BlockHeader::Definite {
                    header_len,
                    data_len,
                } => break (header_len, data_len),
                BlockHeader::Indefinite => {
                    buf.drain(..BlockHeader::INDEFINITE_HEADER_LEN);
                    if !last.complete {
                        buf.extend(self.read_message(None).await?);
                    }
                    if buf.last() == Some(&b'\n') {
                        buf.pop();
                    }
                    return Ok(buf);
                }
            }
        };

        let mut data = buf.split_off(header_len);
        while data.len() < data_len {
            if last.ended {
                return Err(block_error(format!(
                    "response ended after {} of {data_len} block bytes",
                    data.len()
                )));
            }
            let want = (data_len - data.len()).min(READ_CHUNK);
            last = self.read_into(&mut data, want).await?;
        }
        let trailing = data.split_off(data_len);

        // Consume the rest of the response (the terminator) so the next read
        // starts at the next response.
        let finished = if self.conn.reports_message_end() {
            last.complete
        } else {
            trailing.contains(&self.attrs.term_char)
        };
        if !finished {
            let term_char = Some(self.attrs.term_char);
            let mut scratch = [0u8; 64];
            while !self
                .read(&mut scratch, term_char)
                .await?
                .status
                .is_complete()
            {}
        }

        Ok(data)
    }
}

/// How a read inside an arbitrary block finished.
struct BlockRead {
    /// The read reported END (or the termination character).
    complete: bool,
    /// END arrived on a short read from a connection that reports message
    /// ends: the response is over.
    ended: bool,
}

fn block_error(msg: impl std::fmt::Display) -> Error {
    Error::new(StatusCode::ERROR_IO).with_context(format!("invalid IEEE 488.2 block: {msg}"))
}

fn into_string(bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes).map_err(|e| {
        Error::new(StatusCode::ERROR_IO)
            .with_context("invalid UTF-8 in response")
            .with_source(e)
    })
}

fn closed() -> Error {
    Error::new(StatusCode::ERROR_INV_OBJECT).with_context("the session is closed")
}

impl Session {
    /// Create a new session with default attributes.
    #[cfg_attr(
        not(any(feature = "usb", feature = "tcpip", test)),
        expect(dead_code, reason = "used by the USB and TCP/IP interfaces")
    )]
    pub(crate) fn new(
        id: SessionId,
        address: ResourceAddress,
        connection: Box<dyn DeviceConnection>,
    ) -> Self {
        Self::with_attributes(id, address, connection, SessionAttributes::default())
    }

    /// Create a new session with the given initial attributes.
    pub(crate) fn with_attributes(
        id: SessionId,
        address: ResourceAddress,
        connection: Box<dyn DeviceConnection>,
        attributes: SessionAttributes,
    ) -> Self {
        tracing::debug!(session = id.raw(), resource = %address, "session opened");
        Self {
            id,
            resource: address.to_resource_string().to_ascii_uppercase(),
            address,
            connection: Mutex::new(Some(connection)),
            attributes: Mutex::new(attributes),
            locks: Arc::default(),
        }
    }

    /// Share a resource manager's lock table.
    pub(crate) fn set_lock_table(&mut self, locks: Arc<LockTable>) {
        self.locks = locks;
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

    /// Whether the session has been closed.
    pub async fn is_closed(&self) -> bool {
        self.connection.lock().await.is_none()
    }

    /// Run `f` with the connection locked and a snapshot of the attributes.
    async fn with_io<T>(&self, f: impl AsyncFnOnce(&mut Io<'_>) -> Result<T>) -> Result<T> {
        let attrs = self.attributes.lock().await.clone();
        let mut conn = self.connection.lock().await;
        let conn = conn.as_mut().ok_or_else(closed)?;
        self.locks.check(&self.resource, self.id)?;
        let mut io = Io {
            conn: &mut **conn,
            attrs: &attrs,
        };
        f(&mut io).await
    }

    /// Run `f` on the connection, for operations other than reads and writes.
    async fn with_connection<T>(
        &self,
        f: impl AsyncFnOnce(&mut dyn DeviceConnection) -> Result<T>,
    ) -> Result<T> {
        let mut conn = self.connection.lock().await;
        let conn = conn.as_mut().ok_or_else(closed)?;
        self.locks.check(&self.resource, self.id)?;
        f(&mut **conn).await
    }

    /// Write raw bytes to the device as one message (`viWrite`).
    ///
    /// Nothing is appended. The last byte carries END if
    /// [`send_end_enabled`](SessionAttributes::send_end_enabled) is set.
    pub async fn write(&self, data: &[u8]) -> Result<usize> {
        let result = self.with_io(async |io| io.write(data).await).await;
        tracing::trace!(
            session = self.id.raw(),
            len = data.len(),
            ok = result.is_ok(),
            "write"
        );
        result
    }

    /// Write a command, followed by the
    /// [write termination](SessionAttributes::write_termination).
    pub async fn write_string(&self, command: &str) -> Result<usize> {
        tracing::trace!(session = self.id.raw(), command, "write_string");
        self.with_io(async |io| io.write_command(command).await)
            .await
    }

    /// Read once into `buffer` (`viRead`).
    ///
    /// Stops at END, at the termination character (if enabled) or when
    /// `buffer` is full. If [`ReadOutcome::status`] is
    /// [`MaxCount`](crate::interface::ReadStatus::MaxCount), the rest of the
    /// response is still waiting: read again to get it.
    pub async fn read(&self, buffer: &mut [u8]) -> Result<ReadOutcome> {
        let result = self
            .with_io(async |io| {
                let term_char = io.attrs.term_char();
                io.read(buffer, term_char).await
            })
            .await;
        tracing::trace!(session = self.id.raw(), outcome = ?result.as_ref().ok(), "read");
        result
    }

    /// Read a whole response as raw bytes.
    ///
    /// Reads until END or the termination character (if enabled), however
    /// long the response is.
    pub async fn read_bytes(&self) -> Result<Vec<u8>> {
        self.with_io(async |io| {
            let term_char = io.attrs.term_char();
            io.read_message(term_char).await
        })
        .await
    }

    /// Read a whole response as a string. The terminator is kept.
    pub async fn read_string(&self) -> Result<String> {
        into_string(self.read_bytes().await?)
    }

    /// Read an IEEE 488.2 arbitrary block response (`#<n><len><data>` or
    /// `#0<data>`) and return its data.
    ///
    /// The termination character is ignored inside the block, so binary data
    /// can contain any byte value. See [`ieee488`].
    pub async fn read_block(&self) -> Result<Vec<u8>> {
        self.with_io(async |io| io.read_block().await).await
    }

    /// Send a command and read the whole response as a string.
    ///
    /// The write and the read happen as one operation: no other task using
    /// this session can get in between.
    pub async fn query(&self, command: &str) -> Result<String> {
        into_string(self.query_bytes(command).await?)
    }

    /// Send a command and read the whole response as raw bytes.
    pub async fn query_bytes(&self, command: &str) -> Result<Vec<u8>> {
        let result = self
            .with_io(async |io| {
                io.write_command(command).await?;
                let term_char = io.attrs.term_char();
                io.read_message(term_char).await
            })
            .await;
        tracing::trace!(
            session = self.id.raw(),
            command,
            response_len = result.as_ref().map(Vec::len).ok(),
            "query"
        );
        result
    }

    /// Send a command and read an IEEE 488.2 arbitrary block response, such
    /// as waveform data or a screenshot.
    ///
    /// ```rust,no_run
    /// # async fn example(scope: &rvisa::Session) -> rvisa::Result<()> {
    /// let samples: Vec<u8> = scope.query_block(":WAVeform:DATA?").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn query_block(&self, command: &str) -> Result<Vec<u8>> {
        self.with_io(async |io| {
            io.write_command(command).await?;
            io.read_block().await
        })
        .await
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

    /// Enable or disable the END indicator on writes.
    pub async fn set_send_end(&self, enabled: bool) {
        self.attributes.lock().await.send_end_enabled = enabled;
    }

    /// Set what [`write_string`](Self::write_string) and the `query*` methods
    /// append to each command. Use `""` to append nothing.
    pub async fn set_write_termination(&self, termination: &str) {
        self.attributes.lock().await.write_termination = termination.to_string();
    }

    /// Enable/disable the termination character and set its value.
    ///
    /// Returns an error if the caller tries to enable TermChar on a transport
    /// that doesn't support it (e.g. a USBTMC device whose GET_CAPABILITIES
    /// reported no TermChar support).
    pub async fn set_term_char(&self, term_char: u8, enabled: bool) -> Result<()> {
        if enabled {
            let conn = self.connection.lock().await;
            let conn = conn.as_ref().ok_or_else(closed)?;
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

    /// Read an attribute (`viGetAttribute`).
    ///
    /// ```rust,no_run
    /// # async fn example(instr: &rvisa::Session) -> rvisa::Result<()> {
    /// use rvisa::attribute::attrs;
    ///
    /// let timeout = instr.get_attribute(attrs::TMO_VALUE).await?;
    /// let serial = instr.get_attribute(attrs::USB_SERIAL_NUM).await?;
    /// println!("timeout {timeout} ms, serial number {serial}");
    /// # Ok(())
    /// # }
    /// ```
    pub async fn get_attribute(&self, attr: ViAttr) -> Result<AttrValue> {
        {
            let a = self.attributes.lock().await;
            match attr {
                attrs::TMO_VALUE => return Ok(AttrValue::U32(a.timeout_ms)),
                attrs::SEND_END_EN => return Ok(AttrValue::Bool(a.send_end_enabled)),
                attrs::TERMCHAR => return Ok(AttrValue::U8(a.term_char)),
                attrs::TERMCHAR_EN => return Ok(AttrValue::Bool(a.term_char_enabled)),
                _ => {}
            }
        }
        if attr == attrs::RSRC_LOCK_STATE {
            let locked = self.locks.holder(&self.resource) == Some(self.id);
            return Ok(AttrValue::U32(u32::from(locked)));
        }
        if let Some(value) = self.address_attribute(attr) {
            return Ok(value);
        }

        let mut conn = self.connection.lock().await;
        let conn = conn.as_mut().ok_or_else(closed)?;
        conn.get_attribute(attr).await
    }

    /// Attributes that come from the resource string.
    fn address_attribute(&self, attr: ViAttr) -> Option<AttrValue> {
        use crate::resource::types::ResourceAddress as A;
        let a = &self.address;
        let value = match (attr, a) {
            (attrs::RSRC_NAME, _) => AttrValue::String(self.resource_string()),
            (attrs::RSRC_CLASS, _) => AttrValue::String(a.resource_class().as_str().into()),
            (attrs::INTF_TYPE, _) => AttrValue::U16(a.interface_type().visa_code()),
            (attrs::INTF_NUM, _) => AttrValue::U16(a.board()),
            (attrs::INTF_INST_NAME, _) => {
                AttrValue::String(format!("{}{}", a.interface_type().prefix(), a.board()))
            }
            (attrs::MANF_ID, A::Usb(u)) => AttrValue::U16(u.manufacturer_id),
            (attrs::MODEL_CODE, A::Usb(u)) => AttrValue::U16(u.model_code),
            (attrs::USB_SERIAL_NUM, A::Usb(u)) => AttrValue::String(u.serial_number.clone()),
            (attrs::TCPIP_ADDR, A::TcpIp(t)) => AttrValue::String(t.host.clone()),
            (attrs::TCPIP_PORT, A::TcpIp(t)) => AttrValue::U16(t.port?),
            (attrs::TCPIP_DEVICE_NAME, A::TcpIp(t)) => {
                AttrValue::String(t.lan_device_name.clone()?)
            }
            (attrs::GPIB_PRIMARY_ADDR, A::Gpib(g)) => AttrValue::U16(g.primary_address.into()),
            (attrs::GPIB_SECONDARY_ADDR, A::Gpib(g)) => {
                AttrValue::U16(g.secondary_address.map_or(0xFFFF, u16::from))
            }
            _ => return None,
        };
        Some(value)
    }

    /// Write an attribute (`viSetAttribute`).
    ///
    /// ```rust,no_run
    /// # async fn example(instr: &rvisa::Session) -> rvisa::Result<()> {
    /// use rvisa::attribute::attrs;
    ///
    /// instr.set_attribute(attrs::TMO_VALUE, 5000u32).await?;
    /// instr.set_attribute(attrs::TERMCHAR_EN, true).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn set_attribute(&self, attr: ViAttr, value: impl Into<AttrValue>) -> Result<()> {
        let value = value.into();
        tracing::debug!(session = self.id.raw(), ?attr, %value, "set attribute");
        match attr {
            attrs::TMO_VALUE => {
                self.set_timeout(value.as_u32(attr)?).await;
                Ok(())
            }
            attrs::SEND_END_EN => {
                self.set_send_end(value.as_bool(attr)?).await;
                Ok(())
            }
            attrs::TERMCHAR => {
                self.attributes.lock().await.term_char = value.as_u8(attr)?;
                Ok(())
            }
            attrs::TERMCHAR_EN => {
                let term_char = self.attributes.lock().await.term_char;
                self.set_term_char(term_char, value.as_bool(attr)?).await
            }
            attrs::RSRC_LOCK_STATE => Err(attribute::read_only(attr)),
            _ if self.address_attribute(attr).is_some() => Err(attribute::read_only(attr)),
            _ => {
                let mut conn = self.connection.lock().await;
                let conn = conn.as_mut().ok_or_else(closed)?;
                conn.set_attribute(attr, &value).await
            }
        }
    }

    /// Take an exclusive lock on the resource (`viLock` with
    /// `VI_EXCLUSIVE_LOCK`).
    ///
    /// While locked, I/O through other sessions of the same resource manager
    /// fails with `VI_ERROR_RSRC_LOCKED`. Locking fails the same way if
    /// another session holds the lock. Locks don't extend to other processes.
    pub fn lock_exclusive(&self) -> Result<()> {
        self.locks.acquire(&self.resource, self.id)
    }

    /// Release this session's exclusive lock (`viUnlock`).
    pub fn unlock(&self) -> Result<()> {
        self.locks.release(&self.resource, self.id)
    }

    /// Close the session (`viClose`) and release the device.
    ///
    /// Further operations fail with `VI_ERROR_INV_OBJECT`. Closing a closed
    /// session does nothing.
    pub async fn close(&self) -> Result<()> {
        let conn = self.connection.lock().await.take();
        self.locks.release_if_held(&self.resource, self.id);
        match conn {
            Some(mut conn) => {
                tracing::debug!(session = self.id.raw(), "session closed");
                conn.close().await
            }
            None => Ok(()),
        }
    }

    /// Clear the device (`viClear`).
    pub async fn clear(&self) -> Result<()> {
        tracing::debug!(session = self.id.raw(), "clear");
        self.with_connection(async |conn| conn.clear().await).await
    }

    /// Trigger the device (`viAssertTrigger`).
    pub async fn trigger(&self) -> Result<()> {
        self.with_connection(async |conn| conn.trigger().await)
            .await
    }

    /// Read status byte (`viReadSTB`, for IEEE 488.2 devices).
    pub async fn read_stb(&self) -> Result<u8> {
        self.with_connection(async |conn| conn.read_stb().await)
            .await
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // The connection itself is closed by dropping it.
        self.locks.release_if_held(&self.resource, self.id);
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
    use std::sync::Arc;
    use std::time::Duration;

    use crate::interface::mock::{MockDevice, MockHandle};
    use crate::interface::{ReadStatus, SessionId};
    use crate::resource::types::{ResourceAddress, ResourceClass, UsbAddress};

    fn address() -> ResourceAddress {
        ResourceAddress::Usb(UsbAddress {
            board: 0,
            manufacturer_id: 0x1234,
            model_code: 0x5678,
            serial_number: "T".into(),
            interface_number: None,
            resource_class: ResourceClass::Instr,
        })
    }

    fn session(dev: MockDevice) -> Session {
        Session::new(SessionId::new(1), address(), Box::new(dev))
    }

    fn mock() -> (Session, MockHandle) {
        let (dev, state) = MockDevice::new();
        (session(dev), state)
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn read_times_out() {
        let (session, _) = mock();
        session.set_timeout(50).await;
        let start = tokio::time::Instant::now();
        let err = session.read_bytes().await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_TMO);
        assert!(start.elapsed() >= Duration::from_millis(50));

        let mut buf = [0u8; 8];
        let err = session.read(&mut buf).await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_TMO);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn write_times_out() {
        struct Stuck;
        #[async_trait::async_trait]
        impl DeviceConnection for Stuck {
            async fn write(&mut self, _: &[u8], _: bool) -> Result<usize> {
                std::future::pending().await
            }
            async fn read(&mut self, _: &mut [u8], _: Option<u8>) -> Result<ReadOutcome> {
                std::future::pending().await
            }
            async fn close(&mut self) -> Result<()> {
                Ok(())
            }
        }
        let session = Session::new(SessionId::new(1), address(), Box::new(Stuck));
        session.set_timeout(50).await;
        let err = session.write(b"hello").await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_TMO);
        // A stuck write also bounds a query.
        let err = session.query("*IDN?").await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_TMO);
    }

    #[tokio::test]
    async fn set_term_char_requires_support() {
        let (session, state) = mock();
        state.lock().supports_term_char = false;
        let err = session.set_term_char(b'\n', true).await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_NSUP_ATTR);
        // Disabling is always allowed.
        session.set_term_char(b'\n', false).await.unwrap();
    }

    #[tokio::test]
    async fn write_string_appends_termination_and_end() {
        let (session, state) = mock();
        session.write_string("*RST").await.unwrap();
        session.set_write_termination("\r\n").await;
        session.write_string("*CLS").await.unwrap();
        session.set_send_end(false).await;
        session.write(b"raw").await.unwrap();

        let writes = state.lock().writes.clone();
        assert_eq!(
            writes,
            vec![
                (b"*RST\n".to_vec(), true),
                (b"*CLS\r\n".to_vec(), true),
                (b"raw".to_vec(), false),
            ]
        );
    }

    #[tokio::test]
    async fn send_end_does_not_change_the_payload() {
        // Previously, disabling send END also dropped the newline.
        let (session, state) = mock();
        session.set_send_end(false).await;
        session.write_string("*RST").await.unwrap();
        assert_eq!(state.lock().writes[0], (b"*RST\n".to_vec(), false));
    }

    #[tokio::test]
    async fn long_responses_are_read_whole() {
        // Longer than the old 4096-byte limit and than one read chunk.
        let body: String = (0..200_000)
            .map(|i| (b'a' + (i % 26) as u8) as char)
            .collect();
        let response = format!("{body}\n");
        let (dev, state) = MockDevice::responding({
            let response = response.clone();
            move |cmd| {
                if cmd == b"BIG?\n" {
                    response.clone().into_bytes()
                } else {
                    b"SMALL\n".to_vec()
                }
            }
        });
        let session = session(dev);

        assert_eq!(session.query("BIG?").await.unwrap(), response);
        // Nothing was left behind to be mistaken for the next answer.
        assert_eq!(session.query("SMALL?").await.unwrap(), "SMALL\n");
        assert!(state.lock().output.is_empty());
    }

    #[tokio::test]
    async fn read_reports_why_it_stopped() {
        let (session, state) = mock();
        state.lock().push(b"0123456789".to_vec());

        let mut buf = [0u8; 4];
        let first = session.read(&mut buf).await.unwrap();
        assert_eq!(first, ReadOutcome::new(4, ReadStatus::MaxCount));
        assert_eq!(first.status.status_code(), StatusCode::SUCCESS_MAX_CNT);
        assert_eq!(&buf, b"0123");

        let mut buf = [0u8; 16];
        let rest = session.read(&mut buf).await.unwrap();
        assert_eq!(rest, ReadOutcome::new(6, ReadStatus::End));
        assert_eq!(rest.status.status_code(), StatusCode::SUCCESS);
        assert_eq!(&buf[..6], b"456789");
    }

    #[tokio::test]
    async fn reads_stop_at_term_char_when_enabled() {
        let (session, state) = mock();
        state.lock().push(b"1,2\n3,4\n".to_vec());
        session.set_term_char(b'\n', true).await.unwrap();

        let mut buf = [0u8; 16];
        let outcome = session.read(&mut buf).await.unwrap();
        assert_eq!(outcome, ReadOutcome::new(4, ReadStatus::TermChar));
        assert_eq!(outcome.status.status_code(), StatusCode::SUCCESS_TERM_CHAR);
        assert_eq!(session.read_string().await.unwrap(), "3,4\n");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_queries_get_their_own_answers() {
        // The mock, like a real instrument, throws away unread output when a
        // new command arrives, so an interleaved write would steal a response.
        let (dev, _) = MockDevice::responding(|cmd| {
            let mut answer = b"ANS:".to_vec();
            answer.extend_from_slice(cmd);
            answer
        });
        let session = Arc::new(session(dev));

        let tasks: Vec<_> = (0..16)
            .map(|i| {
                let session = session.clone();
                tokio::spawn(async move {
                    for j in 0..20 {
                        let cmd = format!("Q{i}:{j}");
                        let answer = session.query(&cmd).await.unwrap();
                        assert_eq!(answer, format!("ANS:{cmd}\n"));
                    }
                })
            })
            .collect();
        for task in tasks {
            task.await.unwrap();
        }
    }

    fn block_device() -> (Session, MockHandle) {
        let mut payload: Vec<u8> = (0..=255u8).cycle().take(100_000).collect();
        // Plenty of newlines inside the binary data.
        payload[10] = b'\n';
        let (dev, state) = MockDevice::responding(move |cmd| match cmd {
            b"DEF?\n" => {
                let mut msg = format!("#6{:06}", payload.len()).into_bytes();
                msg.extend_from_slice(&payload);
                msg.push(b'\n');
                msg
            }
            b"SMALL?\n" => b"#15he\nlo\n".to_vec(),
            b"NOTERM?\n" => b"#13abc".to_vec(),
            b"EMPTY?\n" => b"#10\n".to_vec(),
            b"INDEF?\n" => b"#0x\ny\n".to_vec(),
            b"SHORT?\n" => b"#19abc\n".to_vec(),
            b"NOTBLOCK?\n" => b"1.234\n".to_vec(),
            _ => b"OK\n".to_vec(),
        });
        (session(dev), state)
    }

    #[tokio::test]
    async fn query_block_reads_binary_data() {
        let (session, _) = block_device();
        // Even with the termination character enabled, the block is read whole.
        session.set_term_char(b'\n', true).await.unwrap();

        let data = session.query_block("DEF?").await.unwrap();
        assert_eq!(data.len(), 100_000);
        assert_eq!(data[10], b'\n');
        assert_eq!(data[11], 11);
        assert_eq!(session.query("NEXT?").await.unwrap(), "OK\n");

        assert_eq!(session.query_block("SMALL?").await.unwrap(), b"he\nlo");
        assert_eq!(session.query_block("NOTERM?").await.unwrap(), b"abc");
        assert_eq!(session.query_block("EMPTY?").await.unwrap(), b"");
        assert_eq!(session.query_block("INDEF?").await.unwrap(), b"x\ny");
        assert_eq!(session.query("NEXT?").await.unwrap(), "OK\n");
    }

    #[tokio::test]
    async fn read_block_rejects_bad_blocks() {
        let (session, _) = block_device();
        for cmd in ["SHORT?", "NOTBLOCK?"] {
            let err = session.query_block(cmd).await.unwrap_err();
            assert_eq!(err.code(), StatusCode::ERROR_IO, "{cmd}");
        }
    }

    #[tokio::test]
    async fn read_block_after_separate_write() {
        let (session, _) = block_device();
        session.write_string("SMALL?").await.unwrap();
        assert_eq!(session.read_block().await.unwrap(), b"he\nlo");
    }

    fn tcp_session(dev: MockDevice, id: u32, locks: &Arc<LockTable>) -> Session {
        let address: ResourceAddress = "TCPIP0::10.0.0.5::5025::SOCKET".parse().unwrap();
        let mut s = Session::new(SessionId::new(id), address, Box::new(dev));
        s.set_lock_table(locks.clone());
        s
    }

    #[tokio::test]
    async fn session_attributes_round_trip() {
        let (session, _) = mock();
        session
            .set_attribute(attrs::TMO_VALUE, 1234u32)
            .await
            .unwrap();
        assert_eq!(
            session.get_attribute(attrs::TMO_VALUE).await.unwrap(),
            AttrValue::U32(1234)
        );
        assert_eq!(session.attributes().await.timeout_ms, 1234);

        session.set_attribute(attrs::TERMCHAR, b'\r').await.unwrap();
        session
            .set_attribute(attrs::TERMCHAR_EN, true)
            .await
            .unwrap();
        let a = session.attributes().await;
        assert_eq!((a.term_char, a.term_char_enabled), (b'\r', true));

        session
            .set_attribute(attrs::SEND_END_EN, false)
            .await
            .unwrap();
        assert_eq!(
            session.get_attribute(attrs::SEND_END_EN).await.unwrap(),
            AttrValue::Bool(false)
        );

        // Wrong value types are rejected and change nothing.
        let err = session
            .set_attribute(attrs::TMO_VALUE, true)
            .await
            .unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_NSUP_ATTR_STATE);
        assert_eq!(session.attributes().await.timeout_ms, 1234);
    }

    #[tokio::test]
    async fn address_attributes_are_read_only() {
        let (session, _) = mock();
        let get = async |attr| session.get_attribute(attr).await.unwrap();
        assert_eq!(get(attrs::MANF_ID).await, AttrValue::U16(0x1234));
        assert_eq!(get(attrs::MODEL_CODE).await, AttrValue::U16(0x5678));
        assert_eq!(
            get(attrs::USB_SERIAL_NUM).await,
            AttrValue::String("T".into())
        );
        assert_eq!(get(attrs::INTF_TYPE).await, AttrValue::U16(7));
        assert_eq!(get(attrs::INTF_NUM).await, AttrValue::U16(0));
        assert_eq!(
            get(attrs::RSRC_CLASS).await,
            AttrValue::String("INSTR".into())
        );
        assert_eq!(
            get(attrs::RSRC_NAME).await,
            AttrValue::String("USB0::0x1234::0x5678::T::INSTR".into())
        );

        let err = session
            .set_attribute(attrs::MANF_ID, 1u16)
            .await
            .unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_ATTR_READONLY);
        // TCP attributes don't apply to a USB session.
        let err = session.get_attribute(attrs::TCPIP_PORT).await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_NSUP_ATTR);
    }

    #[tokio::test]
    async fn tcp_address_attributes() {
        let (dev, _) = MockDevice::new();
        let session = tcp_session(dev, 1, &Arc::default());
        let get = async |attr| session.get_attribute(attr).await.unwrap();
        assert_eq!(
            get(attrs::TCPIP_ADDR).await,
            AttrValue::String("10.0.0.5".into())
        );
        assert_eq!(get(attrs::TCPIP_PORT).await, AttrValue::U16(5025));
        assert_eq!(get(attrs::INTF_TYPE).await, AttrValue::U16(6));
        assert_eq!(
            get(attrs::INTF_INST_NAME).await,
            AttrValue::String("TCPIP0".into())
        );
    }

    #[tokio::test]
    async fn exclusive_lock_blocks_other_sessions() {
        let locks = Arc::new(LockTable::default());
        let (dev_a, _) = MockDevice::responding(|_| b"A\n".to_vec());
        let (dev_b, _) = MockDevice::responding(|_| b"B\n".to_vec());
        let a = tcp_session(dev_a, 1, &locks);
        let b = tcp_session(dev_b, 2, &locks);

        a.lock_exclusive().unwrap();
        assert_eq!(
            a.get_attribute(attrs::RSRC_LOCK_STATE).await.unwrap(),
            AttrValue::U32(1)
        );
        assert_eq!(a.query("X").await.unwrap(), "A\n");

        let err = b.query("X").await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_RSRC_LOCKED);
        let err = b.lock_exclusive().unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_RSRC_LOCKED);
        let err = b.unlock().unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_SESN_NLOCKED);
        // Attributes stay readable while another session holds the lock.
        b.get_attribute(attrs::TMO_VALUE).await.unwrap();

        a.unlock().unwrap();
        assert_eq!(b.query("X").await.unwrap(), "B\n");
    }

    #[tokio::test]
    async fn close_and_drop_release_the_lock() {
        let locks = Arc::new(LockTable::default());
        let (dev_a, state_a) = MockDevice::new();
        let (dev_b, _) = MockDevice::new();
        let a = tcp_session(dev_a, 1, &locks);
        let b = tcp_session(dev_b, 2, &locks);

        a.lock_exclusive().unwrap();
        a.close().await.unwrap();
        assert!(state_a.lock().closed);
        assert!(a.is_closed().await);
        b.lock_exclusive().unwrap();

        drop(b);
        assert_eq!(locks.holder("TCPIP0::10.0.0.5::5025::SOCKET"), None);
    }

    #[tokio::test]
    async fn closed_session_rejects_operations() {
        let (session, state) = mock();
        session.close().await.unwrap();
        session.close().await.unwrap();
        assert!(state.lock().closed);

        for err in [
            session.write_string("X").await.unwrap_err(),
            session.query("X").await.unwrap_err(),
            session.clear().await.unwrap_err(),
            session
                .get_attribute(attrs::USB_PROTOCOL)
                .await
                .unwrap_err(),
        ] {
            assert_eq!(err.code(), StatusCode::ERROR_INV_OBJECT);
        }
        // Session-level attributes are still readable.
        session.get_attribute(attrs::TMO_VALUE).await.unwrap();
    }
}
