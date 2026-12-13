//! Gated profile-slot writes with bounded retries and verified backup recovery.

use std::fmt;
use std::path::Path;
use std::time::Duration;

use mdapex_proto::command::{Feature, Output, ReplyError};
use mdapex_proto::edit::{Change, Edit, preflight};
use mdapex_proto::flash::{CHUNK_LEN, Slot, chunk_offsets};
use mdapex_proto::flash_write::{self, ERASE_TIMEOUT_MS};
use mdapex_proto::profile::{PROFILE_LEN, Profile};

use crate::backup::{Backup, BackupError, DeviceInfo};
use crate::guard::ProcessProbe;
use crate::{Error, Keyboard, LiveKeyboard, MockTransport, Result, Transport};
#[cfg(windows)]
use crate::{FlashHid, Pacing, write_lock::WriteLock};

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

/// A gated session and its original and last verified slot images.
#[cfg_attr(
    windows,
    doc = r#"
Hardware identity requires a baseline.

```compile_fail
use mdapex_device::{FlashHid, FlashWriter};
use mdapex_proto::flash::Slot;
fn bypass(writer: &mut FlashWriter<FlashHid>) {
    writer.prepare_identity(Slot::Slot0).unwrap().execute().unwrap();
}
```

The writer cannot lend or release its hardware live session.

```compile_fail
use mdapex_device::{FlashHid, FlashWriter};
fn bypass(writer: &mut FlashWriter<FlashHid>) {
    writer.live().clear_volatile().unwrap();
}
```

```compile_fail
use mdapex_device::{FlashHid, FlashWriter};
fn bypass(writer: FlashWriter<FlashHid>) {
    writer.into_live().clear_volatile().unwrap();
}
```
"#
)]
pub struct FlashWriter<T: Transport> {
    live: LiveKeyboard<T>,
    backup: Backup,
    expected: [Vec<u8>; 5],
    checkpoint: Option<Backup>,
    checkpoint_number: usize,
    recovery_slot: Option<Slot>,
}

#[cfg(windows)]
impl FlashWriter<FlashHid> {
    pub fn open(backup_dir: &Path, created: &str, tool: &str) -> Result<Self> {
        Self::begin_any(open_flash_live()?, backup_dir, created, tool)
    }

    /// Open a recovery session using an existing backup. It can identify a keyboard whose
    /// selected slot cannot be read, and compares all four peers before any erase.
    pub fn open_recovery(slot: Slot, from: &Path) -> Result<Self> {
        Self::begin_recovery_any(open_flash_live()?, slot, from)
    }
}

#[cfg(windows)]
fn open_flash_live() -> Result<LiveKeyboard<FlashHid>> {
    use crate::guard::{any_steelseries_processes, require_no_steelseries};
    WriteLock::open_session(WriteLock::acquire, |lock| {
        require_no_steelseries(any_steelseries_processes)?;
        let transport = FlashHid::open(lock)?;
        LiveKeyboard::new(
            Keyboard::new(transport, Pacing::HARDWARE),
            any_steelseries_processes,
        )
    })
}

impl FlashWriter<MockTransport> {
    pub fn prepare_identity(&mut self, slot: Slot) -> Result<PreparedFlash<'_, MockTransport>> {
        self.prepare_identity_inner(slot, None)
    }

    pub fn live(&mut self) -> &mut LiveKeyboard<MockTransport> {
        &mut self.live
    }

    pub fn into_live(self) -> LiveKeyboard<MockTransport> {
        self.live
    }

    pub fn begin(
        live: LiveKeyboard<MockTransport>,
        backup_dir: &Path,
        created: &str,
        tool: &str,
    ) -> Result<Self> {
        Self::begin_any(live, backup_dir, created, tool)
    }

    pub fn begin_recovery(
        live: LiveKeyboard<MockTransport>,
        slot: Slot,
        from: &Path,
    ) -> Result<Self> {
        Self::begin_recovery_any(live, slot, from)
    }

    pub fn mock_mut(&mut self) -> &mut MockTransport {
        self.live.mock_mut()
    }
}

