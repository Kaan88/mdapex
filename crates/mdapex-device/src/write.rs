//! One gated profile-slot identity rewrite or explicit restore.

use std::fmt;
use std::path::Path;
use std::time::Duration;

use mdapex_proto::command::{Feature, Output};
use mdapex_proto::edit::preflight;
use mdapex_proto::flash::{CHUNK_LEN, Slot, chunk_offsets};
use mdapex_proto::flash_write::{self, ERASE_TIMEOUT_MS};
use mdapex_proto::profile::Profile;

#[cfg(windows)]
use crate::HidTransport;
use crate::backup::{Backup, DeviceInfo};
use crate::guard::ProcessProbe;
use crate::{Error, LiveKeyboard, MockTransport, Result, Transport};

/// The private proof required by the sealed transport's flash methods.
///
/// ```compile_fail
/// use mdapex_device::write::FlashPermit;
/// use mdapex_proto::flash::Slot;
/// let _permit = FlashPermit { slot: Slot::Slot1, probe: || Some(Vec::new()) };
/// ```
#[doc(hidden)]
pub struct FlashPermit {
    slot: Slot,
    probe: ProcessProbe,
}

impl FlashPermit {
    pub(crate) fn mock_probe(&self) -> ProcessProbe {
        self.probe
    }

    pub(crate) fn validate_output(&self, report: &Output) -> Result<()> {
        flash_write::validate_output(report).map_err(Error::Refused)?;
        if *report != flash_write::erase(self.slot)
            && *report != flash_write::validate_profile(self.slot)
        {
            return Err(Error::Refused(
                "flash output names a slot outside this operation".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn validate_feature(&self, report: &Feature) -> Result<()> {
        flash_write::validate_feature(report).map_err(Error::Refused)?;
        if report[2] != self.slot as u8 {
            return Err(Error::Refused(
                "flash chunk names a slot outside this operation".into(),
            ));
        }
        Ok(())
    }
}

/// A gated session and the verified snapshot taken before any mutation.
pub struct FlashWriter<T: Transport> {
    live: LiveKeyboard<T>,
    backup: Backup,
    used: bool,
}

#[cfg(windows)]
impl FlashWriter<HidTransport> {
    /// Take the same Windows lock and pass the same device identity checks as a live session,
    /// then back up all five slots. The lock stays held through the write and verification.
    pub fn open(backup_dir: &Path, created: &str, tool: &str) -> Result<Self> {
        Self::begin_any(LiveKeyboard::open()?, backup_dir, created, tool)
    }
}

impl FlashWriter<MockTransport> {
    /// Take and verify a fresh snapshot of all five slots on the mock.
    pub fn begin(
        live: LiveKeyboard<MockTransport>,
        backup_dir: &Path,
        created: &str,
        tool: &str,
    ) -> Result<Self> {
        Self::begin_any(live, backup_dir, created, tool)
    }

    /// Inspect or inject faults into the mock.
    pub fn mock_mut(&mut self) -> &mut MockTransport {
        self.live.mock_mut()
    }
}

/// The phase where a write failed after reaching the erase boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlashStep {
    Erase,
    Chunk(u32),
    Validate,
    ReadBack,
    Recheck(Slot),
}

impl fmt::Display for FlashStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Erase => f.write_str("erase (02)"),
            Self::Chunk(offset) => write!(f, "chunk (03) at byte offset {offset}"),
            Self::Validate => f.write_str("validation (B1) after all 25 chunks"),
            Self::ReadBack => f.write_str("target read-back (83) after B1"),
            Self::Recheck(slot) => write!(f, "five-slot comparison at slot {}", slot.index()),
        }
    }
}

#[derive(Debug)]
pub struct Written {
    /// B1 reply bytes 2 and 3, preserved without interpretation.
    pub validation: (u8, u8),
}

/// The exact image and reports of a flash operation. Dropping a plan performs no write.
pub struct PreparedFlash<'a, T: Transport> {
    writer: &'a mut FlashWriter<T>,
    slot: Slot,
    image: Vec<u8>,
    source: Option<Backup>,
}

