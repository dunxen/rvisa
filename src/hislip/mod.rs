//! HiSLIP (IVI-6.1, `TCPIP::host::hislip0[,port]::INSTR`).
//!
//! HiSLIP uses two TCP connections to one port (4880 by default): a
//! synchronous channel for data and triggers, and an asynchronous channel
//! for device clear and status queries. Messages end with a DataEND message,
//! the counterpart of USBTMC's EOM bit.

mod message;

#[cfg(test)]
mod tests;

use async_trait::async_trait;
use tokio::net::TcpStream;

use crate::error::{Error, Result};
use crate::interface::{DeviceConnection, ReadOutcome, ReadStatus};
use crate::types::StatusCode;
use message::{Channel, MAX_PAYLOAD, Message, kind, protocol_error};

/// The HiSLIP port registered with IANA.
pub const DEFAULT_PORT: u16 = 4880;

/// The first MessageID after initialization or a device clear.
const INITIAL_MESSAGE_ID: u32 = 0xFFFF_FF00;

/// Protocol version 1.0, the version this client speaks.
const PROTOCOL_VERSION: u16 = 0x0100;

/// Our two-character vendor ID.
const VENDOR_ID: u16 = u16::from_be_bytes(*b"RV");

/// A HiSLIP session with a device.
#[derive(Debug)]
pub struct HislipConnection {
    sync: Channel,
    async_: Channel,
    session_id: u16,
    /// MessageID for the next Data, DataEND or Trigger message.
    message_id: u32,
    /// A complete response (DataEND) was delivered since the last message
    /// was sent (the RMT-delivered flag).
    rmt_delivered: bool,
    /// Largest payload the server accepts.
    max_message_size: usize,
    /// Received data not yet returned by `read`, from `rx_pos` on.
    rx: Vec<u8>,
    rx_pos: usize,
    /// Whether `rx` ends the response (came from DataEND).
    rx_end: bool,
    /// A service request arrived on the asynchronous channel.
    srq: bool,
}

impl HislipConnection {
    /// Open a HiSLIP session to `sub_address` (such as "hislip0") on
    /// `host`.
    pub async fn connect(host: &str, port: u16, sub_address: &str) -> Result<Self> {
        let mut sync = Channel::new(connect(host, port).await?);
        sync.send(&Message::new(
            kind::INITIALIZE,
            0,
            (u32::from(PROTOCOL_VERSION) << 16) | u32::from(VENDOR_ID),
            sub_address.as_bytes(),
        ))
        .await?;
        let reply = sync.recv().await?;
        expect(&reply, kind::INITIALIZE_RESPONSE)?;
        let session_id = reply.parameter as u16;

        let mut async_ = Channel::new(connect(host, port).await?);
        async_
            .send(&Message::new(
                kind::ASYNC_INITIALIZE,
                0,
                session_id.into(),
                Vec::new(),
            ))
            .await?;
        expect(&async_.recv().await?, kind::ASYNC_INITIALIZE_RESPONSE)?;

        async_
            .send(&Message::new(
                kind::ASYNC_MAXIMUM_MESSAGE_SIZE,
                0,
                0,
                MAX_PAYLOAD.to_be_bytes(),
            ))
            .await?;
        let reply = async_.recv().await?;
        expect(&reply, kind::ASYNC_MAXIMUM_MESSAGE_SIZE_RESPONSE)?;
        let size: [u8; 8] = reply
            .payload
            .as_slice()
            .try_into()
            .map_err(|_| protocol_error("bad maximum message size response"))?;
        let max_message_size = usize::try_from(u64::from_be_bytes(size))
            .unwrap_or(usize::MAX)
            .max(1);

        tracing::debug!(
            host,
            sub_address,
            session_id,
            server_version = reply.parameter >> 16,
            max_message_size,
            "HiSLIP session opened"
        );
        Ok(Self {
            sync,
            async_,
            session_id,
            message_id: INITIAL_MESSAGE_ID,
            rmt_delivered: false,
            max_message_size,
            rx: Vec::new(),
            rx_pos: 0,
            rx_end: false,
            srq: false,
        })
    }