/// The phase where a flash attempt failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlashStep {
    Erase,
    Chunk(u32),
    Validate,
    ReadBack,
    Recheck(Slot),
    VerificationQuiet,
}

impl fmt::Display for FlashStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Erase => f.write_str("erase (02)"),
            Self::Chunk(offset) => write!(f, "chunk (03) at byte offset {offset}"),
            Self::Validate => f.write_str("validation (B1) after all 25 chunks"),
            Self::ReadBack => f.write_str("target read-back (83) after B1"),
            Self::Recheck(slot) => write!(f, "five-slot comparison at slot {}", slot.index()),
            Self::VerificationQuiet => f.write_str("final verification input check"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub changes: Vec<Change>,
    pub attempts: usize,
    /// B1 reply bytes 2 and 3, preserved without interpretation.
    pub validation: (u8, u8),
    pub failures: Vec<String>,
}

/// The exact image and reports of a flash operation. Dropping a plan performs no write.
pub struct PreparedFlash<'a, T: Transport> {
    writer: &'a mut FlashWriter<T>,
    slot: Slot,
    image: Vec<u8>,
    changes: Vec<Change>,
    source: Option<Backup>,
    baseline: Option<Backup>,
    target_read_error: Option<Error>,
}

/// A dry-run description. Its reports can be displayed or inspected.
///
/// ```compile_fail
/// use mdapex_device::write::IdentityPreview;
/// fn bypass(preview: IdentityPreview<'_>) {
///     preview.execute().unwrap();
/// }
/// ```
pub struct IdentityPreview<'a> {
    backup: &'a Backup,
    slot: Slot,
    image: Vec<u8>,
}

impl IdentityPreview<'_> {
    pub fn backup(&self) -> &Backup {
        self.backup
    }

    pub fn reports(&self) -> FlashReports<'_> {
        FlashReports {
            slot: self.slot,
            image: &self.image,
        }
    }
}

/// The immutable reports displayed for a preview or a prepared operation.
pub struct FlashReports<'a> {
    slot: Slot,
    image: &'a [u8],
}

impl FlashReports<'_> {
    pub fn erase_report(&self) -> Output {
        flash_write::erase(self.slot)
    }

    pub fn chunk_reports(&self) -> impl Iterator<Item = (u32, Feature)> + '_ {
        chunks(self.image, self.slot)
    }

    pub fn validate_report(&self) -> Output {
        flash_write::validate_profile(self.slot)
    }
}

impl<T: Transport> FlashWriter<T> {
    fn begin_any(
        mut live: LiveKeyboard<T>,
        backup_dir: &Path,
        created: &str,
        tool: &str,
    ) -> Result<Self> {
        let device = identify(&mut live)?;
        let kb = live.keyboard_mut();
        let mut images: [Vec<u8>; 5] = Default::default();
        for (slot, image) in Slot::ALL.into_iter().zip(&mut images) {
            *image = kb.verify_flash_slot(slot)?;
        }
        kb.finish_flash_verification()?;
        let backup = Backup::create(backup_dir, images, &device, created, tool)?;
        backup.verify()?;
        Ok(Self::from_backup(live, backup, None))
    }

    fn begin_recovery_any(mut live: LiveKeyboard<T>, slot: Slot, from: &Path) -> Result<Self> {
        let device = identify(&mut live)?;
        let pinned = from.canonicalize().map_err(|source| BackupError::Io {
            path: from.to_path_buf(),
            source,
        })?;
        let backup = Backup::load(&pinned)?;
        check_device(&device, &backup)?;
        Ok(Self::from_backup(live, backup, Some(slot)))
    }

    fn from_backup(live: LiveKeyboard<T>, backup: Backup, recovery_slot: Option<Slot>) -> Self {
        let expected = Slot::ALL.map(|slot| backup.image(slot).to_vec());
        Self {
            live,
            backup,
            expected,
            checkpoint: None,
            checkpoint_number: 0,
            recovery_slot,
        }
    }