impl<T: Transport> FlashWriter<T> {
    fn begin_any(
        mut live: LiveKeyboard<T>,
        backup_dir: &Path,
        created: &str,
        tool: &str,
    ) -> Result<Self> {
        live.gate()?;
        let firmware = live.firmware().to_owned();
        // Flash has its own firmware restriction even if the volatile allow-list grows.
        if firmware != "1.19.7" {
            return Err(Error::UnsupportedFirmware(firmware));
        }
        let kb = live.keyboard_mut();
        let device = DeviceInfo {
            firmware,
            layout: kb.layout()?,
            region: kb.region()?,
        };
        let mut images: [Vec<u8>; 5] = Default::default();
        for (slot, image) in Slot::ALL.into_iter().zip(&mut images) {
            *image = kb.read_slot(slot)?;
        }
        let backup = Backup::create(backup_dir, images, &device, created, tool)?;
        backup.verify()?;
        Ok(Self {
            live,
            backup,
            used: false,
        })
    }

    pub fn backup(&self) -> &Backup {
        &self.backup
    }

    /// Return the live session, preserving any write stop recorded during a failure.
    pub fn into_live(self) -> LiveKeyboard<T> {
        self.live
    }

    pub fn prepare_identity(&mut self, slot: Slot) -> Result<PreparedFlash<'_, T>> {
        self.prepare(slot, None)
    }

    /// Plan a restore of this slot's exact image from a verified backup. The current slot may
    /// be blank or invalid, but must still match the fresh snapshot taken by this session.
    pub fn prepare_restore(&mut self, slot: Slot, from: &Path) -> Result<PreparedFlash<'_, T>> {
        let source = Backup::load(from)?;
        if source.info().device != self.backup.info().device {
            return Err(Error::Preflight(format!(
                "restore backup describes a different firmware, layout or region ({:?})",
                source.info().device
            )));
        }
        self.prepare(slot, Some(source))
    }

    fn prepare(&mut self, slot: Slot, source: Option<Backup>) -> Result<PreparedFlash<'_, T>> {
        self.check_current(slot)?;
        let intended = source.as_ref().unwrap_or(&self.backup).image(slot);
        let base = Profile::parse(intended).map_err(|e| Error::InvalidSlot {
            index: slot.index(),
            reason: e.to_string(),
        })?;
        let changes =
            preflight(&base, intended, &[]).map_err(|e| Error::Preflight(e.to_string()))?;
        let image = base.to_image();
        if !changes.is_empty() || image != intended {
            return Err(Error::Preflight(
                "the transfer image differs from the intended slot bytes".into(),
            ));
        }
        Ok(PreparedFlash {
            writer: self,
            slot,
            image,
            source,
        })
    }

    fn check_current(&mut self, slot: Slot) -> Result<()> {
        self.live.gate()?;
        if self.used {
            return Err(Error::Refused(
                "a flash attempt already ran in this session".into(),
            ));
        }
        if self.live.read_slot(slot)? != self.backup.image(slot) {
            return Err(Error::SlotChanged {
                index: slot.index(),
            });
        }
        Ok(())
    }
}

