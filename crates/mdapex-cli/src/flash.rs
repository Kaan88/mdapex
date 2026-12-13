//! Command-line entry point for the single-slot flash gate.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use clap::Subcommand;
use mdapex_device::backup::{Backup, crc32};
use mdapex_device::write::{ATTEMPTS, FlashReports, RESTORE_ATTEMPTS};
use mdapex_device::{Error, FlashWriter};
use mdapex_proto::flash::{CHUNK_LEN, Slot};

use crate::Result;
#[cfg(windows)]
use mdapex_device::FlashHid;
#[cfg(not(windows))]
use mdapex_device::MockTransport as FlashHid;

#[derive(Subcommand)]
pub enum Action {
    /// Preview the write of an unchanged slot. Use flash --write to send it.
    Identity {
        /// Onboard slot index (0..4).
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..5))]
        slot: u8,
        /// Verified dry-run backup. Required for an identity write.
        #[arg(long)]
        baseline: Option<PathBuf>,
    },
    /// Restore one slot from a verified backup. Requires flash --write.
    Restore {
        /// Onboard slot index (0..4).
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..5))]
        slot: u8,
        /// Backup folder containing the manifest and all five slot files.
        #[arg(long)]
        from: PathBuf,
    },
}

#[cfg(windows)]
fn open(backup: &Path, created: &str, tool: &str) -> Result<FlashWriter<FlashHid>> {
    Ok(FlashWriter::open(backup, created, tool)?)
}

#[cfg(windows)]
fn open_recovery(slot: Slot, source: &Path) -> Result<FlashWriter<FlashHid>> {
    Ok(FlashWriter::open_recovery(slot, source)?)
}

#[cfg(not(windows))]
fn open_recovery(_slot: Slot, _source: &Path) -> Result<FlashWriter<FlashHid>> {
    Err(crate::NOT_WINDOWS.into())
}

#[cfg(not(windows))]
fn open(_backup: &Path, _created: &str, _tool: &str) -> Result<FlashWriter<FlashHid>> {
    Err(crate::NOT_WINDOWS.into())
}

pub fn run(write: bool, action: Action) -> Result<()> {
    run_inner(write, action).map_err(|error| failure_message(error.as_ref()).into())
}

