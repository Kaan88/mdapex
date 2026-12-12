//! Report payloads and reply parsers. Payloads exclude the report ID (always 0); the transport
//! adds it.
//!
//! Two groups of commands exist:
//! - **read-only**: firmware version (`90`), layout (`F2`), region (`F5`), flash read (`83`);
//! - **volatile** (RAM only, no flash): load a profile slot (`B2`), the profile volatile flag
//!   (`34`), live actuation (`38 61`, layer 0), direct OLED (`1F 81/82`) and RGB (`40/41`).
//!
//! Commands that change the keyboard are added one at a time, each after review, and never as a
//! generic "send these bytes". Flash erase/write (`02`, `03`) and region write (`75`) cannot be
//! built at all; a test holds every builder to an allow-list.

use std::fmt;

use crate::actuation::ActuationTable;
use crate::flash::{CHUNK_LEN, IMAGE_LEN, PROFILE_FS, Slot};
use crate::keys::{Key, NUM_ANALOG_KEYS};
use crate::oled::{FRAME_LEN, Frame};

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
const CMD_LOAD_PROFILE: u8 = 0xB2;
const CMD_SET_VOLATILE: u8 = 0x34;
const CMD_LIVE: u8 = 0x38;
/// `38 61`: actuation thresholds (the descriptor's `hall_thresholds`).
const LIVE_HALL_THRESHOLDS: u8 = 0x61;
/// Layer byte of `38 61`: 0 = main actuation (captured). Layer 2 (second actuation) is not built.
const THRESHOLD_LAYER_MAIN: u8 = 0x00;
const CMD_OLED: u8 = 0x1F;
const OLED_DIRECT_WRITE: u8 = 0x81;
const OLED_STOP_DIRECT_WRITE: u8 = 0x82;
const CMD_RGB_DIRECT: u8 = 0x40;
const CMD_RGB_CLEAR: u8 = 0x41;

/// Report capacity for `40 <n> (hid, r, g, b) × n`. Each entry must address a distinct lit key.
pub const MAX_RGB_KEYS: usize = (FEATURE_LEN - 2) / 4;

/// Command bytes of the read-only commands.
pub const READ_ONLY_COMMANDS: &[u8] = &[
    CMD_FLASH_READ,
    CMD_FW_VERSION,
    CMD_READ_LAYOUT,
    CMD_READ_REGION,
];
/// Command bytes of the volatile (RAM-only) commands.
pub const VOLATILE_COMMANDS: &[u8] = &[
    CMD_LOAD_PROFILE,
    CMD_SET_VOLATILE,
    CMD_LIVE,
    CMD_OLED,
    CMD_RGB_DIRECT,
    CMD_RGB_CLEAR,
];
/// Every command byte this module can build: exactly the two lists above. A test checks every
/// builder against it.
pub const BUILT_COMMANDS: &[u8] = &[
    CMD_FLASH_READ,
    CMD_FW_VERSION,
    CMD_READ_LAYOUT,
    CMD_READ_REGION,
    CMD_LOAD_PROFILE,
    CMD_SET_VOLATILE,
    CMD_LIVE,
    CMD_OLED,
    CMD_RGB_DIRECT,
    CMD_RGB_CLEAR,
];
/// The only `38 xx` sub-command this module can build.
pub const LIVE_SUBCOMMANDS: &[u8] = &[LIVE_HALL_THRESHOLDS];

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

/// Load (activate) a profile slot: `B2 <index 0..=4>`, an output report. Reply `B2 00 <x>`
/// (GG at start-up and after every save: `B2 01` → `B2 00 01`, about 19 ms).
/// RAM only as far as is known; GG sends it on every start-up.
pub fn load_profile(slot: Slot) -> Output {
    output(&[CMD_LOAD_PROFILE, slot.index()])
}

/// Set the profile volatile flag: `34 00` or `34 01`, an output report. GG sends `34 00` after a
/// save and at start-up (reply `34 00`); `34 01` is what its `post_deploy_onboard` sends for a
/// deploy that is not saved to a slot (descriptor only, never captured).
pub fn set_volatile(volatile: bool) -> Output {
    output(&[CMD_SET_VOLATILE, volatile as u8])
}

