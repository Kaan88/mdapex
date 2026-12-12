//! An onboard profile (schema 3, device-profile schema 8, firmware ≥ 1.19.0).
//!
//! A [`Profile`] *is* its 12324 bytes. Fields are read through a zero-copy view and written by
//! patching those bytes in place, so everything this code does not understand (macros, GUID,
//! reserved bytes) survives unchanged by construction. Every setter re-seals the CRC, so a
//! `Profile` is always a valid profile. [`crate::edit`] says which bytes each change may touch and
//! checks a changed profile against that before anything could write it.

use std::fmt;

use zerocopy::little_endian::U32;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use crate::actuation::Level;
use crate::crc::stm32_crc;
use crate::flash::IMAGE_LEN;
use crate::keys::{Key, NUM_ANALOG_SLOTS, NUM_KEYS};

/// Bytes of a profile including its trailing CRC.
pub const PROFILE_LEN: usize = 12324;
/// Offset of the CRC (the CRC covers everything before it).
pub const CRC_OFFSET: usize = PROFILE_LEN - 4;
/// Profile schema this code understands.
pub const SCHEMA: u32 = 3;
/// Device-profile schema this code understands.
pub const DEVICE_SCHEMA: u32 = 8;
/// Mapping `function` meaning "send these HID key codes".
pub const FUNCTION_KEY: u8 = 0x51;

/// One key's binding: a function and up to four codes.
#[derive(
    FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug, PartialEq, Eq,
)]
#[repr(C)]
pub struct Mapping {
    pub function: u8,
    pub key_codes: [u8; 4],
}

#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub struct LightingProfile {
    pub lock_keys_brightness: u8,
    pub lock_keys_color: [u8; 3],
    pub lock_keys_phys_hids: [u8; 4],
    pub meta_keys_brightness: u8,
    pub meta_keys_color: [u8; 3],
    pub meta_keys_phys_hids_msk: [u8; 32],
    pub meta_background_dimmer: u8,
    pub reserved_padding: [u8; 3],
}

#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub struct MultiActuationV2 {
    pub sensitivity_h: [u8; NUM_ANALOG_SLOTS],
    pub sensitivity_l: [u8; NUM_ANALOG_SLOTS],
    pub release_mode: [u8; NUM_ANALOG_SLOTS],
    pub adaptive_dist_10: [u8; NUM_ANALOG_SLOTS],
    pub protection_dur_ms: U32,
    pub protection_dist_10: [u8; NUM_ANALOG_SLOTS],
    pub ma_mappings: [Mapping; NUM_ANALOG_SLOTS],
}

#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub struct RapidTap {
    /// Ten pairs of `(hid_1, hid_2, mode | 0x80 if both keys report, reserved, reserved)`.
    pub pairs: [[u8; 5]; 10],
    pub enable: u8,
}

#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub struct DeviceProfileV8 {
    pub schema: U32,
    pub sensitivity_h: [u8; NUM_ANALOG_SLOTS],
    pub sensitivity_l: [u8; NUM_ANALOG_SLOTS],
    pub zone_levels: [U32; 3],
    pub zone_key_subscriptions: [u8; NUM_ANALOG_SLOTS],
    pub multi_actuation: MultiActuationV2,
    pub oled: [u8; crate::oled::FRAME_LEN],
    pub rapid_tap: RapidTap,
    pub padding: [u8; 3],
}

/// The profile as stored in a flash slot, CRC included.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub struct ProfileV8 {
    pub schema: U32,
    pub name: [u8; 24],
    pub lighting: LightingProfile,
    pub meta_key_phys_hid: U32,
    pub button_mappings: [Mapping; NUM_KEYS],
    pub button_meta_mappings: [Mapping; NUM_KEYS],
    pub device: DeviceProfileV8,
    pub macro_events: [u8; 9600],
    pub guid: [u8; 16],
    pub crc: U32,
}

// The layout is checked at compile time: a wrong array length fails the build, not the keyboard.
const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<LightingProfile>() == 48);
    assert!(size_of::<MultiActuationV2>() == 704);
    assert!(size_of::<ProfileV8>() == PROFILE_LEN);
    assert!(offset_of!(ProfileV8, name) == 4);
    assert!(offset_of!(ProfileV8, lighting) == 28);
    assert!(offset_of!(ProfileV8, button_mappings) == 80);
    assert!(offset_of!(ProfileV8, button_meta_mappings) == 580);
    assert!(offset_of!(ProfileV8, device) == 1080);
    assert!(offset_of!(ProfileV8, device) + offset_of!(DeviceProfileV8, sensitivity_h) == 1084);
    assert!(offset_of!(ProfileV8, device) + offset_of!(DeviceProfileV8, sensitivity_l) == 1154);
    assert!(offset_of!(ProfileV8, device) + offset_of!(DeviceProfileV8, multi_actuation) == 1306);
    assert!(offset_of!(ProfileV8, device) + offset_of!(DeviceProfileV8, oled) == 2010);
    assert!(offset_of!(ProfileV8, device) + offset_of!(DeviceProfileV8, rapid_tap) == 2650);
    assert!(offset_of!(ProfileV8, macro_events) == 2704);
    assert!(offset_of!(ProfileV8, guid) == 12304);
    assert!(offset_of!(ProfileV8, crc) == CRC_OFFSET);
};

