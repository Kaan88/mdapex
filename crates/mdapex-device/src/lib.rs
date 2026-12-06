//! Device access for the Apex Pro TKL (2022): a HID transport, a read-only keyboard session and
//! a mock transport for tests.
//!
//! **Read-only.** The only reports this crate can send are the ones built by
//! [`mdapex_proto::command`]: firmware version (`90`), layout (`F2`), region (`F5`) and the
//! profile-slot flash read (`83`). Nothing here writes to the keyboard.
#![deny(unsafe_code)]

mod error;
pub mod guard;
pub mod hid;
pub mod keyboard;
pub mod mock;
pub mod transport;

pub use error::{Error, Result};
pub use hid::HidTransport;
pub use keyboard::{Keyboard, Pacing};
pub use mock::MockTransport;
pub use transport::Transport;
