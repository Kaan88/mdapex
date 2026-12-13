//! The gated M4 flash flow against the mock, including its recovery boundaries.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use mdapex_device::backup::Backup;
use mdapex_device::mock::{ReadFault, Sent, VerificationFault, WriteFault};
use mdapex_device::write::{ATTEMPTS, FlashStep, RESTORE_ATTEMPTS};
use mdapex_device::{Error, FlashWriter, Keyboard, LiveKeyboard, MockTransport, Pacing};
use mdapex_proto::command::{OUTPUT_LEN, flash_read};
use mdapex_proto::edit::Edit;
use mdapex_proto::flash::{CHUNK_LEN, CHUNKS, IMAGE_LEN, Slot, chunk_offsets};
use mdapex_proto::flash_write;
use mdapex_proto::profile::{PROFILE_LEN, Profile};

const TARGET: Slot = Slot::Slot3;
const OTHER: Slot = Slot::Slot0;
const SLOT_POLLS: usize = CHUNKS * 2;
const SNAPSHOT_POLLS: usize = SLOT_POLLS * Slot::ALL.len() + 1;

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
    static TAMPER_AT: RefCell<Option<(usize, PathBuf)>> = const { RefCell::new(None) };
}

fn probe() -> Option<Vec<String>> {
    TAMPER_AT.with(|scheduled| {
        let mut scheduled = scheduled.borrow_mut();
        match scheduled.as_mut() {
            Some((0, path)) => {
                std::fs::write(path, b"changed during the first attempt").unwrap();
                scheduled.take();
            }
            Some((left, _)) => *left -= 1,
            None => {}
        }
    });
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
    FlashWriter::begin(live, &dir.0, "test", "mdapex test").unwrap()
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
    let preview = w.prepare_identity_preview(TARGET).unwrap();
    let plan = preview.reports();
    assert_eq!(plan.chunk_reports().count(), CHUNKS);
    assert_eq!(&plan.erase_report()[..3], &[0x02, 0x01, 0x83]);
    assert_eq!(&plan.validate_report()[..2], &[0xB1, 0x03]);
    let t = w.mock_mut();
    assert_reads(&t.sent()[3..], &Slot::ALL);
    assert_eq!(t.verification_polls.len(), SNAPSHOT_POLLS);
    let (last, zero_polls) = t.verification_polls.split_last().unwrap();
    assert!(zero_polls.iter().all(Duration::is_zero));
    assert_eq!(*last, Duration::from_millis(50));
    assert!(mutations(t).is_empty());
}

#[test]
fn dry_run_refuses_to_publish_a_backup_after_an_input_fault() {
    for poll in [1, 2, SNAPSHOT_POLLS] {
        let dir = TempDir::new();
        let mut mock = MockTransport::valid_profiles();
        let mut packet = [0; OUTPUT_LEN];
        packet[..4].copy_from_slice(&[0xB1, 0, 0xAB, 0xCD]);
        mock.verification_fault = Some((poll, VerificationFault::Interrupt(packet)));
        let live = LiveKeyboard::with_mock(Keyboard::new(mock, Pacing::NONE), probe).unwrap();
        let result = FlashWriter::begin(live, &dir.0, "test", "mdapex test");
        assert!(matches!(result, Err(Error::UnexpectedFlashPacket(bytes)) if bytes == packet));
        assert!(!dir.0.exists());
    }

    let dir = TempDir::new();
    let mut mock = MockTransport::valid_profiles();
    mock.verification_fault = Some((SNAPSHOT_POLLS, VerificationFault::Deadline));
    let live = LiveKeyboard::with_mock(Keyboard::new(mock, Pacing::NONE), probe).unwrap();
    assert!(matches!(
        FlashWriter::begin(live, &dir.0, "test", "mdapex test"),
        Err(Error::HidDeadline {
            operation: "input ReadFile",
            ..
        })
    ));
    assert!(!dir.0.exists());
}

