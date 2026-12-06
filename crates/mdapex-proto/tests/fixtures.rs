//! Tests against real profile dumps. The dumps are personal data, so they are not in the
//! repository: put them in `fixtures/local/` (see the names below). Tests skip when absent.

use std::path::PathBuf;

use mdapex_proto::keys::Key;
use mdapex_proto::profile::{Layer, Profile, CRC_OFFSET, FUNCTION_KEY};

fn load(name: &str) -> Option<Vec<u8>> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/local").join(name);
    match std::fs::read(&p) {
        Ok(b) => Some(b),
        Err(_) => {
            eprintln!("skipping: {} not present", p.display());
            None
        }
    }
}

fn a() -> Key {
    Key::from_hid(0x04).unwrap()
}

#[test]
fn all_slots_parse_and_reimage_identically() {
    for name in ["slot_80.bin", "slot_81.bin", "slot_82.bin", "slot_83.bin", "slot_84.bin"] {
        let Some(raw) = load(name) else { return };
        let p = Profile::parse(&raw).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(p.to_image(), raw, "{name}: image round trip");
        assert!(!p.name().is_empty());
    }
}

#[test]
fn remap_saves_decode() {
    for (name, expect) in [
        ("save_remap_a_to_b.bin", 0x05),
        ("save_remap_a_to_c.bin", 0x06),
        ("save_remap_a_to_a.bin", 0x04),
    ] {
        let Some(raw) = load(name) else { return };
        let p = Profile::parse(&raw).unwrap();
        let m = p.mapping(Layer::Normal, a());
        assert_eq!(m.function, FUNCTION_KEY, "{name}");
        assert_eq!(m.key_codes[0], expect, "{name}");
    }
}

#[test]
fn actuation_saves_decode() {
    for (name, level) in [("save_act_a_2_0.bin", 20), ("save_act_a_1_0.bin", 10), ("slot_81.bin", 18)] {
        let Some(raw) = load(name) else { return };
        let p = Profile::parse(&raw).unwrap();
        assert_eq!(p.actuation(a()).unwrap().get(), level, "{name}");
        // Every other analog key of "zoo" is at 1.8 mm.
        let b = Key::from_hid(0x05).unwrap();
        assert_eq!(p.actuation(b).unwrap().get(), 18, "{name}");
    }
}

#[test]
fn corrupt_byte_fails_crc() {
    let Some(mut raw) = load("slot_81.bin") else { return };
    raw[100] ^= 1;
    assert!(Profile::parse(&raw).is_err());
    raw[100] ^= 1;
    raw[CRC_OFFSET] ^= 1;
    assert!(Profile::parse(&raw).is_err());
}

/// Byte offsets where two images differ.
fn diff(a: &[u8], b: &[u8]) -> Vec<usize> {
    a.iter().zip(b).enumerate().filter(|(_, (x, y))| x != y).map(|(i, _)| i).collect()
}

fn is_crc(i: usize) -> bool {
    (CRC_OFFSET..CRC_OFFSET + 4).contains(&i)
}

#[test]
fn remap_diff_is_one_key_code_and_the_crc() {
    let (Some(b), Some(c)) = (load("save_remap_a_to_b.bin"), load("save_remap_a_to_c.bin")) else {
        return;
    };
    let d = diff(&b, &c);
    // A is firmware index 29: entry at 80 + 29 * 5 = 225 (function), key_codes[0] at 226.
    assert!(d.contains(&226));
    assert!(d.iter().all(|&i| i == 226 || is_crc(i)), "unexpected diff {d:?}");
}

#[test]
fn actuation_diff_is_one_threshold_pair_and_the_crc() {
    let (Some(x), Some(y)) = (load("save_act_a_2_0.bin"), load("save_act_a_1_0.bin")) else {
        return;
    };
    let d = diff(&x, &y);
    let (h, l) = (1084 + 29, 1154 + 29);
    assert!(d.contains(&h) && d.contains(&l));
    assert!(d.iter().all(|&i| i == h || i == l || is_crc(i)), "unexpected diff {d:?}");
}

#[test]
fn oled_image_is_a_picture() {
    let Some(raw) = load("slot_81.bin") else { return };
    let p = Profile::parse(&raw).unwrap();
    let lit = p.oled().iter().map(|b| b.count_ones()).sum::<u32>();
    // Neither blank nor inverted: a logo and the word "zoo" (checked by eye with --nocapture).
    assert!(lit > 100 && lit < 128 * 40 - 100, "{lit} pixels lit");
    println!("{}", mdapex_proto::oled::to_text(p.oled()));
}

#[test]
fn parse_error_keeps_the_bytes() {
    let Some(mut raw) = load("slot_80.bin") else { return };
    raw[4] ^= 0x20;
    let e = Profile::parse(&raw).unwrap_err();
    assert_eq!(e.bytes, raw);
    assert!(Profile::parse(&raw[..100]).is_err());
}