    /// The session ID the server assigned.
    pub fn session_id(&self) -> u16 {
        self.session_id
    }

    /// Whether a service request has arrived since the last call.
    pub fn take_service_request(&mut self) -> bool {
        std::mem::take(&mut self.srq)
    }

    /// Send a Data, DataEND or Trigger message with the next MessageID.
    async fn send_sync(&mut self, kind: u8, payload: &[u8]) -> Result<()> {
        let message = Message::new(kind, u8::from(self.rmt_delivered), self.message_id, payload);
        self.sync.send(&message).await?;
        self.rmt_delivered = false;
        self.message_id = self.message_id.wrapping_add(2);
        Ok(())
    }

    /// Wait for a message of type `wanted` on the asynchronous channel.
    async fn recv_async(&mut self, wanted: u8) -> Result<Message> {
        loop {
            let message = self.async_.recv().await?;
            match message.kind {
                k if k == wanted => return Ok(message),
                kind::ASYNC_SERVICE_REQUEST => self.srq = true,
                _ => check_error(&message)?,
            }
        }
    }

    fn take_rx(&mut self, buffer: &mut [u8], term_char: Option<u8>) -> ReadOutcome {
        let available = &self.rx[self.rx_pos..];
        let mut n = available.len().min(buffer.len());
        let mut hit_term = false;
        if let Some(t) = term_char
            && let Some(i) = available[..n].iter().position(|&b| b == t)
        {
            n = i + 1;
            hit_term = true;
        }
        buffer[..n].copy_from_slice(&available[..n]);
        self.rx_pos += n;
        let drained = self.rx_pos == self.rx.len();
        if drained {
            self.rx.clear();
            self.rx_pos = 0;
        }
        let status = if drained && self.rx_end {
            self.rx_end = false;
            self.rmt_delivered = true;
            ReadStatus::End
        } else if hit_term {
            ReadStatus::TermChar
        } else {
            ReadStatus::MaxCount
        };
        ReadOutcome { count: n, status }
    }
}

#[async_trait]
impl DeviceConnection for HislipConnection {
    async fn write(&mut self, data: &[u8], end: bool) -> Result<usize> {
        let mut chunks = data.chunks(self.max_message_size).peekable();
        if chunks.peek().is_none() {
            if end {
                self.send_sync(kind::DATA_END, &[]).await?;
            }
            return Ok(0);
        }
        while let Some(chunk) = chunks.next() {
            let last = chunks.peek().is_none();
            let kind = if end && last {
                kind::DATA_END
            } else {
                kind::DATA
            };
            self.send_sync(kind, chunk).await?;
        }
        Ok(data.len())
    }

    async fn read(&mut self, buffer: &mut [u8], term_char: Option<u8>) -> Result<ReadOutcome> {
        loop {
            if self.rx_pos < self.rx.len() || self.rx_end {
                return Ok(self.take_rx(buffer, term_char));
            }
            let message = self.sync.recv().await?;
            match message.kind {
                kind::DATA | kind::DATA_END => {
                    self.rx = message.payload;
                    self.rx_pos = 0;
                    self.rx_end = message.kind == kind::DATA_END;
                }
                // Sent in overlapped mode when a query was interrupted by
                // a new message; nothing to deliver.
                kind::INTERRUPTED => {}
                _ => check_error(&message)?,
            }
        }
    }

    fn supports_term_char(&self) -> bool {
        true
    }

    async fn close(&mut self) -> Result<()> {
        Ok(())
    }

