//! Builders for commands known only from GG's device descriptor (📄 in PROTOCOL.md), waiting for
//! a hardware check.
//!
//! **Nothing built here can reach the keyboard.** These reports are not on the HID transport's
//! allow-list: [`command::validate_output`] and [`command::validate_feature`] refuse every one of
//! them, and a test below holds that. They exist so the byte layouts can be written down, typed
//! and tested ahead of time. A builder moves into [`command`] (and its report shape onto the
//! allow-list) only after review and a hardware check of that one command (DESIGN.md, M3b for
//! the OLED and RGB direct writes, M6 for the other live commands). `38 83` is in neither
//! milestone: it may write flash, so it is not a "RAM only" command until a capture of GG
//! storing an OLED image (DESIGN.md 9, C2) shows otherwise.
//!
//! Each builder says what is known (✅ seen in a capture, 📄 descriptor only) and what is not.
//! The inputs are typed so that only real keys can be addressed and only the mode values the
//! descriptor lists can be sent; every report is zero padded to its fixed size.
//!
//! [`command`]: crate::command
//! [`command::validate_output`]: crate::command::validate_output
//! [`command::validate_feature`]: crate::command::validate_feature

use std::fmt;

use crate::actuation::ActuationTable;
use crate::command::{FEATURE_LEN, Feature, OUTPUT_LEN, Output};
use crate::keys::{Key, NUM_ANALOG_KEYS};
use crate::oled::{FRAME_LEN, Frame};

const CMD_OLED: u8 = 0x1F;
/// `1F 81`: OLED direct write.
const OLED_DIRECT_WRITE: u8 = 0x81;
/// `1F 82`: OLED stop direct write.
const OLED_STOP_DIRECT_WRITE: u8 = 0x82;
const CMD_LIVE: u8 = 0x38;
/// `38 61`: actuation thresholds; layer 2 here.
const LIVE_HALL_THRESHOLDS: u8 = 0x61;
/// Layer byte of `38 61` for the second actuation point.
const THRESHOLD_LAYER_SECOND: u8 = 0x02;
/// `38 62`: release mode per key.
const LIVE_RELEASE_MODE: u8 = 0x62;
/// `38 65`: rapid-trigger sensitivity per key.
const LIVE_RT_SENSITIVITY: u8 = 0x65;
/// `38 66`: rapid tap enable.
const LIVE_RAPID_TAP_ENABLE: u8 = 0x66;
/// `38 67`: rapid tap pairs.
const LIVE_RAPID_TAP_PAIRS: u8 = 0x67;
/// `38 83`: the OLED image stored in the profile.
const LIVE_STORED_OLED: u8 = 0x83;
const CMD_RGB_DIRECT: u8 = 0x40;
const CMD_RGB_CLEAR: u8 = 0x41;

/// Most keys one `40` report can carry: `40 <n>` then 4 bytes a key, in 644 bytes.
pub const MAX_RGB_KEYS: usize = (FEATURE_LEN - 2) / 4;
/// Rapid tap pairs a profile holds, and the most one `38 67` report carries (3 + 6 × 10 = 63
/// bytes, inside the 64-byte output report).
pub const MAX_RAPID_TAP_PAIRS: usize = 10;
/// Bit set in a rapid tap pair's mode byte when both keys report while held.
pub const RAPID_TAP_BOTH: u8 = 0x80;

/// The command and sub-command bytes of every builder in this module. None of them may appear on
/// the allow-list in [`crate::command`] until it has been checked on hardware.
pub const PENDING_COMMANDS: &[(u8, Option<u8>)] = &[
    (CMD_OLED, Some(OLED_DIRECT_WRITE)),
    (CMD_OLED, Some(OLED_STOP_DIRECT_WRITE)),
    (CMD_LIVE, Some(LIVE_HALL_THRESHOLDS)), // layer 2 only
    (CMD_LIVE, Some(LIVE_RELEASE_MODE)),
    (CMD_LIVE, Some(LIVE_RT_SENSITIVITY)),
    (CMD_LIVE, Some(LIVE_RAPID_TAP_ENABLE)),
    (CMD_LIVE, Some(LIVE_RAPID_TAP_PAIRS)),
    (CMD_LIVE, Some(LIVE_STORED_OLED)),
    (CMD_RGB_DIRECT, None),
    (CMD_RGB_CLEAR, None),
];