/// Live actuation thresholds for all 68 analog keys, main layer: feature report
/// `38 61 44 00 (hid, h, l) × 68`, zero padded. The keyboard sends no reply. RAM only: lost on
/// `B2` or a power cycle.
pub fn live_actuation(table: &ActuationTable) -> Feature {
    let mut r = [0u8; FEATURE_LEN];
    r[..4].copy_from_slice(&[
        CMD_LIVE,
        LIVE_HALL_THRESHOLDS,
        NUM_ANALOG_KEYS as u8,
        THRESHOLD_LAYER_MAIN,
    ]);
    for (i, (hid, h, l)) in table.triples().enumerate() {
        r[4 + 3 * i..7 + 3 * i].copy_from_slice(&[hid, h, l]);
    }
    r
}

/// Temporary OLED image: `1F 81 <640 packed bytes>`, with two zero bytes after the frame.
/// Hardware accepted stored-image packing, held the image until restore, and sent no reply.
pub fn oled_direct_write(frame: &Frame) -> Feature {
    let mut r = [0u8; FEATURE_LEN];
    r[..2].copy_from_slice(&[CMD_OLED, OLED_DIRECT_WRITE]);
    r[2..2 + FRAME_LEN].copy_from_slice(frame.as_bytes());
    r
}

/// Restore the profile OLED image: `1F 82`. Reply `1F 00 82`.
pub fn oled_stop_direct_write() -> Output {
    output(&[CMD_OLED, OLED_STOP_DIRECT_WRITE])
}

/// A key colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// Per-key direct RGB: `40 <n> (hid, r, g, b) × n`, zero padded. Uses the default HID usage
/// of each LED key in the supplied order. The hardware test changed A until clear, left the
/// other keys on their onboard lighting, and saw no reply.
pub fn rgb_direct(colours: &[(Key, Rgb)]) -> Result<Feature, String> {
    if colours.len() > MAX_RGB_KEYS {
        return Err(format!(
            "{} RGB entries, at most {MAX_RGB_KEYS} fit in one report",
            colours.len()
        ));
    }
    let mut r = [0u8; FEATURE_LEN];
    r[..2].copy_from_slice(&[CMD_RGB_DIRECT, colours.len() as u8]);
    for (entry, (key, rgb)) in r[2..].as_chunks_mut::<4>().0.iter_mut().zip(colours) {
        *entry = [key.default_hid(), rgb.r, rgb.g, rgb.b];
    }
    validate_feature(&r)?;
    Ok(r)
}

/// Clear direct RGB and return to onboard lighting: `41`. Reply `41 00`.
pub fn rgb_clear() -> Output {
    output(&[CMD_RGB_CLEAR])
}

/// Whether an output report may be sent, byte for byte in shape: `90 00`, `F2 00`, `F5 00`,
/// `B2 <0..=4>`, `34 00`, `1F 82`, `41`, all zero after that. `34 01` is refused here until a
/// capture shows what it does. The HID transport calls this
/// on every report before it reaches the device, so nothing else can be sent even by code that
/// bypasses the builders.
pub fn validate_output(r: &Output) -> Result<(), String> {
    let shape_ok = match (r[0], r[1]) {
        (CMD_FW_VERSION | CMD_READ_LAYOUT | CMD_READ_REGION | CMD_RGB_CLEAR, 0x00) => true,
        (CMD_LOAD_PROFILE, idx) => idx <= 4,
        (CMD_SET_VOLATILE, v) => v == 0,
        (CMD_OLED, OLED_STOP_DIRECT_WRITE) => true,
        _ => false,
    };
    if !shape_ok || r[2..].iter().any(|&b| b != 0) {
        return Err(format!(
            "output report {:02x?} is not on the allow-list",
            &r[..4]
        ));
    }
    Ok(())
}