#[test]
fn identity_rechecks_stop_before_erase_on_unexpected_interrupt_input() {
    let baseline = TempDir::new();
    writer(MockTransport::valid_profiles(), &baseline)
        .prepare_identity_preview(TARGET)
        .unwrap();
    for poll in [
        SNAPSHOT_POLLS + 2,
        SNAPSHOT_POLLS + SLOT_POLLS + 2,
        SNAPSHOT_POLLS + 2 * SLOT_POLLS + 2,
        SNAPSHOT_POLLS + 6 * SLOT_POLLS + 1,
    ] {
        let fresh = TempDir::new();
        let mut w = writer(MockTransport::valid_profiles(), &fresh);
        let mut packet = [0; OUTPUT_LEN];
        packet[..4].copy_from_slice(&[0xB1, 0, 0xAB, 0xCD]);
        w.mock_mut().verification_fault = Some((poll, VerificationFault::Interrupt(packet)));
        let error = w
            .prepare_identity_from_baseline(TARGET, &baseline.0)
            .and_then(|plan| plan.execute())
            .unwrap_err();
        assert!(error.to_string().contains("B1, 00, AB, CD"), "{error}");
        let mock = w.mock_mut();
        assert_eq!(mock.verification_polls.len(), poll);
        assert!(mock.quiet_periods.is_empty());
        assert!(mutations(mock).is_empty());
    }
}

#[test]
fn identity_final_pre_erase_poll_failure_sends_no_erase() {
    let baseline = TempDir::new();
    writer(MockTransport::valid_profiles(), &baseline)
        .prepare_identity_preview(TARGET)
        .unwrap();
    let fresh = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &fresh);
    w.mock_mut().verification_fault = Some((
        SNAPSHOT_POLLS + 6 * SLOT_POLLS + 1,
        VerificationFault::Deadline,
    ));
    assert!(matches!(
        w.prepare_identity_from_baseline(TARGET, &baseline.0)
            .unwrap()
            .execute(),
        Err(Error::HidDeadline {
            operation: "input ReadFile",
            ..
        })
    ));
    let mock = w.mock_mut();
    assert_eq!(
        mock.verification_polls.last(),
        Some(&Duration::from_millis(50))
    );
    assert!(mock.quiet_periods.is_empty());
    assert!(mutations(mock).is_empty());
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
    let result = FlashWriter::begin(live, &dir.0, "test", "mdapex test");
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
    assert!(matches!(
        err,
        Error::FlashInput {
            received: Some(0x02),
            ..
        }
    ));
    assert!(mutations(w.mock_mut()).is_empty());

    let dir = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    t.write_faults.push_back(WriteFault::LateEraseReply);
    let mut w = writer(t, &dir);
    let err = w.prepare_identity(TARGET).unwrap().execute().unwrap_err();
    assert!(matches!(err, Error::WriteFailedUnrestored { cause, .. }
        if cause.contains("no reply to command 02") && cause.contains("Erase may have happened")));
    assert_eq!(mutations(w.mock_mut()).len(), 1);
}

#[test]
fn identity_retry_records_each_failure_phase_and_restarts_the_exact_sequence() {
    for (fault, expected_step, count) in [
        (WriteFault::RefuseChunk(5), FlashStep::Chunk(2500), 6),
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
    assert!(
        matches!(err, Error::FlashPeerCheck { index: 3, backup, cause }
        if backup == dir.0 && cause.contains("slot 0 peer verification failed")
            && cause.contains("B1 reply bytes 2 and 3 were 01 01"))
    );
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
                && cause.matches("SteelSeries software is running").count() == 1)
        );
        assert_eq!(mutations(w.mock_mut()).len(), count);
        assert!(w.mock_mut().flash_closed);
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
    t.write_faults.push_back(WriteFault::DropEraseReply);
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
    assert_eq!(restore.mock_mut().erases(), 2);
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
    let mut t = MockTransport::valid_profiles();
    t.set_slot(TARGET, vec![0xFF; IMAGE_LEN]);
    let mut attempt = writer(t, &fresh);
    assert!(matches!(
        attempt.prepare_restore(TARGET, invalid.backup().dir()),
        Err(Error::InvalidSlot { .. })
    ));
    assert!(mutations(attempt.mock_mut()).is_empty());
    attempt
        .mock_mut()
        .write_faults
        .extend([WriteFault::RefuseChunk(0); RESTORE_ATTEMPTS]);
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

