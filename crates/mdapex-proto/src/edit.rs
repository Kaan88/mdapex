//! What a change to a profile touches, and the pre-flight check on a changed profile (DESIGN
//! section 5, step 6).
//!
//! [`diff`] names every changed byte range by its field (per key where the field is per key), so
//! a change can be shown to the user as "button_mappings[A]" rather than as offsets. [`preflight`]
//! re-parses the new bytes on their own (length, CRC, schemas) and requires every change to lie
//! inside the byte ranges the requested [`Edit`]s own, plus the CRC. A bug that touches anything
//! else (macros, GUID, another key) is caught here, before any write could happen.

use std::fmt;
use std::ops::Range;

use crate::actuation::Level;
use crate::flash::IMAGE_LEN;
use crate::keys::{Key, NUM_ANALOG_SLOTS, NUM_KEYS};
use crate::profile::{
    CRC_OFFSET, DeviceProfileV8, FUNCTION_KEY, PROFILE_LEN, ParseError, Profile, ProfileV8,
    key_code_ok, name_ok,
};

/// One change the user asked for. Each owns fixed byte ranges of the profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    /// Profile name, bytes 4..28.
    Rename,
    /// A key's normal-layer mapping entry (5 bytes).
    Remap(Key),
    /// An analog key's `sensitivity_h` and `sensitivity_l` bytes.
    Actuation(Key),
}

/// The fields of a profile in byte order: name, start offset, element size, whether elements are
/// indexed by firmware key index.
struct Field {
    name: &'static str,
    start: usize,
    len: usize,
    elem: usize,
    per_key: bool,
}

const fn device(off: usize) -> usize {
    core::mem::offset_of!(ProfileV8, device) + off
}

const FIELDS: &[Field] = {
    use core::mem::offset_of;
    &[
        Field {
            name: "schema",
            start: 0,
            len: 4,
            elem: 4,
            per_key: false,
        },
        Field {
            name: "name",
            start: offset_of!(ProfileV8, name),
            len: 24,
            elem: 24,
            per_key: false,
        },
        Field {
            name: "lighting",
            start: offset_of!(ProfileV8, lighting),
            len: 48,
            elem: 48,
            per_key: false,
        },
        Field {
            name: "meta_key_phys_hid",
            start: offset_of!(ProfileV8, meta_key_phys_hid),
            len: 4,
            elem: 4,
            per_key: false,
        },
        Field {
            name: "button_mappings",
            start: offset_of!(ProfileV8, button_mappings),
            len: 5 * NUM_KEYS,
            elem: 5,
            per_key: true,
        },
        Field {
            name: "button_meta_mappings",
            start: offset_of!(ProfileV8, button_meta_mappings),
            len: 5 * NUM_KEYS,
            elem: 5,
            per_key: true,
        },
        Field {
            name: "device.schema",
            start: device(offset_of!(DeviceProfileV8, schema)),
            len: 4,
            elem: 4,
            per_key: false,
        },
        Field {
            name: "sensitivity_h",
            start: device(offset_of!(DeviceProfileV8, sensitivity_h)),
            len: NUM_ANALOG_SLOTS,
            elem: 1,
            per_key: true,
        },
        Field {
            name: "sensitivity_l",
            start: device(offset_of!(DeviceProfileV8, sensitivity_l)),
            len: NUM_ANALOG_SLOTS,
            elem: 1,
            per_key: true,
        },
        Field {
            name: "zone_levels",
            start: device(offset_of!(DeviceProfileV8, zone_levels)),
            len: 12,
            elem: 12,
            per_key: false,
        },
        Field {
            name: "zone_key_subscriptions",
            start: device(offset_of!(DeviceProfileV8, zone_key_subscriptions)),
            len: NUM_ANALOG_SLOTS,
            elem: 1,
            per_key: true,
        },
        Field {
            name: "multi_actuation",
            start: device(offset_of!(DeviceProfileV8, multi_actuation)),
            len: 704,
            elem: 704,
            per_key: false,
        },
        Field {
            name: "oled",
            start: device(offset_of!(DeviceProfileV8, oled)),
            len: 640,
            elem: 640,
            per_key: false,
        },
        Field {
            name: "rapid_tap",
            start: device(offset_of!(DeviceProfileV8, rapid_tap)),
            len: 51,
            elem: 51,
            per_key: false,
        },
        Field {
            name: "device.padding",
            start: device(offset_of!(DeviceProfileV8, padding)),
            len: 3,
            elem: 3,
            per_key: false,
        },
        Field {
            name: "macro_events",
            start: offset_of!(ProfileV8, macro_events),
            len: 9600,
            elem: 9600,
            per_key: false,
        },
        Field {
            name: "guid",
            start: offset_of!(ProfileV8, guid),
            len: 16,
            elem: 16,
            per_key: false,
        },
        Field {
            name: "crc",
            start: CRC_OFFSET,
            len: 4,
            elem: 4,
            per_key: false,
        },
    ]
};

