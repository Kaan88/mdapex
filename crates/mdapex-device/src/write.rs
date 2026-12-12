//! The gated profile-slot write (DESIGN section 5, steps 4 to 9; milestone M0.5).
//!
//! **Mock only.** [`FlashWriter`] can only be created on [`MockTransport`]; there is no
//! constructor for the HID transport, and the HID transport's allow-list refuses the erase,
//! chunk and validate reports anyway (see [`mdapex_proto::flash_write`]). Making this reach the
//! keyboard is DESIGN M4, done on the user's machine after review.
//!
//! What a write does, in order:
//! 1. [`FlashWriter::begin`]: pass the [`LiveKeyboard`] gate (no SteelSeries process, known
//!    firmware), read all five slots and store them as a verified [`Backup`] before anything is
//!    sent that could change the keyboard.
//! 2. [`FlashWriter::write_slot`]: read the slot again; it must still equal its backup (or what
//!    this session last wrote to it) and parse
//!    (read-modify-write only). Run [`preflight`] on the new profile: it must parse on its own and
//!    change nothing outside the requested [`Edit`]s. Re-read the slot's backup file from disk.
//! 3. GG's sequence: erase (`02`), 25 chunks (`03`), validate (`B1`); then, beyond GG, read the
//!    slot back and compare all 12500 bytes.
//!    The erase waits up to [`flash_write::ERASE_TIMEOUT_MS`] for its reply.
//! 4. On any failure after the erase: try the same image again, up to [`ATTEMPTS`] in all, each
//!    try behind the gate again; then write the slot's backup (also read back); then stop. The
//!    stop is kept in the [`LiveKeyboard`], so the session stays read-only even if the keyboard is
//!    taken back out of the writer, and the error names the backup folder.
//! 5. Only after a verified write: load the slot (`B2`) if it is the active slot the caller named,
//!    and clear the volatile flag (`34 00`), as GG does after a save. Loading any other slot would
//!    switch profiles, so a write to an inactive slot sends no `B2`. If one of the two fails, the
//!    error is [`Error::WrittenFollowUpFailed`]: the slot does hold the new profile by then.

use mdapex_proto::edit::{Change, Edit, preflight};
use mdapex_proto::flash::{CHUNK_LEN, Slot, chunk_offsets};
use mdapex_proto::flash_write::{self, ERASE_TIMEOUT_MS};
use mdapex_proto::profile::PROFILE_LEN;
use mdapex_proto::profile::Profile;

use crate::backup::{Backup, DeviceInfo};
use crate::{Error, LiveKeyboard, MockTransport, Result, Transport};

/// Tries of the new image before the backup is restored (DESIGN: retry up to twice).
pub const ATTEMPTS: usize = 3;
/// Tries of the backup image when restoring.
pub const RESTORE_ATTEMPTS: usize = 2;

/// A write session: a gated keyboard plus the backup made at its start.
pub struct FlashWriter<T: Transport> {
    live: LiveKeyboard<T>,
    backup: Backup,
    /// The slot the caller says is active (the tool cannot read it).
    active: Slot,
    /// What each slot should hold now: its backup, or the last image this session wrote.
    expected: [Vec<u8>; 5],
}

impl FlashWriter<MockTransport> {
    /// Start a write session on the mock: back up all five slots into `backup_dir` (which must
    /// not already hold a backup) before anything else. `active` is the slot active on the
    /// keyboard, as the user asserts it. `created` and `tool` go into the manifest.
    pub fn begin(
        live: LiveKeyboard<MockTransport>,
        active: Slot,
        backup_dir: &std::path::Path,
        created: &str,
        tool: &str,
    ) -> Result<Self> {
        FlashWriter::begin_any(live, active, backup_dir, created, tool)
    }
}

/// What a successful write did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// The changed fields, by name (from the pre-flight check).
    pub changes: Vec<Change>,
    /// How many tries it took (1 = first time).
    pub attempts: usize,
}

/// How one try of [`FlashWriter::write_image`] failed.
enum Fail {
    /// Nothing reached the keyboard (the erase was refused or gated): the slot is untouched.
    NotSent(Error),
    /// The erase may have run: the slot's state is unknown.
    Sent(Error),
}

impl<T: Transport> FlashWriter<T> {
    fn begin_any(
        mut live: LiveKeyboard<T>,
        active: Slot,
        backup_dir: &std::path::Path,
        created: &str,
        tool: &str,
    ) -> Result<Self> {
        live.gate()?;
        let kb = live.reader();
        let device = DeviceInfo {
            firmware: kb.firmware_version()?,
            layout: kb.layout()?,
            region: kb.region()?,
        };
        let mut images: [Vec<u8>; 5] = Default::default();
        for (slot, image) in Slot::ALL.iter().zip(images.iter_mut()) {
            *image = kb.read_slot(*slot)?;
        }
        let expected = images.clone();
        let backup = Backup::create(backup_dir, images, &device, created, tool)?;
        Ok(FlashWriter {
            live,
            backup,
            active,
            expected,
        })
    }

    pub fn backup(&self) -> &Backup {
        &self.backup
    }

    /// The keyboard session, for reads and live commands.
    pub fn live(&mut self) -> &mut LiveKeyboard<T> {
        &mut self.live
    }