#[test]
fn ambiguous_erase_chunk_and_validation_outcomes_never_retry() {
    for (fault, phase, reports) in [
        (WriteFault::EraseStatus(7), FlashStep::Erase, 1),
        (WriteFault::DropEraseReply, FlashStep::Erase, 1),
        (WriteFault::EraseSendError, FlashStep::Erase, 1),
        (WriteFault::FailChunk(5), FlashStep::Chunk(2500), 7),
        (WriteFault::CorruptChunk(0), FlashStep::Validate, 27),
        (WriteFault::DropValidateReply, FlashStep::Validate, 27),
        (WriteFault::ValidateSendError, FlashStep::Validate, 27),
        (WriteFault::ValidateStatus(9), FlashStep::Validate, 27),
    ] {
        let dir = TempDir::new();
        let mut t = MockTransport::valid_profiles();
        t.write_faults.push_back(fault);
        let mut w = writer(t, &dir);
        let err = w.prepare_identity(TARGET).unwrap().execute().unwrap_err();
        assert!(
            matches!(&err, Error::WriteFailedUnrestored { backup, cause, .. }
            if *backup == dir.0 && cause.contains(&phase.to_string())),
            "{err}"
        );
        if fault == WriteFault::ValidateStatus(9) {
            assert!(
                err.to_string()
                    .contains("B1 reply bytes 2 and 3 were A5 5A")
            );
        }
        assert_eq!(w.mock_mut().quiet_periods, [Duration::from_secs(1)]);
        assert_eq!(mutations(w.mock_mut()).len(), reports, "{fault:?}");
        assert_eq!(w.mock_mut().erases(), 1);
        assert!(w.stopped().is_some());
    }
}

#[test]
fn unsolicited_input_during_the_one_second_window_refuses_first_erase() {
    let dir = TempDir::new();
    let mut mock = MockTransport::valid_profiles();
    let mut packet = [0; OUTPUT_LEN];
    packet[0] = 0xB1;
    mock.input_during_quiet = Some(packet);
    let mut w = writer(mock, &dir);
    let err = w.prepare_identity(TARGET).unwrap().execute().unwrap_err();
    assert!(matches!(
        err,
        Error::FlashInput {
            command: None,
            received: Some(0xB1),
            ..
        }
    ));
    assert_eq!(w.mock_mut().quiet_periods, [Duration::from_secs(1)]);
    assert!(mutations(w.mock_mut()).is_empty());
}

#[test]
fn full_sweep_keeps_target_mismatch_and_a_higher_peer_failure() {
    for fault in [
        WriteFault::ChangeTargetAndPeer(Slot::Slot4),
        WriteFault::ChangeTargetAndFailPeerRead(Slot::Slot4),
    ] {
        let dir = TempDir::new();
        let mut t = MockTransport::valid_profiles();
        t.write_faults.push_back(fault);
        let mut w = writer(t, &dir);
        let error = w.prepare_identity(TARGET).unwrap().execute().unwrap_err();
        assert!(
            matches!(&error, Error::FlashPeerCheck { cause, backup, .. }
            if cause.contains("target read-back") && cause.contains("slot 4 peer verification failed")
                && *backup == dir.0),
            "{error}"
        );
        assert_eq!(w.mock_mut().erases(), 1);
        let sent = w.mock_mut().sent();
        let after_b1 = sent
            .iter()
            .position(|r| matches!(r, Sent::Output(p) if p[0] == 0xB1))
            .unwrap()
            + 1;
        let slots: std::collections::BTreeSet<_> = sent[after_b1..]
            .iter()
            .filter_map(|r| match r {
                Sent::SetFeature(p) if p[0] == 0x83 => Some(p[2]),
                _ => None,
            })
            .collect();
        assert_eq!(
            slots,
            Slot::ALL.into_iter().map(|slot| slot as u8).collect()
        );
    }
}

