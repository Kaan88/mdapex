//! A session that may change the keyboard's **RAM** state: load a profile slot (`B2`), the
//! volatile flag (`34`), live actuation (`38 61`), direct OLED (`1F 81/82`) and RGB (`40/41`).
//! The HID transport refuses reports outside the allow-list, including flash writes.
//!
//! Getting a [`LiveKeyboard`] on real hardware goes through the write gate: no SteelSeries
//! process may be running (checked again before every command; a failed check refuses), and the
//! firmware must be on [`SUPPORTED_FIRMWARE`].

use std::time::Duration;

use mdapex_proto::actuation::ActuationTable;
use mdapex_proto::command::{self, Feature, Output, Rgb};
use mdapex_proto::flash::Slot;
use mdapex_proto::keys::Key;
use mdapex_proto::oled::Frame;
use mdapex_proto::profile::Profile;

#[cfg(windows)]
use crate::HidTransport;
use crate::guard::{self, ProcessProbe};
use crate::{Error, Keyboard, MockTransport, Result, Transport};

/// Firmware versions allowed by the volatile write gate. M3b commands still need hardware tests.
pub const SUPPORTED_FIRMWARE: &[&str] = &["1.19.7"];

/// Pause after `B2` before the next report. The reply comes after about 19 ms; GG sent its next
/// command about 50 ms after the reply.
pub const LOAD_SETTLE: Duration = Duration::from_millis(100);

/// Pause after a live feature report before the confirming `90` query. GG sent nothing for
/// seconds after `38 61`.
pub const LIVE_SETTLE: Duration = Duration::from_millis(100);

/// The keyboard, with the volatile commands unlocked. Wraps a read-only [`Keyboard`].
pub struct LiveKeyboard<T: Transport> {
    kb: Keyboard<T>,
    probe: ProcessProbe,
    firmware: String,
    settle: bool,
    /// Set when a flash write failed: the session is read-only from then on (DESIGN section 5,
    /// step 9). Nothing clears it; a new session needs a new [`LiveKeyboard`].
    stopped: Option<String>,
}

#[cfg(windows)]
impl LiveKeyboard<HidTransport> {
    /// Check for SteelSeries software **before** opening the device, then open it and pass the
    /// rest of the gate. The process probe is always the real one here.
    pub fn open() -> Result<Self> {
        guard::require_no_steelseries(guard::any_steelseries_processes)?;
        LiveKeyboard::new(Keyboard::open()?, guard::any_steelseries_processes)
    }
}

impl LiveKeyboard<MockTransport> {
    /// A session on the mock, with a caller-chosen process probe and no settle pauses.
    pub fn with_mock(kb: Keyboard<MockTransport>, probe: ProcessProbe) -> Result<Self> {
        let mut k = LiveKeyboard::new(kb, probe)?;
        k.settle = false;
        Ok(k)
    }
}

/// Wrap an error from a state-changing command: once the report was handed to the transport, a
/// failure no longer proves that nothing reached the keyboard.
fn after_send(command: &str, e: Error) -> Error {
    match e {
        // Refused by the allow-list or the gate before anything was written.
        Error::Refused(_)
        | Error::SteelSeriesRunning(_)
        | Error::ProcessCheckFailed
        | Error::WriterStopped(_) => e,
        cause => Error::MaybeSent {
            command: command.into(),
            cause: Box::new(cause),
        },
    }
}

impl<T: Transport> LiveKeyboard<T> {
    /// Pass the write gate: `probe` must report no SteelSeries process, and the firmware
    /// (`90`, read-only) must be on [`SUPPORTED_FIRMWARE`]. `probe` runs again before every
    /// command this session sends.
    fn new(mut kb: Keyboard<T>, probe: ProcessProbe) -> Result<Self> {
        guard::require_no_steelseries(probe)?;
        let firmware = kb.firmware_version()?;
        if !SUPPORTED_FIRMWARE.contains(&firmware.as_str()) {
            return Err(Error::UnsupportedFirmware(firmware));
        }
        Ok(LiveKeyboard {
            kb,
            probe,
            firmware,
            settle: true,
            stopped: None,
        })
    }

    pub fn firmware(&self) -> &str {
        &self.firmware
    }

    /// The read-only operations (firmware, layout, region, slot reads).
    pub fn reader(&mut self) -> &mut Keyboard<T> {
        &mut self.kb
    }

    pub fn into_keyboard(self) -> Keyboard<T> {
        self.kb
    }

    pub(crate) fn gate(&self) -> Result<()> {
        if let Some(why) = &self.stopped {
            return Err(Error::WriterStopped(why.clone()));
        }
        guard::require_no_steelseries(self.probe)
    }

