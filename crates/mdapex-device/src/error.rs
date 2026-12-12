use std::fmt;

use mdapex_proto::command::ReplyError;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    /// The HID layer failed (open, write, read, feature report).
    Hid(String),
    /// No configuration interface of an Apex Pro TKL (2022) was found.
    NotFound { seen: Vec<String> },
    /// The keyboard is in bootloader mode (PID 0x1629). Nothing in this project talks to it.
    Bootloader,
    /// The configuration collection is not on USB interface 1, so it is not the interface the
    /// protocol notes describe. Refused rather than guessed.
    WrongInterface { found: i32 },
    /// No reply within the timeout.
    Timeout { command: u8 },
    /// Too many replies to other commands arrived before the expected one.
    StrayReplies { command: u8, strays: Vec<u8> },
    /// A report of an unexpected size came back.
    ReportSize { expected: usize, got: usize },
    /// The keyboard answered, but not as expected.
    Reply(ReplyError),
    /// Write gate: SteelSeries software is running (these processes).
    SteelSeriesRunning(Vec<String>),
    /// Write gate: the process list could not be read, so GG cannot be ruled out.
    ProcessCheckFailed,
    /// Write gate: the firmware is not one the write commands were verified on.
    UnsupportedFirmware(String),
    /// A slot was not loaded because its contents do not parse as a valid profile.
    InvalidSlot { index: u8, reason: String },
    /// The transport refused a report that is not on the allow-list. Nothing was sent.
    Refused(String),
    /// A state-changing command failed after it may already have reached the keyboard.
    MaybeSent { command: String, cause: Box<Error> },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Hid(m) => write!(f, "HID error: {m}"),
            Error::NotFound { seen } if seen.is_empty() => {
                write!(f, "no Apex Pro TKL (2022) (USB 1038:1628) found")
            }
            Error::NotFound { seen } => write!(
                f,
                "found the keyboard but not its configuration interface (usage page FFC0, usage 1); interfaces seen: {}",
                seen.join(", ")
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
            Error::UnsupportedFirmware(v) => write!(
                f,
                "refusing to write: firmware {v} is not one this tool was verified on ({})",
                crate::live::SUPPORTED_FIRMWARE.join(", ")
            ),
            Error::InvalidSlot { index, reason } => {
                write!(f, "refusing to load slot {index}: it is not a valid profile ({reason})")
            }
            Error::Refused(why) => write!(f, "not sent: {why}"),
            Error::MaybeSent { command, cause } => write!(
                f,
                "{command} may have been sent; the keyboard's state is unknown ({cause}). `mdapex live --write reload --active-slot <n>` returns to the stored profile"
            ),
        }
    }
}

impl std::error::Error for Error {}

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