#[test]
fn a_peer_check_before_retry_reads_all_peers_and_preserves_the_first_failure() {
    let dir = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    t.write_faults
        .push_back(WriteFault::RefuseChunkAndChangePeer {
            chunk: 0,
            peer: Slot::Slot0,
        });
    let mut w = writer(t, &dir);
    let error = w.prepare_identity(TARGET).unwrap().execute().unwrap_err();
    assert!(
        matches!(&error, Error::FlashPeerCheck { cause, .. }
        if cause.contains("write attempt 1") && cause.contains("chunk (03) at byte offset 0")
            && cause.contains("write attempt 2") && cause.contains("slot 0 peer verification failed")),
        "{error}"
    );
    assert_eq!(w.mock_mut().erases(), 1);
    let sent = w.mock_mut().sent();
    let after_erase = sent
        .iter()
        .position(|r| matches!(r, Sent::Output(p) if p[0] == 0x02))
        .unwrap()
        + 1;
    assert_reads(
        &sent[after_erase..],
        &[Slot::Slot0, Slot::Slot1, Slot::Slot2, Slot::Slot4],
    );
}

#[test]
fn dedicated_restore_accepts_target_set_get_and_status_errors() {
    let baseline = TempDir::new();
    let _ = writer(MockTransport::valid_profiles(), &baseline);
    let source = Backup::load(&baseline.0).unwrap();
    for fault in [ReadFault::Set, ReadFault::Get, ReadFault::Status(7)] {
        let mut t = MockTransport::valid_profiles();
        t.set_slot(TARGET, vec![0xFF; IMAGE_LEN]);
        t.read_faults[TARGET.index() as usize] = Some(fault);
        let live = LiveKeyboard::with_mock(Keyboard::new(t, Pacing::NONE), probe).unwrap();
        let mut w = FlashWriter::begin_recovery(live, TARGET, source.dir()).unwrap();
        let plan = w.prepare_restore(TARGET, source.dir()).unwrap();
        let observed = plan
            .target_read_error()
            .expect("target read failure was recorded");
        match fault {
            ReadFault::Set => assert!(observed.to_string().contains("SET_REPORT")),
            ReadFault::Get => assert!(observed.to_string().contains("GET_REPORT")),
            ReadFault::Status(_) => assert!(matches!(observed, Error::Reply(_))),
            ReadFault::Deadline => assert!(matches!(observed, Error::HidDeadline { .. })),
            ReadFault::WrongOpcode(_) | ReadFault::WrongReportId { .. } => {
                unreachable!("an unattributable reply refuses recovery")
            }
        }
        assert_eq!(plan.execute().unwrap().validation, (1, 1));
        assert_eq!(w.mock_mut().quiet_periods, [Duration::from_secs(2)]);
        for slot in Slot::ALL {
            assert_eq!(w.mock_mut().slot(slot), source.image(slot));
        }
    }
}

#[test]
fn restore_preparation_rejects_an_unexpected_feature_report_id() {
    let baseline = TempDir::new();
    let _ = writer(MockTransport::valid_profiles(), &baseline);
    let mut t = MockTransport::valid_profiles();
    t.set_slot(TARGET, vec![0xFF; IMAGE_LEN]);
    t.read_faults[TARGET.index() as usize] = Some(ReadFault::WrongReportId {
        got: 0x2A,
        after_chunks: 0,
    });
    let live = LiveKeyboard::with_mock(Keyboard::new(t, Pacing::NONE), probe).unwrap();
    let mut w = FlashWriter::begin_recovery(live, TARGET, &baseline.0).unwrap();
    assert!(matches!(
        w.prepare_restore(TARGET, &baseline.0),
        Err(Error::UnexpectedFeatureReportId { got: 0x2A })
    ));
    assert!(mutations(w.mock_mut()).is_empty());
}

