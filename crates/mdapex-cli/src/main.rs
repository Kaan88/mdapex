//! `mdapex`: command-line tool for the SteelSeries Apex Pro TKL (2022). It identifies the
//! keyboard, backs up the five onboard profiles and shows what is in them (read-only), and with
//! `live --write` sends volatile RAM commands. `flash --write` can rewrite one backed-up slot.

mod dump;
mod flash;
mod live;
mod show;
mod time;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
/// Off Windows no keyboard is ever opened: [`open`] and [`open_live`] fail first. The mock only
/// fills the type parameter.
#[cfg(not(windows))]
use mdapex_device::MockTransport as HidTransport;
#[cfg(windows)]
use mdapex_device::{HidTransport, guard};
use mdapex_device::{Keyboard, LiveKeyboard};

#[derive(Parser)]
#[command(
    name = "mdapex",
    version,
    about = "Apex Pro TKL (2022) tool with read-only, volatile and gated flash commands."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Firmware version, layout, region and unit identifier.
    Info {
        /// Also display the recorded unit identifier from this verified backup.
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Read all five onboard profiles into a backup folder (slot0.bin .. slot4.bin + manifest.txt).
    Dump {
        /// Folder to write to (default: %APPDATA%\mdapex\backups\<UTC timestamp>). Must not
        /// exist yet or be empty; nothing is ever overwritten.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Check a backup folder made by `dump`: manifest present, all five slot files present,
    /// 12500 bytes each and matching the CRC-32 in the manifest, and whether each parses.
    /// Reads files only; does not open the keyboard.
    VerifyBackup {
        /// The backup folder.
        dir: PathBuf,
    },
    /// Show a profile: name, remaps, actuation, optionally the OLED image.
    Show {
        /// A slot dump (12500 bytes) or bare profile (12324 bytes).
        #[arg(required_unless_present = "slot", conflicts_with = "slot")]
        file: Option<PathBuf>,
        /// Read slot N (0..4) from the keyboard instead.
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..5))]
        slot: Option<u8>,
        /// Also draw the profile's OLED image.
        #[arg(long)]
        oled: bool,
    },
    /// Volatile commands (RAM only): reload a slot, volatile flag, live actuation, OLED and RGB.
    /// Without --write, prints what would be sent and changes nothing.
    Live {
        /// Actually send. Refuses while any SteelSeries program is running.
        #[arg(long)]
        write: bool,
        #[command(subcommand)]
        action: live::Action,
    },
    /// Back up all five slots and plan an identity rewrite or explicitly restore one slot.
    Flash {
        /// Enable one flash write after backup and pre-flight checks.
        #[arg(long)]
        write: bool,
        #[command(subcommand)]
        action: flash::Action,
    },
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[cfg(not(windows))]
const NOT_WINDOWS: &str = "the keyboard is only supported on Windows";

/// Open the keyboard, warning (not refusing: everything here is read-only) when SteelSeries
/// software is running, since its traffic can interleave with ours.
#[cfg(windows)]
fn open() -> Result<Keyboard<HidTransport>> {
    match guard::steelseries_processes() {
        Some(p) if !p.is_empty() => eprintln!(
            "warning: {} running; reads usually work, but its traffic can mix with ours",
            p.join(", ")
        ),
        Some(_) => {}
        None => eprintln!("warning: could not list processes to check for SteelSeries GG"),
    }
    Ok(Keyboard::open()?)
}

#[cfg(not(windows))]
fn open() -> Result<Keyboard<HidTransport>> {
    Err(NOT_WINDOWS.into())
}

/// Open the keyboard for volatile commands (the write gate runs inside).
#[cfg(windows)]
fn open_live() -> Result<LiveKeyboard<HidTransport>> {
    Ok(LiveKeyboard::open()?)
}

#[cfg(not(windows))]
fn open_live() -> Result<LiveKeyboard<HidTransport>> {
    Err(NOT_WINDOWS.into())
}

fn info(from: Option<&Path>) -> Result<()> {
    let backup = from.map(mdapex_device::backup::Backup::load).transpose()?;
    let mut kb = open()?;
    println!("firmware {}", kb.firmware_version()?);
    println!("layout   {}", kb.layout()?);
    println!("region   {}", kb.region()?);
    if let Some(backup) = backup {
        flash::write_unit_ids(
            &mut std::io::stdout().lock(),
            backup.info().device.unit_id.as_deref(),
            kb.unit_id(),
        )?;
    } else {
        println!("Current unit {}", kb.unit_id().unwrap_or("(unavailable)"));
    }
    Ok(())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let r = match cli.command {
        Command::Info { from } => info(from.as_deref()),
        Command::Dump { out } => dump::run(out),
        Command::VerifyBackup { dir } => dump::verify(&dir),
        Command::Show { file, slot, oled } => show::run(file, slot, oled),
        Command::Live { write, action } => live::run(write, action),
        Command::Flash { write, action } => flash::run(write, action),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