    pub fn backup(&self) -> &Backup {
        &self.backup
    }

    pub fn current_unit_id(&self) -> Option<&str> {
        self.live.unit_id()
    }

    pub fn stopped(&self) -> Option<&str> {
        self.live.stopped()
    }

    /// Write a profile containing only the declared edits.
    pub fn write_slot(&mut self, slot: Slot, new: &Profile, edits: &[Edit]) -> Result<Written> {
        self.prepare_edit(slot, new, edits)?.execute_checked()
    }

    /// Write the edits, with volatile follow-ups only if the target is the active slot
    /// asserted by the caller for this operation.
    pub fn write_slot_with_active(
        &mut self,
        slot: Slot,
        new: &Profile,
        edits: &[Edit],
        active: Slot,
    ) -> Result<Written> {
        let written = self.write_slot(slot, new, edits)?;
        if slot == active {
            if let Err(cause) = self.live.load_profile(slot) {
                return Err(self.follow_up_failed(slot, "loading it (B2)", cause));
            }
            if let Err(cause) = self.live.clear_volatile() {
                return Err(self.follow_up_failed(
                    slot,
                    "clearing the volatile flag (34 00)",
                    cause,
                ));
            }
        }
        Ok(written)
    }

    fn follow_up_failed(&mut self, slot: Slot, step: &'static str, cause: Error) -> Error {
        let stop = terminal_follow_up(&cause);
        let error = Error::WrittenFollowUpFailed {
            index: slot.index(),
            step,
            cause: Box::new(cause),
        };
        if stop {
            self.stop(&error);
        }
        error
    }