#[test]
fn restore_final_target_recheck_rejects_an_unexpected_feature_report_id() {
    let baseline = TempDir::new();
    let _ = writer(MockTransport::valid_profiles(), &baseline);
    let mut t = MockTransport::valid_profiles();
    t.set_slot(TARGET, vec![0xFF; IMAGE_LEN]);
    t.read_faults[TARGET.index() as usize] = Some(ReadFault::WrongReportId {
        got: 0x2A,
        after_chunks: CHUNKS,
    });
    let live = LiveKeyboard::with_mock(Keyboard::new(t, Pacing::NONE), probe).unwrap();
    let mut w = FlashWriter::begin_recovery(live, TARGET, &baseline.0).unwrap();
    let plan = w.prepare_restore(TARGET, &baseline.0).unwrap();
    assert!(plan.target_read_error().is_none());
    assert!(matches!(
        plan.execute(),
        Err(Error::UnexpectedFeatureReportId { got: 0x2A })
    ));
    let t = w.mock_mut();
    assert!(mutations(t).is_empty());
    assert!(t.quiet_periods.is_empty());
    let sent = t.sent();
    let (earlier, last_read) = sent.split_last_chunk::<2>().unwrap();
    assert_reads(
        &earlier[3..],
        &[TARGET, Slot::Slot0, Slot::Slot1, Slot::Slot2, Slot::Slot4],
    );
    assert_eq!(
        last_read,
        &[
            Sent::SetFeature(Box::new(flash_read(TARGET, 0))),
            Sent::GetFeature,
        ],
    );
}

#[test]
fn identity_target_recheck_rejects_an_unexpected_feature_report_id_before_erase() {
    let baseline = TempDir::new();
    writer(MockTransport::valid_profiles(), &baseline)
        .prepare_identity_preview(TARGET)
        .unwrap();
    let fresh = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &fresh);
    w.mock_mut().read_faults[TARGET.index() as usize] = Some(ReadFault::WrongReportId {
        got: 0x2A,
        after_chunks: CHUNKS,
    });
    let plan = w
        .prepare_identity_from_baseline(TARGET, &baseline.0)
        .unwrap();
    assert!(matches!(
        plan.execute(),
        Err(Error::UnexpectedFeatureReportId { got: 0x2A })
    ));
    assert!(mutations(w.mock_mut()).is_empty());
}

#[test]
fn dedicated_restore_refuses_a_changed_or_unreadable_peer() {
    let baseline = TempDir::new();
    let _ = writer(MockTransport::valid_profiles(), &baseline);
    for changed in [false, true] {
        let mut t = MockTransport::valid_profiles();
        t.read_faults[TARGET.index() as usize] = Some(ReadFault::Get);
        if changed {
            let mut image = t.slot(OTHER).to_vec();
            image[0] ^= 1;
            t.set_slot(OTHER, image);
        } else {
            t.read_faults[OTHER.index() as usize] = Some(ReadFault::Status(7));
        }
        let live = LiveKeyboard::with_mock(Keyboard::new(t, Pacing::NONE), probe).unwrap();
        let mut w = FlashWriter::begin_recovery(live, TARGET, &baseline.0).unwrap();
        let err = w
            .prepare_restore(TARGET, &baseline.0)
            .unwrap()
            .execute()
            .unwrap_err();
        assert!(
            matches!(err, Error::FlashPeerCheck { cause, .. } if cause.contains("slot 0 peer verification failed"))
        );
        assert!(mutations(w.mock_mut()).is_empty());
    }
}

#[test]
fn identity_requires_every_fresh_image_to_match_baseline() {
    let baseline = TempDir::new();
    let preview = writer(MockTransport::valid_profiles(), &baseline);
    assert!(preview.prepare_identity_preview(TARGET).is_ok());
    for changed in Slot::ALL {
        let dir = TempDir::new();
        let mut t = MockTransport::valid_profiles();
        let mut image = t.slot(changed).to_vec();
        image[PROFILE_LEN] ^= 1;
        t.set_slot(changed, image);
        let mut w = writer(t, &dir);
        assert!(
            matches!(w.prepare_identity_from_baseline(TARGET, &baseline.0), Err(Error::Preflight(cause))
            if cause.contains(&format!("slot {} differs from the dry-run baseline", changed.index())))
        );
        assert!(mutations(w.mock_mut()).is_empty());
    }
    let dir = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &dir);
    assert_eq!(
        w.prepare_identity_from_baseline(TARGET, &baseline.0)
            .unwrap()
            .execute()
            .unwrap()
            .attempts,
        1
    );
}