/// Why a list of keys cannot be turned into a report.
#[derive(Debug, PartialEq, Eq)]
pub enum PendingError {
    /// No entries: a report that changes nothing is not built.
    Empty,
    /// More entries than one report carries.
    TooMany { max: usize, got: usize },
    /// The same key appears twice.
    Duplicate(Key),
    /// The command only applies to analog (Hall-effect) keys.
    NotAnalog(Key),
    /// One of the six OLED menu keys, which have no LED.
    NoLed(Key),
    /// A rapid tap pair made of one key twice.
    SameKey(Key),
}

impl fmt::Display for PendingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PendingError::Empty => write!(f, "no keys given"),
            PendingError::TooMany { max, got } => {
                write!(f, "{got} entries, at most {max} fit in one report")
            }
            PendingError::Duplicate(k) => write!(f, "key {} given twice", k.name()),
            PendingError::NotAnalog(k) => write!(f, "key {} is not an analog key", k.name()),
            PendingError::NoLed(k) => write!(f, "key {} has no LED", k.name()),
            PendingError::SameKey(k) => write!(f, "rapid tap pair uses key {} twice", k.name()),
        }
    }
}

impl std::error::Error for PendingError {}

fn output(bytes: &[u8]) -> Output {
    let mut r = [0u8; OUTPUT_LEN];
    r[..bytes.len()].copy_from_slice(bytes);
    r
}

/// Refuse an empty list, a list longer than `max`, and a key given twice.
fn check_keys(keys: impl Iterator<Item = Key>, max: usize) -> Result<(), PendingError> {
    let mut seen = Vec::new();
    for k in keys {
        if seen.contains(&k) {
            return Err(PendingError::Duplicate(k));
        }
        seen.push(k);
    }
    match seen.len() {
        0 => Err(PendingError::Empty),
        n if n > max => Err(PendingError::TooMany { max, got: n }),
        _ => Ok(()),
    }
}

fn analog(k: Key) -> Result<u8, PendingError> {
    if k.is_analog() {
        Ok(k.default_hid())
    } else {
        Err(PendingError::NotAnalog(k))
    }
}

// ---------------------------------------------------------------------------------------------
// OLED

/// 📄 OLED direct write: feature report `1F 81 <640 bytes>`, zero padded. Shows `frame` at once
/// instead of the profile's image, RAM only (GG uses it for GIFs, up to 10 frames a second).
///
/// Unknown: whether `1F 81` packs pixels like the stored image (assumed here: the frame's bytes
/// are sent as they are; the descriptor uses the same `oled_display_data` type for both), whether
/// the picture stays until `1F 82` or times out, and whether the keyboard replies.
pub fn oled_direct_write(frame: &Frame) -> Feature {
    let mut r = [0u8; FEATURE_LEN];
    r[..2].copy_from_slice(&[CMD_OLED, OLED_DIRECT_WRITE]);
    r[2..2 + FRAME_LEN].copy_from_slice(frame.as_bytes());
    r
}

/// ✅ (captured, never sent by mdapex) OLED stop direct write: output report `1F 82`. Goes back
/// to the profile's image. GG sends it at start-up; the keyboard answered `1F 00 82` (status
/// before the sub-command echo).
pub fn oled_stop_direct_write() -> Output {
    output(&[CMD_OLED, OLED_STOP_DIRECT_WRITE])
}

/// 📄 Set the OLED image stored in the active profile: feature report `38 83 00 <640 bytes>`,
/// zero padded.
///
/// Unknown: what the `00` byte means, whether this changes only the profile in RAM (like the other
/// `38` live commands) or also writes flash, and whether it shows the image at once. Until that
/// is known, treat it as a flash write: the full write gate of DESIGN.md 5 applies, not the
/// rules for volatile commands.
pub fn set_stored_oled_image(frame: &Frame) -> Feature {
    let mut r = [0u8; FEATURE_LEN];
    r[..3].copy_from_slice(&[CMD_LIVE, LIVE_STORED_OLED, 0x00]);
    r[3..3 + FRAME_LEN].copy_from_slice(frame.as_bytes());
    r
}

