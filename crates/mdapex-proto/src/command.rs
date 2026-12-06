//! Report payloads and reply parsers. Payloads exclude the report ID (always 0); the transport
//! adds it.
//!
//! Only **read-only** commands exist so far. Commands that change the keyboard are added one at a
//! time, each after review, and never as a generic "send these bytes".

use std::fmt;

use crate::flash::{CHUNK_LEN, PROFILE_FS, Slot};

/// Output/input report payload length.
pub const OUTPUT_LEN: usize = 64;
/// Feature report payload length.
pub const FEATURE_LEN: usize = 644;

pub type Output = [u8; OUTPUT_LEN];
pub type Feature = [u8; FEATURE_LEN];

const CMD_FLASH_READ: u8 = 0x83;
const CMD_FW_VERSION: u8 = 0x90;
const CMD_READ_LAYOUT: u8 = 0xF2;
const CMD_READ_REGION: u8 = 0xF5;

/// Every command byte this module can build. Checked by a test against a deny-list.
pub const BUILT_COMMANDS: &[u8] = &[CMD_FLASH_READ, CMD_FW_VERSION, CMD_READ_LAYOUT, CMD_READ_REGION];

fn output(bytes: &[u8]) -> Output {
    let mut r = [0u8; OUTPUT_LEN];
    r[..bytes.len()].copy_from_slice(bytes);
    r
}

/// Ask for the firmware version string. Reply: `90 00 <ASCII, zero padded>`.
pub fn fw_version() -> Output {
    output(&[CMD_FW_VERSION, 0x00])
}

/// Ask for the layout id. Reply: `F2 <err> <layout>`.
pub fn read_layout() -> Output {
    output(&[CMD_READ_LAYOUT, 0x00])
}

/// Ask for the region id. Reply: `F5 <err> <region>`.
pub fn read_region() -> Output {
    output(&[CMD_READ_REGION, 0x00])
}

/// Request one 500-byte chunk of a profile slot (sent as a feature report; the data comes back
/// with a feature GET_REPORT, parsed by [`parse_flash_read`]).
pub fn flash_read(slot: Slot, offset: u32) -> Feature {
    let mut r = [0u8; FEATURE_LEN];
    r[0] = CMD_FLASH_READ;
    r[1] = PROFILE_FS;
    r[2] = slot.file_id();
    r[3..5].copy_from_slice(&(CHUNK_LEN as u16).to_le_bytes());
    r[5..9].copy_from_slice(&offset.to_le_bytes());
    r
}

/// A reply that is not what was expected.
#[derive(Debug, PartialEq, Eq)]
pub enum ReplyError {
    /// The reply echoes a different command.
    WrongCommand { expected: u8, got: u8 },
    /// The keyboard reported an error (non-zero status byte).
    Status { command: u8, status: u8 },
}

impl fmt::Display for ReplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReplyError::WrongCommand { expected, got } => {
                write!(f, "reply to command {got:02x}, expected {expected:02x}")
            }
            ReplyError::Status { command, status } => {
                write!(f, "keyboard returned status {status:02x} for command {command:02x}")
            }
        }
    }
}

impl std::error::Error for ReplyError {}

fn check(reply: &[u8], command: u8) -> Result<(), ReplyError> {
    if reply[0] != command {
        return Err(ReplyError::WrongCommand { expected: command, got: reply[0] });
    }
    if reply[1] != 0 {
        return Err(ReplyError::Status { command, status: reply[1] });
    }
    Ok(())
}

pub fn parse_fw_version(reply: &Output) -> Result<String, ReplyError> {
    check(reply, CMD_FW_VERSION)?;
    let text = &reply[2..];
    let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
    Ok(String::from_utf8_lossy(&text[..end]).into_owned())
}

pub fn parse_layout(reply: &Output) -> Result<u8, ReplyError> {
    check(reply, CMD_READ_LAYOUT)?;
    Ok(reply[2])
}

pub fn parse_region(reply: &Output) -> Result<u8, ReplyError> {
    check(reply, CMD_READ_REGION)?;
    Ok(reply[2])
}

/// The 500 data bytes of a flash-read reply (`83 00 <data>`).
pub fn parse_flash_read(reply: &Feature) -> Result<&[u8], ReplyError> {
    check(reply, CMD_FLASH_READ)?;
    Ok(&reply[2..2 + CHUNK_LEN])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn flash_read_matches_capture() {
        // GG at start-up: read slot 0x80 at offset 0, then slot 0x80 at offset 500.
        assert_eq!(&flash_read(Slot::Slot0, 0)[..9], &hex("830180f40100000000")[..]);
        assert_eq!(&flash_read(Slot::Slot0, 500)[..9], &hex("830180f401f4010000")[..]);
        assert!(flash_read(Slot::Slot0, 0)[9..].iter().all(|&b| b == 0));
    }

    #[test]
    fn parses_captured_replies() {
        assert_eq!(parse_fw_version(&output(&hex("9000312e31392e37"))).unwrap(), "1.19.7");
        assert_eq!(parse_layout(&output(&hex("f20001"))).unwrap(), 1);
        assert_eq!(parse_region(&output(&hex("f50001"))).unwrap(), 1);
    }

    #[test]
    fn rejects_wrong_echo_and_error_status() {
        assert_eq!(
            parse_layout(&output(&hex("f50001"))),
            Err(ReplyError::WrongCommand { expected: 0xF2, got: 0xF5 })
        );
        assert_eq!(
            parse_layout(&output(&hex("f20101"))),
            Err(ReplyError::Status { command: 0xF2, status: 1 })
        );
    }

    #[test]
    fn builds_no_dangerous_command() {
        // Flash erase/write, region write (writes flash every call), firmware update.
        const DENY: &[u8] = &[0x02, 0x03, 0x75];
        for c in BUILT_COMMANDS {
            assert!(!DENY.contains(c), "command {c:02x} is not allowed in the read-only build");
        }
    }
}