#[test]
fn failed_edit_restores_the_last_verified_image_and_uses_its_own_backup_path() {
    let dir = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &dir);
    let mut first = Profile::parse(w.backup().image(TARGET)).unwrap();
    first.set_name("last verified").unwrap();
    w.write_slot(TARGET, &first, &[Edit::Rename]).unwrap();
    let mut second = first.clone();
    second.set_name("next edit").unwrap();
    w.mock_mut()
        .write_faults
        .extend([WriteFault::RefuseChunk(0); ATTEMPTS]);
    let err = w.write_slot(TARGET, &second, &[Edit::Rename]).unwrap_err();
    let Error::WriteFailedRestored { backup, .. } = err else {
        panic!("{err}")
    };
    assert_ne!(backup, dir.0);
    assert_eq!(
        Backup::load(&backup).unwrap().image(TARGET),
        first.to_image()
    );
    assert_eq!(w.mock_mut().slot(TARGET), first.to_image());
}

#[test]
fn followups_require_an_active_slot_assertion_for_each_operation() {
    let dir = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &dir);
    w.live().load_profile(TARGET).unwrap();
    let start = w.mock_mut().sent().len();
    let previous = Profile::parse(w.backup().image(Slot::Slot1)).unwrap();
    w.write_slot_with_active(Slot::Slot1, &previous, &[], TARGET)
        .unwrap();
    let active = Profile::parse(w.backup().image(TARGET)).unwrap();
    w.write_slot(TARGET, &active, &[]).unwrap();
    assert!(
        !w.mock_mut().sent()[start..]
            .iter()
            .any(|r| matches!(r, Sent::Output(p) if matches!(p[0], 0x34 | 0xB2)))
    );
    w.write_slot_with_active(TARGET, &active, &[], TARGET)
        .unwrap();
    assert!(matches!(w.mock_mut().sent().last(), Some(Sent::Output(p)) if p[..2] == [0x34, 0]));
    assert_eq!(w.mock_mut().active, TARGET.index());
}

#[test]
fn a_backup_check_failure_after_erase_preserves_the_original_phase_and_stops() {
    let dir = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &dir);
    let image = Profile::parse(w.backup().image(TARGET)).unwrap();
    w.mock_mut()
        .write_faults
        .push_back(WriteFault::RefuseChunk(0));
    TAMPER_AT.with(|scheduled| scheduled.replace(Some((3, dir.0.join("slot0.bin")))));
    let err = w.write_slot(TARGET, &image, &[]).unwrap_err();
    assert!(
        matches!(&err, Error::WriteFailedUnrestored { cause, .. }
        if cause.contains("write attempt 1:") && cause.contains("chunk (03) at byte offset 0")
            && cause.contains("write attempt 2 stopped before erase: backup check failed")
            && !cause.contains("nothing was written")),
        "{err}"
    );
    assert_eq!(w.mock_mut().erases(), 1);
}