// ---------------------------------------------------------------------------------------------
// RGB

/// A key colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// 📄 Per-key RGB direct write: feature report `40 <n> (hid, r, g, b) × n`, zero padded. Keys are
/// named by their default HID usage, in the order given. Every key with an LED can be addressed
/// (the six OLED menu keys cannot); at most [`MAX_RGB_KEYS`] keys, each once.
///
/// Unknown: whether colours hold until `41` or fade without a keep-alive, whether keys left out
/// keep their colour or go dark, and whether the key byte is the HID usage (as the descriptor's
/// field name says) for every key.
pub fn rgb_direct(colours: &[(Key, Rgb)]) -> Result<Feature, PendingError> {
    check_keys(colours.iter().map(|&(k, _)| k), MAX_RGB_KEYS)?;
    if let Some(&(k, _)) = colours.iter().find(|(k, _)| k.is_oled_key()) {
        return Err(PendingError::NoLed(k));
    }
    let mut r = [0u8; FEATURE_LEN];
    r[0] = CMD_RGB_DIRECT;
    r[1] = colours.len() as u8;
    for (i, (k, c)) in colours.iter().enumerate() {
        r[2 + 4 * i..6 + 4 * i].copy_from_slice(&[k.default_hid(), c.r, c.g, c.b]);
    }
    Ok(r)
}

/// 📄 Clear the direct RGB colours and go back to the onboard lighting: output report `41`.
///
/// Unknown: the reply.
pub fn rgb_clear() -> Output {
    output(&[CMD_RGB_CLEAR])
}

// ---------------------------------------------------------------------------------------------
// Actuation, rapid trigger, rapid tap (live, RAM only as far as the other `38` commands go)

/// 📄 Second actuation point for all 68 analog keys: feature report
/// `38 61 44 02 (hid, h, l) × 68`, zero padded. The same layout as the captured main layer
/// ([`crate::command::live_actuation`]) with layer byte 2.
///
/// Unknown: whether layer 2 takes its `(h, l)` pairs from the same level table as the main layer
/// (assumed here, the builder takes an [`ActuationTable`]), whether layer 2 needs a
/// second-actuation binding on the key to do anything, and how a second point above the main
/// one behaves.
pub fn live_second_actuation(table: &ActuationTable) -> Feature {
    let mut r = [0u8; FEATURE_LEN];
    r[..4].copy_from_slice(&[
        CMD_LIVE,
        LIVE_HALL_THRESHOLDS,
        NUM_ANALOG_KEYS as u8,
        THRESHOLD_LAYER_SECOND,
    ]);
    for (i, (hid, h, l)) in table.triples().enumerate() {
        r[4 + 3 * i..7 + 3 * i].copy_from_slice(&[hid, h, l]);
    }
    r
}

/// The release-mode values the descriptor allows for `38 62`. What each one does is not decoded;
/// 0 is probably normal release (rapid trigger off). The OLED menu's rapid-trigger toggle sent
/// events `0D 02` / `0D 04` and `0D 00` / `0D 03`, which may be these values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ReleaseMode {
    Mode0 = 0,
    Mode2 = 2,
    Mode3 = 3,
    Mode4 = 4,
}

impl ReleaseMode {
    pub const ALL: [ReleaseMode; 4] = [
        ReleaseMode::Mode0,
        ReleaseMode::Mode2,
        ReleaseMode::Mode3,
        ReleaseMode::Mode4,
    ];

    /// The mode for a byte, if it is one of the four allowed values.
    pub fn from_byte(b: u8) -> Option<ReleaseMode> {
        Self::ALL.into_iter().find(|&m| m as u8 == b)
    }
}

