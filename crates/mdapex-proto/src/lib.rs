//! Data side of the Apex Pro TKL (2022, USB `1038:1628`) protocol.
//!
//! Pure functions and types only: no HID, no files, no threads. Everything here is testable
//! without a keyboard. See `PROTOCOL.md` at the repository root for the protocol itself.
#![forbid(unsafe_code)]

pub mod actuation;
pub mod command;
pub mod crc;
pub mod edit;
pub mod flash;
pub mod flash_write;
pub mod keys;
pub mod oled;
pub mod pending;
pub mod profile;

/// USB vendor id of SteelSeries.
pub const VID: u16 = 0x1038;
/// USB product id of the Apex Pro TKL (2022) in normal mode.
pub const PID: u16 = 0x1628;
/// Product id of the same keyboard in bootloader mode. Nothing in this project talks to it.
pub const PID_BOOTLOADER: u16 = 0x1629;
/// HID usage page and usage of the configuration collection (interface 1).
pub const CONFIG_USAGE_PAGE: u16 = 0xFFC0;
pub const CONFIG_USAGE: u16 = 0x0001;
/// USB interface number the configuration collection must be on.
pub const CONFIG_INTERFACE: i32 = 1;
