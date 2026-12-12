//! Device access for the Apex Pro TKL (2022): a HID transport, a read-only keyboard session, a
//! volatile (RAM-only) session behind a write gate, and a mock transport for tests.
//!
//! The only reports this crate can send are the ones built by [`mdapex_proto::command`]:
//! - [`Keyboard`] (read-only): firmware version (`90`), layout (`F2`), region (`F5`) and the
//!   profile-slot flash read (`83`);
//! - [`LiveKeyboard`] (gated: no SteelSeries process running, known firmware): additionally load
//!   slot (`B2`), volatile flag (`34`) and live actuation (`38 61`). RAM only.
//!
//! [`backup`] is the on-disk store of slot images (files only, no keyboard).
//!
//! [`FlashWriter`] is the gated slot write (erase, chunks, validate, read-back, recovery). It runs
//! on the mock only: it has no constructor for the HID transport, whose allow-list refuses the
//! write reports. Nothing here can erase or write the keyboard's flash.
#![deny(unsafe_code)]

pub mod backup;
#[cfg(any(windows, test))]
mod checked_hid;
mod error;
pub mod guard;
#[cfg(windows)]
pub mod hid;
pub mod keyboard;
pub mod live;
pub mod mock;
pub mod transport;
pub mod write;
#[cfg(windows)]
#[allow(unsafe_code)]
mod write_lock;

pub use error::{Error, LiveRecovery, Result};
#[cfg(windows)]
pub use hid::HidTransport;
pub use keyboard::{Keyboard, Pacing};
pub use live::LiveKeyboard;
pub use mock::MockTransport;
pub use transport::Transport;
pub use write::FlashWriter;
