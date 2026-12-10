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

use std::time::Duration;

use tokio::sync::Mutex;

use crate::attribute::Timeout;
use crate::error::{Error, Result};
use crate::ieee488::{self, BlockHeader};
use crate::interface::{DeviceConnection, ReadOutcome, SessionId};
use crate::resource::types::ResourceAddress;
use crate::types::StatusCode;

/// Size of each read when collecting a whole response.
const READ_CHUNK: usize = 64 * 1024;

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
    async fn write(&mut self, data: &[u8]) -> Result<usize> {
        let end = self.attrs.send_end_enabled;
        with_timeout(self.attrs.timeout_ms, self.conn.write(data, end)).await
    }

    async fn write_command(&mut self, command: &str) -> Result<usize> {
        let terminated = format!("{command}{}", self.attrs.write_termination);
        self.write(terminated.as_bytes()).await
    }

    async fn read(&mut self, buf: &mut [u8], term_char: Option<u8>) -> Result<ReadOutcome> {
        with_timeout(self.attrs.timeout_ms, self.conn.read(buf, term_char)).await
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

    /// Read an IEEE 488.2 arbitrary block and return its data.
    ///
    /// The termination character is ignored inside the block, since binary
    /// data can contain any byte. Whatever follows a definite-length block
    /// (normally the response terminator) is read and discarded.
    async fn read_block(&mut self) -> Result<Vec<u8>> {
        // '#', the digit count, and up to 9 length digits.
        let mut header = [0u8; 11];
        let mut have = 0;
        let mut needed = 2;
        let mut complete;

        let data_len = loop {
            let outcome = self.read(&mut header[have..needed], None).await?;
            have += outcome.count;
            complete = outcome.status.is_complete();
            if have < needed {
                if complete {
                    return Err(block_error("response ended inside the block header"));
                }
                continue;
            }
            match ieee488::parse_block_header(&header[..have])? {
                BlockHeader::Incomplete { needed: n } => {
                    if complete {
                        return Err(block_error("response ended inside the block header"));
                    }
                    needed = n;
                }
                BlockHeader::Definite { data_len, .. } => break data_len,
                BlockHeader::Indefinite => {
                    if complete {
                        return Ok(Vec::new());
                    }
                    let mut data = self.read_message(None).await?;
                    if data.last() == Some(&b'\n') {
                        data.pop();
                    }
                    return Ok(data);
                }
            }
        };

        let mut data = vec![0u8; data_len];
        let mut filled = 0;
        while filled < data_len {
            if complete {
                return Err(block_error(format!(
                    "response ended after {filled} of {data_len} block bytes"
                )));
            }
            let outcome = self.read(&mut data[filled..], None).await?;
            filled += outcome.count;
            complete = outcome.status.is_complete();
        }

        // Consume the rest of the response (the terminator) so the next read
        // starts at the next response.
        if !complete {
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

impl Session {
    /// Create a new session with default attributes.
    #[cfg_attr(not(feature = "usb"), allow(dead_code))]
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
        Self {
            id,
            address,
            connection: Mutex::new(connection),
            attributes: Mutex::new(attributes),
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

    /// Run `f` with the connection locked and a snapshot of the attributes.
    async fn with_io<T>(&self, f: impl AsyncFnOnce(&mut Io<'_>) -> Result<T>) -> Result<T> {
        let attrs = self.attributes.lock().await.clone();
        let mut conn = self.connection.lock().await;
        let mut io = Io {
            conn: &mut **conn,
            attrs: &attrs,
        };
        f(&mut io).await
    }

    /// Write raw bytes to the device as one message (`viWrite`).
    ///
    /// Nothing is appended. The last byte carries END if
    /// [`send_end_enabled`](SessionAttributes::send_end_enabled) is set.
    pub async fn write(&self, data: &[u8]) -> Result<usize> {
        self.with_io(async |io| io.write(data).await).await
    }

    /// Write a command, followed by the
    /// [write termination](SessionAttributes::write_termination).
    pub async fn write_string(&self, command: &str) -> Result<usize> {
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
        self.with_io(async |io| {
            let term_char = io.attrs.term_char();
            io.read(buffer, term_char).await
        })
        .await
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
        self.with_io(async |io| {
            io.write_command(command).await?;
            let term_char = io.attrs.term_char();
            io.read_message(term_char).await
        })
        .await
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
}
