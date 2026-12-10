//! TCP/IP interface implementation.

use async_trait::async_trait;
use socket2::SockRef;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::attribute::{self, AttrValue, attrs};
use crate::error::{Error, Result};
use crate::resource::types::{InterfaceType, ResourceAddress, ResourceClass};
use crate::session::{Session, SessionAttributes};
use crate::types::{StatusCode, ViAttr};

use super::{
    DeviceConnection, Interface, InterfaceCapabilities, ReadOutcome, ReadStatus, SessionId,
};

/// How much to read from the socket at a time.
const RECV_CHUNK: usize = 64 * 1024;

/// TCP/IP Interface implementation.
///
/// Supports both raw SOCKET connections and INSTR resources.
#[derive(Debug)]
pub struct TcpIpInterface {
    /// Default port for SOCKET connections.
    default_port: u16,
    /// How long `find_resources` waits for LAN instruments; `None` turns
    /// discovery off.
    discovery_timeout: Option<std::time::Duration>,
}

impl TcpIpInterface {
    /// Create a new TCP/IP interface.
    pub fn new() -> Self {
        Self {
            default_port: 5025, // SCPI raw socket default
            discovery_timeout: None,
        }
    }

    /// Search the local network for instruments when finding resources,
    /// waiting `timeout` for answers (see [`crate::discovery`]). Off by
    /// default, since it makes every `find_resources` call take this long.
    ///
    /// ```rust,no_run
    /// # async fn example() -> rvisa::Result<()> {
    /// use std::sync::Arc;
    /// use std::time::Duration;
    /// use rvisa::interface::tcpip::TcpIpInterface;
    ///
    /// let rm = rvisa::DefaultRM::open().await?;
    /// rm.register_interface(Arc::new(
    ///     TcpIpInterface::new().with_discovery(Duration::from_secs(1)),
    /// ));
    /// let found = rm.find_resources("TCPIP?*::INSTR").await?.collect_all().await;
    /// # Ok(())
    /// # }
    /// ```
    pub fn with_discovery(mut self, timeout: std::time::Duration) -> Self {
        self.discovery_timeout = Some(timeout);
        self
    }

    /// Set the default port.
    pub fn with_default_port(mut self, port: u16) -> Self {
        self.default_port = port;
        self
    }
}

impl Default for TcpIpInterface {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Interface for TcpIpInterface {
    fn interface_type(&self) -> InterfaceType {
        InterfaceType::TcpIp
    }

    async fn enumerate_resources(&self) -> Result<Vec<ResourceAddress>> {
        match self.discovery_timeout {
            Some(timeout) => Ok(crate::discovery::discover_lan(timeout).await),
            None => Ok(Vec::new()),
        }
    }

    async fn open_session(
        &self,
        session_id: SessionId,
        address: ResourceAddress,
    ) -> Result<Session> {
        let tcp_addr = match address {
            ResourceAddress::TcpIp(ref addr) => addr,
            _ => {
                return Err(Error::new(StatusCode::ERROR_INV_RSRC_NAME)
                    .with_context("Expected TCP/IP address"));
            }
        };

        let connection: Box<dyn DeviceConnection> = match tcp_addr.resource_class {
            ResourceClass::Socket => {
                let port = tcp_addr.port.unwrap_or(self.default_port);
                let conn = TcpSocketConnection::connect(&tcp_addr.host, port).await?;
                Box::new(conn)
            }
            ResourceClass::Instr => {
                let device = tcp_addr
                    .lan_device_name
                    .as_deref()
                    .unwrap_or(crate::vxi11::DEFAULT_DEVICE_NAME);
                let conn: Box<dyn DeviceConnection> = match crate::hislip::parse_device_name(device)
                {
                    Some((sub_address, port)) => Box::new(
                        crate::hislip::HislipConnection::connect(&tcp_addr.host, port, sub_address)
                            .await?,
                    ),
                    None => Box::new(
                        crate::vxi11::Vxi11Connection::connect(&tcp_addr.host, device).await?,
                    ),
                };
                return Ok(Session::new(session_id, address, conn));
            }
            _ => {
                return Err(
                    Error::new(StatusCode::ERROR_NSUP_OPER).with_context(format!(
                        "Resource class {:?} not supported for TCP/IP",
                        tcp_addr.resource_class
                    )),
                );
            }
        };

        // A raw socket has no END indicator, so responses are delimited by
        // the newline that SCPI instruments send. This differs from NI-VISA,
        // where TermChar is off by default; turn it off with
        // `Session::set_term_char(b'\n', false)`.
        let attributes = SessionAttributes {
            term_char_enabled: true,
            ..SessionAttributes::default()
        };
        Ok(Session::with_attributes(
            session_id, address, connection, attributes,
        ))
    }