    fn prepare_edit(
        &mut self,
        slot: Slot,
        new: &Profile,
        edits: &[Edit],
    ) -> Result<PreparedFlash<'_, T>> {
        let current = self.check_current(slot, false)?;
        let base = parse_slot(slot, &current)?;
        let changes =
            preflight(&base, new.as_bytes(), edits).map_err(|e| Error::Preflight(e.to_string()))?;
        if changes.is_empty()
            && self
                .live
                .keyboard_mut()
                .transport()
                .requires_identity_baseline()
        {
            return Err(Error::Preflight(
                "unchanged profiles require an identity baseline".into(),
            ));
        }
        self.checkpoint_expected()?;
        Ok(PreparedFlash {
            writer: self,
            slot,
            image: new.to_image(),
            changes,
            source: None,
            baseline: None,
            target_read_error: None,
        })
    }

    /// Save the dry-run slot selection alongside the fresh backup. Use the image already
    /// read for the snapshot so preview performs exactly one full read of each slot.
    pub fn prepare_identity_preview(&self, slot: Slot) -> Result<IdentityPreview<'_>> {
        self.live.gate()?;
        if self.recovery_slot.is_some() {
            return Err(Error::Refused(
                "this session requires explicit recovery first".into(),
            ));
        }
        self.backup.verify()?;
        if Slot::ALL
            .into_iter()
            .any(|slot| self.backup.image(slot) != self.expected[slot.index() as usize])
        {
            return Err(Error::Refused(
                "a dry run needs a fresh five-slot snapshot".into(),
            ));
        }
        let image = exact_image(slot, self.backup.image(slot))?;
        self.backup.record_preview(slot)?;
        Ok(IdentityPreview {
            backup: &self.backup,
            slot,
            image,
        })
    }

    /// Require the five freshly backed-up images to match the operator's dry-run backup.
    pub fn prepare_identity_from_baseline(
        &mut self,
        slot: Slot,
        from: &Path,
    ) -> Result<PreparedFlash<'_, T>> {
        let baseline = Backup::load(from)?;
        check_device(&self.backup.info().device, &baseline)?;
        baseline.verify_preview(slot)?;
        for slot in Slot::ALL {
            if self.backup.image(slot) != baseline.image(slot)
                || self.expected[slot.index() as usize] != baseline.image(slot)
            {
                return Err(Error::Preflight(format!(
                    "slot {} differs from the dry-run baseline",
                    slot.index()
                )));
            }
        }
        self.prepare_identity_inner(slot, Some(baseline))
    }

    fn prepare_identity_inner(
        &mut self,
        slot: Slot,
        baseline: Option<Backup>,
    ) -> Result<PreparedFlash<'_, T>> {
        let current = self.check_current(slot, baseline.is_some())?;
        let image = exact_image(slot, &current)?;
        self.checkpoint_expected()?;
        Ok(PreparedFlash {
            writer: self,
            slot,
            image,
            changes: Vec::new(),
            source: None,
            baseline,
            target_read_error: None,
        })
    }

    /// Plan recovery of just the selected slot. Target read failures can be diagnostic.
    /// An unattributable reply refuses recovery. The source manifest, device identity
    /// and all four peers must verify before erasing.
    pub fn prepare_restore(&mut self, slot: Slot, from: &Path) -> Result<PreparedFlash<'_, T>> {
        self.live.gate()?;
        let source = match self.recovery_slot {
            Some(selected) => {
                if selected != slot {
                    return Err(Error::Refused(
                        "recovery session was opened for a different slot".into(),
                    ));
                }
                if !from
                    .canonicalize()
                    .is_ok_and(|from| from == self.backup.dir())
                {
                    return Err(Error::Refused(
                        "recovery session is pinned to its original backup folder".into(),
                    ));
                }
                self.backup.verify()?;
                self.backup.clone()
            }
            None => Backup::load(from)?,
        };
        check_device(&self.backup.info().device, &source)?;
        let image = exact_image(slot, source.image(slot))?;
        let target_read_error = match self.live.read_slot(slot) {
            Err(error) if unattributable(&error) => return Err(error),
            result => result.err(),
        };
        Ok(PreparedFlash {
            writer: self,
            slot,
            image,
            changes: Vec::new(),
            source: Some(source),
            baseline: None,
            target_read_error,
        })
    }

    fn check_current(&mut self, slot: Slot, poll_input: bool) -> Result<Vec<u8>> {
        self.live.gate()?;
        if self.recovery_slot.is_some() {
            return Err(Error::Refused(
                "this session requires explicit recovery first".into(),
            ));
        }
        let index = slot.index();
        check_slot(
            self.live.keyboard_mut(),
            slot,
            &self.expected[index as usize],
            Error::SlotChanged { index },
            poll_input,
        )
    }

    fn rollback_backup(&self) -> &Backup {
        self.checkpoint.as_ref().unwrap_or(&self.backup)
    }

    /// A stopped hardware writer gives up its exclusive device handle and lock.
    fn stop(&mut self, error: &Error) {
        self.live.stop(error.to_string());
        self.live.keyboard_mut().close_flash();
    }

    // A later operation may need to roll back to a previous verified edit. Keep its full
    // image set on disk before mutating, so the printed recovery command names those bytes.
    fn checkpoint_expected(&mut self) -> Result<()> {
        let current = self.rollback_backup();
        current.verify()?;
        if Slot::ALL
            .into_iter()
            .any(|slot| current.image(slot) != self.expected[slot.index() as usize])
        {
            let number = self.checkpoint_number + 1;
            let dir = self.backup.dir().join(format!("before-write-{number}"));
            let info = self.backup.info();
            self.checkpoint = Some(Backup::create(
                &dir,
                self.expected.clone(),
                &info.device,
                &info.created,
                &info.tool,
            )?);
            self.checkpoint_number = number;
        }
        Ok(())
    }
}

fn identify<T: Transport>(live: &mut LiveKeyboard<T>) -> Result<DeviceInfo> {
    live.gate()?;
    let firmware = live.firmware().to_owned();
    if firmware != "1.19.7" {
        return Err(Error::UnsupportedFirmware(firmware));
    }
    let kb = live.keyboard_mut();
    Ok(DeviceInfo {
        firmware,
        layout: kb.layout()?,
        region: kb.region()?,
        unit_id: kb.unit_id().map(str::to_owned),
    })
}

