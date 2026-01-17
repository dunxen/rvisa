//! USB TMC bulk transfer message handling.

use crate::error::{Error, Result};
use crate::types::StatusCode;

use super::constants::MsgId;

/// Header size for all USBTMC bulk messages.
pub const HEADER_SIZE: usize = 12;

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

    // Header
    packet[0] = MsgId::DevDepMsgOut as u8;
    packet[1] = btag;
    packet[2] = !btag;
    packet[3] = 0; // Reserved

    // Transfer size (little endian)
    packet[4..8].copy_from_slice(&transfer_size.to_le_bytes());

    // Transfer attributes (bit 0 = EOM)
    packet[8] = if eom { 0x01 } else { 0x00 };
    packet[9] = 0;
    packet[10] = 0;
    packet[11] = 0;

    // Data
    packet[HEADER_SIZE..HEADER_SIZE + data.len()].copy_from_slice(data);

    // Padding is already zero

    packet
}

/// Build a REQUEST_DEV_DEP_MSG_IN packet.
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
pub fn build_request_dev_dep_msg_in(btag: u8, max_transfer_size: u32) -> Vec<u8> {
    let mut packet = vec![0u8; HEADER_SIZE];

    packet[0] = MsgId::DevDepMsgIn as u8;
    packet[1] = btag;
    packet[2] = !btag;
    packet[3] = 0;

    packet[4..8].copy_from_slice(&max_transfer_size.to_le_bytes());

    // No termination character by default
    packet[8] = 0;
    packet[9] = 0;
    packet[10] = 0;
    packet[11] = 0;

    packet
}

/// Parse a DEV_DEP_MSG_IN response.
///
/// Returns the message data (without header).
pub fn parse_dev_dep_msg_in(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < HEADER_SIZE {
        return Err(Error::new(StatusCode::ERROR_IO)
            .with_context("response too short"));
    }

    // Verify message ID
    if data[0] != MsgId::DevDepMsgIn as u8 {
        return Err(Error::new(StatusCode::ERROR_IO)
            .with_context(format!("unexpected message ID: {}", data[0])));
    }

    // Verify bTag inverse
    let btag = data[1];
    let btag_inverse = data[2];
    if btag_inverse != !btag {
        return Err(Error::new(StatusCode::ERROR_IO)
            .with_context("bTag verification failed"));
    }

    // Get transfer size
    let transfer_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;

    // Extract data
    if data.len() < HEADER_SIZE + transfer_size {
        return Err(Error::new(StatusCode::ERROR_IO)
            .with_context("response data truncated"));
    }

    Ok(data[HEADER_SIZE..HEADER_SIZE + transfer_size].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_dev_dep_msg_out() {
        let data = b"*IDN?\n";
        let packet = build_dev_dep_msg_out(1, data, true);

        assert_eq!(packet[0], 1); // MsgID
        assert_eq!(packet[1], 1); // bTag
        assert_eq!(packet[2], !1u8); // bTagInverse
        assert_eq!(packet[8], 1); // EOM = true

        let transfer_size = u32::from_le_bytes([packet[4], packet[5], packet[6], packet[7]]);
        assert_eq!(transfer_size, 6);
    }

    #[test]
    fn test_padding() {
        // 5 bytes of data should be padded to 8 (next 4-byte boundary)
        let packet = build_dev_dep_msg_out(1, b"hello", true);
        assert_eq!(packet.len(), HEADER_SIZE + 8); // 12 + 5 + 3 padding
    }
}