    fn name(&self) -> &'static str {
        "TCP/IP"
    }

    fn capabilities(&self) -> InterfaceCapabilities {
        InterfaceCapabilities {
            async_io: true,
            srq: false,
            trigger: false,
            clear: false,
            max_transfer_size: 0,
        }
    }
}

/// Raw TCP socket connection.
struct TcpSocketConnection {
    stream: TcpStream,
    /// Received bytes not yet returned by `read`, from `recv_pos` on. A
    /// socket read can return the start of the next response together with
    /// the end of this one; those bytes wait here.
    recv: Vec<u8>,
    recv_pos: usize,
}

impl std::fmt::Debug for TcpSocketConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TcpSocketConnection")
            .field("buffered", &(self.recv.len() - self.recv_pos))
            .finish_non_exhaustive()
    }
}

impl TcpSocketConnection {
    async fn connect(host: &str, port: u16) -> Result<Self> {
        // Only used for messages; connect with (host, port) so that IPv6
        // literals don't need brackets.
        let addr = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };

        // The resource manager bounds this with the open timeout.
        let stream = TcpStream::connect((host, port)).await.map_err(|e| {
            Error::new(StatusCode::ERROR_RSRC_NFOUND)
                .with_context(format!("failed to connect to {}", addr))
                .with_source(e)
        })?;

        // Disable Nagle's algorithm for lower latency
        stream.set_nodelay(true)?;

        Ok(Self {
            stream,
            recv: Vec::new(),
            recv_pos: 0,
        })
    }

    fn buffered(&self) -> &[u8] {
        &self.recv[self.recv_pos..]
    }

    fn consume(&mut self, n: usize) {
        self.recv_pos += n;
        if self.recv_pos == self.recv.len() {
            self.recv.clear();
            self.recv_pos = 0;
        }
    }
}

#[async_trait]
impl DeviceConnection for TcpSocketConnection {
    async fn get_attribute(&mut self, attr: ViAttr) -> Result<AttrValue> {
        match attr {
            attrs::TCPIP_NODELAY => Ok(self.stream.nodelay()?.into()),
            attrs::TCPIP_KEEPALIVE => Ok(SockRef::from(&self.stream).keepalive()?.into()),
            _ => Err(attribute::not_supported(attr)),
        }
    }

    async fn set_attribute(&mut self, attr: ViAttr, value: &AttrValue) -> Result<()> {
        match attr {
            attrs::TCPIP_NODELAY => Ok(self.stream.set_nodelay(value.as_bool(attr)?)?),
            attrs::TCPIP_KEEPALIVE => {
                Ok(SockRef::from(&self.stream).set_keepalive(value.as_bool(attr)?)?)
            }
            _ => Err(attribute::not_supported(attr)),
        }
    }

    async fn write(&mut self, data: &[u8], _end: bool) -> Result<usize> {
        self.stream.write_all(data).await?;
        self.stream.flush().await?;
        Ok(data.len())
    }

    /// Without a termination character, a read returns what has arrived so
    /// far (at least one byte), since a raw socket has no END indicator.
    async fn read(&mut self, buffer: &mut [u8], term_char: Option<u8>) -> Result<ReadOutcome> {
        if buffer.is_empty() {
            return Ok(ReadOutcome::new(0, ReadStatus::MaxCount));
        }
        let mut filled = 0;

        loop {
            let available = self.buffered();
            if !available.is_empty() {
                let take = available.len().min(buffer.len() - filled);
                let chunk = &available[..take];
                if let Some(t) = term_char
                    && let Some(i) = chunk.iter().position(|&b| b == t)
                {
                    buffer[filled..=filled + i].copy_from_slice(&chunk[..=i]);
                    self.consume(i + 1);
                    return Ok(ReadOutcome::new(filled + i + 1, ReadStatus::TermChar));
                }
                buffer[filled..filled + take].copy_from_slice(chunk);
                self.consume(take);
                filled += take;
                if filled == buffer.len() {
                    return Ok(ReadOutcome::new(filled, ReadStatus::MaxCount));
                }
                if term_char.is_none() {
                    return Ok(ReadOutcome::new(filled, ReadStatus::End));
                }
            }

            // Everything buffered has been consumed (consume() reset it).
            self.recv.reserve(RECV_CHUNK);
            if self.stream.read_buf(&mut self.recv).await? == 0 {
                if filled > 0 {
                    // The peer closed after a partial response: return it.
                    return Ok(ReadOutcome::new(filled, ReadStatus::End));
                }
                return Err(Error::new(StatusCode::ERROR_CONN_LOST)
                    .with_context("connection closed by the instrument"));
            }
        }
    }

