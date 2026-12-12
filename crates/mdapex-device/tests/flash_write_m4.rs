//! The gated M4 flash flow against the mock, including its recovery boundaries.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use mdapex_device::backup::Backup;
use mdapex_device::mock::{Sent, WriteFault};
use mdapex_device::write::{ATTEMPTS, FlashStep, RESTORE_ATTEMPTS};
use mdapex_device::{Error, FlashWriter, Keyboard, LiveKeyboard, MockTransport, Pacing};
use mdapex_proto::command::{OUTPUT_LEN, flash_read};
use mdapex_proto::flash::{CHUNK_LEN, CHUNKS, IMAGE_LEN, Slot, chunk_offsets};
use mdapex_proto::flash_write;
use mdapex_proto::profile::PROFILE_LEN;

const TARGET: Slot = Slot::Slot3;
const OTHER: Slot = Slot::Slot0;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!("mdapex-m4-{}-{n}", std::process::id())))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

thread_local! {
    static CLEAR_PROBES: Cell<Option<usize>> = const { Cell::new(None) };
}

fn probe() -> Option<Vec<String>> {
    Some(CLEAR_PROBES.with(|left| match left.get() {
        Some(0) => vec!["SteelSeriesGGClient.exe".into()],
        Some(n) => {
            left.set(Some(n - 1));
            Vec::new()
        }
        None => Vec::new(),
    }))
}

fn writer(mock: MockTransport, dir: &TempDir) -> FlashWriter<MockTransport> {
    let live = LiveKeyboard::with_mock(Keyboard::new(mock, Pacing::NONE), probe).unwrap();
    FlashWriter::begin(live, Slot::Slot1, &dir.0, "test", "mdapex test").unwrap()
}

fn mutations(t: &MockTransport) -> Vec<&Sent> {
    t.sent()
        .iter()
        .filter(|s| match s {
            Sent::Output(r) => !matches!(r[0], 0x90 | 0xF2 | 0xF5),
            Sent::SetFeature(r) => r[0] != 0x83,
            Sent::GetFeature => false,
        })
        .collect()
}

fn assert_reads(sent: &[Sent], slots: &[Slot]) {
    assert_eq!(sent.len(), slots.len() * CHUNKS * 2);
    for (request, pair) in slots
        .iter()
        .flat_map(|&s| chunk_offsets().map(move |off| flash_read(s, off)))
        .zip(sent.as_chunks::<2>().0)
    {
        assert_eq!(
            pair,
            &[Sent::SetFeature(Box::new(request)), Sent::GetFeature]
        );
    }
}

#[test]
fn dry_run_backs_up_all_five_slots_and_sends_only_reads() {
    let dir = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &dir);
    let disk = Backup::load(&dir.0).unwrap();
    for slot in Slot::ALL {
        assert_eq!(disk.image(slot), w.mock_mut().slot(slot));
    }
    let plan = w.prepare_identity(TARGET).unwrap();
    assert_eq!(plan.chunk_reports().count(), CHUNKS);
    assert_eq!(&plan.erase_report()[..3], &[0x02, 0x01, 0x83]);
    assert_eq!(&plan.validate_report()[..2], &[0xB1, 0x03]);
    let t = w.mock_mut();
    assert_reads(&t.sent()[3..3 + 5 * CHUNKS * 2], &Slot::ALL);
    assert!(mutations(t).is_empty());
}

#[test]
fn identity_has_the_exact_write_and_read_back_sequence_for_every_slot() {
    for target in Slot::ALL {
        let dir = TempDir::new();
        let mut w = writer(MockTransport::valid_profiles(), &dir);
        let disk = Backup::load(&dir.0).unwrap();
        let written = w.prepare_identity(target).unwrap().execute().unwrap();
        assert_eq!(written.validation, (1, 1));
        let t = w.mock_mut();
        let sent = t.sent();
        let start = sent
            .iter()
            .position(|s| matches!(s, Sent::Output(r) if r[0] == 0x02))
            .unwrap();
        assert_eq!(sent[start], Sent::Output(flash_write::erase(target)));
        for (chunk, offset) in disk
            .image(target)
            .as_chunks::<CHUNK_LEN>()
            .0
            .iter()
            .zip(chunk_offsets())
        {
            let report = flash_write::write_chunk(target, offset, chunk).unwrap();
            assert_eq!(
                sent[start + 1 + offset as usize / CHUNK_LEN],
                Sent::SetFeature(Box::new(report))
            );
        }
        assert_eq!(
            sent[start + 1 + CHUNKS],
            Sent::Output(flash_write::validate_profile(target))
        );
        let reads = &sent[start + 2 + CHUNKS..];
        assert_reads(&reads[..CHUNKS * 2], &[target]);
        assert_reads(&reads[CHUNKS * 2..], &Slot::ALL);
        assert_eq!(t.erase_timeout, Some(Duration::from_secs(5)));
        assert_eq!(mutations(t).len(), 27);
        assert_eq!(t.active, 1);
        for slot in Slot::ALL {
            assert_eq!(t.slot(slot), disk.image(slot));
        }
    }
}

