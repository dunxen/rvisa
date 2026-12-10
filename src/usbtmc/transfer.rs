//! USB TMC bulk transfer message handling.

use crate::error::{Error, Result};
use crate::types::StatusCode;

use super::constants::MsgId;

/// Header size for all USBTMC bulk messages.
pub const HEADER_SIZE: usize = 12;

/// Parsed DEV_DEP_MSG_IN response.
#[derive(Debug, Clone)]
pub struct MsgInResponse {
    /// Payload bytes (header stripped).
    pub data: Vec<u8>,
    /// bTag echoed by the device; must match the request's.
    pub btag: u8,
    /// End-of-message bit from bmTransferAttributes (bit 0).
    pub eom: bool,
    /// The transfer ended on the termination character, which is the last
    /// data byte (bmTransferAttributes bit 1).
    pub term_char: bool,
}

/// Build a DEV_DEP_MSG_OUT packet.
///
/// Format:
/// - Byte 0: MsgID (1)
/// - Byte 1: bTag
/// - Byte 2: bTagInverse (~bTag)
/// - Byte 3: Reserved
/// - Bytes 4-7: TransferSize (little endian)
/// - Byte 8: bmTransferAttributes (bit 0 = EOM)
/// - Bytes 9-11: Reserved
/// - Bytes 12+: Message data (padded to 4-byte boundary)
pub fn build_dev_dep_msg_out(btag: u8, data: &[u8], eom: bool) -> Vec<u8> {
    let transfer_size = data.len() as u32;
    let padding = (4 - (data.len() % 4)) % 4;
    let total_size = HEADER_SIZE + data.len() + padding;

    let mut packet = vec![0u8; total_size];

    packet[0] = MsgId::DevDepMsgOut as u8;
    packet[1] = btag;
    packet[2] = !btag;
    packet[3] = 0;

    packet[4..8].copy_from_slice(&transfer_size.to_le_bytes());

    packet[8] = if eom { 0x01 } else { 0x00 };
    packet[9] = 0;
    packet[10] = 0;
    packet[11] = 0;

    packet[HEADER_SIZE..HEADER_SIZE + data.len()].copy_from_slice(data);

    packet
}

/// Build a REQUEST_DEV_DEP_MSG_IN packet.
///
/// When `term_char` is `Some(c)`, bmTransferAttributes bit 1 (TermCharEnabled) is set
/// and byte 9 carries the termination character, so the device stops the transfer
/// as soon as it sees `c` in the outgoing data (USBTMC 1.00 §3.2.2).
///
/// Format:
/// - Byte 0: MsgID (2)
/// - Byte 1: bTag
/// - Byte 2: bTagInverse (~bTag)
/// - Byte 3: Reserved
/// - Bytes 4-7: TransferSize (max bytes to read)
/// - Byte 8: bmTransferAttributes (bit 1 = TermCharEnabled)
/// - Byte 9: TermChar
/// - Bytes 10-11: Reserved
pub fn build_request_dev_dep_msg_in(
    btag: u8,
    max_transfer_size: u32,
    term_char: Option<u8>,
) -> Vec<u8> {
    let mut packet = vec![0u8; HEADER_SIZE];

    packet[0] = MsgId::DevDepMsgIn as u8;
    packet[1] = btag;
    packet[2] = !btag;
    packet[3] = 0;

    packet[4..8].copy_from_slice(&max_transfer_size.to_le_bytes());

    match term_char {
        Some(c) => {
            packet[8] = 0x02;
            packet[9] = c;
        }
        None => {
            packet[8] = 0;
            packet[9] = 0;
        }
    }
    packet[10] = 0;
    packet[11] = 0;

    packet
}

/// Header of a DEV_DEP_MSG_IN response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MsgInHeader {
    /// bTag echoed by the device.
    pub btag: u8,
    /// Number of message bytes that follow the header.
    pub transfer_size: usize,
    /// End-of-message bit (bmTransferAttributes bit 0).
    pub eom: bool,
    /// Ended on the termination character (bmTransferAttributes bit 1).
    pub term_char: bool,
}

impl MsgInHeader {
    /// Header plus data, without alignment padding.
    pub fn message_len(&self) -> usize {
        HEADER_SIZE + self.transfer_size
    }
}