// The table covers every byte exactly once, in order.
const _: () = {
    let mut at = 0;
    let mut i = 0;
    while i < FIELDS.len() {
        assert!(FIELDS[i].start == at);
        assert!(FIELDS[i].len.is_multiple_of(FIELDS[i].elem));
        at += FIELDS[i].len;
        i += 1;
    }
    assert!(at == PROFILE_LEN);
};

fn field(name: &str) -> &'static Field {
    FIELDS.iter().find(|f| f.name == name).expect("known field")
}

fn element(name: &str, index: usize) -> Range<usize> {
    let f = field(name);
    assert!(index < f.len / f.elem, "{name}[{index}] is past the field");
    let start = f.start + index * f.elem;
    start..start + f.elem
}

impl Edit {
    /// Whether the edit names something a setter can change: the same rules as
    /// [`Profile::set_remap`] and [`Profile::set_actuation`].
    pub fn check(self) -> Result<(), PreflightError> {
        let ok = match self {
            Edit::Rename => true,
            Edit::Remap(k) => !k.is_oled_key() && k.default_hid() <= 0xE7,
            Edit::Actuation(k) => k.is_analog(),
        };
        if ok {
            Ok(())
        } else {
            Err(PreflightError::BadEdit(self))
        }
    }

    /// The byte ranges this edit may change (the CRC is always allowed on top). Empty for an edit
    /// that fails [`Edit::check`].
    pub fn ranges(self) -> Vec<Range<usize>> {
        if self.check().is_err() {
            return Vec::new();
        }
        match self {
            Edit::Rename => vec![element("name", 0)],
            Edit::Remap(k) => vec![element("button_mappings", k.index())],
            Edit::Actuation(k) => vec![
                element("sensitivity_h", k.index()),
                element("sensitivity_l", k.index()),
            ],
        }
    }

    /// Whether the bytes this edit owns in `new` hold a value the matching setter writes: a
    /// zero-padded name of 1..=23 printable ASCII characters, a mapping `51 <code> 00 00 00` with
    /// a keyboard key code, a threshold pair from the actuation table. Owning the bytes is not
    /// enough: a mapping entry could otherwise carry any function, and thresholds any value.
    fn value_ok(self, new: &Profile) -> bool {
        let v = new.view();
        match self {
            Edit::Rename => {
                let end = v.name.iter().position(|&b| b == 0).unwrap_or(v.name.len());
                name_ok(&v.name[..end]) && v.name[end..].iter().all(|&b| b == 0)
            }
            Edit::Remap(k) => {
                let m = v.button_mappings[k.index()];
                m.function == FUNCTION_KEY
                    && key_code_ok(m.key_codes[0])
                    && m.key_codes[1..] == [0, 0, 0]
            }
            Edit::Actuation(k) => {
                // Exact table pairs only: the legacy pairs `Level::from_thresholds` reads are
                // never written.
                let pair = (
                    v.device.sensitivity_h[k.index()],
                    v.device.sensitivity_l[k.index()],
                );
                (Level::MIN.get()..=Level::MAX.get())
                    .filter_map(Level::new)
                    .any(|l| l.thresholds() == pair)
            }
        }
    }
}