#[test]
fn changed_target_or_invalid_profile_or_padding_refuses_erase() {
    let dir = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &dir);
    w.mock_mut().set_slot(TARGET, vec![0xFF; IMAGE_LEN]);
    assert!(matches!(
        w.prepare_identity(TARGET),
        Err(Error::SlotChanged { index: 3 })
    ));
    assert!(mutations(w.mock_mut()).is_empty());

    for padding_only in [false, true] {
        let dir = TempDir::new();
        let mut t = MockTransport::valid_profiles();
        let mut image = t.slot(TARGET).to_vec();
        image[if padding_only { PROFILE_LEN } else { 0 }] ^= 1;
        t.set_slot(TARGET, image);
        let mut w = writer(t, &dir);
        let result = w.prepare_identity(TARGET);
        if padding_only {
            assert!(
                matches!(result, Err(Error::InvalidSlot { reason, .. }) if reason.contains("padding"))
            );
        } else {
            assert!(matches!(result, Err(Error::InvalidSlot { index: 3, .. })));
        }
        assert!(mutations(w.mock_mut()).is_empty());
    }
}

#[test]
fn changed_other_backup_file_or_manifest_refuses_erase_even_after_preview() {
    for name in ["slot0.bin", "manifest.txt"] {
        let dir = TempDir::new();
        let mut w = writer(MockTransport::valid_profiles(), &dir);
        let plan = w.prepare_identity(TARGET).unwrap();
        std::fs::write(dir.0.join(name), b"changed").unwrap();
        assert!(matches!(plan.execute(), Err(Error::Backup(_))));
        assert!(mutations(w.mock_mut()).is_empty());
    }
}

#[test]
fn refuses_if_steelseries_starts_during_backup_or_at_erase_boundary() {
    let dir = TempDir::new();
    let live = LiveKeyboard::with_mock(
        Keyboard::new(MockTransport::valid_profiles(), Pacing::NONE),
        probe,
    )
    .unwrap();
    CLEAR_PROBES.set(Some(0));
    let result = FlashWriter::begin(live, Slot::Slot1, &dir.0, "test", "mdapex test");
    CLEAR_PROBES.set(None);
    assert!(matches!(result, Err(Error::SteelSeriesRunning(_))));
    assert!(!dir.0.exists());

    let mut w = writer(MockTransport::valid_profiles(), &dir);
    let plan = w.prepare_identity(TARGET).unwrap();
    CLEAR_PROBES.set(Some(2));
    let result = plan.execute();
    CLEAR_PROBES.set(None);
    assert!(matches!(result, Err(Error::SteelSeriesRunning(_))));
    assert!(mutations(w.mock_mut()).is_empty());
}

#[test]
fn input_drain_failure_is_before_erase_and_stale_erase_reply_cannot_acknowledge_an_erase() {
    let dir = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &dir);
    let mut stale = [0; OUTPUT_LEN];
    stale[0] = 0x02;
    for _ in 0..33 {
        w.mock_mut().queue_stale(stale);
    }
    let err = w.prepare_identity(TARGET).unwrap().execute().unwrap_err();
    assert!(matches!(err, Error::StrayReplies { command: 0x02, .. }));
    assert!(mutations(w.mock_mut()).is_empty());

    let dir = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    t.write_faults.push_back(WriteFault::DropEraseReply);
    let mut w = writer(t, &dir);
    w.mock_mut().queue_stale(stale);
    let written = w.prepare_identity(TARGET).unwrap().execute().unwrap();
    assert_eq!(written.attempts, 2);
    assert!(written.failures[0].contains("no reply to command 02"));
    assert!(written.failures[0].contains("Erase may have happened"));
    assert_eq!(mutations(w.mock_mut()).len(), 1 + 27);
}

#[test]
fn identity_retry_records_each_failure_phase_and_restarts_the_exact_sequence() {
    for (fault, expected_step, count) in [
        (WriteFault::EraseStatus(7), FlashStep::Erase, 1),
        (WriteFault::DropEraseReply, FlashStep::Erase, 1),
        (WriteFault::FailChunk(5), FlashStep::Chunk(2500), 7),
        (WriteFault::RefuseChunk(5), FlashStep::Chunk(2500), 6),
        (WriteFault::CorruptChunk(0), FlashStep::Validate, 27),
        (WriteFault::ValidateStatus(9), FlashStep::Validate, 27),
        (
            WriteFault::CorruptChunkUnnoticed(10),
            FlashStep::ReadBack,
            27,
        ),
    ] {
        let dir = TempDir::new();
        let mut t = MockTransport::valid_profiles();
        t.write_faults.push_back(fault);
        let mut w = writer(t, &dir);
        let written = w.prepare_identity(TARGET).unwrap().execute().unwrap();
        assert_eq!(written.attempts, 2);
        assert_eq!(written.failures.len(), 1);
        let failure = &written.failures[0];
        assert!(
            failure.contains(&expected_step.to_string()),
            "{fault:?}: {failure}"
        );
        if fault == WriteFault::DropEraseReply {
            assert!(failure.contains("Erase may have happened"));
        }
        if expected_step == FlashStep::ReadBack {
            assert!(failure.contains("B1 reply bytes 2 and 3 were 01 01"));
        }
        assert_eq!(mutations(w.mock_mut()).len(), count + 27, "{fault:?}");
        assert_eq!(w.mock_mut().erases(), 2);
    }
}

