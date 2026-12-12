//! Builders for the profile-slot flash write: erase (`02`), write chunk (`03`), validate (`B1`).
//! Captured from GG saving slot 1 (✅): `02 01 81` → 25 × `03 01 81 f401 <offset> <500 bytes>` →
//! `B1 01`, replies `02 00` and `B1 00 01 01`.
//!
//! **Not sendable to the keyboard.** These reports are deliberately absent from the HID
//! transport's allow-list: [`crate::command::validate_output`] and
//! [`crate::command::validate_feature`] refuse every one of them (a test holds this), so the real
//! transport cannot send them. Only the mock transport accepts them, through [`validate_output`]
//! and [`validate_feature`] here, to test the write path, its checks and its recovery (DESIGN
//! M0.5). Moving them onto the HID allow-list is DESIGN M4, on the user's machine, after review.
//!
//! As everywhere in this crate, the file id comes from [`Slot`], so only profile slots
//! (`0x80..=0x84`) can be named; the firmware image (`01 02`) cannot.

use crate::command::{FEATURE_LEN, Feature, OUTPUT_LEN, Output, ReplyError};
use crate::flash::{CHUNK_LEN, IMAGE_LEN, PROFILE_FS, Slot};

const CMD_ERASE: u8 = 0x02;
const CMD_WRITE: u8 = 0x03;
const CMD_VALIDATE: u8 = 0xB1;

/// Command bytes this module builds.
pub const WRITE_COMMANDS: &[u8] = &[CMD_ERASE, CMD_WRITE, CMD_VALIDATE];

/// How long the erase reply may take. Observed: about 130 ms. DESIGN section 3: wait up to 5 s.
pub const ERASE_TIMEOUT_MS: u64 = 5000;

fn output(bytes: &[u8]) -> Output {
    let mut r = [0u8; OUTPUT_LEN];
    r[..bytes.len()].copy_from_slice(bytes);
    r
}

/// Erase a profile slot: output report `02 01 <file>`. Reply `02 00`. After this the slot is
/// empty until all 25 chunks and `B1` have gone through.
pub fn erase(slot: Slot) -> Output {
    output(&[CMD_ERASE, PROFILE_FS, slot.file_id()])
}

/// Write one 500-byte chunk: feature report `03 01 <file> f401 <offset u32 LE> <500 bytes>`,
/// zero padded. No reply. `offset` must be one of [`crate::flash::chunk_offsets`]; anything else
/// returns `None`.
pub fn write_chunk(slot: Slot, offset: u32, data: &[u8]) -> Option<Feature> {
    let off = offset as usize;
    if data.len() != CHUNK_LEN || !off.is_multiple_of(CHUNK_LEN) || off + CHUNK_LEN > IMAGE_LEN {
        return None;
    }
    let mut r = [0u8; FEATURE_LEN];
    r[0] = CMD_WRITE;
    r[1] = PROFILE_FS;
    r[2] = slot.file_id();
    r[3..5].copy_from_slice(&(CHUNK_LEN as u16).to_le_bytes());
    r[5..9].copy_from_slice(&offset.to_le_bytes());
    r[9..9 + CHUNK_LEN].copy_from_slice(data);
    Some(r)
}

/// Ask the firmware to validate a slot after writing it: output report `B1 <index>`. Reply
/// `B1 00 01 01` for GG's write of slot 1; what bytes 2..3 mean is unknown (DESIGN 9, question 5).
pub fn validate_profile(slot: Slot) -> Output {
    output(&[CMD_VALIDATE, slot.index()])
}

fn check(reply: &Output, command: u8) -> Result<(), ReplyError> {
    if reply[0] != command {
        return Err(ReplyError::WrongCommand {
            expected: command,
            got: reply[0],
        });
    }
    if reply[1] != 0 {
        return Err(ReplyError::Status {
            command,
            status: reply[1],
        });
    }
    Ok(())
}

/// Reply to [`erase`]: `02 00`.
pub fn parse_erase(reply: &Output) -> Result<(), ReplyError> {
    check(reply, CMD_ERASE)
}

/// Reply to [`validate_profile`]: `B1 00 <x> <y>`. Returns `(x, y)` uninterpreted (`01 01` seen).
pub fn parse_validate(reply: &Output) -> Result<(u8, u8), ReplyError> {
    check(reply, CMD_VALIDATE)?;
    Ok((reply[2], reply[3]))
}