/// 📄 Release mode (rapid trigger) per analog key: feature report `38 62 <n> (hid, mode) × n`,
/// zero padded. Analog keys only, each once.
///
/// Unknown: what the modes do (see [`ReleaseMode`]), and whether keys left out keep their mode.
pub fn live_release_mode(modes: &[(Key, ReleaseMode)]) -> Result<Feature, PendingError> {
    check_keys(modes.iter().map(|&(k, _)| k), NUM_ANALOG_KEYS)?;
    let mut r = [0u8; FEATURE_LEN];
    r[..3].copy_from_slice(&[CMD_LIVE, LIVE_RELEASE_MODE, modes.len() as u8]);
    for (i, &(k, m)) in modes.iter().enumerate() {
        r[3 + 2 * i..5 + 2 * i].copy_from_slice(&[analog(k)?, m as u8]);
    }
    Ok(r)
}

/// A rapid-trigger sensitivity value, limited to 1..=40.
///
/// The range is an assumption (the same 0.1 mm steps as actuation); the descriptor gives no
/// range and the unit is not confirmed. Narrower than the truth is the safe side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sensitivity(u8);

impl Sensitivity {
    pub const MIN: Sensitivity = Sensitivity(1);
    pub const MAX: Sensitivity = Sensitivity(40);

    pub fn new(value: u8) -> Option<Sensitivity> {
        (1..=40).contains(&value).then_some(Sensitivity(value))
    }

    pub fn get(self) -> u8 {
        self.0
    }
}

/// 📄 Rapid-trigger sensitivity per analog key: feature report `38 65 <n> (hid, sens) × n`, zero
/// padded. Analog keys only, each once.
///
/// Unknown: the unit and range of the value (see [`Sensitivity`]), and whether it matters for
/// keys whose release mode is 0.
pub fn live_rt_sensitivity(values: &[(Key, Sensitivity)]) -> Result<Feature, PendingError> {
    check_keys(values.iter().map(|&(k, _)| k), NUM_ANALOG_KEYS)?;
    let mut r = [0u8; FEATURE_LEN];
    r[..3].copy_from_slice(&[CMD_LIVE, LIVE_RT_SENSITIVITY, values.len() as u8]);
    for (i, &(k, s)) in values.iter().enumerate() {
        r[3 + 2 * i..5 + 2 * i].copy_from_slice(&[analog(k)?, s.get()]);
    }
    Ok(r)
}

/// 📄 Rapid tap (SOCD) on or off: output report `38 66 <0|1>`.
///
/// Unknown: the reply, and whether the pairs must be sent first.
pub fn live_rapid_tap_enable(enable: bool) -> Output {
    output(&[CMD_LIVE, LIVE_RAPID_TAP_ENABLE, enable as u8])
}

/// A rapid tap mode byte, 0..=0x7F (bit 7 is [`RAPID_TAP_BOTH`]). The descriptor does not name
/// the values, so this is kept raw rather than guessed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RapidTapMode(u8);

impl RapidTapMode {
    pub fn new(mode: u8) -> Option<RapidTapMode> {
        (mode & RAPID_TAP_BOTH == 0).then_some(RapidTapMode(mode))
    }

    pub fn get(self) -> u8 {
        self.0
    }
}

/// One rapid tap pair: two analog keys, a mode and whether both keys report while held.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RapidTapPair {
    pub first: Key,
    pub second: Key,
    pub mode: RapidTapMode,
    pub report_both: bool,
}

