//! `mdapex live`: volatile (RAM-only) commands. Without `--write` nothing changes on the keyboard:
//! the report that would be sent is printed (a dry run, which may still *read* a slot).

mod display;

use clap::Subcommand;
use mdapex_device::{LiveKeyboard, Transport};
use mdapex_proto::actuation::{ActuationTable, Level};
use mdapex_proto::command;
use mdapex_proto::flash::Slot;
use mdapex_proto::keys::Key;
use mdapex_proto::profile::Profile;

use crate::Result;

#[derive(Subcommand)]
pub enum Action {
    /// Reload the ACTIVE profile slot: `B2 <N>`. This undoes every live change. The tool cannot
    /// read which slot is active, so you assert it; loading any other slot would switch profiles,
    /// which M3 does not do on purpose. The slot is read first and must be a valid profile.
    Reload {
        /// The slot that is active on the keyboard right now (0..4).
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..5))]
        active_slot: u8,
    },
    /// Clear the profile volatile flag: `34 00`, as GG sends after every save and at start-up.
    /// (`34 01` was never captured and is not offered.)
    VolatileOff,
    /// Live actuation of one key (`38 61`, all 68 analog keys). The other 67 keys are sent at the
    /// levels stored in --active-slot. RAM only: `reload --active-slot N` or a power cycle
    /// restores the stored depths. Do not use the keyboard's OLED menu while a live change is in
    /// effect.
    Actuation {
        /// The slot that is active on the keyboard right now (0..4); the other keys keep its
        /// stored levels.
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..5))]
        active_slot: u8,
        /// Key name, e.g. A, Space, LShift. Must be an analog key.
        #[arg(long)]
        key: String,
        /// Depth in mm, 0.1 to 4.0 in steps of 0.1.
        #[arg(long)]
        mm: String,
    },
    #[command(flatten)]
    Display(display::Action),
}

fn slot(n: u8) -> Slot {
    Slot::from_index(n).expect("clap limits the range to 0..=4")
}

fn hex(b: &[u8]) -> String {
    b.iter()
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// "2.0" -> level 20. Exact tenths only.
fn parse_mm(s: &str) -> Result<Level> {
    let (int, frac) = s.split_once('.').unwrap_or((s, "0"));
    let ok = !int.is_empty()
        && int.len() <= 1
        && frac.len() == 1
        && int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit());
    let level = ok.then(|| int.parse::<u8>().unwrap() * 10 + frac.parse::<u8>().unwrap());
    level
        .and_then(Level::new)
        .ok_or_else(|| format!("--mm {s:?}: expected 0.1 to 4.0 in steps of 0.1").into())
}

fn analog_key(name: &str) -> Result<Key> {
    let key = Key::from_name(name).ok_or_else(|| format!("unknown key {name:?}"))?;
    if !key.is_analog() {
        return Err(format!(
            "{} is not an analog key; its actuation cannot be changed",
            key.name()
        )
        .into());
    }
    Ok(key)
}

/// The table to send, after printing what it changes. Refuses a slot whose thresholds match no
/// level; notes keys whose stored (legacy) pair will be sent in its table form.
fn plan_actuation(n: u8, base: &Profile, key: Key, level: Level) -> Result<ActuationTable> {
    let mut t = ActuationTable::from_profile(base).map_err(|k| {
        format!(
            "slot {n} holds thresholds for {} that match no known level; refusing",
            k.name()
        )
    })?;
    let d = &base.view().device;
    for k in Key::all().filter(|k| k.is_analog() && *k != key) {
        let stored = (d.sensitivity_h[k.index()], d.sensitivity_l[k.index()]);
        let sent = t.get(k).expect("analog").thresholds();
        if stored != sent {
            eprintln!(
                "note: {} is stored as (h {}, l {}), a legacy pair; it is sent as (h {}, l {}), the same level",
                k.name(),
                stored.0,
                stored.1,
                sent.0,
                sent.1
            );
        }
    }
    let old = t.get(key).expect("analog");
    eprintln!(
        "slot {n} {:?}: {} {:.1} mm -> {:.1} mm; the other 67 keys keep this slot's levels",
        base.name(),
        key.name(),
        old.mm(),
        level.mm()
    );
    t.set(key, level);
    Ok(t)
}

fn read_profile(
    kb: &mut mdapex_device::Keyboard<impl mdapex_device::Transport>,
    n: u8,
) -> Result<Profile> {
    Ok(Profile::parse(&kb.read_slot(slot(n))?)?)
}

pub fn run(write: bool, action: Action) -> Result<()> {
    run_with(write, action, crate::open_live)
}