/// The shape check for the output reports of this module (`02 01 <80..=84>`, `B1 <0..=4>`, zero
/// padded). **For the mock transport only**; the HID transport uses
/// [`crate::command::validate_output`], which refuses these.
pub fn validate_output(r: &Output) -> Result<(), String> {
    let (ok, end) = match r[0] {
        CMD_ERASE => (
            r[1] == PROFILE_FS && Slot::ALL.iter().any(|s| s.file_id() == r[2]),
            3,
        ),
        CMD_VALIDATE => (r[1] <= 4, 2),
        _ => (false, 0),
    };
    if !ok || r[end..].iter().any(|&b| b != 0) {
        return Err(format!(
            "output report {:02x?} is not a profile-slot write command",
            &r[..4]
        ));
    }
    Ok(())
}

/// The shape check for [`write_chunk`] reports. **For the mock transport only.**
pub fn validate_feature(r: &Feature) -> Result<(), String> {
    let size = u16::from_le_bytes([r[3], r[4]]) as usize;
    let offset = u32::from_le_bytes([r[5], r[6], r[7], r[8]]) as usize;
    let ok = r[0] == CMD_WRITE
        && r[1] == PROFILE_FS
        && Slot::ALL.iter().any(|s| s.file_id() == r[2])
        && size == CHUNK_LEN
        && offset.is_multiple_of(CHUNK_LEN)
        && offset + CHUNK_LEN <= IMAGE_LEN
        && r[9 + CHUNK_LEN..].iter().all(|&b| b == 0);
    if !ok {
        return Err(format!(
            "feature report {:02x?} is not a profile-slot chunk write",
            &r[..9]
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command;
    use crate::flash::chunk_offsets;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn match_the_captured_save() {
        // GG saving slot 1: 02 01 81, then 03 01 81 f401 <offset>, then B1 01.
        assert_eq!(erase(Slot::Slot1), output(&hex("020181")));
        assert_eq!(validate_profile(Slot::Slot1), output(&hex("b101")));
        let data = [0x5A; CHUNK_LEN];
        let c = write_chunk(Slot::Slot1, 500, &data).unwrap();
        assert_eq!(&c[..9], &hex("030181f401f4010000")[..]);
        assert_eq!(&c[9..509], &data[..]);
        assert!(c[509..].iter().all(|&b| b == 0));
        assert_eq!(
            &write_chunk(Slot::Slot1, 12000, &data).unwrap()[..9],
            &hex("030181f401e02e0000")[..]
        );
    }

    #[test]
    fn chunk_arguments_are_checked() {
        let data = [0u8; CHUNK_LEN];
        assert!(write_chunk(Slot::Slot0, 12500, &data).is_none());
        assert!(write_chunk(Slot::Slot0, 1, &data).is_none());
        assert!(write_chunk(Slot::Slot0, 0, &data[..499]).is_none());
        for off in chunk_offsets() {
            validate_feature(&write_chunk(Slot::Slot4, off, &data).unwrap()).unwrap();
        }
    }

    /// The safety property of this module: the HID transport's validators refuse every report it
    /// can build, for every slot and chunk.
    #[test]
    fn the_hid_allow_list_refuses_all_of_them() {
        let data = [0xFF; CHUNK_LEN];
        for s in Slot::ALL {
            assert!(command::validate_output(&erase(s)).is_err());
            assert!(command::validate_output(&validate_profile(s)).is_err());
            for off in chunk_offsets() {
                assert!(command::validate_feature(&write_chunk(s, off, &data).unwrap()).is_err());
            }
            // ... while the mock-only check accepts them.
            validate_output(&erase(s)).unwrap();
            validate_output(&validate_profile(s)).unwrap();
        }
        for c in WRITE_COMMANDS {
            assert!(!command::BUILT_COMMANDS.contains(c));
        }
    }

    #[test]
    fn mock_checks_refuse_the_firmware_file_and_junk() {
        for bad in [
            "020102", "020180ff", "020185", "0201", "b105", "b101ff", "75", "030181",
        ] {
            assert!(validate_output(&output(&hex(bad))).is_err(), "{bad}");
        }
        let data = [0u8; CHUNK_LEN];
        let mut fw = write_chunk(Slot::Slot0, 0, &data).unwrap();
        fw[2] = 0x02; // firmware image file
        assert!(validate_feature(&fw).is_err());
        let mut junk = write_chunk(Slot::Slot0, 0, &data).unwrap();
        junk[600] = 1;
        assert!(validate_feature(&junk).is_err());
        let mut read = write_chunk(Slot::Slot0, 0, &data).unwrap();
        read[0] = 0x83;
        assert!(validate_feature(&read).is_err());
    }

    #[test]
    fn replies() {
        assert_eq!(parse_erase(&output(&hex("0200"))), Ok(()));
        assert_eq!(
            parse_erase(&output(&hex("0201"))),
            Err(ReplyError::Status {
                command: 2,
                status: 1
            })
        );
        assert_eq!(parse_validate(&output(&hex("b1000101"))), Ok((1, 1)));
        assert!(parse_validate(&output(&hex("b2000101"))).is_err());
    }
}