/// Why bytes are not a usable profile. The bytes are kept so a damaged slot can still be backed up.
#[derive(Debug)]
pub struct ParseError {
    pub kind: ParseErrorKind,
    pub bytes: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ParseErrorKind {
    Length(usize),
    Crc { stored: u32, computed: u32 },
    Schema(u32),
    DeviceSchema(u32),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ParseErrorKind::Length(n) => write!(
                f,
                "profile is {n} bytes, expected {PROFILE_LEN} or {IMAGE_LEN}"
            ),
            ParseErrorKind::Crc { stored, computed } => {
                write!(
                    f,
                    "CRC mismatch: stored {stored:08x}, computed {computed:08x}"
                )
            }
            ParseErrorKind::Schema(s) => write!(f, "profile schema {s}, expected {SCHEMA}"),
            ParseErrorKind::DeviceSchema(s) => {
                write!(f, "device-profile schema {s}, expected {DEVICE_SCHEMA}")
            }
        }
    }
}

impl std::error::Error for ParseError {}

/// Which mapping layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Normal,
    Meta,
}

/// A validated onboard profile.
#[derive(Clone)]
pub struct Profile {
    bytes: Box<[u8; PROFILE_LEN]>,
}

impl Profile {
    /// Parse a profile from a slot image (12500 bytes) or the bare profile (12324 bytes).
    /// Checks length, CRC and both schema numbers.
    pub fn parse(data: &[u8]) -> Result<Profile, ParseError> {
        let fail = |kind| {
            Err(ParseError {
                kind,
                bytes: data.to_vec(),
            })
        };
        if data.len() != PROFILE_LEN && data.len() != IMAGE_LEN {
            return fail(ParseErrorKind::Length(data.len()));
        }
        let mut bytes = Box::new([0u8; PROFILE_LEN]);
        bytes.copy_from_slice(&data[..PROFILE_LEN]);
        let profile = Profile { bytes };
        let stored = profile.view().crc.get();
        let computed = profile.compute_crc();
        if stored != computed {
            return fail(ParseErrorKind::Crc { stored, computed });
        }
        let schema = profile.view().schema.get();
        if schema != SCHEMA {
            return fail(ParseErrorKind::Schema(schema));
        }
        let device_schema = profile.view().device.schema.get();
        if device_schema != DEVICE_SCHEMA {
            return fail(ParseErrorKind::DeviceSchema(device_schema));
        }
        Ok(profile)
    }

    /// Read-only typed view of the bytes.
    pub fn view(&self) -> &ProfileV8 {
        ProfileV8::ref_from_bytes(&self.bytes[..]).expect("size checked at compile time")
    }

    pub fn as_bytes(&self) -> &[u8; PROFILE_LEN] {
        &self.bytes
    }

    fn compute_crc(&self) -> u32 {
        stm32_crc(&self.bytes[..CRC_OFFSET]).expect("CRC_OFFSET is a multiple of 4")
    }

    /// Profile name (ASCII, zero padded in the profile).
    pub fn name(&self) -> String {
        let raw = &self.view().name;
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        String::from_utf8_lossy(&raw[..end]).into_owned()
    }

    pub fn mapping(&self, layer: Layer, key: Key) -> Mapping {
        let v = self.view();
        match layer {
            Layer::Normal => v.button_mappings[key.index()],
            Layer::Meta => v.button_meta_mappings[key.index()],
        }
    }

    /// Actuation level of an analog key. `None` for mechanical keys, or if the stored
    /// thresholds match no known level.
    pub fn actuation(&self, key: Key) -> Option<Level> {
        if !key.is_analog() {
            return None;
        }
        let d = &self.view().device;
        Level::from_thresholds(d.sensitivity_h[key.index()], d.sensitivity_l[key.index()])
    }

    /// The OLED image stored in the profile.
    pub fn oled(&self) -> &[u8; crate::oled::FRAME_LEN] {
        &self.view().device.oled
    }

    /// The slot image GG writes: profile, CRC, then `0xFF` up to 12500 bytes.
    pub fn to_image(&self) -> Vec<u8> {
        let mut image = vec![0xFF; IMAGE_LEN];
        image[..PROFILE_LEN].copy_from_slice(&self.bytes[..]);
        image
    }
}