    async fn clear(&mut self) -> Result<()> {
        // IVI-6.1 section 6.12: request the clear on the asynchronous
        // channel, then finish it on the synchronous one, discarding
        // everything the device sent before its acknowledgement.
        self.async_
            .send(&Message::new(kind::ASYNC_DEVICE_CLEAR, 0, 0, Vec::new()))
            .await?;
        let ack = self
            .recv_async(kind::ASYNC_DEVICE_CLEAR_ACKNOWLEDGE)
            .await?;
        self.sync
            .send(&Message::new(
                kind::DEVICE_CLEAR_COMPLETE,
                ack.control,
                0,
                Vec::new(),
            ))
            .await?;
        loop {
            let message = self.sync.recv().await?;
            match message.kind {
                kind::DEVICE_CLEAR_ACKNOWLEDGE => break,
                kind::FATAL_ERROR => check_error(&message)?,
                _ => {}
            }
        }
        self.message_id = INITIAL_MESSAGE_ID;
        self.rmt_delivered = false;
        self.rx.clear();
        self.rx_pos = 0;
        self.rx_end = false;
        Ok(())
    }

    async fn trigger(&mut self) -> Result<()> {
        self.send_sync(kind::TRIGGER, &[]).await
    }

    async fn read_stb(&mut self) -> Result<u8> {
        let query = Message::new(
            kind::ASYNC_STATUS_QUERY,
            u8::from(self.rmt_delivered),
            self.message_id,
            Vec::new(),
        );
        self.async_.send(&query).await?;
        self.rmt_delivered = false;
        let reply = self.recv_async(kind::ASYNC_STATUS_RESPONSE).await?;
        Ok(reply.control)
    }
}

async fn connect(host: &str, port: u16) -> Result<TcpStream> {
    let stream = TcpStream::connect((host, port)).await.map_err(|e| {
        Error::new(StatusCode::ERROR_RSRC_NFOUND)
            .with_context(format!("failed to connect to {host} port {port}"))
            .with_source(e)
    })?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

/// Fail unless `message` has type `wanted`.
fn expect(message: &Message, wanted: u8) -> Result<()> {
    if message.kind == wanted {
        return Ok(());
    }
    check_error(message)?;
    Err(protocol_error(format!(
        "expected message type {wanted}, got {}",
        message.kind
    )))
}

/// Turn an Error or FatalError message into an error; ignore others.
fn check_error(message: &Message) -> Result<()> {
    let text = String::from_utf8_lossy(&message.payload);
    match message.kind {
        kind::FATAL_ERROR => {
            let (status, meaning) = match message.control {
                1 => (StatusCode::ERROR_IO, "poorly formed message header"),
                2 => (
                    StatusCode::ERROR_IO,
                    "connection used before both channels were open",
                ),
                3 => (StatusCode::ERROR_IO, "invalid initialization sequence"),
                4 => (StatusCode::ERROR_RSRC_BUSY, "server refused the connection"),
                _ => (StatusCode::ERROR_IO, "unidentified error"),
            };
            Err(Error::new(status).with_context(format!("HiSLIP fatal error: {meaning}: {text}")))
        }
        kind::ERROR => {
            let meaning = match message.control {
                1 => "unrecognized message type",
                2 => "unrecognized control code",
                3 => "unrecognized vendor-defined message",
                4 => "message too large",
                _ => "unidentified error",
            };
            Err(Error::new(StatusCode::ERROR_IO)
                .with_context(format!("HiSLIP error: {meaning}: {text}")))
        }
        other => {
            tracing::trace!(kind = other, "ignoring unexpected HiSLIP message");
            Ok(())
        }
    }
}

/// Split a LAN device name such as `hislip0` or `hislip0,4881` into the
/// sub-address and port. Returns `None` for names that aren't HiSLIP.
pub(crate) fn parse_device_name(name: &str) -> Option<(&str, u16)> {
    if !name
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("hislip"))
    {
        return None;
    }
    match name.split_once(',') {
        Some((sub, port)) => Some((sub, port.trim().parse().ok()?)),
        None => Some((name, DEFAULT_PORT)),
    }
}
