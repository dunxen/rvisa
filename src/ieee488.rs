//! IEEE 488.2 helpers.
//!
//! Instruments return binary data (waveforms, screenshots, ...) as
//! *arbitrary block* responses:
//!
//! - definite length: `#<n><length><data>`, where `<n>` is a single non-zero
//!   digit giving the number of digits in `<length>`, e.g. `#15hello`
//! - indefinite length: `#0<data>`, terminated by a newline with END
//!
//! [`Session::read_block`](crate::Session::read_block) and
//! [`Session::query_block`](crate::Session::query_block) read these directly
//! from a device. [`parse_block`] handles a response that is already in memory.

use crate::error::{Error, Result};
use crate::types::StatusCode;

/// A parsed (or partially parsed) arbitrary block header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockHeader {
    /// More bytes are needed: the header is `needed` bytes long in total.
    Incomplete {
        /// Total length of the header, in bytes.
        needed: usize,
    },
    /// A definite-length block.
    Definite {
        /// Length of the header (`#`, the digit count and the length digits).
        header_len: usize,
        /// Number of data bytes that follow the header.
        data_len: usize,
    },
    /// An indefinite-length block (`#0`): the data runs to the end of the
    /// message, minus the final newline.
    Indefinite,
}

impl BlockHeader {
    /// Length of an indefinite-length block header (`#0`).
    pub const INDEFINITE_HEADER_LEN: usize = 2;
}

fn invalid(msg: impl std::fmt::Display) -> Error {
    Error::new(StatusCode::ERROR_IO).with_context(format!("invalid IEEE 488.2 block: {msg}"))
}

/// Parse the header at the start of `data`.
///
/// `data` may be incomplete: with fewer than two bytes, or with only part of
/// the length digits, this returns [`BlockHeader::Incomplete`].
pub fn parse_block_header(data: &[u8]) -> Result<BlockHeader> {
    match data.first() {
        None => return Ok(BlockHeader::Incomplete { needed: 2 }),
        Some(b'#') => {}
        Some(&b) => {
            return Err(invalid(format!(
                "expected '#' at the start of the block, found {:?}",
                b as char
            )));
        }
    }
    let Some(&digit) = data.get(1) else {
        return Ok(BlockHeader::Incomplete { needed: 2 });
    };
    let digits = match digit {
        b'0' => return Ok(BlockHeader::Indefinite),
        b'1'..=b'9' => (digit - b'0') as usize,
        _ => {
            return Err(invalid(format!(
                "expected a digit after '#', found {:?}",
                digit as char
            )));
        }
    };

    let header_len = 2 + digits;
    let Some(len_digits) = data.get(2..header_len) else {
        return Ok(BlockHeader::Incomplete { needed: header_len });
    };
    if !len_digits.iter().all(u8::is_ascii_digit) {
        return Err(invalid("block length is not a decimal number"));
    }
    // At most 9 digits, so this always fits in a usize on 32- and 64-bit targets.
    let data_len = len_digits
        .iter()
        .fold(0usize, |n, d| n * 10 + (d - b'0') as usize);
    Ok(BlockHeader::Definite {
        header_len,
        data_len,
    })
}

/// Extract the data from a complete arbitrary block response.
///
/// For a definite-length block, anything after the data (normally the
/// response terminator) is ignored. For an indefinite-length block, one
/// trailing newline is removed.
///
/// ```
/// use rvisa::ieee488::parse_block;
///
/// assert_eq!(parse_block(b"#15hello\n").unwrap(), b"hello");
/// assert_eq!(parse_block(b"#0raw bytes\n").unwrap(), b"raw bytes");
/// assert!(parse_block(b"#15hel").is_err());
/// ```
pub fn parse_block(data: &[u8]) -> Result<&[u8]> {
    match parse_block_header(data)? {
        BlockHeader::Incomplete { .. } => Err(invalid("response ends inside the block header")),
        BlockHeader::Definite {
            header_len,
            data_len,
        } => data.get(header_len..header_len + data_len).ok_or_else(|| {
            invalid(format!(
                "header announces {data_len} bytes but only {} follow",
                data.len() - header_len
            ))
        }),
        BlockHeader::Indefinite => {
            let body = &data[BlockHeader::INDEFINITE_HEADER_LEN..];
            Ok(body.strip_suffix(b"\n").unwrap_or(body))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_incomplete() {
        assert_eq!(
            parse_block_header(b"").unwrap(),
            BlockHeader::Incomplete { needed: 2 }
        );
        assert_eq!(
            parse_block_header(b"#").unwrap(),
            BlockHeader::Incomplete { needed: 2 }
        );
        assert_eq!(
            parse_block_header(b"#41").unwrap(),
            BlockHeader::Incomplete { needed: 6 }
        );
    }

    #[test]
    fn header_complete() {
        assert_eq!(
            parse_block_header(b"#15hello").unwrap(),
            BlockHeader::Definite {
                header_len: 3,
                data_len: 5
            }
        );
        assert_eq!(
            parse_block_header(b"#9000001024").unwrap(),
            BlockHeader::Definite {
                header_len: 11,
                data_len: 1024
            }
        );
        assert_eq!(parse_block_header(b"#0").unwrap(), BlockHeader::Indefinite);
    }

    #[test]
    fn header_invalid() {
        for bad in [&b"x"[..], b"#x", b"#2a1", b" #15hello"] {
            let err = parse_block_header(bad).unwrap_err();
            assert_eq!(err.code(), StatusCode::ERROR_IO);
        }
    }

    #[test]
    fn block_data() {
        assert_eq!(parse_block(b"#15hello").unwrap(), b"hello");
        assert_eq!(parse_block(b"#15hello\n").unwrap(), b"hello");
        assert_eq!(parse_block(b"#10\n").unwrap(), b"");
        assert_eq!(parse_block(b"#14\n\n\0\xff\n").unwrap(), b"\n\n\0\xff");
        assert_eq!(parse_block(b"#0abc\n").unwrap(), b"abc");
        assert_eq!(parse_block(b"#0abc").unwrap(), b"abc");
        assert!(parse_block(b"#16hello").is_err());
        assert!(parse_block(b"#3").is_err());
    }
}
