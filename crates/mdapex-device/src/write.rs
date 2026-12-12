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
//! 4. On any failure after the erase: try the same image again, up to [`ATTEMPTS`] in all; then
//!    write the slot's backup (also read back); then stop. A stopped writer refuses every later
//!    write, and the error names the backup folder.
//! 5. Only after a verified write: load the slot (`B2`) and clear the volatile flag (`34 00`), as
//!    GG does after a save.

use mdapex_proto::edit::{Change, Edit, preflight};
use mdapex_proto::flash::{CHUNK_LEN, Slot, chunk_offsets};
use mdapex_proto::flash_write;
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
    /// What each slot should hold now: its backup, or the last image this session wrote.
    expected: [Vec<u8>; 5],
    stopped: Option<String>,
}

impl FlashWriter<MockTransport> {
    /// Start a write session on the mock: back up all five slots into `backup_dir` (which must
    /// not already hold a backup) before anything else. `created` and `tool` go into the manifest.
    pub fn begin(
        live: LiveKeyboard<MockTransport>,
        backup_dir: &std::path::Path,
        created: &str,
        tool: &str,
    ) -> Result<Self> {
        FlashWriter::begin_any(live, backup_dir, created, tool)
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

impl<T: Transport> FlashWriter<T> {
    fn begin_any(mut live: LiveKeyboard<T>, backup_dir: &std::path::Path, created: &str, tool: &str) -> Result<Self> {
        live.gate()?;
        let kb = live.reader();
        let device = DeviceInfo { firmware: kb.firmware_version()?, layout: kb.layout()?, region: kb.region()? };
        let mut images: [Vec<u8>; 5] = Default::default();
        for (slot, image) in Slot::ALL.iter().zip(images.iter_mut()) {
            *image = kb.read_slot(*slot)?;
        }
        let expected = images.clone();
        let backup = Backup::create(backup_dir, images, &device, created, tool)?;
        Ok(FlashWriter { live, backup, expected, stopped: None })
    }

    pub fn backup(&self) -> &Backup {
        &self.backup
    }

    /// The keyboard session, for reads and live commands.
    pub fn live(&mut self) -> &mut LiveKeyboard<T> {
        &mut self.live
    }

    pub fn into_live(self) -> LiveKeyboard<T> {
        self.live
    }

    /// Why the writer stopped, if it did. A stopped writer refuses every write.
    pub fn stopped(&self) -> Option<&str> {
        self.stopped.as_deref()
    }

    /// Write `new` to `slot`, where `new` is the slot's current profile changed only by `edits`.
    /// An empty `edits` with an unchanged profile is the identity rewrite (DESIGN M4).
    pub fn write_slot(&mut self, slot: Slot, new: &Profile, edits: &[Edit]) -> Result<Written> {
        if let Some(why) = &self.stopped {
            return Err(Error::WriterStopped(why.clone()));
        }
        let index = slot.index();
        // Read-modify-write: the slot must still hold what was backed up (or what this session
        // last wrote there), and be valid.
        let current = self.live.reader().read_slot(slot)?;
        if current != self.expected[index as usize] {
            return Err(Error::SlotChanged { index });
        }
        let base =
            Profile::parse(&current).map_err(|e| Error::InvalidSlot { index, reason: e.to_string() })?;
        let changes = preflight(&base, new.as_bytes(), edits).map_err(|e| Error::Preflight(e.to_string()))?;
        self.backup.verify_slot(slot)?;
        let image = new.to_image();

        self.live.gate()?;
        let mut last = None;
        for attempt in 1..=ATTEMPTS {
            match self.write_image(slot, &image) {
                Ok(()) => {
                    self.expected[index as usize] = image;
                    self.live.load_profile(slot)?;
                    self.live.clear_volatile()?;
                    return Ok(Written { changes, attempts: attempt });
                }
                // Refused before anything was sent (the HID allow-list): nothing to recover.
                Err(Error::Refused(why)) if attempt == 1 => return Err(Error::Refused(why)),
                Err(e) => last = Some(e),
            }
        }
        let cause = last.map(|e| e.to_string()).unwrap_or_default();
        let backup_dir = self.backup.dir().to_path_buf();
        let restore = self.backup.image(slot).to_vec();
        let restored = (0..RESTORE_ATTEMPTS).any(|_| self.write_image(slot, &restore).is_ok());
        if restored {
            self.expected[index as usize] = restore;
        }
        let err = if restored {
            Error::WriteFailedRestored { index, attempts: ATTEMPTS, backup: backup_dir, cause }
        } else {
            Error::WriteFailedUnrestored { index, backup: backup_dir, cause }
        };
        self.stopped = Some(err.to_string());
        Err(err)
    }

    /// Erase, 25 chunks, validate, read back. Any failure is an error; the slot's state is then
    /// unknown.
    fn write_image(&mut self, slot: Slot, image: &[u8]) -> Result<()> {
        let kb = self.live.reader();
        let reply = kb.exchange(&flash_write::erase(slot))?;
        flash_write::parse_erase(&reply)?;
        for offset in chunk_offsets() {
            let at = offset as usize;
            let report = flash_write::write_chunk(slot, offset, &image[at..at + CHUNK_LEN])
                .expect("offsets come from chunk_offsets");
            kb.set_feature(&report)?;
        }
        let reply = kb.exchange(&flash_write::validate_profile(slot))?;
        flash_write::parse_validate(&reply)?;
        if kb.read_slot(slot)? != image {
            return Err(Error::ReadBack { index: slot.index() });
        }
        Ok(())
    }
}