/// Whether a feature report is one this module builds: a profile-slot flash read
/// (`83 01 <80..=84> f401 <offset, multiple of 500, < 12500>`), main-layer live actuation
/// (`38 61 44 00`, all 68 keys and table thresholds), a direct OLED frame (`1F 81`), or direct
/// RGB (`40`, one or more distinct LED keys).
/// Everything after the payload must be zero. Called by the HID transport, like
/// [`validate_output`].
pub fn validate_feature(r: &Feature) -> Result<(), String> {
    let refuse = |why: &str| {
        Err(format!(
            "feature report {:02x?} is not on the allow-list ({why})",
            &r[..9]
        ))
    };
    let end = match (r[0], r[1]) {
        (CMD_FLASH_READ, PROFILE_FS) => {
            let size = u16::from_le_bytes([r[3], r[4]]) as usize;
            let offset = u32::from_le_bytes([r[5], r[6], r[7], r[8]]) as usize;
            if !Slot::ALL.iter().any(|s| s.file_id() == r[2]) {
                return refuse("not a profile slot file");
            }
            if size != CHUNK_LEN
                || !offset.is_multiple_of(CHUNK_LEN)
                || offset > IMAGE_LEN - CHUNK_LEN
            {
                return refuse("chunk size or offset");
            }
            9
        }
        (CMD_LIVE, LIVE_HALL_THRESHOLDS) => {
            if r[2..4] != [NUM_ANALOG_KEYS as u8, THRESHOLD_LAYER_MAIN] {
                return refuse("key count or layer");
            }
            let body = &r[4..4 + 3 * NUM_ANALOG_KEYS];
            for (t, hid) in body.chunks(3).zip(crate::keys::analog_hids_sorted()) {
                if t[0] != hid {
                    return refuse("key order");
                }
                if crate::actuation::Level::from_thresholds(t[1], t[2]).map(|l| l.thresholds())
                    != Some((t[1], t[2]))
                {
                    return refuse("thresholds not from the level table");
                }
            }
            4 + 3 * NUM_ANALOG_KEYS
        }
        (CMD_OLED, OLED_DIRECT_WRITE) => 2 + FRAME_LEN,
        (CMD_RGB_DIRECT, n) => {
            if !(1..=MAX_RGB_KEYS).contains(&usize::from(n)) {
                return refuse("RGB key count");
            }
            let end = 2 + 4 * usize::from(n);
            let mut seen = [false; 256];
            for entry in r[2..end].as_chunks::<4>().0 {
                let hid = entry[0];
                if !Key::from_hid(hid).is_some_and(|key| !key.is_oled_key()) {
                    return refuse("RGB entry does not address an LED key");
                }
                if std::mem::replace(&mut seen[usize::from(hid)], true) {
                    return refuse("duplicate RGB key");
                }
            }
            end
        }
        _ => return refuse("command"),
    };
    if r[end..].iter().any(|&b| b != 0) {
        return refuse("non-zero padding");
    }
    Ok(())
}

/// A reply that is not what was expected.
#[derive(Debug, PartialEq, Eq)]
pub enum ReplyError {
    /// The reply echoes a different command.
    WrongCommand { expected: u8, got: u8 },
    /// The reply echoes a different sub-command.
    WrongSubcommand { expected: u8, got: u8 },
    /// The keyboard reported an error (non-zero status byte).
    Status { command: u8, status: u8 },
}

impl fmt::Display for ReplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReplyError::WrongCommand { expected, got } => {
                write!(f, "reply to command {got:02x}, expected {expected:02x}")
            }
            ReplyError::WrongSubcommand { expected, got } => {
                write!(f, "reply to sub-command {got:02x}, expected {expected:02x}")
            }
            ReplyError::Status { command, status } => {
                write!(
                    f,
                    "keyboard returned status {status:02x} for command {command:02x}"
                )
            }
        }
    }
}

impl std::error::Error for ReplyError {}