fn run_with<T: Transport>(
    write: bool,
    action: Action,
    open_live: impl FnOnce() -> Result<LiveKeyboard<T>>,
) -> Result<()> {
    if !write {
        return dry_run::<T>(action);
    }
    let mut kb = open_live()?;
    eprintln!(
        "firmware {} (supported); no SteelSeries process running",
        kb.firmware()
    );
    match action {
        Action::Reload { active_slot: n } => {
            let name = Profile::parse(&kb.read_slot(slot(n))?)?.name();
            eprintln!("reloading slot {n} {name:?} (asserted active)");
            let reply = kb.load_profile(slot(n))?;
            println!("sent b2 {n:02x}; reply {}", hex(&reply[..8]));
            if reply[2] != n {
                eprintln!(
                    "note: reply byte 2 is {:02x}, not the slot index {n:02x}",
                    reply[2]
                );
            }
        }
        Action::VolatileOff => {
            let reply = kb.clear_volatile()?;
            println!("sent 34 00; reply {}", hex(&reply[..8]));
        }
        Action::Actuation {
            active_slot: n,
            key,
            mm,
        } => {
            let key = analog_key(&key)?;
            let level = parse_mm(&mm)?;
            let base = Profile::parse(&kb.read_slot(slot(n))?)?;
            let table = plan_actuation(n, &base, key, level)?;
            kb.set_live_actuation(&table)?;
            println!("sent 38 61 (no reply by design); keyboard still answers 90");
            println!(
                "RAM only: `mdapex live --write reload --active-slot {n}` restores the stored depths"
            );
        }
        Action::Display(action) => action.run(Some(&mut kb))?,
    }
    Ok(())
}

fn dry_run<T: Transport>(action: Action) -> Result<()> {
    eprintln!("dry run (no --write): nothing is sent that changes the keyboard");
    match action {
        Action::Reload { active_slot: n } => {
            let name = read_profile(&mut crate::open()?, n)?.name();
            println!(
                "would reload slot {n} {name:?}: send (output) {}",
                hex(&command::load_profile(slot(n))[..4])
            );
        }
        Action::VolatileOff => {
            println!(
                "would send (output) {}",
                hex(&command::set_volatile(false)[..4])
            );
        }
        Action::Actuation {
            active_slot: n,
            key,
            mm,
        } => {
            let key = analog_key(&key)?;
            let level = parse_mm(&mm)?;
            let base = read_profile(&mut crate::open()?, n)?;
            let table = plan_actuation(n, &base, key, level)?;
            let r = command::live_actuation(&table);
            println!("would send (feature, 644 bytes, zero after byte 208):");
            for line in r[..4 + 3 * 68].chunks(24) {
                println!("  {}", hex(line));
            }
        }
        Action::Display(action) => action.run::<T>(None)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Command};
    use clap::Parser;
    use mdapex_device::MockTransport;

    #[test]
    fn mm_parsing_is_strict() {
        assert_eq!(parse_mm("2.0").unwrap().get(), 20);
        assert_eq!(parse_mm("1.8").unwrap().get(), 18);
        assert_eq!(parse_mm("4").unwrap().get(), 40);
        assert_eq!(parse_mm("0.1").unwrap().get(), 1);
        for bad in ["0.0", "4.1", "1.85", "-1.0", "", ".5", "10.0", "1,8", "a"] {
            assert!(parse_mm(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_analog_keys() {
        assert!(analog_key("A").is_ok());
        assert!(analog_key("Esc").is_err());
        assert!(analog_key("F1").is_err());
        assert!(analog_key("zz").is_err());
    }

    #[test]
    fn display_commands_without_write_never_open_the_keyboard() {
        let path = std::env::temp_dir().join(format!("mdapex-dry-run-{}.png", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        let mut encoder = png::Encoder::new(file, 1, 1);
        encoder.set_color(png::ColorType::Grayscale);
        let mut png = encoder.write_header().unwrap();
        png.write_image_data(&[255]).unwrap();
        png.finish().unwrap();

        let path_arg = path.to_str().unwrap();
        let args: &[&[&str]] = &[
            &["oled-test"],
            &["oled-test", "--lsb-first"],
            &["oled-image", path_arg, "--dither"],
            &["oled-restore"],
            &["rgb-key", "A", "fF0080"],
            &["rgb-clear"],
        ];
        for &args in args {
            let cli =
                Cli::try_parse_from(["mdapex", "live"].into_iter().chain(args.iter().copied()))
                    .unwrap();
            let Command::Live { write, action } = cli.command else {
                panic!("expected live")
            };
            assert!(!write);
            run_with::<MockTransport>(write, action, || panic!("dry run invoked the live opener"))
                .unwrap();
        }
        std::fs::remove_file(path).unwrap();
    }
}