impl<T: Transport> PreparedFlash<'_, T> {
    pub fn erase_report(&self) -> Output {
        flash_write::erase(self.slot)
    }

    pub fn chunk_reports(&self) -> impl Iterator<Item = (u32, Feature)> + '_ {
        chunks(&self.image, self.slot)
    }

    pub fn validate_report(&self) -> Output {
        flash_write::validate_profile(self.slot)
    }

    fn recovery_backup(&self) -> &Backup {
        self.source.as_ref().unwrap_or(&self.writer.backup)
    }

    fn authorize(&mut self) -> Result<FlashPermit> {
        self.writer.check_current(self.slot)?;
        self.writer.backup.verify()?;
        if let Some(source) = &self.source {
            source.verify()?;
        }
        self.writer.live.gate()?;
        Ok(FlashPermit {
            slot: self.slot,
            probe: self.writer.live.process_probe(),
        })
    }

    /// Send one erase, 25 paced chunks and B1. Verify the target, then reread all five slots.
    /// Any failure after erase stops the session and identifies the manual recovery backup.
    pub fn execute(mut self) -> Result<Written> {
        let permit = self.authorize()?;
        self.writer.used = true;
        let erase = self.erase_report();
        let validate = self.validate_report();
        let kb = self.writer.live.keyboard_mut();
        let timeout = Duration::from_millis(ERASE_TIMEOUT_MS);
        let reply = match kb.exchange_flash(&permit, &erase, Some(timeout)) {
            Ok(reply) => reply,
            Err(e)
                if !kb.transport().last_exchange().output_attempted
                    || matches!(
                        e,
                        Error::Refused(_)
                            | Error::SteelSeriesRunning(_)
                            | Error::ProcessCheckFailed
                    ) =>
            {
                return Err(e);
            }
            Err(e) => return Err(self.interrupted(FlashStep::Erase, None, e)),
        };
        if let Err(cause) = flash_write::parse_erase(&reply) {
            return Err(self.interrupted(FlashStep::Erase, None, cause.into()));
        }
        // Generate reports from the same immutable image used by the preview.
        let sent_chunks = chunks(&self.image, self.slot).try_for_each(|(offset, report)| {
            kb.set_flash_feature(&permit, &report)
                .map_err(|error| (offset, error))
        });
        if let Err((offset, cause)) = sent_chunks {
            return Err(self.interrupted(FlashStep::Chunk(offset), None, cause));
        }
        let validation = match kb.exchange_flash(&permit, &validate, None) {
            Ok(reply) => match flash_write::parse_validate(&reply) {
                Ok(bytes) => bytes,
                Err(cause) => {
                    return Err(self.interrupted(
                        FlashStep::Validate,
                        Some((reply[2], reply[3])),
                        cause.into(),
                    ));
                }
            },
            Err(e) => return Err(self.interrupted(FlashStep::Validate, None, e)),
        };
        let index = self.slot.index();
        let check = kb.read_slot(self.slot).and_then(|actual| {
            if actual == self.image {
                Ok(())
            } else {
                Err(Error::ReadBack { index })
            }
        });
        if let Err(e) = check {
            return Err(self.interrupted(FlashStep::ReadBack, Some(validation), e));
        }
        for slot in Slot::ALL {
            let (expected, mismatch) = if slot == self.slot {
                (self.image.as_slice(), Error::ReadBack { index })
            } else {
                (
                    self.writer.backup.image(slot),
                    Error::OtherSlotChanged {
                        index: slot.index(),
                    },
                )
            };
            let check = kb.read_slot(slot).and_then(|actual| {
                if actual == expected {
                    Ok(())
                } else {
                    Err(mismatch)
                }
            });
            if let Err(e) = check {
                return Err(self.interrupted(FlashStep::Recheck(slot), Some(validation), e));
            }
        }
        Ok(Written { validation })
    }

    fn interrupted(
        &mut self,
        step: FlashStep,
        validation: Option<(u8, u8)>,
        cause: Error,
    ) -> Error {
        let error = Error::FlashInterrupted {
            index: self.slot.index(),
            step,
            backup: self.recovery_backup().dir().to_path_buf(),
            validation,
            cause: Box::new(cause),
        };
        self.writer.live.stop(error.to_string());
        error
    }
}

fn chunks(image: &[u8], slot: Slot) -> impl Iterator<Item = (u32, Feature)> + '_ {
    image
        .as_chunks::<CHUNK_LEN>()
        .0
        .iter()
        .zip(chunk_offsets())
        .map(move |(data, offset)| {
            let report =
                flash_write::write_chunk(slot, offset, data).expect("checked image and offsets");
            (offset, report)
        })
}

#[cfg(test)]
pub(crate) fn with_test_flash_permit(slot: Slot, test: impl FnOnce(&FlashPermit)) {
    use crate::{Keyboard, Pacing};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);
    let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("mdapex-permit-{}-{id}", std::process::id()));
    let keyboard = Keyboard::new(MockTransport::valid_profiles(), Pacing::NONE);
    let live = LiveKeyboard::with_mock(keyboard, || Some(Vec::new())).unwrap();
    let mut writer = FlashWriter::begin(live, &dir, "test", "mdapex test").unwrap();
    let permit = writer.prepare_identity(slot).unwrap().authorize().unwrap();
    test(&permit);
    std::fs::remove_dir_all(dir).unwrap();
}
