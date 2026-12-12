//! Gated profile-slot writes with bounded retries and verified backup recovery.

use std::fmt;
use std::path::Path;
use std::time::Duration;

use mdapex_proto::command::{Feature, Output};
use mdapex_proto::edit::{Change, Edit, preflight};
use mdapex_proto::flash::{CHUNK_LEN, Slot, chunk_offsets};
use mdapex_proto::flash_write::{self, ERASE_TIMEOUT_MS};
use mdapex_proto::profile::{PROFILE_LEN, Profile};

#[cfg(windows)]
use crate::HidTransport;
use crate::backup::{Backup, DeviceInfo};
use crate::guard::ProcessProbe;
use crate::{Error, Keyboard, LiveKeyboard, MockTransport, Result, Transport};

/// Total attempts of the intended image before restoring the backup.
pub const ATTEMPTS: usize = 3;
/// Total attempts of a verified recovery image.
pub const RESTORE_ATTEMPTS: usize = 2;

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
    active: Option<Slot>,
    expected: [Vec<u8>; 5],
}

#[cfg(windows)]
impl FlashWriter<HidTransport> {
    /// Take the same Windows lock and pass the same device identity checks as a live session,
    /// then back up all five slots. The lock stays held through the write and verification.
    /// An active slot asserted by the caller enables its reload after a verified library edit.
    pub fn open(
        active: Option<Slot>,
        backup_dir: &Path,
        created: &str,
        tool: &str,
    ) -> Result<Self> {
        Self::begin_any(LiveKeyboard::open()?, active, backup_dir, created, tool)
    }
}

impl FlashWriter<MockTransport> {
    /// Take and verify a fresh snapshot of all five slots on the mock.
    pub fn begin(
        live: LiveKeyboard<MockTransport>,
        active: Slot,
        backup_dir: &Path,
        created: &str,
        tool: &str,
    ) -> Result<Self> {
        Self::begin_any(live, Some(active), backup_dir, created, tool)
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// Changed fields from the pre-flight check.
    pub changes: Vec<Change>,
    /// Number of attempts, including the successful one.
    pub attempts: usize,
    /// B1 reply bytes 2 and 3, preserved without interpretation.
    pub validation: (u8, u8),
    /// Phase and diagnostic from each unsuccessful attempt.
    pub failures: Vec<String>,
}

/// The exact image and reports of a flash operation. Dropping a plan performs no write.
pub struct PreparedFlash<'a, T: Transport> {
    writer: &'a mut FlashWriter<T>,
    slot: Slot,
    image: Vec<u8>,
    changes: Vec<Change>,
    source: Option<Backup>,
}

impl<T: Transport> FlashWriter<T> {
    fn begin_any(
        mut live: LiveKeyboard<T>,
        active: Option<Slot>,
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
        let backup = Backup::create(backup_dir, images.clone(), &device, created, tool)?;
        backup.verify()?;
        Ok(Self {
            live,
            backup,
            active,
            expected: images,
        })
    }

    pub fn backup(&self) -> &Backup {
        &self.backup
    }

    /// Access the session for reads and volatile commands. The live API keeps the HID keyboard
    /// private and the session lock excludes any other HID writer.
    pub fn live(&mut self) -> &mut LiveKeyboard<T> {
        &mut self.live
    }

    /// Return the live session, preserving any write stop recorded during a failure.
    pub fn into_live(self) -> LiveKeyboard<T> {
        self.live
    }

    pub fn stopped(&self) -> Option<&str> {
        self.live.stopped()
    }

    /// Write a profile containing only the declared edits. After verification, reload the
    /// caller-asserted active slot if it was written and clear the volatile flag.
    pub fn write_slot(&mut self, slot: Slot, new: &Profile, edits: &[Edit]) -> Result<Written> {
        let current = self.check_current(slot)?;
        let base = parse_slot(slot, &current)?;
        let changes =
            preflight(&base, new.as_bytes(), edits).map_err(|e| Error::Preflight(e.to_string()))?;
        let written = PreparedFlash {
            writer: self,
            slot,
            image: new.to_image(),
            changes,
            source: None,
        }
        .execute_checked()?;

        let follow_up = |step| {
            move |cause| Error::WrittenFollowUpFailed {
                index: slot.index(),
                step,
                cause: Box::new(cause),
            }
        };
        if self.active == Some(slot) {
            self.live
                .load_profile(slot)
                .map_err(follow_up("loading it (B2)"))?;
        }
        self.live
            .clear_volatile()
            .map_err(follow_up("clearing the volatile flag (34 00)"))?;
        Ok(written)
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
        let current = self.check_current(slot)?;
        let intended = source
            .as_ref()
            .map_or(current.as_slice(), |backup| backup.image(slot));
        let base = parse_slot(slot, intended)?;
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
            changes,
            source,
        })
    }

    fn check_current(&mut self, slot: Slot) -> Result<Vec<u8>> {
        self.live.gate()?;
        let current = self.live.read_slot(slot)?;
        if current != self.expected[slot.index() as usize] {
            return Err(Error::SlotChanged {
                index: slot.index(),
            });
        }
        Ok(current)
    }
}

