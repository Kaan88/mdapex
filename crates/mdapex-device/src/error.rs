use std::fmt;

use crate::write::FlashStep;
use mdapex_proto::command::ReplyError;

pub type Result<T> = std::result::Result<T, Error>;

/// How to recover when a live command may have reached the keyboard.
#[derive(Debug, Clone, Copy)]
pub enum LiveRecovery {
    ReloadProfile,
    RestoreOled,
    ClearRgb,
    ObserveRgbClear,
    Replug,
    ReplugAfterLiveness,
}

impl fmt::Display for LiveRecovery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ReloadProfile => "`mdapex live --write reload --active-slot <n>` returns to the stored profile",
            Self::RestoreOled => "If the keyboard responds, try `mdapex live --write oled-restore` once. Replug if the screen stays wrong",
            Self::ClearRgb => "If the keyboard responds, try `mdapex live --write rgb-clear` once. Replug if the lighting stays wrong",
            Self::ObserveRgbClear => "Record the error and check the lighting before any retry. Replug if the lighting stays wrong",
            Self::Replug => "Replug and use a read-only `mdapex dump`",
            Self::ReplugAfterLiveness => "The post-write `90` liveness check failed. Stop writes, replug, and use a read-only `mdapex dump`",
        })
    }
}

#[derive(Debug)]
pub enum Error {
    /// A failed generic output invalidated and closed its native HID handle.
    HidSessionClosed,
    /// The Windows configuration collection already has a reader or writer.
    HidSharingViolation,
    /// The Windows HID driver did not complete a report before the caller deadline.
    HidDeadline {
        operation: &'static str,
        completion: String,
        completed_bytes: Option<usize>,
    },
    /// The target and all four peers already match the recovery source.
    RestoreUnneeded { index: u8 },
    /// The HID layer failed (open, write, read, feature report).
    Hid(String),
    /// No configuration interface of an Apex Pro TKL (2022) was found.
    NotFound { seen: Vec<String> },
    /// More than one matching configuration collection was found.
    MultipleKeyboards,
    /// The keyboard is in bootloader mode (PID 0x1629). Nothing in this project talks to it.
    Bootloader,
    /// The configuration collection is not on USB interface 1, so it is not the interface the
    /// protocol notes describe. Refused rather than guessed.
    WrongInterface { found: i32 },
    /// No reply within the timeout.
    Timeout { command: u8 },
    /// Too many replies to other commands arrived before the expected one.
    StrayReplies { command: u8, strays: Vec<u8> },
    /// Unsolicited or malformed input makes flash reply attribution unsafe.
    FlashInput {
        command: Option<u8>,
        received: Option<u8>,
        before_send: bool,
    },
    /// A pre-send input check failed before any report was submitted.
    FlashInputCheck { command: u8, cause: Box<Error> },
    /// Raw interrupt input that cannot be attributed to a flash operation.
    UnexpectedFlashPacket(Vec<u8>),
    /// A report of an unexpected size came back.
    ReportSize { expected: usize, got: usize },
    /// A feature GET reply had an ID other than 00 and cannot be attributed to the request.
    UnexpectedFeatureReportId { got: u8 },
    /// The keyboard answered, but not as expected.
    Reply(ReplyError),
    /// Write gate: SteelSeries software is running (these processes).
    SteelSeriesRunning(Vec<String>),
    /// Write gate: the process list could not be read, so GG cannot be ruled out.
    ProcessCheckFailed,
    /// Another mdapex writer holds the Windows session lock.
    WriteSessionBusy,
    /// The Windows session lock could not be created.
    WriteLockUnavailable(std::io::Error),
    /// Write gate: the firmware is not one the write commands were verified on.
    UnsupportedFirmware(String),
    /// A slot was not loaded because its contents do not parse as a valid profile.
    InvalidSlot { index: u8, reason: String },
    /// The transport refused a report that is not on the allow-list. Nothing was sent.
    Refused(String),
    /// A state-changing command failed after it may already have reached the keyboard.
    MaybeSent {
        command: String,
        cause: Box<Error>,
        recovery: LiveRecovery,
    },
    /// The backup store failed; nothing was written to the keyboard.
    Backup(crate::backup::BackupError),
    /// The new profile failed the pre-flight check; nothing was written.
    Preflight(String),
    /// The slot no longer equals its backup from the start of the session; nothing was written.
    SlotChanged { index: u8 },
    /// A written slot did not read back as written.
    ReadBack { index: u8 },
    /// Another slot differed from its expected image during the five-slot check.
    OtherSlotChanged { index: u8 },
    /// A flash operation failed at or after the erase may have reached the keyboard.
    FlashInterrupted {
        index: u8,
        step: FlashStep,
        backup: std::path::PathBuf,
        validation: Option<(u8, u8)>,
        cause: Box<Error>,
    },
    /// The intended write failed and the session backup was automatically restored.
    WriteFailedRestored {
        index: u8,
        attempts: usize,
        backup: std::path::PathBuf,
        cause: String,
    },
    /// All available attempts failed and the target may be incomplete.
    WriteFailedUnrestored {
        index: u8,
        backup: std::path::PathBuf,
        cause: String,
    },
    /// A peer was unreadable or different. Earlier attempt diagnostics are retained.
    FlashPeerCheck {
        index: u8,
        backup: std::path::PathBuf,
        cause: String,
    },
    /// Volatile follow-up failed after the flash image was verified.
    WrittenFollowUpFailed {
        index: u8,
        step: &'static str,
        cause: Box<Error>,
    },
    /// An earlier write failed in this session; the writer refuses everything since.
    WriterStopped(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::HidSessionClosed => f.write_str("HID session is closed after an I/O failure"),
            Error::HidSharingViolation => f.write_str(
                "another program has the keyboard's configuration interface open. Close GG, Engine, other mdapex sessions and listen",
            ),
            Error::HidDeadline { operation, completion, .. } => {
                write!(f, "{operation} exceeded its deadline ({completion})")
            }
            Error::RestoreUnneeded { index } => {
                write!(f, "Slot {index} and all four peers already match the backup. Skipped recovery erase.")
            }
            Error::Hid(m) => write!(f, "HID error: {m}"),
            Error::NotFound { seen } if seen.is_empty() => {
                write!(f, "no Apex Pro TKL (2022) (USB 1038:1628) found")
            }
            Error::NotFound { seen } => write!(
                f,
                "found the keyboard but not its configuration interface (usage page FFC0, usage 1); interfaces seen: {}",
                seen.join(", ")
            ),
            Error::MultipleKeyboards => write!(
                f,
                "found more than one Apex Pro TKL (2022) configuration interface (USB 1038:1628). Keep only the intended keyboard connected"
            ),
            Error::Bootloader => write!(
                f,
                "the keyboard is in bootloader mode (USB 1038:1629); unplug and replug it, this tool will not talk to the bootloader"
            ),
            Error::WrongInterface { found } => write!(
                f,
                "configuration collection is on USB interface {found}, expected 1; refusing to guess"
            ),
            Error::Timeout { command } => write!(f, "no reply to command {command:02x}"),
            Error::StrayReplies { command, strays } => {
                write!(f, "waiting for a reply to {command:02x}, got replies to")?;
                for s in strays {
                    write!(f, " {s:02x}")?;
                }
                write!(f, " (is SteelSeries GG talking to the keyboard?)")
            }
            Error::ReportSize { expected, got } => {
                write!(f, "report of {got} bytes, expected {expected}")
            }
            Error::UnexpectedFeatureReportId { got } => {
                write!(f, "feature GET returned report ID 0x{got:02X}, expected 0x00")
            }
            Error::FlashInput {
                command, received, ..
            } => {
                match received {
                    Some(opcode) => write!(f, "unexpected input opcode {opcode:02X}")?,
                    None => f.write_str("malformed input report")?,
                }
                match command {
                    Some(opcode) => write!(f, " during flash exchange {opcode:02X}"),
                    None => f.write_str(" during the required flash quiet period"),
                }
            }
            Error::FlashInputCheck { command, cause } => {
                write!(f, "input check before flash report {command:02X} failed ({cause})")
            }
            Error::UnexpectedFlashPacket(bytes) => {
                write!(f, "unexpected flash interrupt input [{bytes:02X?}]")
            }
            Error::Reply(e) => write!(f, "{e}"),
            Error::SteelSeriesRunning(p) => write!(
                f,
                "refusing to write: SteelSeries software is running ({}); quit it (tray icon > Exit) and try again",
                p.join(", ")
            ),
            Error::ProcessCheckFailed => write!(
                f,
                "refusing to write: could not list running processes to rule out SteelSeries GG"
            ),
            Error::WriteSessionBusy => write!(
                f,
                "another mdapex keyboard session is running. Close it before trying again"
            ),
            Error::WriteLockUnavailable(e) => {
                write!(f, "could not acquire the mdapex write-session lock ({e})")
            }
            Error::UnsupportedFirmware(v) => write!(
                f,
                "refusing to write: firmware {v} is not one this tool was verified on ({})",
                crate::live::SUPPORTED_FIRMWARE.join(", ")
            ),
            Error::InvalidSlot { index, reason } => {
                write!(f, "slot {index} image is invalid ({reason})")
            }
            Error::Refused(why) => write!(f, "not sent: {why}"),
            Error::MaybeSent {
                command,
                cause,
                recovery,
            } => write!(f, "{command} may have been sent ({cause}). {recovery}"),
            Error::Backup(e) => write!(f, "backup check failed: {e}"),
            Error::Preflight(e) => write!(f, "{e}; nothing was written"),
            Error::SlotChanged { index } => write!(
                f,
                "slot {index} changed since the backup at the start of this session (did GG save to it?); nothing was written"
            ),
            Error::ReadBack { index } => write!(f, "slot {index} did not read back as written"),
            Error::OtherSlotChanged { index } => {
                write!(f, "slot {index} differs from its expected pre-write image")
            }
            Error::FlashInterrupted {
                index,
                step,
                backup,
                validation,
                cause,
            } => {
                write!(f, "slot {index} flash attempt failed at {step} ({cause}). ")?;
                match step {
                    FlashStep::Erase => write!(
                        f,
                        "Erase may have happened. Slot {index} may be blank or damaged. "
                    )?,
                    FlashStep::Recheck(slot) if slot.index() != *index => write!(
                        f,
                        "Target slot {index} matched the intended image on read-back. The other-slot check failed at slot {}. ",
                        slot.index()
                    )?,
                    _ => write!(f, "Slot {index} may be blank or damaged. ")?,
                }
                if let Some((a, b)) = validation {
                    write!(f, "B1 reply bytes 2 and 3 were {a:02X} {b:02X}. ")?;
                }
                write!(f, "Recovery backup is in {}.", backup.display())
            }
            Error::WriteFailedRestored {
                index,
                attempts,
                backup,
                cause,
            } => write!(
                f,
                "Slot {index} write failed after {attempts} attempts. The backup was written back and verified. This session is read-only. Backup in {}.\n{cause}",
                backup.display()
            ),
            Error::WriteFailedUnrestored {
                index,
                backup,
                cause,
            } => write!(
                f,
                "Automatic writes stopped for slot {index}. It may be empty or damaged. This session is read-only. Recovery backup in {}.\n{cause}",
                backup.display()
            ),
            Error::FlashPeerCheck {
                index,
                backup,
                cause,
            } => write!(
                f,
                "Stopped flash operations for slot {index} after a peer check failed. Recovery backup in {}.\n{cause}",
                backup.display()
            ),
            Error::WrittenFollowUpFailed { index, step, cause } => write!(
                f,
                "Slot {index} was written and verified. The follow-up for {step} failed ({cause})."
            ),
            Error::WriterStopped(why) => write!(
                f,
                "refusing: an earlier write failed in this session ({why})"
            ),
        }
    }
}

impl std::error::Error for Error {}

impl From<crate::backup::BackupError> for Error {
    fn from(e: crate::backup::BackupError) -> Self {
        Error::Backup(e)
    }
}

impl From<ReplyError> for Error {
    fn from(e: ReplyError) -> Self {
        Error::Reply(e)
    }
}

#[cfg(windows)]
impl From<hidapi::HidError> for Error {
    fn from(e: hidapi::HidError) -> Self {
        Error::Hid(e.to_string())
    }
}