fn failure_message(error: &(dyn std::error::Error + 'static)) -> String {
    match error.downcast_ref() {
        Some(Error::WriteFailedUnrestored { index, backup, .. }) => {
            let command = restore_command(*index, backup);
            format!(
                "{error}\nClose other HID clients, reconnect the same keyboard and verify the backup before restoring with\n  {command}"
            )
        }
        Some(Error::WriteFailedRestored { .. }) => error.to_string(),
        Some(Error::FlashPeerCheck { index, backup, .. }) => {
            let command = restore_command(*index, backup);
            format!(
                "{error}\nInvestigate with read-only checks. If the four peers verify and the target needs recovery, use\n  {command}"
            )
        }
        _ => format!("stopped before erase ({error}). No flash mutation was sent."),
    }
}

fn run_inner(write: bool, action: Action) -> Result<()> {
    let (index, baseline, source) = match action {
        Action::Identity { baseline: None, .. } if write => {
            return Err("identity writes require --baseline <dry-run-backup>".into());
        }
        Action::Identity {
            baseline: Some(_), ..
        } if !write => {
            return Err(
                "--baseline is for identity writes. A dry run creates its own baseline.".into(),
            );
        }
        Action::Identity { slot, baseline } => (slot, baseline, None),
        Action::Restore { slot, from } if write => (slot, None, Some(std::path::absolute(from)?)),
        Action::Restore { .. } => {
            return Err("restore requires `mdapex flash --write restore`".into());
        }
    };
    let slot = Slot::from_index(index).expect("clap limits the range to 0..=4");
    let mut writer = if let Some(from) = &source {
        eprintln!("Checking device identity and the original five-slot recovery backup.");
        open_recovery(slot, from)?
    } else {
        let backup =
            crate::dump::default_dir().map_err(|_| "APPDATA is not set for the flash backup")?;
        let backup = std::path::absolute(backup)?;
        let created = crate::time::now_stamp();
        let tool = format!("mdapex {}", env!("CARGO_PKG_VERSION"));
        eprintln!("Checking the write gate and backing up all five onboard slots.");
        open(&backup, &created, &tool)?
    };
    let current_unit = writer.current_unit_id().map(str::to_owned);
    if !write {
        let preview = writer.prepare_identity_preview(slot)?;
        let mut out = io::stdout().lock();
        write_backup_header(&mut out, preview.backup())?;
        write_unit_ids(
            &mut out,
            preview.backup().info().device.unit_id.as_deref(),
            current_unit.as_deref(),
        )?;
        write_plan(&mut out, preview.reports())?;
        writeln!(out, "Dry run complete. No flash mutation sent.")?;
        out.flush()?;
        return Ok(());
    }
    let plan = if let Some(from) = &source {
        writer.prepare_restore(slot, from)?
    } else {
        writer.prepare_identity_from_baseline(
            slot,
            &baseline.expect("identity write requires a baseline"),
        )?
    };
    {
        let mut out = io::stdout().lock();
        write_backup_header(&mut out, plan.recovery_backup())?;
        if let Some(error) = plan.target_read_error() {
            writeln!(
                out,
                "Pre-restore read of target slot {index} failed ({error}). All four peers must verify before erase."
            )?;
        }
        write_plan(&mut out, plan.reports())?;
        if source.is_some() {
            writeln!(
                out,
                "Explicit restore allows up to {RESTORE_ATTEMPTS} attempts from this verified source when results are unambiguous."
            )?;
        } else {
            writeln!(
                out,
                "Identity allows up to {ATTEMPTS} write attempts and {RESTORE_ATTEMPTS} automatic restores when results are unambiguous."
            )?;
        }
        write_recovery_notice(
            &mut out,
            index,
            plan.recovery_backup().dir(),
            plan.recovery_backup().info().device.unit_id.as_deref(),
            current_unit.as_deref(),
        )?;
    }
    eprintln!("Rechecking the backup, the required slot reads and interface quiet before erase.");
    let written = match plan.execute() {
        Err(error @ Error::RestoreUnneeded { .. }) => {
            println!("{error}");
            return Ok(());
        }
        result => result?,
    };
    let (a, b) = written.validation;
    // Sending and verifying have finished by the time this receipt is printed.
    for failure in &written.failures {
        println!("{failure}");
    }
    println!(
        "Erase acknowledged and all 25 chunks sent on attempt {}.",
        written.attempts
    );
    println!("B1 accepted the slot. Reply bytes 2 and 3 were {a:02X} {b:02X}.");
    println!(
        "Slot {index} matched all 12500 bytes. The five-slot reread verified the target and the four other slots."
    );
    println!("The active profile was not reloaded.");
    Ok(())
}

fn write_backup_header(out: &mut impl Write, backup: &Backup) -> io::Result<()> {
    writeln!(
        out,
        "Firmware {}. Verified backup in {}",
        backup.info().device.firmware,
        backup.dir().display()
    )
}

pub(crate) fn write_unit_ids(
    out: &mut impl Write,
    recorded: Option<&str>,
    current: Option<&str>,
) -> io::Result<()> {
    writeln!(out, "Recorded unit {}", recorded.unwrap_or("(unavailable)"))?;
    writeln!(out, "Current unit {}", current.unwrap_or("(unavailable)"))?;
    if current.is_some_and(|id| id.starts_with("path:")) {
        writeln!(
            out,
            "USB serial unavailable. Using the Windows configuration interface instance path."
        )?;
    }
    Ok(())
}

fn write_recovery_notice(
    out: &mut impl Write,
    index: u8,
    backup: &Path,
    recorded: Option<&str>,
    current: Option<&str>,
) -> io::Result<()> {
    write_unit_ids(out, recorded, current)?;
    writeln!(
        out,
        "Recovery command if the operation is interrupted\n  {}",
        restore_command(index, backup)
    )?;
    out.flush()
}

/// The displayed headers and data checksums come from the same fixed image used by execute.
fn write_plan(out: &mut impl Write, plan: FlashReports<'_>) -> io::Result<()> {
    let erase = plan.erase_report();
    writeln!(
        out,
        "Erase output, 64 bytes (65 with report ID 00): {:02X} {:02X} {:02X} + 61 zeros. Wait up to 5 s for 02 00.",
        erase[0], erase[1], erase[2]
    )?;
    for (offset, report) in plan.chunk_reports() {
        let [a, b, c, d, e, f, g, h, i] = report[..9].try_into().expect("9 header bytes");
        let data_crc = crc32(&report[9..9 + CHUNK_LEN]);
        writeln!(
            out,
            "Chunk at {offset:5}, feature 644 bytes (645 with report ID 00): {a:02X} {b:02X} {c:02X} {d:02X} {e:02X} {f:02X} {g:02X} {h:02X} {i:02X} + 500 image bytes (CRC-32 {data_crc:08X}) + 135 zeros."
        )?;
    }
    let validate = plan.validate_report();
    writeln!(
        out,
        "Validate output, 64 bytes (65 with report ID 00): {:02X} {:02X} + 62 zeros. Require B1 00.",
        validate[0], validate[1]
    )?;
    writeln!(
        out,
        "Verification uses 25 feature SET/GET pairs for the target, then 125 for all five slots."
    )?;
    writeln!(
        out,
        "Read SET payloads are 644 bytes (645 with report ID 00): 83 01 <file> F4 01 <offset u32 LE> + 635 zeros."
    )?;
    writeln!(out, "The active profile is not reloaded.")
}

fn restore_command(index: u8, backup: &Path) -> String {
    // The command is printed for PowerShell. Double each literal quote inside its argument.
    let path: String = backup
        .display()
        .to_string()
        .chars()
        .flat_map(|c| {
            let quote = matches!(c, '\'' | '‘' | '’');
            [Some(c), quote.then_some(c)].into_iter().flatten()
        })
        .collect();
    format!("mdapex flash --write restore --slot {index} --from '{path}'")
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn flash_cli_requires_a_slot_and_explicit_restore_consent() {
        for (args, expected_write) in [
            (&["mdapex", "flash", "identity", "--slot", "4"][..], false),
            (
                &["mdapex", "flash", "--write", "identity", "--slot", "4"][..],
                true,
            ),
        ] {
            assert!(matches!(
                crate::Cli::try_parse_from(args).unwrap().command,
                crate::Command::Flash { write, action: Action::Identity { slot: 4, .. } } if write == expected_write
            ));
        }
        assert!(crate::Cli::try_parse_from(["mdapex", "flash", "identity"]).is_err());
        assert!(
            crate::Cli::try_parse_from(["mdapex", "flash", "identity", "--slot", "5"]).is_err()
        );
        assert!(
            crate::Cli::try_parse_from(["mdapex", "flash", "--write", "restore", "--slot", "4"])
                .is_err()
        );
        let no_consent = Action::Restore {
            slot: 4,
            from: "backup".into(),
        };
        assert!(
            run_inner(false, no_consent)
                .unwrap_err()
                .to_string()
                .contains("restore requires")
        );
    }

    #[test]
    fn recovery_command_quotes_the_exact_powershell_path() {
        let backup = Path::new(r"C:\Backups\Operator's keyboard");
        assert_eq!(
            restore_command(3, backup),
            r"mdapex flash --write restore --slot 3 --from 'C:\Backups\Operator''s keyboard'"
        );
    }

    #[test]
    fn identity_write_requires_baseline_before_opening_a_session() {
        let missing = Action::Identity {
            slot: 3,
            baseline: None,
        };
        assert!(
            run_inner(true, missing)
                .unwrap_err()
                .to_string()
                .contains("--baseline")
        );
        assert!(matches!(
            crate::Cli::try_parse_from(["mdapex", "flash", "--write", "identity", "--slot", "3", "--baseline", "dry-run"])
                .unwrap().command,
            crate::Command::Flash { write: true, action: Action::Identity { slot: 3, baseline: Some(path) } }
            if path == Path::new("dry-run")
        ));
    }

    #[test]
    fn recovery_notice_flushes_the_exact_command() {
        #[derive(Default)]
        struct Output {
            bytes: Vec<u8>,
            flushed: bool,
        }
        impl Write for Output {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.bytes.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                self.flushed = true;
                Ok(())
            }
        }
        let mut out = Output::default();
        let backup = Path::new(r"C:\Backups\pre-write");
        write_recovery_notice(
            &mut out,
            3,
            backup,
            Some("path:instance"),
            Some("path:instance"),
        )
        .unwrap();
        assert!(out.flushed);
        let output = String::from_utf8(out.bytes).unwrap();
        assert!(output.contains(&restore_command(3, backup)));
        assert!(output.contains("Recorded unit path:instance\nCurrent unit path:instance"));
    }

    #[test]
    fn only_failed_recovery_prints_the_exact_fallback_command() {
        let backup = Path::new(r"C:\Backups\Original slot");
        let cause = "write attempt 1: no reply to command 02";
        let unverified = Error::WriteFailedUnrestored {
            index: 3,
            backup: backup.into(),
            cause: cause.into(),
        };
        let restored = Error::WriteFailedRestored {
            index: 3,
            attempts: ATTEMPTS,
            backup: backup.into(),
            cause: cause.into(),
        };
        assert!(failure_message(&unverified).ends_with(&restore_command(3, backup)));
        assert!(failure_message(&unverified).contains(cause));
        assert!(failure_message(&restored).contains("backup was written back and verified"));
        assert!(!failure_message(&restored).contains("mdapex flash --write restore"));
    }
}