    /// The keyboard session back. If a write failed, it stays stopped (read-only).
    pub fn into_live(self) -> LiveKeyboard<T> {
        self.live
    }

    /// Why the session stopped, if it did. A stopped session refuses every write.
    pub fn stopped(&self) -> Option<&str> {
        self.live.stopped()
    }

    /// Write `new` to `slot`, where `new` is the slot's current profile changed only by `edits`.
    /// An empty `edits` with an unchanged profile is the identity rewrite (DESIGN M4).
    pub fn write_slot(&mut self, slot: Slot, new: &Profile, edits: &[Edit]) -> Result<Written> {
        if let Some(why) = self.live.stopped() {
            return Err(Error::WriterStopped(why.into()));
        }
        let index = slot.index();
        // Read-modify-write: the slot must still hold what was backed up (or what this session
        // last wrote there), and be valid.
        let current = self.live.reader().read_slot(slot)?;
        if current != self.expected[index as usize] {
            return Err(Error::SlotChanged { index });
        }
        let base = Profile::parse(&current).map_err(|e| Error::InvalidSlot {
            index,
            reason: e.to_string(),
        })?;
        // The written image ends in `FF` padding (as GG writes it). If the slot's padding holds
        // anything else, the write would change bytes no edit owns: refuse.
        if current[PROFILE_LEN..].iter().any(|&b| b != 0xFF) {
            let reason = "the padding after the profile is not all FF".to_string();
            return Err(Error::InvalidSlot { index, reason });
        }
        let changes =
            preflight(&base, new.as_bytes(), edits).map_err(|e| Error::Preflight(e.to_string()))?;
        self.backup.verify_slot(slot)?;
        let image = new.to_image();

        let mut last = None;
        for attempt in 1..=ATTEMPTS {
            match self.write_image(slot, &image, true) {
                Ok(()) => {
                    self.expected[index as usize] = image;
                    // From here on the slot holds the new profile: a failure of the follow-up
                    // must say so, not read as "refused" or "nothing was written".
                    let follow_up = |step: &'static str| {
                        move |e: Error| Error::WrittenFollowUpFailed {
                            index,
                            step,
                            cause: Box::new(e),
                        }
                    };
                    if slot == self.active {
                        self.live
                            .load_profile(slot)
                            .map_err(follow_up("loading it (B2)"))?;
                    }
                    self.live
                        .clear_volatile()
                        .map_err(follow_up("clearing the volatile flag (34 00)"))?;
                    return Ok(Written {
                        changes,
                        attempts: attempt,
                    });
                }
                // Nothing was sent on the first try: the slot is as it was, nothing to recover.
                Err(Fail::NotSent(e)) if attempt == 1 => return Err(e),
                Err(Fail::NotSent(e) | Fail::Sent(e)) => last = Some(e),
            }
        }
        let cause = last.map(|e| e.to_string()).unwrap_or_default();
        let backup_dir = self.backup.dir().to_path_buf();
        let restore = self.backup.image(slot).to_vec();
        // The restore skips the SteelSeries gate: an erased slot is worse than a clash with GG.
        let restored =
            (0..RESTORE_ATTEMPTS).any(|_| self.write_image(slot, &restore, false).is_ok());
        if restored {
            self.expected[index as usize] = restore;
        }
        let err = if restored {
            Error::WriteFailedRestored {
                index,
                attempts: ATTEMPTS,
                backup: backup_dir,
                cause,
            }
        } else {
            Error::WriteFailedUnrestored {
                index,
                backup: backup_dir,
                cause,
            }
        };
        self.live.stop(err.to_string());
        Err(err)
    }

    /// Erase (waiting up to [`ERASE_TIMEOUT_MS`]), 25 chunks, validate, read back. With `gated`,
    /// the SteelSeries gate runs first.
    fn write_image(
        &mut self,
        slot: Slot,
        image: &[u8],
        gated: bool,
    ) -> std::result::Result<(), Fail> {
        if gated {
            self.live.gate().map_err(Fail::NotSent)?;
        }
        let kb = self.live.reader();
        let timeout = std::time::Duration::from_millis(ERASE_TIMEOUT_MS);
        let reply = match kb.exchange_slow(&flash_write::erase(slot), timeout) {
            Err(e @ Error::Refused(_)) => return Err(Fail::NotSent(e)),
            r => r.map_err(Fail::Sent)?,
        };
        let sent = |e: Error| Fail::Sent(e);
        flash_write::parse_erase(&reply).map_err(|e| sent(e.into()))?;
        for offset in chunk_offsets() {
            let at = offset as usize;
            let report = flash_write::write_chunk(slot, offset, &image[at..at + CHUNK_LEN])
                .expect("offsets come from chunk_offsets");
            kb.set_feature(&report).map_err(sent)?;
        }
        let reply = kb
            .exchange(&flash_write::validate_profile(slot))
            .map_err(sent)?;
        flash_write::parse_validate(&reply).map_err(|e| sent(e.into()))?;
        if kb.read_slot(slot).map_err(sent)? != image {
            return Err(Fail::Sent(Error::ReadBack {
                index: slot.index(),
            }));
        }
        Ok(())
    }
}