    fn reports_message_end(&self) -> bool {
        false
    }

    fn supports_term_char(&self) -> bool {
        true
    }

    async fn close(&mut self) -> Result<()> {
        self.stream.shutdown().await?;
        Ok(())
    }

    /// Discard any response data that has arrived but not been read.
    async fn clear(&mut self) -> Result<()> {
        self.recv.clear();
        self.recv_pos = 0;
        let mut scratch = [0u8; 4096];
        loop {
            match self.stream.try_read(&mut scratch) {
                Ok(0) => {
                    return Err(Error::new(StatusCode::ERROR_CONN_LOST)
                        .with_context("connection closed by the instrument"));
                }
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::net::TcpListener;

    /// Connect to a local listener and return both ends.
    async fn pair() -> (TcpSocketConnection, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (conn, accepted) = tokio::join!(
            TcpSocketConnection::connect("127.0.0.1", port),
            listener.accept()
        );
        (conn.unwrap(), accepted.unwrap().0)
    }

    async fn read_string(
        conn: &mut TcpSocketConnection,
        len: usize,
        term: Option<u8>,
    ) -> (String, ReadStatus) {
        let mut buf = vec![0u8; len];
        let outcome = conn.read(&mut buf, term).await.unwrap();
        buf.truncate(outcome.count);
        (String::from_utf8(buf).unwrap(), outcome.status)
    }

    #[tokio::test]
    async fn socket_attributes() {
        use crate::attribute::{AttrValue, attrs};

        let (mut conn, _server) = pair().await;
        assert_eq!(
            conn.get_attribute(attrs::TCPIP_NODELAY).await.unwrap(),
            AttrValue::Bool(true)
        );
        for attr in [attrs::TCPIP_NODELAY, attrs::TCPIP_KEEPALIVE] {
            for on in [true, false] {
                conn.set_attribute(attr, &on.into()).await.unwrap();
                assert_eq!(conn.get_attribute(attr).await.unwrap(), AttrValue::Bool(on));
            }
        }
        let err = conn
            .set_attribute(attrs::TCPIP_NODELAY, &AttrValue::U32(1))
            .await
            .unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_NSUP_ATTR_STATE);
        let err = conn.get_attribute(attrs::USB_PROTOCOL).await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_NSUP_ATTR);
    }

    #[tokio::test]
    async fn term_char_read_spans_segments_and_keeps_the_rest() {
        let (mut conn, mut server) = pair().await;
        let reader = tokio::spawn(async move {
            let first = read_string(&mut conn, 64, Some(b'\n')).await;
            let second = read_string(&mut conn, 64, Some(b'\n')).await;
            (first, second)
        });
        server.write_all(b"hel").await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        // The end of the first response arrives with the whole second one.
        server.write_all(b"lo\nworld\n").await.unwrap();

        let (first, second) = reader.await.unwrap();
        assert_eq!(first, ("hello\n".to_string(), ReadStatus::TermChar));
        assert_eq!(second, ("world\n".to_string(), ReadStatus::TermChar));
    }

    #[tokio::test]
    async fn small_buffer_reports_max_count() {
        let (mut conn, mut server) = pair().await;
        server.write_all(b"0123456789\n").await.unwrap();
        assert_eq!(
            read_string(&mut conn, 4, Some(b'\n')).await,
            ("0123".to_string(), ReadStatus::MaxCount)
        );
        assert_eq!(
            read_string(&mut conn, 64, Some(b'\n')).await,
            ("456789\n".to_string(), ReadStatus::TermChar)
        );
    }

    #[tokio::test]
    async fn without_term_char_returns_what_has_arrived() {
        let (mut conn, mut server) = pair().await;
        server.write_all(b"abc").await.unwrap();
        assert_eq!(
            read_string(&mut conn, 64, None).await,
            ("abc".to_string(), ReadStatus::End)
        );
    }

    #[tokio::test]
    async fn peer_close_is_connection_lost() {
        let (mut conn, mut server) = pair().await;
        server.write_all(b"partial").await.unwrap();
        drop(server);
        assert_eq!(
            read_string(&mut conn, 64, Some(b'\n')).await,
            ("partial".to_string(), ReadStatus::End)
        );
        let err = conn.read(&mut [0u8; 8], Some(b'\n')).await.unwrap_err();
        assert_eq!(err.code(), StatusCode::ERROR_CONN_LOST);
    }

    #[tokio::test]
    async fn large_writes_are_sent_whole() {
        let (mut conn, mut server) = pair().await;
        let data: Vec<u8> = (0..4_000_000u32).map(|i| i as u8).collect();
        let expected = data.clone();
        let reader = tokio::spawn(async move {
            let mut received = Vec::new();
            server.read_to_end(&mut received).await.unwrap();
            received
        });
        assert_eq!(conn.write(&data, true).await.unwrap(), data.len());
        conn.close().await.unwrap();
        assert_eq!(reader.await.unwrap(), expected);
    }

    #[tokio::test]
    async fn clear_discards_pending_input() {
        let (mut conn, mut server) = pair().await;
        server.write_all(b"stale\nstale2\n").await.unwrap();
        // Buffer part of it, leave the rest in the socket.
        read_string(&mut conn, 2, Some(b'\n')).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        conn.clear().await.unwrap();
        server.write_all(b"fresh\n").await.unwrap();
        assert_eq!(
            read_string(&mut conn, 64, Some(b'\n')).await,
            ("fresh\n".to_string(), ReadStatus::TermChar)
        );
    }

    /// A tiny SCPI-ish instrument: answers `*IDN?` and `BIG?`, line by line,
    /// sending each answer in several segments.
    async fn instrument(listener: TcpListener) {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut pending = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let n = stream.read(&mut buf).await.unwrap();
            if n == 0 {
                return;
            }
            pending.extend_from_slice(&buf[..n]);
            while let Some(i) = pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = pending.drain(..=i).collect();
                let answer = match &line[..] {
                    b"*IDN?\n" => b"ACME,Scope,1234,1.0\n".to_vec(),
                    b"BIG?\n" => {
                        let mut v = vec![b'7'; 300_000];
                        v.push(b'\n');
                        v
                    }
                    b"SMALLBLOCK?\n" => b"#15he\nlo\n".to_vec(),
                    b"BLOCK?\n" => {
                        let mut v = b"#6300000".to_vec();
                        v.extend((0..300_000u32).map(|i| (i % 251) as u8));
                        v.push(b'\n');
                        v
                    }
                    _ => continue,
                };
                for part in answer.chunks(7000) {
                    stream.write_all(part).await.unwrap();
                    tokio::task::yield_now().await;
                }
            }
        }
    }

    #[tokio::test]
    async fn socket_session_queries_whole_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(instrument(listener));

        let address: ResourceAddress = format!("TCPIP0::127.0.0.1::{port}::SOCKET")
            .parse()
            .unwrap();
        let session = TcpIpInterface::new()
            .open_session(SessionId::new(1), address)
            .await
            .unwrap();

        assert!(session.attributes().await.term_char_enabled);
        assert_eq!(
            session.query("*IDN?").await.unwrap(),
            "ACME,Scope,1234,1.0\n"
        );
        let big = session.query("BIG?").await.unwrap();
        assert_eq!(big.len(), 300_001);
        assert_eq!(
            session.query("*IDN?").await.unwrap(),
            "ACME,Scope,1234,1.0\n"
        );
        // A block that arrives in many segments, binary newlines and all.
        for _ in 0..2 {
            let block = session.query_block("BLOCK?").await.unwrap();
            assert!(block.iter().enumerate().all(|(i, &b)| b == (i % 251) as u8));
            assert_eq!(block.len(), 300_000);
            assert_eq!(session.query_block("SMALLBLOCK?").await.unwrap(), b"he\nlo");
        }
        assert_eq!(
            session.query("*IDN?").await.unwrap(),
            "ACME,Scope,1234,1.0\n"
        );

        session.close().await.unwrap();
        server.await.unwrap();
    }
}