#[test]
fn an_edit_after_successful_restore_never_rolls_back_to_a_blank_snapshot() {
    let baseline = TempDir::new();
    let _ = writer(MockTransport::valid_profiles(), &baseline);
    let blank = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    t.set_slot(TARGET, vec![0xFF; IMAGE_LEN]);
    let mut w = writer(t, &blank);
    w.prepare_restore(TARGET, &baseline.0)
        .unwrap()
        .execute()
        .unwrap();
    assert_eq!(w.backup().image(TARGET), vec![0xFF; IMAGE_LEN]);
    let verified = w.mock_mut().slot(TARGET).to_vec();
    let mut edit = Profile::parse(&verified).unwrap();
    edit.set_name("after restore").unwrap();
    w.mock_mut()
        .write_faults
        .extend([WriteFault::RefuseChunk(0); ATTEMPTS]);
    let err = w.write_slot(TARGET, &edit, &[Edit::Rename]).unwrap_err();
    let Error::WriteFailedRestored { backup, .. } = err else {
        panic!("{err}")
    };
    assert_eq!(Backup::load(&backup).unwrap().image(TARGET), verified);
    assert_eq!(w.mock_mut().slot(TARGET), verified);
}

#[test]
fn a_post_erase_report_deadline_closes_the_handle_without_retrying() {
    let dir = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    t.write_faults.push_back(WriteFault::ReadBackDeadline);
    let mut w = writer(t, &dir);
    let err = w.prepare_identity(TARGET).unwrap().execute().unwrap_err();
    assert!(
        matches!(&err, Error::WriteFailedUnrestored { backup, cause, .. }
        if *backup == dir.0 && cause.contains("feature GET exceeded its deadline")),
        "{err}"
    );
    let t = w.mock_mut();
    assert!(t.flash_closed);
    assert_eq!(t.erases(), 1);
    let complete_b1 = t
        .sent()
        .iter()
        .position(|r| matches!(r, Sent::Output(p) if p[0] == 0xB1))
        .unwrap();
    assert_eq!(
        t.sent().len(),
        complete_b1 + 3,
        "only the failing target SET/GET follows B1"
    );
}

#[test]
fn input_queued_after_erase_closes_the_handle_before_the_first_chunk() {
    let dir = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &dir);
    let mut unsolicited = [0; OUTPUT_LEN];
    unsolicited[0] = 0x90;
    w.mock_mut().trailing_after_next.push(unsolicited);
    let err = w.prepare_identity(TARGET).unwrap().execute().unwrap_err();
    assert!(
        matches!(&err, Error::WriteFailedUnrestored { backup, cause, .. }
            if *backup == dir.0 && cause.contains("offset 0")
            && cause.contains("unexpected input opcode 90")),
        "{err}"
    );
    assert!(w.mock_mut().flash_closed);
    assert_eq!(w.mock_mut().erases(), 1);
    assert_eq!(mutations(w.mock_mut()).len(), 1);
}

#[test]
fn identity_refuses_a_preview_for_another_slot_or_folder() {
    let baseline = TempDir::new();
    let preview = writer(MockTransport::valid_profiles(), &baseline);
    assert!(preview.prepare_identity_preview(OTHER).is_ok());
    let fresh = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &fresh);
    assert!(
        matches!(w.prepare_identity_from_baseline(TARGET, &baseline.0), Err(Error::Backup(e))
        if e.to_string().contains("identity preview does not name slot 3"))
    );
    assert!(mutations(w.mock_mut()).is_empty());

    let copied = TempDir::new();
    let _ = writer(MockTransport::valid_profiles(), &copied);
    std::fs::copy(
        baseline.0.join("identity-preview.txt"),
        copied.0.join("identity-preview.txt"),
    )
    .unwrap();
    assert!(
        matches!(w.prepare_identity_from_baseline(OTHER, &copied.0), Err(Error::Backup(e))
        if e.to_string().contains("in this backup folder"))
    );
    assert!(mutations(w.mock_mut()).is_empty());
}