/// Why a setter refused. Nothing was changed.
#[derive(Debug, PartialEq, Eq)]
pub enum EditError {
    /// Names are 1..=23 printable ASCII characters (0x20..=0x7E), as GG writes them, leaving at
    /// least one NUL in the 24-byte field (a full 24-character name is unconfirmed).
    Name(String),
    /// The key's mapping is not changed by this tool: the six OLED menu keys (fixed by the
    /// firmware) and keys whose default is not a keyboard key code, such as Fn, which opens the
    /// meta layer and the OLED menu on the keyboard itself.
    FixedKey(Key),
    /// Only analog keys have an actuation depth.
    NotAnalog(Key),
    /// Not a key code this tool writes (keyboard-page usages 0x04..=0xE7).
    KeyCode(u8),
    /// The meta layer is not editable yet: GG also updates `meta_keys_phys_hids_msk`, and how is
    /// unconfirmed (no capture of a meta-layer change).
    MetaLayer,
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EditError::Name(n) => write!(
                f,
                "profile name {n:?}: use 1 to 23 printable ASCII characters"
            ),
            EditError::FixedKey(k) => write!(f, "{} cannot be remapped with this tool", k.name()),
            EditError::NotAnalog(k) => write!(f, "{} has no adjustable actuation", k.name()),
            EditError::KeyCode(c) => {
                write!(f, "key code {c:02x} is not a keyboard key code (04..e7)")
            }
            EditError::MetaLayer => write!(
                f,
                "editing the meta layer is not supported yet (unconfirmed by capture)"
            ),
        }
    }
}

impl std::error::Error for EditError {}

/// The rule of [`Profile::set_name`]: 1..=23 printable ASCII characters. The pre-flight check
/// holds a changed name to the same rule.
pub(crate) fn name_ok(name: &[u8]) -> bool {
    !name.is_empty() && name.len() <= 23 && name.iter().all(|b| (0x20..=0x7E).contains(b))
}

/// The rule of [`Profile::set_remap`]: keyboard-page usages 0x04..=0xE7.
pub(crate) fn key_code_ok(code: u8) -> bool {
    (0x04..=0xE7).contains(&code)
}

impl Profile {
    fn view_mut(&mut self) -> &mut ProfileV8 {
        ProfileV8::mut_from_bytes(&mut self.bytes[..]).expect("size checked at compile time")
    }

    /// Recompute the CRC after a change. Every setter calls it, so a `Profile` stays valid.
    fn seal(&mut self) {
        let crc = self.compute_crc();
        self.view_mut().crc.set(crc);
    }

    /// Set the profile name: 1..=23 printable ASCII characters, zero padded, as GG writes it.
    /// Touches bytes 4..28 and the CRC.
    pub fn set_name(&mut self, name: &str) -> Result<(), EditError> {
        if !name_ok(name.as_bytes()) {
            return Err(EditError::Name(name.into()));
        }
        let mut raw = [0u8; 24];
        raw[..name.len()].copy_from_slice(name.as_bytes());
        self.view_mut().name = raw;
        self.seal();
        Ok(())
    }

    /// Remap a key on the normal layer to send one keyboard-page key code (`function 0x51`,
    /// `key_codes = [code, 0, 0, 0]`), the shape GG saved for A -> B and A -> C. Mapping a key to
    /// its own default code restores it (GG saved A -> A the same way). Touches the key's 5-byte
    /// entry and the CRC. The meta layer, the OLED menu keys and Fn are refused.
    pub fn set_remap(&mut self, layer: Layer, key: Key, code: u8) -> Result<(), EditError> {
        if layer == Layer::Meta {
            return Err(EditError::MetaLayer);
        }
        if key.is_oled_key() || key.default_hid() > 0xE7 {
            return Err(EditError::FixedKey(key));
        }
        if !key_code_ok(code) {
            return Err(EditError::KeyCode(code));
        }
        self.view_mut().button_mappings[key.index()] = Mapping {
            function: FUNCTION_KEY,
            key_codes: [code, 0, 0, 0],
        };
        self.seal();
        Ok(())
    }

    /// Set an analog key's main actuation depth: its `sensitivity_h` / `sensitivity_l` bytes, the
    /// fields GG changed for A at 1.8 -> 2.0 -> 1.0 mm. Touches those two bytes and the CRC.
    pub fn set_actuation(&mut self, key: Key, level: Level) -> Result<(), EditError> {
        if !key.is_analog() {
            return Err(EditError::NotAnalog(key));
        }
        let (h, l) = level.thresholds();
        let d = &mut self.view_mut().device;
        d.sensitivity_h[key.index()] = h;
        d.sensitivity_l[key.index()] = l;
        self.seal();
        Ok(())
    }
}

impl fmt::Debug for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Profile")
            .field("name", &self.name())
            .finish_non_exhaustive()
    }
}
