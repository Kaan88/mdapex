//! Tests against real profile dumps. The dumps are personal data, so they are not in the
//! repository: put them in `fixtures/local/` (see the names below). Tests skip when absent.

use std::path::PathBuf;

use mdapex_proto::keys::Key;
use mdapex_proto::profile::{CRC_OFFSET, FUNCTION_KEY, Layer, Profile};

fn load(name: &str) -> Option<Vec<u8>> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/local")
        .join(name);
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
    for name in [
        "slot_80.bin",
        "slot_81.bin",
        "slot_82.bin",
        "slot_83.bin",
        "slot_84.bin",
    ] {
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
    for (name, level) in [
        ("save_act_a_2_0.bin", 20),
        ("save_act_a_1_0.bin", 10),
        ("slot_81.bin", 18),
    ] {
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
    let Some(mut raw) = load("slot_81.bin") else {
        return;
    };
    raw[100] ^= 1;
    assert!(Profile::parse(&raw).is_err());
    raw[100] ^= 1;
    raw[CRC_OFFSET] ^= 1;
    assert!(Profile::parse(&raw).is_err());
}

/// Byte offsets where two images differ.
fn diff(a: &[u8], b: &[u8]) -> Vec<usize> {
    a.iter()
        .zip(b)
        .enumerate()
        .filter(|(_, (x, y))| x != y)
        .map(|(i, _)| i)
        .collect()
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
    assert!(
        d.iter().all(|&i| i == 226 || is_crc(i)),
        "unexpected diff {d:?}"
    );
}

#[test]
fn actuation_diff_is_one_threshold_pair_and_the_crc() {
    let (Some(x), Some(y)) = (load("save_act_a_2_0.bin"), load("save_act_a_1_0.bin")) else {
        return;
    };
    let d = diff(&x, &y);
    let (h, l) = (1084 + 29, 1154 + 29);
    assert!(d.contains(&h) && d.contains(&l));
    assert!(
        d.iter().all(|&i| i == h || i == l || is_crc(i)),
        "unexpected diff {d:?}"
    );
}

#[test]
fn oled_image_is_a_picture() {
    let Some(raw) = load("slot_81.bin") else {
        return;
    };
    let p = Profile::parse(&raw).unwrap();
    let lit = p.oled().iter().map(|b| b.count_ones()).sum::<u32>();
    // Neither blank nor inverted: a logo and the word "zoo" (checked by eye with --nocapture).
    assert!(lit > 100 && lit < 128 * 40 - 100, "{lit} pixels lit");
    println!("{}", mdapex_proto::oled::to_text(p.oled()));
}

#[test]
fn parse_error_keeps_the_bytes() {
    let Some(mut raw) = load("slot_80.bin") else {
        return;
    };
    raw[4] ^= 0x20;
    let e = Profile::parse(&raw).unwrap_err();
    assert_eq!(e.bytes, raw);
    assert!(Profile::parse(&raw[..100]).is_err());
}

/// Batch2 capture frames 25 and 121 (GG's live actuation reports), first 208 bytes; the other
/// 436 bytes are zero. Thresholds only, no personal data.
const FRAME_25: &str = "38614400043934052f2a062f2a072f2a082f2a092f2a0a2f2a0b2f2a0c2f2a0d2f2a0e2f2a0f2f2a102f2a112f2a122f2a132f2a142f2a152f2a162f2a172f2a182f2a192f2a1a2f2a1b2f2a1c2f2a1d2f2a1e2f2a1f2f2a202f2a212f2a222f2a232f2a242f2a252f2a262f2a272f2a282f2a2a2f2a2b2f2a2c2f2a2d2f2a2e2f2a2f2f2a302f2a312f2a321512332f2a342f2a352f2a362f2a372f2a382f2a392f2a6415128715128815128915128a15128b1512e02f2ae12f2ae22f2ae32f2ae42f2ae52f2ae62f2ae72f2af02f2a";
const FRAME_121: &str = "38614400041512052f2a062f2a072f2a082f2a092f2a0a2f2a0b2f2a0c2f2a0d2f2a0e2f2a0f2f2a102f2a112f2a122f2a132f2a142f2a152f2a162f2a172f2a182f2a192f2a1a2f2a1b2f2a1c2f2a1d2f2a1e2f2a1f2f2a202f2a212f2a222f2a232f2a242f2a252f2a262f2a272f2a282f2a2a2f2a2b2f2a2c2f2a2d2f2a2e2f2a2f2f2a302f2a312f2a321512332f2a342f2a352f2a362f2a372f2a382f2a392f2a6415128715128815128915128a15128b1512e02f2ae12f2ae22f2ae32f2ae42f2ae52f2ae62f2ae72f2af02f2a";

fn frame(prefix: &str) -> Vec<u8> {
    let mut f = vec![0u8; 644];
    for i in 0..prefix.len() / 2 {
        f[i] = u8::from_str_radix(&prefix[2 * i..2 * i + 2], 16).unwrap();
    }
    f
}

#[test]
fn live_actuation_from_saved_profile_matches_what_gg_sent() {
    use mdapex_proto::actuation::ActuationTable;
    use mdapex_proto::command::live_actuation;
    // GG sent `38 61` (frames 25 / 121) and then saved these profiles: the table built from each
    // saved profile must reproduce, all 644 bytes, the report GG sent just before.
    for (name, expected) in [
        ("save_act_a_2_0.bin", FRAME_25),
        ("save_act_a_1_0.bin", FRAME_121),
    ] {
        let Some(raw) = load(name) else { return };
        let p = Profile::parse(&raw).unwrap();
        let r = live_actuation(&ActuationTable::from_profile(&p).unwrap());
        assert_eq!(r.to_vec(), frame(expected), "{name}");
    }
}

/// The setters reproduce GG's own saves byte for byte: starting from one capture, making the
/// change GG made gives exactly the next capture, and the pre-flight check accepts it. Needs the
/// private dumps; skips without them.
#[test]
fn setters_reproduce_gg_saves() {
    use mdapex_proto::actuation::Level;
    use mdapex_proto::edit::{Edit, preflight};

    type Step = (&'static str, &'static str, Box<dyn Fn(&mut Profile)>, Edit);
    let pairs: [Step; 4] = [
        (
            "save_remap_a_to_a.bin",
            "save_remap_a_to_b.bin",
            Box::new(|p| p.set_remap(Layer::Normal, a(), 0x05).unwrap()),
            Edit::Remap(a()),
        ),
        (
            "save_remap_a_to_b.bin",
            "save_remap_a_to_c.bin",
            Box::new(|p| p.set_remap(Layer::Normal, a(), 0x06).unwrap()),
            Edit::Remap(a()),
        ),
        (
            "slot_81.bin",
            "save_act_a_2_0.bin",
            Box::new(|p| p.set_actuation(a(), Level::new(20).unwrap()).unwrap()),
            Edit::Actuation(a()),
        ),
        (
            "save_act_a_2_0.bin",
            "save_act_a_1_0.bin",
            Box::new(|p| p.set_actuation(a(), Level::new(10).unwrap()).unwrap()),
            Edit::Actuation(a()),
        ),
    ];
    for (from, to, change, edit) in pairs {
        let (Some(from_raw), Some(to_raw)) = (load(from), load(to)) else {
            return;
        };
        let base = Profile::parse(&from_raw).unwrap();
        let gg = Profile::parse(&to_raw).unwrap();
        let mut ours = base.clone();
        change(&mut ours);
        let changes = preflight(&base, gg.as_bytes(), &[edit])
            .unwrap_or_else(|e| panic!("{from} -> {to}: GG changed more than the edit owns: {e}"));
        assert_eq!(
            ours.as_bytes(),
            gg.as_bytes(),
            "{from} -> {to}: ours differs from GG's save ({changes:?})"
        );
    }
}