/// One changed element, named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// `name`, `button_mappings[A]`, `macro_events`, ...
    pub field: String,
    /// Byte range of the element in the profile (the whole element, not only the changed bytes).
    pub range: Range<usize>,
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (bytes {}..{})",
            self.field, self.range.start, self.range.end
        )
    }
}

/// Every element whose bytes differ between `a` and `b`, in byte order.
pub fn diff(a: &[u8; PROFILE_LEN], b: &[u8; PROFILE_LEN]) -> Vec<Change> {
    let mut out = Vec::new();
    for f in FIELDS {
        for i in 0..f.len / f.elem {
            let r = f.start + i * f.elem..f.start + (i + 1) * f.elem;
            if a[r.clone()] == b[r.clone()] {
                continue;
            }
            let field = if f.per_key {
                match Key::from_index(i) {
                    Some(k) => format!("{}[{}]", f.name, k.name()),
                    None => format!("{}[#{i}]", f.name),
                }
            } else {
                f.name.to_string()
            };
            out.push(Change { field, range: r });
        }
    }
    out
}

/// Why a changed profile may not be written.
#[derive(Debug)]
pub enum PreflightError {
    /// The new bytes do not parse on their own.
    Parse(ParseError),
    /// These elements changed although no requested edit owns them.
    Outside(Vec<Change>),
    /// The edit names something no setter changes (actuation of a non-analog key, remap of a
    /// fixed key).
    BadEdit(Edit),
    /// A 12500-byte slot image whose padding after the profile is not all `FF`.
    Padding,
    /// These elements changed inside a requested edit's bytes, but to a value no setter writes
    /// (a mapping that is not `51 <key code> 00 00 00`, thresholds that are no actuation level,
    /// a name that is not 1..=23 printable ASCII characters, zero padded).
    Value(Vec<Change>),
}

