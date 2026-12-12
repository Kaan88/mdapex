//! `mdapex-gui`: the window for the Apex Pro TKL (2022), on markdown-shared-rs's window host.
//!
//! Read-only skeleton (DESIGN M7, first step): device status, the five profile slots and each
//! analog key's stored actuation. Nothing here writes the keyboard's RAM or flash: the device
//! thread holds only the read-only session (`mdapex_device::Keyboard`).
//!
//! The state is a plain model (`model`), the keyboard is behind one thread (`device`), and the
//! window (`window`, Windows only) draws the model and turns clicks into requests.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![forbid(unsafe_code)]

// Off Windows only the tests use these.
#[cfg_attr(not(windows), allow(dead_code))]
mod device;
#[cfg_attr(not(windows), allow(dead_code))]
mod model;
#[cfg(windows)]
mod window;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    window::run()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!(
        "mdapex-gui runs on Windows only (the keyboard is reached through hidapi's Windows backend)"
    );
    std::process::ExitCode::FAILURE
}
