//! `mdapex show`: what is in a profile.

use std::collections::BTreeMap;
use std::path::PathBuf;

use mdapex_proto::flash::Slot;
use mdapex_proto::keys::{Key, hid_name};
use mdapex_proto::profile::{FUNCTION_KEY, Layer, Mapping, Profile};

use crate::Result;

/// How a binding reads, or `None` if it is the key's default.
pub fn describe(key: Key, m: &Mapping) -> Option<String> {
    let codes: Vec<u8> = m.key_codes.iter().copied().filter(|&c| c != 0).collect();
    if m.function == FUNCTION_KEY {
        if codes == [key.default_hid()] && m.key_codes[1..] == [0, 0, 0] {
            return None;
        }
        if codes.is_empty() {
            return Some("nothing".into());
        }
        return Some(
            codes
                .iter()
                .map(|&c| hid_name(c))
                .collect::<Vec<_>>()
                .join("+"),
        );
    }
    Some(format!(
        "function {:02x} [{}]",
        m.function,
        hex(&m.key_codes)
    ))
}

fn hex(b: &[u8]) -> String {
    b.iter()
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn label(key: Key) -> String {
    format!("{} (#{})", key.name(), key.index())
}

/// Text report of a profile.
pub fn report(p: &Profile, oled: bool) -> String {
    let v = p.view();
    let mut s = String::new();
    s += &format!("name     {:?}\n", p.name());
    s += &format!(
        "schema   {} / device {}, crc {:08x} ok\n",
        v.schema.get(),
        v.device.schema.get(),
        v.crc.get()
    );
    s += &format!(
        "guid     {}\n",
        v.guid
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );

    let remaps: Vec<String> = Key::all()
        .filter(|k| !k.is_oled_key())
        .filter_map(|k| {
            describe(k, &p.mapping(Layer::Normal, k)).map(|d| format!("  {} -> {d}", label(k)))
        })
        .collect();
    s += &format!(
        "remaps   {}\n",
        if remaps.is_empty() {
            "none".into()
        } else {
            remaps.len().to_string()
        }
    );
    for r in remaps {
        s += &r;
        s.push('\n');
    }

    let meta: Vec<String> = Key::all()
        .filter_map(|k| {
            let m = p.mapping(Layer::Meta, k);
            (m.function != 0 || m.key_codes != [0; 4]).then(|| {
                format!(
                    "  {} -> function {:02x} [{}]",
                    label(k),
                    m.function,
                    hex(&m.key_codes)
                )
            })
        })
        .collect();
    s += &format!("meta     {} bindings (raw)\n", meta.len());
    for r in meta {
        s += &r;
        s.push('\n');
    }

    // Actuation, grouped by level; the most common level is the profile's "base".
    let mut groups: BTreeMap<String, Vec<Key>> = BTreeMap::new();
    for k in Key::all().filter(|k| k.is_analog()) {
        let label = match p.actuation(k) {
            Some(l) => format!("{:.1} mm", l.mm()),
            None => {
                let d = &v.device;
                format!(
                    "unknown (h {}, l {})",
                    d.sensitivity_h[k.index()],
                    d.sensitivity_l[k.index()]
                )
            }
        };
        groups.entry(label).or_default().push(k);
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
    s += "actuation\n";
    for (i, (level, keys)) in groups.iter().enumerate() {
        if i == 0 {
            s += &format!("  {level}: {} keys\n", keys.len());
        } else {
            let names: Vec<&str> = keys.iter().map(|k| k.name()).collect();
            s += &format!("  {level}: {}\n", names.join(" "));
        }
    }

    if oled {
        s += "oled\n";
        s += &mdapex_proto::oled::to_text(p.oled());
    }
    s
}

pub fn run(file: Option<PathBuf>, slot: Option<u8>, oled: bool) -> Result<()> {
    let bytes = match (file, slot) {
        (Some(f), _) => std::fs::read(&f).map_err(|e| format!("{}: {e}", f.display()))?,
        (None, Some(n)) => {
            let slot = Slot::from_index(n).ok_or("slot must be 0..4")?;
            crate::open()?.read_slot(slot)?
        }
        (None, None) => return Err("give a FILE or --slot N".into()),
    };
    let p = Profile::parse(&bytes)?;
    print!("{}", report(&p, oled));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Option<Profile> {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/local")
            .join(name);
        Some(Profile::parse(&std::fs::read(p).ok()?).unwrap())
    }

    #[test]
    fn default_binding_is_not_a_remap() {
        let a = Key::from_hid(0x04).unwrap();
        assert_eq!(
            describe(
                a,
                &Mapping {
                    function: 0x51,
                    key_codes: [4, 0, 0, 0]
                }
            ),
            None
        );
        assert_eq!(
            describe(
                a,
                &Mapping {
                    function: 0x51,
                    key_codes: [5, 0, 0, 0]
                }
            )
            .unwrap(),
            "B"
        );
        assert_eq!(
            describe(
                a,
                &Mapping {
                    function: 0x51,
                    key_codes: [0xE0, 0x2C, 0, 0]
                }
            )
            .unwrap(),
            "LCtrl+Space"
        );
    }

    #[test]
    fn reports_fixture_profiles() {
        let Some(p) = fixture("save_remap_a_to_b.bin") else {
            return;
        };
        assert!(report(&p, false).contains("A (#29) -> B"));
        let Some(p) = fixture("save_act_a_2_0.bin") else {
            return;
        };
        assert!(
            report(&p, false).contains("2.0 mm: A"),
            "{}",
            report(&p, false)
        );
        let Some(p) = fixture("slot_80.bin") else {
            return;
        };
        let r = report(&p, true);
        assert!(
            r.contains("\"Default\"") && r.contains("remaps   none"),
            "{r}"
        );
    }
}