impl fmt::Display for PreflightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PreflightError::Parse(e) => write!(f, "the new profile is not valid: {e}"),
            PreflightError::BadEdit(e) => write!(f, "{e:?} is not an edit this tool makes"),
            PreflightError::Padding => write!(
                f,
                "the slot image's padding after the profile is not all FF"
            ),
            PreflightError::Value(c) => {
                write!(f, "the new profile holds values this tool does not write:")?;
                for c in c {
                    write!(f, " {c};")?;
                }
                Ok(())
            }
            PreflightError::Outside(c) => {
                write!(f, "the new profile changes fields that were not asked for:")?;
                for c in c {
                    write!(f, " {c};")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for PreflightError {}

/// Check `new` (bytes about to be written) against `base` (the slot as read in this session):
/// `new` must parse by itself, and every changed element must lie inside the ranges of `edits`
/// or be the CRC, and hold a value the matching setter writes. Returns the named changes for display. No edits and no changes is valid (the
/// identity rewrite of DESIGN M4).
pub fn preflight(
    base: &Profile,
    new: &[u8],
    edits: &[Edit],
) -> Result<Vec<Change>, PreflightError> {
    for e in edits {
        e.check()?;
    }
    if new.len() == IMAGE_LEN && new[PROFILE_LEN..].iter().any(|&b| b != 0xFF) {
        return Err(PreflightError::Padding);
    }
    let parsed = Profile::parse(new).map_err(PreflightError::Parse)?;
    let changes = diff(base.as_bytes(), parsed.as_bytes());
    let allowed: Vec<Range<usize>> = edits
        .iter()
        .flat_map(|e| e.ranges())
        .chain([element("crc", 0)])
        .collect();
    let outside: Vec<Change> = changes
        .iter()
        .filter(|c| {
            !allowed
                .iter()
                .any(|a| a.start <= c.range.start && c.range.end <= a.end)
        })
        .cloned()
        .collect();
    if !outside.is_empty() {
        return Err(PreflightError::Outside(outside));
    }
    // What changed must also be a value a setter writes. Unchanged bytes are not judged: the
    // slot may already hold something this tool would not write (a legacy threshold pair).
    let touched = |e: &Edit, c: &Change| {
        e.ranges()
            .iter()
            .any(|a| a.start <= c.range.start && c.range.end <= a.end)
    };
    let bad: Vec<Change> = changes
        .iter()
        .filter(|c| edits.iter().any(|e| touched(e, c) && !e.value_ok(&parsed)))
        .cloned()
        .collect();
    if !bad.is_empty() {
        return Err(PreflightError::Value(bad));
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{EditError, Layer};

    /// A minimal valid profile (same shape as the device crate's mock): schemas 3 / 8, every
    /// analog key at 1.8 mm, every normal mapping `51 <default hid>`.
    fn base() -> Profile {
        let mut p = vec![0u8; PROFILE_LEN];
        p[0..4].copy_from_slice(&3u32.to_le_bytes());
        p[4..8].copy_from_slice(b"base");
        p[1080..1084].copy_from_slice(&8u32.to_le_bytes());
        p[1084..1154].fill(47);
        p[1154..1224].fill(42);
        for k in Key::all() {
            let at = 80 + 5 * k.index();
            p[at] = FUNCTION_KEY;
            p[at + 1] = k.default_hid();
        }
        p[2704..2710].copy_from_slice(&[1, 2, 3, 4, 5, 6]); // something in the macros
        p[12304..12320].fill(0xAB); // GUID
        let crc = crate::crc::stm32_crc(&p[..CRC_OFFSET]).unwrap();
        p[CRC_OFFSET..].copy_from_slice(&crc.to_le_bytes());
        Profile::parse(&p).unwrap()
    }

    fn key(hid: u8) -> Key {
        Key::from_hid(hid).unwrap()
    }

    #[test]
    fn rename_touches_only_name_and_crc() {
        let b = base();
        let mut p = b.clone();
        p.set_name("Gaming 2").unwrap();
        assert_eq!(p.name(), "Gaming 2");
        let reparsed = Profile::parse(p.as_bytes()).unwrap();
        assert_eq!(reparsed.name(), "Gaming 2");
        let names: Vec<String> = diff(b.as_bytes(), p.as_bytes())
            .into_iter()
            .map(|c| c.field)
            .collect();
        assert_eq!(names, ["name", "crc"]);
        assert_eq!(
            preflight(&b, p.as_bytes(), &[Edit::Rename]).unwrap().len(),
            2
        );
        // A shorter name zero-pads the rest.
        p.set_name("x").unwrap();
        assert!(p.view().name[1..].iter().all(|&c| c == 0));
    }

    #[test]
    fn rename_refuses_bad_names() {
        let mut p = base();
        for bad in ["", "this name is far too long!", "tab\there", "naïve"] {
            assert_eq!(p.set_name(bad), Err(EditError::Name(bad.into())), "{bad:?}");
        }
        assert_eq!(
            p.as_bytes(),
            base().as_bytes(),
            "a refused edit changes nothing"
        );
        p.set_name("twenty-three characters").unwrap();
    }

    #[test]
    fn remap_writes_the_captured_shape() {
        let b = base();
        let a = key(0x04);
        let mut p = b.clone();
        p.set_remap(Layer::Normal, a, 0x05).unwrap();
        // GG's A -> B: entry at 225 = 51 05 00 00 00 (only byte 226 differed from A -> A).
        assert_eq!(&p.as_bytes()[225..230], &[0x51, 0x05, 0, 0, 0]);
        let changes = preflight(&b, p.as_bytes(), &[Edit::Remap(a)]).unwrap();
        assert_eq!(changes[0].field, "button_mappings[A]");
        assert_eq!(changes[0].range, 225..230);
        // Back to its own code restores the base bytes exactly.
        p.set_remap(Layer::Normal, a, 0x04).unwrap();
        assert_eq!(p.as_bytes(), b.as_bytes());
    }

    #[test]
    fn remap_refuses_meta_oled_and_bad_codes() {
        let mut p = base();
        let a = key(0x04);
        assert_eq!(p.set_remap(Layer::Meta, a, 0x05), Err(EditError::MetaLayer));
        let oled = Key::all().find(|k| k.is_oled_key()).unwrap();
        assert_eq!(
            p.set_remap(Layer::Normal, oled, 0x05),
            Err(EditError::FixedKey(oled))
        );
        for code in [0x00, 0x03, 0xE8, 0xFF] {
            assert_eq!(
                p.set_remap(Layer::Normal, a, code),
                Err(EditError::KeyCode(code))
            );
        }
        assert_eq!(p.as_bytes(), base().as_bytes());
    }

    #[test]
    fn actuation_touches_both_thresholds_only() {
        let b = base();
        let a = key(0x04);
        let mut p = b.clone();
        p.set_actuation(a, Level::new(20).unwrap()).unwrap();
        assert_eq!(p.actuation(a), Level::new(20));
        // 2.0 mm = h 57, l 52, as GG saved it; A is firmware index 29.
        assert_eq!(p.as_bytes()[1084 + 29], 57);
        assert_eq!(p.as_bytes()[1154 + 29], 52);
        let names: Vec<String> = preflight(&b, p.as_bytes(), &[Edit::Actuation(a)])
            .unwrap()
            .into_iter()
            .map(|c| c.field)
            .collect();
        assert_eq!(names, ["sensitivity_h[A]", "sensitivity_l[A]", "crc"]);
        let esc = key(0x29);
        assert_eq!(
            p.set_actuation(esc, Level::MAX),
            Err(EditError::NotAnalog(esc))
        );
    }

    #[test]
    fn preflight_catches_changes_nobody_asked_for() {
        let b = base();
        let a = key(0x04);
        let mut p = b.clone();
        p.set_actuation(a, Level::new(20).unwrap()).unwrap();
        // Claiming a different edit than the one made.
        match preflight(&b, p.as_bytes(), &[Edit::Rename]) {
            Err(PreflightError::Outside(c)) => {
                assert_eq!(
                    c.iter().map(|c| c.field.as_str()).collect::<Vec<_>>(),
                    ["sensitivity_h[A]", "sensitivity_l[A]"]
                );
            }
            other => panic!("{other:?}"),
        }
        // The same key's neighbour is not covered by A's edit.
        let mut q = b.clone();
        q.set_actuation(key(0x16), Level::new(20).unwrap()).unwrap(); // S
        assert!(matches!(
            preflight(&b, q.as_bytes(), &[Edit::Actuation(a)]),
            Err(PreflightError::Outside(_))
        ));
        // A byte flipped in the macros, CRC fixed up so the profile still parses.
        let mut raw = *p.as_bytes();
        raw[3000] ^= 0xFF;
        let crc = crate::crc::stm32_crc(&raw[..CRC_OFFSET]).unwrap();
        raw[CRC_OFFSET..].copy_from_slice(&crc.to_le_bytes());
        match preflight(&b, &raw, &[Edit::Actuation(a)]) {
            Err(PreflightError::Outside(c)) => assert_eq!(c[0].field, "macro_events"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn preflight_requires_a_valid_profile() {
        let b = base();
        let mut raw = *b.as_bytes();
        raw[4] = b'X'; // name changed without re-sealing: CRC mismatch
        assert!(matches!(
            preflight(&b, &raw, &[Edit::Rename]),
            Err(PreflightError::Parse(_))
        ));
        assert!(matches!(
            preflight(&b, &raw[..100], &[Edit::Rename]),
            Err(PreflightError::Parse(_))
        ));
    }

    #[test]
    fn identity_is_valid_and_slot_images_are_accepted() {
        let b = base();
        assert_eq!(preflight(&b, b.as_bytes(), &[]).unwrap(), vec![]);
        let image = b.to_image();
        assert_eq!(image.len(), IMAGE_LEN);
        assert_eq!(preflight(&b, &image, &[]).unwrap(), vec![]);
    }

    #[test]
    fn edits_cannot_claim_bytes_they_do_not_own() {
        let mechanical = Key::all().find(|k| !k.is_analog()).unwrap();
        let oled = Key::all().find(|k| k.is_oled_key()).unwrap();
        let fn_key = Key::all()
            .find(|k| k.default_hid() > 0xE7 && !k.is_oled_key())
            .unwrap();
        for e in [
            Edit::Actuation(mechanical),
            Edit::Remap(oled),
            Edit::Remap(fn_key),
        ] {
            assert!(e.ranges().is_empty(), "{e:?}");
            assert!(
                matches!(
                    preflight(&base(), base().as_bytes(), &[e]),
                    Err(PreflightError::BadEdit(_))
                ),
                "{e:?}"
            );
        }
        // The last analog key's ranges stay inside sensitivity_h / sensitivity_l.
        for k in Key::all().filter(|k| k.is_analog()) {
            for r in Edit::Actuation(k).ranges() {
                assert!(
                    r.start >= field("sensitivity_h").start
                        && r.end <= field("sensitivity_l").start + field("sensitivity_l").len
                );
            }
        }
        // Remap refuses Fn, like the setter.
        assert_eq!(
            base().set_remap(Layer::Normal, fn_key, 0x05),
            Err(EditError::FixedKey(fn_key))
        );
    }

    /// `raw` with its CRC recomputed, so it parses.
    fn sealed(mut raw: [u8; PROFILE_LEN]) -> [u8; PROFILE_LEN] {
        let crc = crate::crc::stm32_crc(&raw[..CRC_OFFSET]).unwrap();
        raw[CRC_OFFSET..].copy_from_slice(&crc.to_le_bytes());
        raw
    }

    #[test]
    fn preflight_refuses_values_no_setter_writes() {
        let b = base();
        let a = key(0x04);
        let bad_value = |raw: [u8; PROFILE_LEN], edit: Edit, fields: &[&str]| match preflight(
            &b,
            &sealed(raw),
            &[edit],
        ) {
            Err(PreflightError::Value(c)) => assert_eq!(
                c.iter().map(|c| c.field.as_str()).collect::<Vec<_>>(),
                fields
            ),
            other => panic!("{edit:?}: {other:?}"),
        };
        // A's mapping entry (225..230): another function, a code outside the keyboard page,
        // extra codes. All inside the bytes Remap(A) owns.
        for (at, v) in [
            (225, 0x00),
            (225, 0x52),
            (226, 0xF0),
            (226, 0x00),
            (227, 0x05),
            (229, 0x01),
        ] {
            let mut raw = *b.as_bytes();
            raw[at] = v;
            bad_value(raw, Edit::Remap(a), &["button_mappings[A]"]);
        }
        // Thresholds that are no level: zero, a legacy pair, only one byte of a pair changed.
        for (h, l) in [(0, 0), (255, 255), (57, 62), (50, 46), (57, 42)] {
            let mut raw = *b.as_bytes();
            raw[1084 + 29] = h;
            raw[1154 + 29] = l;
            let changed: Vec<&str> = [("sensitivity_h[A]", h != 47), ("sensitivity_l[A]", l != 42)]
                .iter()
                .filter(|x| x.1)
                .map(|x| x.0)
                .collect();
            bad_value(raw, Edit::Actuation(a), &changed);
        }
        // Names: empty, 24 characters, not printable, bytes after the terminator.
        for name in [&[0u8; 24][..], &[b'x'; 24][..], b"tab\there", b"ok\0junk"] {
            let mut raw = *b.as_bytes();
            raw[4..28].fill(0);
            raw[4..4 + name.len()].copy_from_slice(name);
            bad_value(raw, Edit::Rename, &["name"]);
        }
        // A good edit next to a bad one: only the bad one is named.
        let mut p = b.clone();
        p.set_name("fine").unwrap();
        let mut raw = *p.as_bytes();
        raw[226] = 0xFF;
        match preflight(&b, &sealed(raw), &[Edit::Rename, Edit::Remap(a)]) {
            Err(PreflightError::Value(c)) => assert_eq!(c[0].field, "button_mappings[A]"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn preflight_does_not_judge_bytes_that_did_not_change() {
        // A slot that already holds a legacy threshold pair and a non-key mapping: asking for
        // edits there without changing them is fine, and so is replacing them with good values.
        let mut raw = *base().as_bytes();
        (raw[1084 + 29], raw[1154 + 29]) = (50, 46);
        raw[225] = 0x52;
        let b = Profile::parse(&sealed(raw)).unwrap();
        let a = key(0x04);
        assert_eq!(
            preflight(&b, b.as_bytes(), &[Edit::Actuation(a), Edit::Remap(a)]).unwrap(),
            vec![]
        );
        let mut p = b.clone();
        p.set_actuation(a, Level::new(18).unwrap()).unwrap();
        p.set_remap(Layer::Normal, a, 0x05).unwrap();
        assert_eq!(
            preflight(&b, p.as_bytes(), &[Edit::Actuation(a), Edit::Remap(a)])
                .unwrap()
                .len(),
            4
        );
    }

    #[test]
    fn every_setter_result_passes_preflight() {
        let b = base();
        for k in Key::all() {
            let mut p = b.clone();
            if p.set_remap(Layer::Normal, k, 0xE7).is_ok() {
                preflight(&b, p.as_bytes(), &[Edit::Remap(k)]).unwrap();
            }
            for n in 1..=40 {
                let mut p = b.clone();
                if p.set_actuation(k, Level::new(n).unwrap()).is_ok() {
                    preflight(&b, p.as_bytes(), &[Edit::Actuation(k)]).unwrap();
                }
            }
        }
        for name in ["x", " ", "twenty-three characters", "~!@#"] {
            let mut p = b.clone();
            p.set_name(name).unwrap();
            preflight(&b, p.as_bytes(), &[Edit::Rename]).unwrap();
        }
    }

    #[test]
    fn slot_image_padding_must_be_erased_flash() {
        let mut image = base().to_image();
        assert!(preflight(&base(), &image, &[]).is_ok());
        image[IMAGE_LEN - 100] = 0;
        assert!(matches!(
            preflight(&base(), &image, &[]),
            Err(PreflightError::Padding)
        ));
    }

    #[test]
    fn names_leave_room_for_a_terminator() {
        let mut p = base();
        assert!(p.set_name(&"x".repeat(23)).is_ok());
        assert!(p.set_name(&"x".repeat(24)).is_err());
    }

    #[test]
    fn diff_names_every_field() {
        // Flip one byte of each field and check the name that comes back.
        let b = base();
        for f in FIELDS {
            let mut raw = *b.as_bytes();
            raw[f.start] ^= 1;
            let c = diff(b.as_bytes(), &raw);
            assert_eq!(c.len(), 1, "{}", f.name);
            assert!(
                c[0].field.starts_with(f.name),
                "{} vs {}",
                c[0].field,
                f.name
            );
        }
        // Unused analog slots (68, 69) get an index, not a key name.
        let mut raw = *b.as_bytes();
        raw[1084 + 69] ^= 1;
        assert_eq!(diff(b.as_bytes(), &raw)[0].field, "sensitivity_h[#69]");
    }
}