    /// Make the session read-only for good: every later state-changing command is refused.
    pub(crate) fn stop(&mut self, why: String) {
        self.stopped = Some(why);
    }

    /// Why the session was stopped, if it was (an earlier flash write failed).
    pub fn stopped(&self) -> Option<&str> {
        self.stopped.as_deref()
    }

    fn pause(&self, d: Duration) {
        if self.settle {
            std::thread::sleep(d);
        }
    }

    /// Load (activate) a profile slot: `B2 <index>`. Loading the **active** slot again is the
    /// undo for every live change. Loading another slot switches profiles, with unknown
    /// persistence; callers must make sure `slot` is the active one.
    ///
    /// The slot is read first (read-only) and must parse as a valid profile (CRC, schemas);
    /// otherwise nothing is sent. Returns the raw reply (`B2 00 <x>`, `x` observed = index).
    pub fn load_profile(&mut self, slot: Slot) -> Result<Output> {
        let image = self.kb.read_slot(slot)?;
        if let Err(e) = Profile::parse(&image) {
            return Err(Error::InvalidSlot {
                index: slot.index(),
                reason: e.to_string(),
            });
        }
        self.gate()?;
        let what = format!("b2 {:02x}", slot.index());
        let reply = self
            .kb
            .exchange(&command::load_profile(slot))
            .map_err(|e| after_send(&what, e))?;
        command::parse_load_profile(&reply).map_err(|e| after_send(&what, e.into()))?;
        self.pause(LOAD_SETTLE);
        Ok(reply)
    }

    /// Clear the profile volatile flag: `34 00`, as GG sends after a save and at start-up.
    /// (`34 01` is never sent: it was not captured, and the transports refuse it.)
    /// Returns the raw reply.
    pub fn clear_volatile(&mut self) -> Result<Output> {
        self.gate()?;
        let what = "34 00";
        let reply = self
            .kb
            .exchange(&command::set_volatile(false))
            .map_err(|e| after_send(what, e))?;
        command::parse_set_volatile(&reply).map_err(|e| after_send(what, e.into()))?;
        Ok(reply)
    }

    /// Live actuation for all 68 analog keys (`38 61`, main layer): RAM only, undone by
    /// [`LiveKeyboard::load_profile`] of the active slot. The keyboard does not answer the feature
    /// report, so after a pause a firmware query (`90`, read-only) confirms it still responds.
    pub fn set_live_actuation(&mut self, table: &ActuationTable) -> Result<()> {
        self.send_live_feature(&command::live_actuation(table), "38 61 (live actuation)")
    }

    /// Show a temporary OLED frame (`1F 81`), then check that the keyboard still answers `90`.
    pub fn set_live_oled(&mut self, frame: &Frame) -> Result<()> {
        self.send_live_feature(&command::oled_direct_write(frame), "1f 81 (direct OLED)")
    }

    /// Restore the profile OLED image (`1F 82`) and return the `1F 00 82` reply.
    pub fn restore_oled(&mut self) -> Result<Output> {
        self.gate()?;
        let what = "1f 82 (restore OLED)";
        let reply = self
            .kb
            .exchange(&command::oled_stop_direct_write())
            .map_err(|e| after_send(what, e))?;
        command::parse_oled_stop_direct_write(&reply).map_err(|e| after_send(what, e.into()))?;
        Ok(reply)
    }

    /// Change the selected keys' lighting (`40`), then check that the keyboard still answers `90`.
    pub fn set_live_rgb(&mut self, colours: &[(Key, Rgb)]) -> Result<()> {
        let report = command::rgb_direct(colours).map_err(Error::Refused)?;
        self.send_live_feature(&report, "40 (direct RGB)")
    }

    /// Clear direct RGB (`41`). Return the raw matching reply since its format is undocumented.
    pub fn clear_rgb(&mut self) -> Result<Output> {
        self.gate()?;
        self.kb
            .exchange(&command::rgb_clear())
            .map_err(|e| after_send("41 (clear RGB)", e))
    }

    fn send_live_feature(&mut self, report: &Feature, what: &str) -> Result<()> {
        self.gate()?;
        self.kb
            .set_feature(report)
            .map_err(|e| after_send(what, e))?;
        self.pause(LIVE_SETTLE);
        let fw = self
            .kb
            .firmware_version()
            .map_err(|e| after_send(what, e))?;
        if fw != self.firmware {
            return Err(after_send(
                what,
                Error::Hid(format!(
                    "firmware answered {fw:?} afterwards, {:?} before",
                    self.firmware
                )),
            ));
        }
        Ok(())
    }
}