fn check_device(device: &DeviceInfo, source: &Backup) -> Result<()> {
    let recorded = &source.info().device;
    if recorded.unit_id.is_none() || device.unit_id != recorded.unit_id {
        let recorded = recorded.unit_id.as_deref().unwrap_or("(unavailable)");
        let current = device.unit_id.as_deref().unwrap_or("(unavailable)");
        return Err(Error::Preflight(format!(
            "backup unit identifier is missing or does not match this keyboard. Recorded unit {recorded}. Current unit {current}."
        )));
    }
    if device.firmware != recorded.firmware
        || device.layout != recorded.layout
        || device.region != recorded.region
    {
        return Err(Error::Preflight(
            "backup describes a different firmware, layout or region".into(),
        ));
    }
    Ok(())
}

fn exact_image(slot: Slot, intended: &[u8]) -> Result<Vec<u8>> {
    let base = parse_slot(slot, intended)?;
    let changes = preflight(&base, intended, &[]).map_err(|e| Error::Preflight(e.to_string()))?;
    let image = base.to_image();
    if !changes.is_empty() || image != intended {
        return Err(Error::Preflight(
            "the transfer image differs from the intended slot bytes".into(),
        ));
    }
    Ok(image)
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
    pub fn reports(&self) -> FlashReports<'_> {
        FlashReports {
            slot: self.slot,
            image: &self.image,
        }
    }

    pub fn target_read_error(&self) -> Option<&Error> {
        self.target_read_error.as_ref()
    }

    pub fn recovery_backup(&self) -> &Backup {
        self.source
            .as_ref()
            .unwrap_or_else(|| self.writer.rollback_backup())
    }

    fn authorize(&self) -> Result<FlashPermit> {
        self.recovery_backup().verify()?;
        if let Some(baseline) = &self.baseline {
            baseline.verify()?;
            baseline.verify_preview(self.slot)?;
        }
        self.writer.live.gate()?;
        Ok(FlashPermit {
            slot: self.slot,
            probe: self.writer.live.process_probe(),
        })
    }

    /// Execute the displayed plan. Only unambiguous failures can lead to another erase.
    pub fn execute(self) -> Result<Written> {
        if self.source.is_none() {
            self.writer
                .check_current(self.slot, self.baseline.is_some())?;
        }
        self.execute_checked()
    }

    fn execute_checked(self) -> Result<Written> {
        let index = self.slot.index();
        let rollback = self.recovery_backup();
        let backup = rollback.dir().to_path_buf();
        let recovery = self.source.is_some();
        let (write_limit, restore_limit) = if recovery {
            (RESTORE_ATTEMPTS, 0)
        } else {
            (ATTEMPTS, RESTORE_ATTEMPTS)
        };
        let rollback_image = rollback.image(self.slot).to_vec();
        let expected = if let Some(source) = &self.source {
            Slot::ALL.map(|slot| source.image(slot).to_vec())
        } else {
            self.writer.expected.clone()
        };
        let quiet = Duration::from_secs(if recovery { 2 } else { 1 });

        let mut failures = Vec::new();
        for attempt in 1..=write_limit + restore_limit {
            let restoring = attempt > write_limit;
            let image = if restoring {
                &rollback_image
            } else {
                &self.image
            };
            let label = if restoring {
                format!("automatic restore attempt {}", attempt - write_limit)
            } else if recovery {
                format!("explicit restore attempt {attempt}")
            } else {
                format!("write attempt {attempt}")
            };
            let result = self
                .authorize()
                .map_err(Fail::BeforeErase)
                .and_then(|permit| {
                    let kb = self.writer.live.keyboard_mut();
                    let identity = self.baseline.is_some();
                    if attempt > 1 || recovery || identity {
                        let peers = check_slots(kb, self.slot, &expected, None, identity).peers;
                        if !peers.is_empty() {
                            return Err(Fail::Peers(format!("before erase: {}", peers.join("; "))));
                        }
                    }
                    if identity {
                        kb.finish_flash_verification().map_err(Fail::BeforeErase)?;
                    }
                    if recovery && attempt == 1 {
                        match kb.read_slot(self.slot) {
                            Ok(current) if current == self.image => {
                                return Err(Fail::BeforeErase(Error::RestoreUnneeded { index }));
                            }
                            Err(error) if unattributable(&error) => {
                                return Err(Fail::BeforeErase(error));
                            }
                            _ => {}
                        }
                    }
                    if let Err(error) = kb.require_flash_quiet(quiet) {
                        return Err(Fail::BeforeErase(error));
                    }
                    write_image(kb, &permit, image, &expected, &backup)
                });
            match result {
                Ok(validation) => {
                    self.writer.expected = expected;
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
                        self.writer.stop(&error);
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
                Err(Fail::BeforeErase(error)) => {
                    failures.push(format!("{label} stopped before erase: {error}"));
                    break;
                }
                Err(Fail::Peers(details)) => {
                    failures.push(format!("{label}: {details}"));
                    let error = Error::FlashPeerCheck {
                        index,
                        backup,
                        cause: failures.join("\n"),
                    };
                    self.writer.stop(&error);
                    return Err(error);
                }
                Err(Fail::Retry(error)) => failures.push(format!("{label}: {error}")),
                Err(Fail::Stop(error)) => {
                    failures.push(format!("{label}: {error}"));
                    break;
                }
            }
        }
        let error = Error::WriteFailedUnrestored {
            index,
            backup,
            cause: failures.join("\n"),
        };
        self.writer.stop(&error);
        Err(error)
    }
}