fn parse_slot(slot: Slot, image: &[u8]) -> Result<Profile> {
    let invalid = |reason| Error::InvalidSlot {
        index: slot.index(),
        reason,
    };
    let profile = Profile::parse(image).map_err(|e| invalid(e.to_string()))?;
    if image[PROFILE_LEN..].iter().any(|&byte| byte != 0xFF) {
        return Err(invalid(
            "the padding after the profile is not all FF".into(),
        ));
    }
    Ok(profile)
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

    fn authorize(&self) -> Result<FlashPermit> {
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

    /// Execute the displayed plan. Each attempt verifies the target and then all five slots.
    /// A failed identity can retry, then restore the original verified backup. An explicit
    /// restore retries only the verified source, since its current target may be damaged.
    pub fn execute(self) -> Result<Written> {
        self.writer.check_current(self.slot)?;
        self.execute_checked()
    }

    fn execute_checked(self) -> Result<Written> {
        let index = self.slot.index();
        let backup = self.recovery_backup().dir().to_path_buf();
        let (write_limit, restore_limit) = if self.source.is_some() {
            (RESTORE_ATTEMPTS, 0)
        } else {
            (ATTEMPTS, RESTORE_ATTEMPTS)
        };

        let mut failures = Vec::new();
        for attempt in 1..=write_limit + restore_limit {
            let restoring = attempt > write_limit;
            let image = if restoring {
                self.writer.backup.image(self.slot)
            } else {
                &self.image
            };
            let result = self
                .authorize()
                .map_err(Fail::BeforeErase)
                .and_then(|permit| {
                    write_image(
                        self.writer.live.keyboard_mut(),
                        &permit,
                        image,
                        &self.writer.expected,
                        &backup,
                    )
                });
            let label = if restoring {
                format!("automatic restore attempt {}", attempt - write_limit)
            } else if self.source.is_some() {
                format!("explicit restore attempt {attempt}")
            } else {
                format!("write attempt {attempt}")
            };
            match result {
                Ok(validation) => {
                    self.writer.expected[index as usize] = image.to_vec();
                    if restoring {
                        let (a, b) = validation;
                        failures.push(format!("{label} verified with B1 bytes {a:02X} {b:02X}"));
                        let error = Error::WriteFailedRestored {
                            index,
                            attempts: write_limit,
                            backup,
                            cause: failures.join("\n"),
                        };
                        self.writer.live.stop(error.to_string());
                        return Err(error);
                    }
                    return Ok(Written {
                        changes: self.changes,
                        attempts: attempt,
                        validation,
                        failures,
                    });
                }
                Err(Fail::BeforeErase(error)) if failures.is_empty() => return Err(error),
                Err(Fail::OtherSlot(error)) => {
                    self.writer.live.stop(error.to_string());
                    return Err(error);
                }
                Err(Fail::BeforeErase(error) | Fail::AfterErase(error)) => {
                    failures.push(format!("{label}: {error}"));
                }
            }
        }
        let error = Error::WriteFailedUnrestored {
            index,
            backup,
            cause: failures.join("\n"),
        };
        self.writer.live.stop(error.to_string());
        Err(error)
    }
}

enum Fail {
    BeforeErase(Error),
    AfterErase(Error),
    OtherSlot(Error),
}

/// One attempt, shared by edits, identity and both forms of restore.
fn write_image<T: Transport>(
    kb: &mut Keyboard<T>,
    permit: &FlashPermit,
    image: &[u8],
    expected_slots: &[Vec<u8>; 5],
    backup: &Path,
) -> std::result::Result<(u8, u8), Fail> {
    let slot = permit.slot;
    let index = slot.index();
    let interrupted = |step, validation, cause| Error::FlashInterrupted {
        index,
        step,
        backup: backup.to_path_buf(),
        validation,
        cause: Box::new(cause),
    };
    let after_erase =
        |step, validation, cause| Fail::AfterErase(interrupted(step, validation, cause));
    let timeout = Duration::from_millis(ERASE_TIMEOUT_MS);
    let reply = match kb.exchange_flash(permit, &flash_write::erase(slot), Some(timeout)) {
        Ok(reply) => reply,
        Err(e)
            if !kb.transport().last_exchange().output_attempted
                || matches!(
                    e,
                    Error::Refused(_) | Error::SteelSeriesRunning(_) | Error::ProcessCheckFailed
                ) =>
        {
            return Err(Fail::BeforeErase(e));
        }
        Err(e) => return Err(after_erase(FlashStep::Erase, None, e)),
    };
    flash_write::parse_erase(&reply)
        .map_err(|cause| after_erase(FlashStep::Erase, None, cause.into()))?;
    for (offset, report) in chunks(image, slot) {
        kb.set_flash_feature(permit, &report)
            .map_err(|cause| after_erase(FlashStep::Chunk(offset), None, cause))?;
    }
    let reply = kb
        .exchange_flash(permit, &flash_write::validate_profile(slot), None)
        .map_err(|cause| after_erase(FlashStep::Validate, None, cause))?;
    let validation = flash_write::parse_validate(&reply).map_err(|cause| {
        after_erase(
            FlashStep::Validate,
            Some((reply[2], reply[3])),
            cause.into(),
        )
    })?;
    let check = |kb: &mut Keyboard<T>, checked: Slot, expected: &[u8], mismatch| {
        if kb.read_slot(checked)? == expected {
            Ok(())
        } else {
            Err(mismatch)
        }
    };
    check(kb, slot, image, Error::ReadBack { index })
        .map_err(|cause| after_erase(FlashStep::ReadBack, Some(validation), cause))?;
    for checked in Slot::ALL {
        let step = FlashStep::Recheck(checked);
        if checked == slot {
            check(kb, slot, image, Error::ReadBack { index })
                .map_err(|cause| after_erase(step, Some(validation), cause))?;
        } else {
            let index = checked.index();
            check(
                kb,
                checked,
                &expected_slots[index as usize],
                Error::OtherSlotChanged { index },
            )
            .map_err(|cause| Fail::OtherSlot(interrupted(step, Some(validation), cause)))?;
        }
    }
    Ok(validation)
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
    let mut writer = FlashWriter::begin(live, slot, &dir, "test", "mdapex test").unwrap();
    let permit = writer.prepare_identity(slot).unwrap().authorize().unwrap();
    test(&permit);
    std::fs::remove_dir_all(dir).unwrap();
}