#[test]
fn an_unexpected_other_slot_stops_the_session_without_more_erases() {
    let dir = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    t.write_faults.push_back(WriteFault::ChangeOtherSlot(OTHER));
    let mut w = writer(t, &dir);
    let err = w.prepare_identity(TARGET).unwrap().execute().unwrap_err();
    assert!(matches!(err, Error::FlashInterrupted {
        index: 3, step: FlashStep::Recheck(OTHER), validation: Some((1, 1)), backup, cause,
    } if backup == dir.0 && matches!(*cause, Error::OtherSlotChanged { index: 0 })));
    assert_eq!(mutations(w.mock_mut()).len(), 27);
    assert!(matches!(
        w.into_live().clear_volatile(),
        Err(Error::WriterStopped(_))
    ));
}

#[test]
fn persistent_steelseries_blocks_every_retry_and_automatic_restore() {
    for (clear, step, count) in [(4, FlashStep::Chunk(500), 2), (28, FlashStep::Validate, 26)] {
        let dir = TempDir::new();
        let mut w = writer(MockTransport::valid_profiles(), &dir);
        let plan = w.prepare_identity(TARGET).unwrap();
        CLEAR_PROBES.set(Some(clear));
        let result = plan.execute();
        CLEAR_PROBES.set(None);
        let err = result.unwrap_err();
        assert!(
            matches!(&err, Error::WriteFailedUnrestored { backup, cause, .. }
            if *backup == dir.0 && cause.contains(&step.to_string())
                && cause.matches("SteelSeries software is running").count() == ATTEMPTS + RESTORE_ATTEMPTS)
        );
        assert_eq!(mutations(w.mock_mut()).len(), count);
        assert!(matches!(
            w.into_live().clear_volatile(),
            Err(Error::WriterStopped(_))
        ));
    }
}

#[test]
fn explicit_restore_recovers_a_blank_slot_using_the_original_verified_backup() {
    let baseline = TempDir::new();
    let recovery = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    t.write_faults
        .extend([WriteFault::DropEraseReply; ATTEMPTS + RESTORE_ATTEMPTS]);
    let mut initial = writer(t, &baseline);
    let _ = initial
        .prepare_identity(TARGET)
        .unwrap()
        .execute()
        .unwrap_err();
    let t = initial.into_live().into_keyboard().into_transport();
    assert!(t.slot(TARGET).iter().all(|&byte| byte == 0xFF));
    let mut restore = writer(t, &recovery);
    assert_eq!(restore.backup().image(TARGET), vec![0xFF; IMAGE_LEN]);
    let written = restore
        .prepare_restore(TARGET, &baseline.0)
        .unwrap()
        .execute()
        .unwrap();
    assert_eq!(written.validation, (1, 1));
    let baseline = Backup::load(&baseline.0).unwrap();
    for slot in Slot::ALL {
        assert_eq!(restore.mock_mut().slot(slot), baseline.image(slot));
    }
    assert_eq!(restore.mock_mut().erases(), ATTEMPTS + RESTORE_ATTEMPTS + 1);
}

#[test]
fn restore_refuses_a_bad_source_and_keeps_the_original_source_in_recovery_errors() {
    let baseline = TempDir::new();
    let damaged = TempDir::new();
    let fresh = TempDir::new();
    let source = writer(MockTransport::valid_profiles(), &baseline);
    let mut t = MockTransport::valid_profiles();
    t.set_slot(TARGET, vec![0xFF; IMAGE_LEN]);
    let invalid = writer(t, &damaged);
    let mut attempt = writer(MockTransport::valid_profiles(), &fresh);
    assert!(matches!(
        attempt.prepare_restore(TARGET, invalid.backup().dir()),
        Err(Error::InvalidSlot { .. })
    ));
    assert!(mutations(attempt.mock_mut()).is_empty());
    attempt
        .mock_mut()
        .write_faults
        .extend([WriteFault::FailChunk(0); RESTORE_ATTEMPTS]);
    let err = attempt
        .prepare_restore(TARGET, source.backup().dir())
        .unwrap()
        .execute()
        .unwrap_err();
    assert!(matches!(err, Error::WriteFailedUnrestored { backup, .. } if backup == baseline.0));
    assert_eq!(attempt.mock_mut().erases(), RESTORE_ATTEMPTS);
}

#[test]
fn restore_rechecks_source_manifest_and_all_files_before_erasing() {
    let baseline = TempDir::new();
    let fresh = TempDir::new();
    let _ = writer(MockTransport::valid_profiles(), &baseline);
    let mut w = writer(MockTransport::valid_profiles(), &fresh);
    let plan = w.prepare_restore(TARGET, &baseline.0).unwrap();
    std::fs::write(baseline.0.join("slot0.bin"), b"tampered").unwrap();
    assert!(matches!(plan.execute(), Err(Error::Backup(_))));
    assert!(mutations(w.mock_mut()).is_empty());
}