/// Parse the 12-byte header at the start of a DEV_DEP_MSG_IN response.
pub fn parse_dev_dep_msg_in_header(data: &[u8]) -> Result<MsgInHeader> {
    if data.len() < HEADER_SIZE {
        return Err(Error::new(StatusCode::ERROR_IO).with_context("response too short"));
    }

    if data[0] != MsgId::DevDepMsgIn as u8 {
        return Err(Error::new(StatusCode::ERROR_IO)
            .with_context(format!("unexpected message ID: {}", data[0])));
    }

    let btag = data[1];
    if data[2] != !btag {
        return Err(Error::new(StatusCode::ERROR_IO).with_context("bTag verification failed"));
    }

    Ok(MsgInHeader {
        btag,
        transfer_size: u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize,
        eom: (data[8] & 0x01) != 0,
        term_char: (data[8] & 0x02) != 0,
    })
}

/// Parse a complete DEV_DEP_MSG_IN response.
pub fn parse_dev_dep_msg_in(data: &[u8]) -> Result<MsgInResponse> {
    let header = parse_dev_dep_msg_in_header(data)?;
    if data.len() < header.message_len() {
        return Err(Error::new(StatusCode::ERROR_IO).with_context("response data truncated"));
    }

    Ok(MsgInResponse {
        data: data[HEADER_SIZE..header.message_len()].to_vec(),
        btag: header.btag,
        eom: header.eom,
        term_char: header.term_char,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_dev_dep_msg_out() {
        let data = b"*IDN?\n";
        let packet = build_dev_dep_msg_out(1, data, true);

        assert_eq!(packet[0], 1);
        assert_eq!(packet[1], 1);
        assert_eq!(packet[2], !1u8);
        assert_eq!(packet[8], 1);

        let transfer_size = u32::from_le_bytes([packet[4], packet[5], packet[6], packet[7]]);
        assert_eq!(transfer_size, 6);
    }

    #[test]
    fn test_padding() {
        let packet = build_dev_dep_msg_out(1, b"hello", true);
        assert_eq!(packet.len(), HEADER_SIZE + 8);
    }

    #[test]
    fn test_request_dev_dep_msg_in_no_termchar() {
        let packet = build_request_dev_dep_msg_in(7, 1024, None);
        assert_eq!(packet[0], 2);
        assert_eq!(packet[1], 7);
        assert_eq!(packet[8], 0);
        assert_eq!(packet[9], 0);
    }

    #[test]
    fn test_request_dev_dep_msg_in_with_termchar() {
        let packet = build_request_dev_dep_msg_in(3, 4096, Some(b'\n'));
        assert_eq!(packet[8], 0x02);
        assert_eq!(packet[9], b'\n');
    }

    #[test]
    fn test_parse_dev_dep_msg_in_eom() {
        let mut packet = vec![0u8; HEADER_SIZE + 3];
        packet[0] = MsgId::DevDepMsgIn as u8;
        packet[1] = 5;
        packet[2] = !5u8;
        packet[4..8].copy_from_slice(&3u32.to_le_bytes());
        packet[8] = 0x01;
        packet[HEADER_SIZE..].copy_from_slice(b"abc");

        let resp = parse_dev_dep_msg_in(&packet).unwrap();
        assert_eq!(resp.data, b"abc");
        assert!(resp.eom);
    }

    #[test]
    fn test_parse_dev_dep_msg_in_not_eom() {
        let mut packet = vec![0u8; HEADER_SIZE + 2];
        packet[0] = MsgId::DevDepMsgIn as u8;
        packet[1] = 9;
        packet[2] = !9u8;
        packet[4..8].copy_from_slice(&2u32.to_le_bytes());
        packet[8] = 0x00;
        packet[HEADER_SIZE..].copy_from_slice(b"xy");

        let resp = parse_dev_dep_msg_in(&packet).unwrap();
        assert_eq!(resp.data, b"xy");
        assert!(!resp.eom);
    }

    #[test]
    fn test_parse_dev_dep_msg_in_term_char_and_btag() {
        let mut packet = vec![0u8; HEADER_SIZE + 4];
        packet[0] = MsgId::DevDepMsgIn as u8;
        packet[1] = 42;
        packet[2] = !42u8;
        packet[4..8].copy_from_slice(&2u32.to_le_bytes());
        packet[8] = 0x02;
        packet[HEADER_SIZE..HEADER_SIZE + 2].copy_from_slice(b"a\n");

        let resp = parse_dev_dep_msg_in(&packet).unwrap();
        assert_eq!(resp.btag, 42);
        assert!(resp.term_char);
        assert!(!resp.eom);
        // Alignment padding after TransferSize bytes is not data.
        assert_eq!(resp.data, b"a\n");
    }
}