#[test]
fn identical_images_from_a_different_keyboard_do_not_authorize_identity_or_restore() {
    for (old_id, other_id) in [
        ("serial:unit-A", "serial:unit-B"),
        ("path:mock-interface1", "path:mock-interface2"),
    ] {
        let baseline = TempDir::new();
        let mut t = MockTransport::valid_profiles();
        t.unit_id = old_id.into();
        let preview = writer(t, &baseline);
        preview.prepare_identity_preview(TARGET).unwrap();
        assert_eq!(
            Backup::load(&baseline.0)
                .unwrap()
                .info()
                .device
                .unit_id
                .as_deref(),
            Some(old_id)
        );

        let fresh = TempDir::new();
        let mut t = MockTransport::valid_profiles();
        t.unit_id = other_id.into();
        let mut w = writer(t, &fresh);
        assert!(
            matches!(w.prepare_identity_from_baseline(TARGET, &baseline.0), Err(Error::Preflight(e))
            if e.contains("unit identifier"))
        );
        assert!(mutations(w.mock_mut()).is_empty());
        assert!(
            matches!(FlashWriter::begin_recovery(w.into_live(), TARGET, &baseline.0), Err(Error::Preflight(e))
            if e.contains("unit identifier"))
        );
    }
}

#[test]
fn recovery_pins_one_source_and_skips_erase_if_all_slots_already_match() {
    let source = TempDir::new();
    let replacement = TempDir::new();
    let _ = writer(MockTransport::valid_profiles(), &source);
    let _ = writer(MockTransport::valid_profiles(), &replacement);
    let t = MockTransport::valid_profiles();
    let live = LiveKeyboard::with_mock(Keyboard::new(t, Pacing::NONE), probe).unwrap();
    let mut recovery = FlashWriter::begin_recovery(live, TARGET, &source.0).unwrap();
    assert!(
        matches!(recovery.prepare_restore(TARGET, &replacement.0), Err(Error::Refused(message))
        if message.contains("pinned"))
    );
    let e = recovery
        .prepare_restore(TARGET, &source.0)
        .unwrap()
        .execute()
        .unwrap_err();
    assert!(matches!(e, Error::RestoreUnneeded { index: 3 }));
    assert!(mutations(recovery.mock_mut()).is_empty());
}

#[test]
fn wrong_feature_reply_opcode_after_b1_is_terminal() {
    let dir = TempDir::new();
    let mut mock = MockTransport::valid_profiles();
    mock.write_faults.push_back(WriteFault::WrongReadBackOpcode);
    let mut writer = writer(mock, &dir);
    let error = writer
        .prepare_identity(TARGET)
        .unwrap()
        .execute()
        .unwrap_err();
    assert!(
        matches!(&error, Error::WriteFailedUnrestored { cause, .. }
        if cause.contains("target read-back") && cause.contains("reply to command 90, expected 83")),
        "{error}"
    );
    let mock = writer.mock_mut();
    assert!(mock.flash_closed);
    assert_eq!(mock.erases(), 1);
}

#[test]
fn unexpected_interrupt_during_and_at_the_end_of_verification_is_terminal() {
    for (fault, phase, hex) in [
        (
            WriteFault::InterruptDuringVerification,
            "target read-back",
            "[90, 00, AB, CD",
        ),
        (
            WriteFault::InterruptAtVerificationEnd,
            "final verification input check",
            "[B1, 00, AB, CD",
        ),
    ] {
        let dir = TempDir::new();
        let mut mock = MockTransport::valid_profiles();
        mock.write_faults.push_back(fault);
        let mut writer = writer(mock, &dir);
        let error = writer
            .prepare_identity(TARGET)
            .unwrap()
            .execute()
            .unwrap_err();
        assert!(
            matches!(&error, Error::WriteFailedUnrestored { cause, .. }
            if cause.contains(phase) && cause.contains(hex)),
            "{error}"
        );
        let mock = writer.mock_mut();
        assert!(mock.flash_closed);
        assert_eq!(mock.erases(), 1);
    }
}

#[test]
fn the_hardware_edit_policy_refuses_an_unchanged_profile_without_baseline() {
    let dir = TempDir::new();
    let mut mock = MockTransport::valid_profiles();
    mock.require_identity_baseline = true;
    let mut writer = writer(mock, &dir);
    let image = Profile::parse(writer.backup().image(TARGET)).unwrap();
    assert!(
        matches!(writer.write_slot(TARGET, &image, &[]), Err(Error::Preflight(e))
        if e.contains("identity baseline"))
    );
    assert!(mutations(writer.mock_mut()).is_empty());
}