fn check(reply: &[u8], command: u8) -> Result<(), ReplyError> {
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

/// Reply to [`load_profile`]: `B2 00 <x>`. Returns `x` uninterpreted. It was `01` after `B2 01`,
/// so it is probably the slot index, but that is one observation, not a fact: callers report it
/// rather than rely on it. (Byte 2 means different things for different commands: `1F 82`
/// answers `1F 00 82`.)
pub fn parse_load_profile(reply: &Output) -> Result<u8, ReplyError> {
    check(reply, CMD_LOAD_PROFILE)?;
    Ok(reply[2])
}

/// Reply to [`set_volatile`]: `34 00`. Byte 1 is read as a status, like every other reply seen
/// (`B2 00 01`, `B1 00 01 01`, `F5 00 01`, `1F 00 82`: command, status, payload). Only the reply
/// to `34 00` has been seen, so callers should also show the raw reply.
pub fn parse_set_volatile(reply: &Output) -> Result<(), ReplyError> {
    check(reply, CMD_SET_VOLATILE)
}

/// Reply to [`oled_stop_direct_write`]: `1F 00 82`, with status before the sub-command echo.
pub fn parse_oled_stop_direct_write(reply: &Output) -> Result<(), ReplyError> {
    check(reply, CMD_OLED)?;
    if reply[2] != OLED_STOP_DIRECT_WRITE {
        return Err(ReplyError::WrongSubcommand {
            expected: OLED_STOP_DIRECT_WRITE,
            got: reply[2],
        });
    }
    Ok(())
}

/// Reply to [`rgb_clear`]: opcode `41` followed by status `00` on success.
pub fn parse_rgb_clear(reply: &Output) -> Result<(), ReplyError> {
    check(reply, CMD_RGB_CLEAR)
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
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn flash_read_matches_capture() {
        // GG at start-up: read slot 0x80 at offset 0, then slot 0x80 at offset 500.
        assert_eq!(
            &flash_read(Slot::Slot0, 0)[..9],
            &hex("830180f40100000000")[..]
        );
        assert_eq!(
            &flash_read(Slot::Slot0, 500)[..9],
            &hex("830180f401f4010000")[..]
        );
        assert!(flash_read(Slot::Slot0, 0)[9..].iter().all(|&b| b == 0));
    }

    #[test]
    fn rejects_a_large_aligned_flash_offset_without_overflow() {
        let chunk = CHUNK_LEN as u32;
        let offset = u32::MAX - u32::MAX % chunk;
        assert!(validate_feature(&flash_read(Slot::Slot0, offset)).is_err());
        assert!(validate_feature(&flash_read(Slot::Slot0, IMAGE_LEN as u32)).is_err());
        assert!(validate_feature(&flash_read(Slot::Slot0, (IMAGE_LEN - CHUNK_LEN) as u32)).is_ok());
    }

    #[test]
    fn parses_captured_replies() {
        assert_eq!(
            parse_fw_version(&output(&hex("9000312e31392e37"))).unwrap(),
            "1.19.7"
        );
        assert_eq!(parse_layout(&output(&hex("f20001"))).unwrap(), 1);
        assert_eq!(parse_region(&output(&hex("f50001"))).unwrap(), 1);
    }

    #[test]
    fn rejects_wrong_echo_and_error_status() {
        assert_eq!(
            parse_layout(&output(&hex("f50001"))),
            Err(ReplyError::WrongCommand {
                expected: 0xF2,
                got: 0xF5
            })
        );
        assert_eq!(
            parse_layout(&output(&hex("f20101"))),
            Err(ReplyError::Status {
                command: 0xF2,
                status: 1
            })
        );
    }

    use crate::actuation::Level;

    /// Batch2 capture frames 25 and 121 (GG, live actuation before each save), first 208 bytes;
    /// the remaining 436 bytes are zero. "zoo" at the time: every key 1.8 mm, the seven
    /// ISO/intl keys 1.0 mm, A at 2.0 mm (frame 25) and 1.0 mm (frame 121).
    const FRAME_25: &str = "38614400043934052f2a062f2a072f2a082f2a092f2a0a2f2a0b2f2a0c2f2a0d2f2a0e2f2a0f2f2a102f2a112f2a122f2a132f2a142f2a152f2a162f2a172f2a182f2a192f2a1a2f2a1b2f2a1c2f2a1d2f2a1e2f2a1f2f2a202f2a212f2a222f2a232f2a242f2a252f2a262f2a272f2a282f2a2a2f2a2b2f2a2c2f2a2d2f2a2e2f2a2f2f2a302f2a312f2a321512332f2a342f2a352f2a362f2a372f2a382f2a392f2a6415128715128815128915128a15128b1512e02f2ae12f2ae22f2ae32f2ae42f2ae52f2ae62f2ae72f2af02f2a";
    const FRAME_121: &str = "38614400041512052f2a062f2a072f2a082f2a092f2a0a2f2a0b2f2a0c2f2a0d2f2a0e2f2a0f2f2a102f2a112f2a122f2a132f2a142f2a152f2a162f2a172f2a182f2a192f2a1a2f2a1b2f2a1c2f2a1d2f2a1e2f2a1f2f2a202f2a212f2a222f2a232f2a242f2a252f2a262f2a272f2a282f2a2a2f2a2b2f2a2c2f2a2d2f2a2e2f2a2f2f2a302f2a312f2a321512332f2a342f2a352f2a362f2a372f2a382f2a392f2a6415128715128815128915128a15128b1512e02f2ae12f2ae22f2ae32f2ae42f2ae52f2ae62f2ae72f2af02f2a";

    fn zoo_table(a_level: u8) -> ActuationTable {
        let mut t = ActuationTable::uniform(Level::new(18).unwrap());
        for hid in [0x32, 0x64, 0x87, 0x88, 0x89, 0x8A, 0x8B] {
            assert!(t.set(Key::from_hid(hid).unwrap(), Level::new(10).unwrap()));
        }
        assert!(t.set(Key::from_hid(0x04).unwrap(), Level::new(a_level).unwrap()));
        t
    }

    fn feature(prefix: &str) -> Feature {
        let mut f = [0u8; FEATURE_LEN];
        let b = hex(prefix);
        f[..b.len()].copy_from_slice(&b);
        f
    }

    #[test]
    fn live_actuation_matches_capture() {
        assert_eq!(live_actuation(&zoo_table(20)), feature(FRAME_25));
        assert_eq!(live_actuation(&zoo_table(10)), feature(FRAME_121));
    }

    #[test]
    fn load_profile_and_volatile_match_capture() {
        // Save sequence: `B2 01`, `34 00`; zero padded to 64 bytes.
        assert_eq!(load_profile(Slot::Slot1), output(&hex("b201")));
        assert_eq!(set_volatile(false), output(&hex("3400")));
        assert_eq!(set_volatile(true), output(&hex("3401")));
        for s in Slot::ALL {
            assert_eq!(load_profile(s)[1], s.index());
            assert!(load_profile(s)[1] <= 4);
        }
    }

    #[test]
    fn parses_volatile_replies() {
        assert_eq!(parse_load_profile(&output(&hex("b20001"))), Ok(1));
        assert_eq!(parse_set_volatile(&output(&hex("3400"))), Ok(()));
        assert_eq!(
            parse_oled_stop_direct_write(&output(&hex("1f0082"))),
            Ok(())
        );
        assert_eq!(
            parse_oled_stop_direct_write(&output(&hex("1f0081"))),
            Err(ReplyError::WrongSubcommand {
                expected: 0x82,
                got: 0x81
            })
        );
        assert_eq!(
            parse_oled_stop_direct_write(&output(&hex("1f8282"))),
            Err(ReplyError::Status {
                command: 0x1F,
                status: 0x82
            })
        );
        assert_eq!(
            parse_load_profile(&output(&hex("340001"))),
            Err(ReplyError::WrongCommand {
                expected: 0xB2,
                got: 0x34
            })
        );
        assert_eq!(
            parse_set_volatile(&output(&hex("3401"))),
            Err(ReplyError::Status {
                command: 0x34,
                status: 1
            })
        );
    }

    #[test]
    fn rgb_report_can_address_every_led() {
        let rgb = Rgb {
            r: 0x12,
            g: 0x34,
            b: 0x56,
        };
        let all: Vec<_> = Key::all()
            .filter(|k| !k.is_oled_key())
            .map(|key| (key, rgb))
            .collect();
        let report = rgb_direct(&all).unwrap();
        assert_eq!(report[..2], [0x40, 91]);
        for (wire, (key, _)) in report[2..366].as_chunks::<4>().0.iter().zip(all) {
            assert_eq!(*wire, [key.default_hid(), rgb.r, rgb.g, rgb.b]);
        }
        assert!(report[366..].iter().all(|&b| b == 0));
    }

    /// One report of every kind this module can build.
    fn every_builder() -> Vec<Vec<u8>> {
        let mut v: Vec<Vec<u8>> = vec![
            fw_version().to_vec(),
            read_layout().to_vec(),
            read_region().to_vec(),
            set_volatile(false).to_vec(),
            live_actuation(&ActuationTable::uniform(Level::MIN)).to_vec(),
            live_actuation(&ActuationTable::uniform(Level::MAX)).to_vec(),
            oled_direct_write(&Frame::blank()).to_vec(),
            oled_stop_direct_write().to_vec(),
            rgb_direct(&[(Key::from_name("A").unwrap(), Rgb { r: 255, g: 0, b: 0 })])
                .unwrap()
                .to_vec(),
            rgb_clear().to_vec(),
        ];
        for s in Slot::ALL {
            v.push(load_profile(s).to_vec());
            v.push(flash_read(s, 0).to_vec());
        }
        v
    }

    #[test]
    fn builds_only_allowed_commands() {
        // Allow-list: exactly these command bytes, and `38` only with sub-command `61`.
        const ALLOWED: &[u8] = &[0x83, 0x90, 0xF2, 0xF5, 0xB2, 0x34, 0x38, 0x1F, 0x40, 0x41];
        let mut built: Vec<u8> = BUILT_COMMANDS.to_vec();
        built.sort_unstable();
        let mut allowed = ALLOWED.to_vec();
        allowed.sort_unstable();
        assert_eq!(
            built, allowed,
            "BUILT_COMMANDS changed: review before extending the allow-list"
        );
        let mut lists = [READ_ONLY_COMMANDS, VOLATILE_COMMANDS].concat();
        lists.sort_unstable();
        assert_eq!(lists, allowed);
        for r in every_builder() {
            assert!(ALLOWED.contains(&r[0]), "built command {:02x}", r[0]);
            if r[0] == 0x38 {
                assert!(LIVE_SUBCOMMANDS.contains(&r[1]) && r[1] == 0x61);
                assert_eq!(r[3], 0x00, "only the main actuation layer");
            }
            if r[0] == 0x83 {
                assert_eq!(r[1], 0x01, "profile filesystem only");
                assert!((0x80..=0x84).contains(&r[2]), "profile slot files only");
            }
        }
        // Flash erase / write, region write: never buildable.
        for c in [0x02, 0x03, 0x75] {
            assert!(!BUILT_COMMANDS.contains(&c));
        }
    }

    #[test]
    fn every_builder_passes_the_transport_validators() {
        for r in every_builder() {
            match r.len() {
                OUTPUT_LEN => validate_output(&r.try_into().unwrap()).unwrap(),
                FEATURE_LEN => validate_feature(&r.try_into().unwrap()).unwrap(),
                n => panic!("report of {n} bytes"),
            }
        }
        for offset in crate::flash::chunk_offsets() {
            validate_feature(&flash_read(Slot::Slot4, offset)).unwrap();
        }
        validate_feature(&feature(FRAME_25)).unwrap();
    }

    #[test]
    fn validators_refuse_dangerous_and_malformed_reports() {
        // Output: erase (even of a slot), region write, unknown commands, out-of-range args.
        for bad in [
            "020181", "020102", "75", "7501", "b205", "b2ff", "3401", "3402", "9001", "4101",
            "410001", "1f81", "1f83", "1f8201", "b101", "0090",
        ] {
            assert!(validate_output(&output(&hex(bad))).is_err(), "{bad}");
        }
        // Trailing junk after an allowed command.
        assert!(validate_output(&output(&hex("b20100ff"))).is_err());
        // Feature: flash write, firmware file read, wrong fs, bad chunk, other 38 sub-commands,
        // second-actuation layer, bad key order / thresholds, malformed OLED / RGB direct.
        let mut bad: Vec<Feature> = vec![
            feature("030181f40100000000"),
            feature("830102f40100000000"),
            feature("830080f40100000000"),
            feature("830185f40100000000"),
            feature("830180f50100000000"),
            feature("830180f401d0300000"),
            feature("830180f40101000000"),
            feature("3862440004"),
            feature("388300"),
            feature("1f82"),
            feature("1f83"),
            feature("41"),
            feature("40"),
            feature("40a1"),
            feature("4001"),
            feature("4001ff000000"),
            feature("400204ff0000040000ff"),
            feature("40010400ff0001"),
        ];
        let mut layer2 = feature(FRAME_25);
        layer2[3] = 2;
        let mut order = feature(FRAME_25);
        order.swap(4, 7);
        let mut thresholds = feature(FRAME_25);
        thresholds[5] = 0x99;
        let mut legacy = feature(FRAME_25); // (h 50, l 46): only accepted when reading profiles
        legacy[5..7].copy_from_slice(&[50, 46]);
        let mut padding = feature(FRAME_25);
        padding[643] = 1;
        let mut count = feature(FRAME_25);
        count[2] = 1;
        let mut oled_padding = oled_direct_write(&Frame::blank());
        oled_padding[642] = 1;
        bad.extend([
            layer2,
            order,
            thresholds,
            legacy,
            padding,
            count,
            oled_padding,
        ]);
        for (i, r) in bad.iter().enumerate() {
            assert!(validate_feature(r).is_err(), "case {i}: {:02x?}", &r[..8]);
        }
        let mut read_junk = flash_read(Slot::Slot0, 0);
        read_junk[100] = 1;
        assert!(validate_feature(&read_junk).is_err());
    }
}