enum Fail {
    BeforeErase(Error),
    Retry(Error),
    Stop(Error),
    Peers(String),
}

#[derive(Default)]
struct SlotChecks {
    target: Option<Error>,
    peers: Vec<String>,
    terminal_target: bool,
}

/// Sweep every requested slot, retaining all mismatches and read errors.
fn check_slots<T: Transport>(
    kb: &mut Keyboard<T>,
    target: Slot,
    expected: &[Vec<u8>; 5],
    target_image: Option<&[u8]>,
    poll_input: bool,
) -> SlotChecks {
    let mut checks = SlotChecks::default();
    for slot in Slot::ALL {
        let index = slot.index();
        if slot == target {
            if let Some(image) = target_image {
                checks.target =
                    check_slot(kb, slot, image, Error::ReadBack { index }, poll_input).err();
                if checks.target.as_ref().is_some_and(transport_lost) {
                    checks.terminal_target = true;
                    break;
                }
            }
        } else if let Err(error) = check_slot(
            kb,
            slot,
            &expected[index as usize],
            Error::OtherSlotChanged { index },
            poll_input,
        ) {
            checks
                .peers
                .push(format!("slot {index} peer verification failed ({error})"));
            if transport_lost(&error) {
                break;
            }
        }
    }
    checks
}

fn check_slot<T: Transport>(
    kb: &mut Keyboard<T>,
    slot: Slot,
    expected: &[u8],
    mismatch: Error,
    flash_verification: bool,
) -> Result<Vec<u8>> {
    let actual = if flash_verification {
        kb.verify_flash_slot(slot)?
    } else {
        kb.read_slot(slot)?
    };
    if actual == expected {
        Ok(actual)
    } else {
        Err(mismatch)
    }
}

fn known_unsent(error: &Error) -> bool {
    matches!(
        error,
        Error::Refused(_)
            | Error::SteelSeriesRunning(_)
            | Error::ProcessCheckFailed
            | Error::FlashInputCheck { .. }
    )
}

fn unattributable(error: &Error) -> bool {
    matches!(
        error,
        Error::Reply(ReplyError::WrongCommand { .. } | ReplyError::WrongSubcommand { .. })
            | Error::FlashInput { .. }
            | Error::UnexpectedFlashPacket(_)
            | Error::ReportSize { .. }
            | Error::UnexpectedFeatureReportId { .. }
    )
}

