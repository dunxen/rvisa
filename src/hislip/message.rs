//! HiSLIP message framing (IVI-6.1 section 2.3).
//!
//! Each message is a 16-byte header — "HS", message type, control code,
//! a 32-bit message parameter and a 64-bit payload length, big-endian —
//! followed by the payload.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::error::{Error, Result};
use crate::types::StatusCode;

pub(crate) const HEADER_LEN: usize = 16;

/// Largest payload accepted, to bound memory use on a misbehaving server.
pub(crate) const MAX_PAYLOAD: u64 = 256 * 1024 * 1024;

/// HiSLIP message types. Not all of them are used.
#[expect(dead_code)]
pub(crate) mod kind {
    pub const INITIALIZE: u8 = 0;
    pub const INITIALIZE_RESPONSE: u8 = 1;
    pub const FATAL_ERROR: u8 = 2;
    pub const ERROR: u8 = 3;
    pub const ASYNC_LOCK: u8 = 4;
    pub const ASYNC_LOCK_RESPONSE: u8 = 5;
    pub const DATA: u8 = 6;
    pub const DATA_END: u8 = 7;
    pub const DEVICE_CLEAR_COMPLETE: u8 = 8;
    pub const DEVICE_CLEAR_ACKNOWLEDGE: u8 = 9;
    pub const ASYNC_REMOTE_LOCAL_CONTROL: u8 = 10;
    pub const ASYNC_REMOTE_LOCAL_RESPONSE: u8 = 11;
    pub const TRIGGER: u8 = 12;
    pub const INTERRUPTED: u8 = 13;
    pub const ASYNC_INTERRUPTED: u8 = 14;
    pub const ASYNC_MAXIMUM_MESSAGE_SIZE: u8 = 15;
    pub const ASYNC_MAXIMUM_MESSAGE_SIZE_RESPONSE: u8 = 16;
    pub const ASYNC_INITIALIZE: u8 = 17;
    pub const ASYNC_INITIALIZE_RESPONSE: u8 = 18;
    pub const ASYNC_DEVICE_CLEAR: u8 = 19;
    pub const ASYNC_SERVICE_REQUEST: u8 = 20;
    pub const ASYNC_STATUS_QUERY: u8 = 21;
    pub const ASYNC_STATUS_RESPONSE: u8 = 22;
    pub const ASYNC_DEVICE_CLEAR_ACKNOWLEDGE: u8 = 23;
}

/// One HiSLIP message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Message {
    pub kind: u8,
    pub control: u8,
    pub parameter: u32,
    pub payload: Vec<u8>,
}

impl Message {
    pub fn new(kind: u8, control: u8, parameter: u32, payload: impl Into<Vec<u8>>) -> Self {
        Self {
            kind,
            control,
            parameter,
            payload: payload.into(),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.payload.len());
        out.extend_from_slice(b"HS");
        out.push(self.kind);
        out.push(self.control);
        out.extend_from_slice(&self.parameter.to_be_bytes());
        out.extend_from_slice(&(self.payload.len() as u64).to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// Decode one message from the front of `input`, returning it and the
    /// bytes used, or `None` if more input is needed.
    pub fn decode(input: &[u8]) -> Result<Option<(Self, usize)>> {
        if input.len() < HEADER_LEN {
            return Ok(None);
        }
        if &input[..2] != b"HS" {
            return Err(protocol_error("message does not start with \"HS\""));
        }
        // The header is 16 bytes: "HS", type, control, parameter, length.
        let header: &[u8; HEADER_LEN] = input.first_chunk().expect("length checked above");
        let parameter = u32::from_be_bytes(*header[4..8].as_array().unwrap());
        let len = u64::from_be_bytes(*header[8..].as_array().unwrap());
        if len > MAX_PAYLOAD {
            return Err(protocol_error(format!("{len}-byte payload is too large")));
        }
        let end = HEADER_LEN + len as usize;
        if input.len() < end {
            return Ok(None);
        }
        let message = Self::new(input[2], input[3], parameter, &input[HEADER_LEN..end]);
        Ok(Some((message, end)))
    }
}

/// One of the two HiSLIP TCP connections.
///
/// Sending and receiving are cancel-safe: an unfinished send is completed
/// by the next one, and partly received messages stay buffered.
#[derive(Debug)]
pub(crate) struct Channel {
    stream: TcpStream,
    out: Vec<u8>,
    out_pos: usize,
    input: Vec<u8>,
}

impl Channel {
    pub fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            out: Vec::new(),
            out_pos: 0,
            input: Vec::new(),
        }
    }

    pub async fn send(&mut self, message: &Message) -> Result<()> {
        self.flush().await?;
        self.out = message.encode();
        self.out_pos = 0;
        self.flush().await
    }

    async fn flush(&mut self) -> Result<()> {
        while self.out_pos < self.out.len() {
            let n = self.stream.write(&self.out[self.out_pos..]).await?;
            if n == 0 {
                return Err(conn_lost());
            }
            self.out_pos += n;
        }
        Ok(())
    }

    pub async fn recv(&mut self) -> Result<Message> {
        loop {
            if let Some((message, used)) = Message::decode(&self.input)? {
                self.input.drain(..used);
                return Ok(message);
            }
            let mut chunk = [0u8; 64 * 1024];
            let n = self.stream.read(&mut chunk).await?;
            if n == 0 {
                return Err(conn_lost());
            }
            self.input.extend_from_slice(&chunk[..n]);
        }
    }
}

pub(crate) fn protocol_error(msg: impl std::fmt::Display) -> Error {
    Error::new(StatusCode::ERROR_IO).with_context(format!("HiSLIP protocol error: {msg}"))
}

fn conn_lost() -> Error {
    Error::new(StatusCode::ERROR_CONN_LOST).with_context("connection closed by the instrument")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_partial_input() {
        let msg = Message::new(kind::DATA_END, 1, 0xFFFF_FF00, b"*IDN?\n".to_vec());
        let bytes = msg.encode();
        assert_eq!(bytes.len(), HEADER_LEN + 6);
        assert_eq!(&bytes[..4], b"HS\x07\x01");
        for cut in 0..bytes.len() {
            assert!(Message::decode(&bytes[..cut]).unwrap().is_none());
        }
        let mut two = bytes.clone();
        two.extend_from_slice(&bytes);
        let (decoded, used) = Message::decode(&two).unwrap().unwrap();
        assert_eq!((decoded, used), (msg, bytes.len()));
    }

    #[test]
    fn rejects_bad_headers() {
        let mut bytes = Message::new(kind::DATA, 0, 0, Vec::new()).encode();
        bytes[0] = b'X';
        assert!(Message::decode(&bytes).is_err());
        let mut huge = Message::new(kind::DATA, 0, 0, Vec::new()).encode();
        huge[8..16].copy_from_slice(&u64::MAX.to_be_bytes());
        assert!(Message::decode(&huge).is_err());
    }
}
