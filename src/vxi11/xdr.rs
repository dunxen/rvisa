//! XDR encoding (RFC 4506), as much as ONC RPC and VXI-11 need.

use crate::error::{Error, Result};
use crate::types::StatusCode;

/// Builds an XDR-encoded message.
#[derive(Debug, Default)]
pub(crate) struct Encoder {
    buf: Vec<u8>,
}

impl Encoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn bool(&mut self, v: bool) -> &mut Self {
        self.u32(u32::from(v))
    }

    /// Variable-length opaque data: length, bytes, padding to 4 bytes.
    pub fn opaque(&mut self, data: &[u8]) -> &mut Self {
        let len = u32::try_from(data.len()).expect("XDR opaque data over 4 GiB");
        self.u32(len);
        self.buf.extend_from_slice(data);
        self.buf.resize(self.buf.len().next_multiple_of(4), 0);
        self
    }

    pub fn string(&mut self, s: &str) -> &mut Self {
        self.opaque(s.as_bytes())
    }

    pub fn bytes(&mut self, data: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(data);
        self
    }

    pub fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buf)
    }
}

/// Reads an XDR-encoded message.
#[derive(Debug)]
pub(crate) struct Decoder<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Decoder<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&end| end <= self.data.len())
            .ok_or_else(|| malformed("message is truncated"))?;
        let out = &self.data[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    pub fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "used by the test server"))]
    pub fn bool(&mut self) -> Result<bool> {
        match self.u32()? {
            0 => Ok(false),
            1 => Ok(true),
            v => Err(malformed(format!("invalid boolean {v}"))),
        }
    }

    pub fn opaque(&mut self) -> Result<&'a [u8]> {
        let len = self.u32()? as usize;
        let data = self.take(len)?;
        self.take(len.next_multiple_of(4) - len)?;
        Ok(data)
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "used by the test server"))]
    pub fn string(&mut self) -> Result<String> {
        let data = self.opaque()?;
        String::from_utf8(data.to_vec()).map_err(|_| malformed("string is not UTF-8"))
    }

    /// The bytes not yet decoded.
    pub fn rest(&mut self) -> &'a [u8] {
        let out = &self.data[self.pos..];
        self.pos = self.data.len();
        out
    }
}

pub(crate) fn malformed(msg: impl std::fmt::Display) -> Error {
    Error::new(StatusCode::ERROR_IO).with_context(format!("malformed RPC message: {msg}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let msg = Encoder::new()
            .u32(7)
            .i32(-2)
            .bool(true)
            .opaque(b"abcde")
            .string("inst0")
            .finish();
        // 4 + 4 + 4 + (4 + 8) + (4 + 8)
        assert_eq!(msg.len(), 36);
        assert_eq!(&msg[16..24], b"abcde\0\0\0");

        let mut d = Decoder::new(&msg);
        assert_eq!(d.u32().unwrap(), 7);
        assert_eq!(d.i32().unwrap(), -2);
        assert!(d.bool().unwrap());
        assert_eq!(d.opaque().unwrap(), b"abcde");
        assert_eq!(d.string().unwrap(), "inst0");
        assert!(d.rest().is_empty());
    }

    #[test]
    fn rejects_truncated_and_invalid_data() {
        assert!(Decoder::new(&[0, 0, 1]).u32().is_err());
        assert!(Decoder::new(&[0, 0, 0, 2]).bool().is_err());
        // Length 5 but only 4 bytes of data and padding.
        assert!(Decoder::new(&[0, 0, 0, 5, 1, 2, 3, 4]).opaque().is_err());
        assert!(Decoder::new(&[0xFF, 0xFF, 0xFF, 0xFF]).opaque().is_err());
    }
}