fn transport_lost(error: &Error) -> bool {
    unattributable(error)
        || matches!(
            error,
            Error::Hid(_)
                | Error::HidDeadline { .. }
                | Error::HidSessionClosed
                | Error::HidSharingViolation
                | Error::Timeout { .. }
                | Error::FlashInputCheck { .. }
        )
}

fn terminal_follow_up(error: &Error) -> bool {
    match error {
        Error::MaybeSent { cause, .. } => terminal_follow_up(cause),
        Error::SteelSeriesRunning(_) | Error::ProcessCheckFailed => true,
        _ => transport_lost(error),
    }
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
    let timeout = Duration::from_millis(ERASE_TIMEOUT_MS);
    let reply = match kb.exchange_flash(permit, &flash_write::erase(slot), Some(timeout)) {
        Ok(reply) => reply,
        Err(error)
            if !kb.transport().last_exchange().output_attempted
                || matches!(
                    error,
                    Error::FlashInput {
                        before_send: true,
                        ..
                    }
                )
                || known_unsent(&error) =>
        {
            return Err(Fail::BeforeErase(error));
        }
        Err(error) => return Err(Fail::Stop(interrupted(FlashStep::Erase, None, error))),
    };
    flash_write::parse_erase(&reply)
        .map_err(|error| Fail::Stop(interrupted(FlashStep::Erase, None, error.into())))?;
    for (offset, report) in chunks(image, slot) {
        if let Err(error) = kb.set_flash_feature(permit, &report) {
            // A gate failure during a flash sequence is terminal even if the failed send
            // was refused. Another client or a failed probe must not trigger a fresh erase.
            let retry = matches!(error, Error::Refused(_));
            let error = interrupted(FlashStep::Chunk(offset), None, error);
            return Err(if retry {
                Fail::Retry(error)
            } else {
                Fail::Stop(error)
            });
        }
    }
    let reply = kb
        .exchange_flash(permit, &flash_write::validate_profile(slot), None)
        .map_err(|error| Fail::Stop(interrupted(FlashStep::Validate, None, error)))?;
    let validation = flash_write::parse_validate(&reply).map_err(|error| {
        Fail::Stop(interrupted(
            FlashStep::Validate,
            Some((reply[2], reply[3])),
            error.into(),
        ))
    })?;

    let first = match check_slot(kb, slot, image, Error::ReadBack { index }, true) {
        Err(error) if transport_lost(&error) => {
            return Err(Fail::Stop(interrupted(
                FlashStep::ReadBack,
                Some(validation),
                error,
            )));
        }
        Err(error) => Some(interrupted(FlashStep::ReadBack, Some(validation), error)),
        Ok(_) => None,
    };
    let checks = check_slots(kb, slot, expected_slots, Some(image), true);
    let second = checks
        .target
        .map(|error| interrupted(FlashStep::Recheck(slot), Some(validation), error));
    if !checks.peers.is_empty() {
        let (a, b) = validation;
        let mut details = vec![format!("B1 reply bytes 2 and 3 were {a:02X} {b:02X}")];
        details.extend(first.iter().chain(second.iter()).map(ToString::to_string));
        details.extend(checks.peers);
        return Err(Fail::Peers(details.join("; ")));
    }
    if checks.terminal_target {
        return Err(Fail::Stop(
            second.expect("terminal target check has an error"),
        ));
    }
    kb.finish_flash_verification().map_err(|error| {
        Fail::Stop(interrupted(
            FlashStep::VerificationQuiet,
            Some(validation),
            error,
        ))
    })?;
    if let Some(error) = first.or(second) {
        return Err(Fail::Retry(error));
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
    let mut writer = FlashWriter::begin(live, &dir, "test", "mdapex test").unwrap();
    let permit = writer.prepare_identity(slot).unwrap().authorize().unwrap();
    test(&permit);
    std::fs::remove_dir_all(dir).unwrap();
}
