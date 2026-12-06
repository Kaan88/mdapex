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
        }
    }
}

impl std::error::Error for Error {}

impl From<ReplyError> for Error {
    fn from(e: ReplyError) -> Self {
        Error::Reply(e)
    }
}

impl From<hidapi::HidError> for Error {
    fn from(e: hidapi::HidError) -> Self {
        Error::Hid(e.to_string())
    }
}