/// 📄 Rapid tap pairs: output report `38 67 <n> (i, hid1, hid2, mode | 0x80 if both, 0, 0) × n`,
/// zero padded; `i` is the pair's position 0..n. At most [`MAX_RAPID_TAP_PAIRS`] pairs, analog
/// keys only, no key in two places.
///
/// Unknown: the mode values, whether `i` must start at 0 and run in order (assumed), what the
/// two trailing zero bytes are, the reply, whether a key may belong to two pairs (refused
/// here), and whether `n = 0` clears the stored pairs (an empty list is refused here, so this
/// builder cannot remove the last pair).
pub fn live_rapid_tap_pairs(pairs: &[RapidTapPair]) -> Result<Output, PendingError> {
    if pairs.len() > MAX_RAPID_TAP_PAIRS {
        return Err(PendingError::TooMany {
            max: MAX_RAPID_TAP_PAIRS,
            got: pairs.len(),
        });
    }
    if let Some(p) = pairs.iter().find(|p| p.first == p.second) {
        return Err(PendingError::SameKey(p.first));
    }
    check_keys(
        pairs.iter().flat_map(|p| [p.first, p.second]),
        2 * MAX_RAPID_TAP_PAIRS,
    )?;
    let mut r = [0u8; OUTPUT_LEN];
    r[..3].copy_from_slice(&[CMD_LIVE, LIVE_RAPID_TAP_PAIRS, pairs.len() as u8]);
    for (i, p) in pairs.iter().enumerate() {
        let mode = p.mode.get() | if p.report_both { RAPID_TAP_BOTH } else { 0 };
        r[3 + 6 * i..9 + 6 * i].copy_from_slice(&[
            i as u8,
            analog(p.first)?,
            analog(p.second)?,
            mode,
            0,
            0,
        ]);
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actuation::Level;
    use crate::command::{validate_feature, validate_output};

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn feature(prefix: &str) -> Feature {
        let mut f = [0u8; FEATURE_LEN];
        let b = hex(prefix);
        f[..b.len()].copy_from_slice(&b);
        f
    }

    fn key(name: &str) -> Key {
        Key::from_name(name).unwrap()
    }

    fn corner_frame() -> Frame {
        let mut f = Frame::blank();
        f.set(0, 0, true);
        f.set(127, 39, true);
        f
    }

    fn pair(a: &str, b: &str, mode: u8, both: bool) -> RapidTapPair {
        RapidTapPair {
            first: key(a),
            second: key(b),
            mode: RapidTapMode::new(mode).unwrap(),
            report_both: both,
        }
    }

    /// `n` pairs of neighbouring analog keys (in firmware order).
    fn analog_pairs(n: usize, mode: u8, both: bool) -> Vec<RapidTapPair> {
        let analog: Vec<Key> = Key::all().filter(|k| k.is_analog()).collect();
        let mode = RapidTapMode::new(mode).unwrap();
        analog
            .chunks(2)
            .take(n)
            .map(|c| RapidTapPair {
                first: c[0],
                second: c[1],
                mode,
                report_both: both,
            })
            .collect()
    }

    /// One report of every kind this module builds, including the largest.
    fn every_builder() -> Vec<Vec<u8>> {
        let red = Rgb {
            r: 0xFF,
            g: 0,
            b: 0,
        };
        let lit: Vec<(Key, Rgb)> = Key::all()
            .filter(|k| !k.is_oled_key())
            .map(|k| (k, red))
            .collect();
        let analog: Vec<Key> = Key::all().filter(|k| k.is_analog()).collect();
        let mut v = vec![
            oled_direct_write(&Frame::blank()).to_vec(),
            oled_direct_write(&corner_frame()).to_vec(),
            oled_stop_direct_write().to_vec(),
            set_stored_oled_image(&corner_frame()).to_vec(),
            rgb_direct(&[(key("A"), red)]).unwrap().to_vec(),
            rgb_direct(&lit).unwrap().to_vec(),
            rgb_clear().to_vec(),
            live_second_actuation(&ActuationTable::uniform(Level::MIN)).to_vec(),
            live_second_actuation(&ActuationTable::uniform(Level::new(18).unwrap())).to_vec(),
            live_rt_sensitivity(&[(key("A"), Sensitivity::MAX)])
                .unwrap()
                .to_vec(),
            live_rapid_tap_enable(false).to_vec(),
            live_rapid_tap_enable(true).to_vec(),
            live_rapid_tap_pairs(&[pair("A", "D", 0, false)])
                .unwrap()
                .to_vec(),
            live_rapid_tap_pairs(&analog_pairs(MAX_RAPID_TAP_PAIRS, 0, true))
                .unwrap()
                .to_vec(),
        ];
        for m in ReleaseMode::ALL {
            v.push(live_release_mode(&[(key("A"), m)]).unwrap().to_vec());
        }
        let all_modes: Vec<(Key, ReleaseMode)> =
            analog.iter().map(|&k| (k, ReleaseMode::Mode2)).collect();
        v.push(live_release_mode(&all_modes).unwrap().to_vec());
        v
    }

    /// The safety property of this module: the transport refuses everything it builds.
    #[test]
    fn transport_refuses_every_pending_report() {
        for r in every_builder() {
            let refused = match r.len() {
                OUTPUT_LEN => validate_output(&r.clone().try_into().unwrap()).is_err(),
                FEATURE_LEN => validate_feature(&r.clone().try_into().unwrap()).is_err(),
                n => panic!("report of {n} bytes"),
            };
            assert!(
                refused,
                "the allow-list accepts pending report {:02x?}",
                &r[..4]
            );
            assert!(
                PENDING_COMMANDS
                    .iter()
                    .any(|&(c, s)| c == r[0] && s.is_none_or(|s| s == r[1])),
                "{:02x?} missing from PENDING_COMMANDS",
                &r[..2]
            );
        }
        // And the allow-list in `command` names none of them.
        for &(c, s) in PENDING_COMMANDS {
            match s {
                Some(s) if c == CMD_LIVE && s == LIVE_HALL_THRESHOLDS => {} // only layer 0 is allowed there
                Some(s) if c == CMD_LIVE => assert!(!crate::command::LIVE_SUBCOMMANDS.contains(&s)),
                _ => assert!(!crate::command::BUILT_COMMANDS.contains(&c), "{c:02x}"),
            }
        }
    }

    #[test]
    fn oled_layouts() {
        let f = corner_frame();
        let mut expected = feature("1f81 80");
        expected[2 + 639] = 0x01;
        assert_eq!(oled_direct_write(&f), expected);
        let mut expected = feature("388300 80");
        expected[3 + 639] = 0x01;
        assert_eq!(set_stored_oled_image(&f), expected);
        // The last byte of the frame is the last non-zero byte: 642 / 643 bytes of 644.
        assert!(oled_direct_write(&f)[642..].iter().all(|&b| b == 0));
        assert!(set_stored_oled_image(&f)[643..].iter().all(|&b| b == 0));
        assert_eq!(
            oled_stop_direct_write().to_vec(),
            [hex("1f82"), vec![0; 62]].concat()
        );
    }

    #[test]
    fn rgb_layouts() {
        let c = |r, g, b| Rgb { r, g, b };
        let r =
            rgb_direct(&[(key("A"), c(0xFF, 0x80, 0x01)), (key("Esc"), c(0, 0, 0xFF))]).unwrap();
        assert_eq!(r, feature("4002 04ff8001 290000ff"));
        assert_eq!(rgb_clear().to_vec(), [vec![0x41], vec![0; 63]].concat());
        // Every key with an LED fits in one report.
        let n = Key::all().filter(|k| !k.is_oled_key()).count();
        assert!(n <= MAX_RGB_KEYS && n <= u8::MAX as usize);
        let all: Vec<(Key, Rgb)> = Key::all()
            .filter(|k| !k.is_oled_key())
            .map(|k| (k, c(1, 2, 3)))
            .collect();
        let r = rgb_direct(&all).unwrap();
        assert_eq!(r[1] as usize, n);
        assert!(r[2 + 4 * n..].iter().all(|&b| b == 0));
        assert_eq!(MAX_RGB_KEYS, 160);
    }

    #[test]
    fn rgb_refuses_bad_lists() {
        let c = Rgb { r: 1, g: 2, b: 3 };
        let oled = Key::all().find(|k| k.is_oled_key()).unwrap();
        assert_eq!(rgb_direct(&[]), Err(PendingError::Empty));
        assert_eq!(
            rgb_direct(&[(key("A"), c), (key("A"), c)]),
            Err(PendingError::Duplicate(key("A")))
        );
        assert_eq!(
            rgb_direct(&[(key("A"), c), (oled, c)]),
            Err(PendingError::NoLed(oled))
        );
    }

    #[test]
    fn second_actuation_layout() {
        // The captured main-layer report with the layer byte set to 2.
        let mut t = ActuationTable::uniform(Level::new(18).unwrap());
        t.set(key("A"), Level::new(20).unwrap());
        let r = live_second_actuation(&t);
        let mut main = crate::command::live_actuation(&t);
        assert_eq!(&r[..8], &hex("38614402 043934 05")[..]);
        main[3] = 0x02;
        assert_eq!(r, main);
        assert!(r[4 + 3 * NUM_ANALOG_KEYS..].iter().all(|&b| b == 0));
    }

    #[test]
    fn release_mode_layout() {
        let r = live_release_mode(&[
            (key("A"), ReleaseMode::Mode2),
            (key("D"), ReleaseMode::Mode4),
        ])
        .unwrap();
        assert_eq!(r, feature("386202 0402 0704"));
        for m in ReleaseMode::ALL {
            assert_eq!(ReleaseMode::from_byte(m as u8), Some(m));
        }
        assert_eq!(ReleaseMode::from_byte(1), None);
        assert_eq!(ReleaseMode::from_byte(5), None);
        assert_eq!(live_release_mode(&[]), Err(PendingError::Empty));
        let esc = key("Esc");
        assert_eq!(
            live_release_mode(&[(esc, ReleaseMode::Mode0)]),
            Err(PendingError::NotAnalog(esc))
        );
        let a = key("A");
        assert_eq!(
            live_release_mode(&[(a, ReleaseMode::Mode0), (a, ReleaseMode::Mode2)]),
            Err(PendingError::Duplicate(a))
        );
    }

    #[test]
    fn sensitivity_layout() {
        let s = |v| Sensitivity::new(v).unwrap();
        let r = live_rt_sensitivity(&[(key("W"), s(1)), (key("Space"), s(40))]).unwrap();
        assert_eq!(r, feature("386502 1a01 2c28"));
        assert_eq!(Sensitivity::new(0), None);
        assert_eq!(Sensitivity::new(41), None);
        assert_eq!(live_rt_sensitivity(&[]), Err(PendingError::Empty));
        let up = key("Up");
        assert_eq!(
            live_rt_sensitivity(&[(up, s(5))]),
            Err(PendingError::NotAnalog(up))
        );
    }

    #[test]
    fn rapid_tap_layouts() {
        assert_eq!(
            live_rapid_tap_enable(true).to_vec(),
            [hex("386601"), vec![0; 61]].concat()
        );
        assert_eq!(
            live_rapid_tap_enable(false).to_vec(),
            [hex("386600"), vec![0; 61]].concat()
        );
        let r = live_rapid_tap_pairs(&[pair("A", "D", 0, false), pair("W", "S", 3, true)]).unwrap();
        let expected = hex("386702 00040700 0000 011a1683 0000");
        assert_eq!(&r[..expected.len()], &expected[..]);
        assert!(r[expected.len()..].iter().all(|&b| b == 0));
        // Ten pairs end at byte 63, inside the 64-byte report.
        let r = live_rapid_tap_pairs(&analog_pairs(10, 1, false)).unwrap();
        assert_eq!((r[2], r[3 + 6 * 9]), (10, 9));
        assert_eq!(r[63], 0);
    }

    #[test]
    fn rapid_tap_refuses_bad_pairs() {
        assert_eq!(RapidTapMode::new(0x80), None);
        assert_eq!(RapidTapMode::new(0x7F).map(RapidTapMode::get), Some(0x7F));
        assert_eq!(live_rapid_tap_pairs(&[]), Err(PendingError::Empty));
        assert_eq!(
            live_rapid_tap_pairs(&[pair("A", "A", 0, false)]),
            Err(PendingError::SameKey(key("A")))
        );
        assert_eq!(
            live_rapid_tap_pairs(&[pair("A", "D", 0, false), pair("D", "W", 0, false)]),
            Err(PendingError::Duplicate(key("D")))
        );
        assert_eq!(
            live_rapid_tap_pairs(&[pair("A", "Up", 0, false)]),
            Err(PendingError::NotAnalog(key("Up")))
        );
        assert_eq!(
            live_rapid_tap_pairs(&analog_pairs(11, 0, false)),
            Err(PendingError::TooMany {
                max: MAX_RAPID_TAP_PAIRS,
                got: 11
            })
        );
        assert!(!PendingError::Empty.to_string().is_empty());
    }
}
