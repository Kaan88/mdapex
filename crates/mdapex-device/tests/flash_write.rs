//! The gated slot write against the mock, including injected failures (DESIGN M0.5).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use mdapex_device::mock::{Sent, WriteFault};
use mdapex_device::{Error, FlashWriter, Keyboard, LiveKeyboard, MockTransport, Pacing};
use mdapex_proto::actuation::Level;
use mdapex_proto::edit::Edit;
use mdapex_proto::flash::Slot;
use mdapex_proto::keys::Key;
use mdapex_proto::profile::{Layer, Profile};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        TempDir(std::env::temp_dir().join(format!("mdapex-write-{}-{n}", std::process::id())))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn no_gg() -> Option<Vec<String>> {
    Some(vec![])
}

fn gg_running() -> Option<Vec<String>> {
    Some(vec!["SteelSeriesGG.exe".into()])
}

fn writer(t: MockTransport, dir: &TempDir) -> FlashWriter<MockTransport> {
    let live = LiveKeyboard::with_mock(Keyboard::new(t, Pacing::NONE), no_gg).unwrap();
    FlashWriter::begin(live, &dir.0, "test", "mdapex test").unwrap()
}

fn a() -> Key {
    Key::from_hid(0x04).unwrap()
}

/// Slot 1's profile with A at 2.0 mm.
fn changed(w: &mut FlashWriter<MockTransport>) -> Profile {
    let mut p = Profile::parse(w.backup().image(Slot::Slot1)).unwrap();
    p.set_actuation(a(), Level::new(20).unwrap()).unwrap();
    p
}

fn mock(w: FlashWriter<MockTransport>) -> MockTransport {
    w.into_live().into_keyboard().into_transport()
}

/// Command bytes of the output reports and the kind of every feature report, after `from`.
fn trace(t: &MockTransport, from: usize) -> Vec<String> {
    t.sent()[from..]
        .iter()
        .map(|s| match s {
            Sent::Output(r) => format!("{:02x} {:02x}", r[0], r[1]),
            Sent::SetFeature(r) => format!("feat {:02x}", r[0]),
            Sent::GetFeature => "get".into(),
        })
        .collect()
}

#[test]
fn backs_up_all_slots_before_anything_else() {
    let d = TempDir::new();
    let w = writer(MockTransport::valid_profiles(), &d);
    let t = mock(w);
    // Only reads so far: 90 (gate), 90 F2 F5, then 5 x 25 flash reads.
    assert!(t.sent().iter().all(|s| match s {
        Sent::Output(r) => matches!(r[0], 0x90 | 0xF2 | 0xF5),
        Sent::SetFeature(r) => r[0] == 0x83,
        Sent::GetFeature => true,
    }));
    for s in Slot::ALL {
        assert_eq!(
            std::fs::read(d.0.join(format!("slot{}.bin", s.index()))).unwrap(),
            t.slot(s)
        );
    }
    assert!(d.0.join("manifest.txt").exists());
}

#[test]
fn a_clean_write_follows_gg_and_reads_back() {
    let d = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &d);
    let new = changed(&mut w);
    let start = w.live().mock_mut().sent().len();
    let written = w
        .write_slot_with_active(Slot::Slot1, &new, &[Edit::Actuation(a())], Slot::Slot1)
        .unwrap();
    assert_eq!(written.attempts, 1);
    let fields: Vec<&str> = written.changes.iter().map(|c| c.field.as_str()).collect();
    assert_eq!(fields, ["sensitivity_h[A]", "sensitivity_l[A]", "crc"]);
    let t = mock(w);
    assert_eq!(t.slot(Slot::Slot1), &new.to_image()[..]);
    for s in [Slot::Slot0, Slot::Slot2, Slot::Slot3, Slot::Slot4] {
        assert_eq!(
            Profile::parse(t.slot(s)).unwrap().name(),
            format!("mock {}", s.index()),
            "other slots untouched"
        );
    }
    // Pre-check read, then GG's sequence, then target and five-slot read-back, then B2 (with its own read) and 34 00.
    let tr = trace(&t, start);
    let reads =
        |n: usize| std::iter::repeat_n(["feat 83".to_string(), "get".to_string()], n).flatten();
    let mut want: Vec<String> = reads(25).collect();
    want.push("02 01".into());
    want.extend(std::iter::repeat_n("feat 03".to_string(), 25));
    want.push("b1 01".into());
    want.extend(reads(25)); // read-back
    want.extend(reads(125)); // five-slot recheck
    want.extend(reads(25)); // load_profile parses the slot first
    want.extend(["b2 01".into(), "34 00".into()]);
    assert_eq!(tr, want);
    assert_eq!(t.active, 1);
}

#[test]
fn identity_rewrite_is_allowed() {
    let d = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &d);
    let same = Profile::parse(w.backup().image(Slot::Slot1)).unwrap();
    let written = w.write_slot(Slot::Slot1, &same, &[]).unwrap();
    assert!(written.changes.is_empty());
    assert_eq!(mock(w).erases(), 1);
}

#[test]
fn preflight_failure_sends_nothing_that_writes() {
    let d = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &d);
    let new = changed(&mut w);
    // Claims a rename, but changes actuation.
    assert!(matches!(
        w.write_slot(Slot::Slot1, &new, &[Edit::Rename]),
        Err(Error::Preflight(_))
    ));
    // Slot 2's profile over slot 1: only the name differs, which a remap does not cover.
    let other = Profile::parse(w.backup().image(Slot::Slot2)).unwrap();
    assert!(matches!(
        w.write_slot(Slot::Slot1, &other, &[Edit::Remap(a())]),
        Err(Error::Preflight(_))
    ));
    assert!(
        w.stopped().is_none(),
        "a refused write does not stop the session"
    );
    assert_eq!(mock(w).erases(), 0);
}

#[test]
fn a_slot_that_changed_since_the_backup_is_refused() {
    let d = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &d);
    let new = changed(&mut w);
    // GG saves to slot 1 after the backup was taken.
    let mut other = Profile::parse(w.backup().image(Slot::Slot1)).unwrap();
    other.set_name("saved by GG").unwrap();
    w.live().mock_mut().set_slot(Slot::Slot1, other.to_image());
    assert!(matches!(
        w.write_slot(Slot::Slot1, &new, &[Edit::Actuation(a())]),
        Err(Error::SlotChanged { index: 1 })
    ));
    assert_eq!(mock(w).erases(), 0);
}

#[test]
fn a_second_write_builds_on_the_first() {
    let d = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &d);
    let first = changed(&mut w);
    w.write_slot(Slot::Slot1, &first, &[Edit::Actuation(a())])
        .unwrap();
    let mut second = first.clone();
    second.set_name("second").unwrap();
    w.write_slot(Slot::Slot1, &second, &[Edit::Rename]).unwrap();
    // The backup still holds the slot as it was before the session.
    assert_eq!(
        Profile::parse(w.backup().image(Slot::Slot1))
            .unwrap()
            .name(),
        "mock 1"
    );
    assert_eq!(mock(w).slot(Slot::Slot1), &second.to_image()[..]);
}

#[test]
fn a_changed_backup_file_is_refused() {
    let d = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &d);
    let new = changed(&mut w);
    let path = w.backup().slot_path(Slot::Slot1);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[0] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    assert!(matches!(
        w.write_slot(Slot::Slot1, &new, &[Edit::Actuation(a())]),
        Err(Error::Backup(_))
    ));
    assert_eq!(mock(w).erases(), 0);
}

static GG: AtomicBool = AtomicBool::new(false);

/// A process probe that sees GG only once the test says it started.
fn gg_later() -> Option<Vec<String>> {
    Some(if GG.load(Ordering::SeqCst) {
        vec!["SteelSeriesGG.exe".into()]
    } else {
        vec![]
    })
}

/// The only test that uses [`GG`], so parallel tests do not see it.
#[test]
fn steelseries_starting_blocks_backups_and_writes() {
    let d = TempDir::new();
    let live = LiveKeyboard::with_mock(
        Keyboard::new(MockTransport::valid_profiles(), Pacing::NONE),
        gg_later,
    )
    .unwrap();
    let mut w = FlashWriter::begin(live, &d.0, "t", "t").unwrap();
    let new = changed(&mut w);
    GG.store(true, Ordering::SeqCst);
    assert!(matches!(
        w.write_slot(Slot::Slot1, &new, &[Edit::Actuation(a())]),
        Err(Error::SteelSeriesRunning(_))
    ));
    assert!(
        w.stopped().is_none(),
        "nothing was sent, so the session is not stopped"
    );
    // A new session on the same keyboard: no backup is taken while GG runs.
    let d2 = TempDir::new();
    assert!(matches!(
        FlashWriter::begin(w.into_live(), &d2.0, "t", "t"),
        Err(Error::SteelSeriesRunning(_))
    ));
    assert!(!d2.0.exists(), "no backup folder either");
}

#[test]
fn no_session_while_steelseries_runs() {
    let live = LiveKeyboard::with_mock(
        Keyboard::new(MockTransport::valid_profiles(), Pacing::NONE),
        gg_running,
    );
    assert!(matches!(live, Err(Error::SteelSeriesRunning(_))));
}

#[test]
fn the_erase_waits_long_enough() {
    let d = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &d);
    let new = changed(&mut w);
    w.write_slot(Slot::Slot1, &new, &[Edit::Actuation(a())])
        .unwrap();
    assert_eq!(
        mock(w).erase_timeout,
        Some(std::time::Duration::from_millis(5000))
    );
}

#[test]
fn an_inactive_slot_is_written_without_switching_profiles() {
    let d = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &d);
    let mut p = Profile::parse(w.backup().image(Slot::Slot3)).unwrap();
    p.set_name("slot three").unwrap();
    w.write_slot_with_active(Slot::Slot3, &p, &[Edit::Rename], Slot::Slot1)
        .unwrap();
    let t = mock(w);
    assert_eq!(t.slot(Slot::Slot3), &p.to_image()[..]);
    assert!(
        !t.sent()
            .iter()
            .any(|s| matches!(s, Sent::Output(r) if r[0] == 0xB2)),
        "no B2"
    );
    assert!(
        !t.sent()
            .iter()
            .any(|s| matches!(s, Sent::Output(r) if r[0] == 0x34)),
        "clearing the volatile flag would affect the currently active slot"
    );
    assert_eq!(t.active, 1);
}

#[test]
fn a_refusal_after_the_erase_is_recovered_not_ignored() {
    let d = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    t.write_faults.push_back(WriteFault::RefuseChunk(5));
    let mut w = writer(t, &d);
    let new = changed(&mut w);
    let written = w
        .write_slot(Slot::Slot1, &new, &[Edit::Actuation(a())])
        .unwrap();
    assert_eq!(written.attempts, 2);
}

#[test]
fn a_stopped_session_stays_stopped() {
    let d = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    t.write_faults.extend([WriteFault::RefuseChunk(1); 3]);
    let mut w = writer(t, &d);
    let new = changed(&mut w);
    assert!(matches!(
        w.write_slot(Slot::Slot1, &new, &[Edit::Actuation(a())]),
        Err(Error::WriteFailedRestored { .. })
    ));
    let mut live = w.into_live();
    assert!(live.stopped().is_some());
    // No new writer, and no volatile command either.
    assert!(matches!(
        live.load_profile(Slot::Slot1),
        Err(Error::WriterStopped(_))
    ));
    let d2 = TempDir::new();
    assert!(matches!(
        FlashWriter::begin(live, &d2.0, "t", "t"),
        Err(Error::WriterStopped(_))
    ));
    assert!(!d2.0.exists());
}

#[test]
fn each_fault_is_recovered_by_a_retry() {
    for fault in [
        WriteFault::RefuseChunk(0),
        WriteFault::RefuseChunk(24),
        WriteFault::CorruptChunkUnnoticed(7),
    ] {
        let d = TempDir::new();
        let mut t = MockTransport::valid_profiles();
        t.write_faults.push_back(fault);
        let mut w = writer(t, &d);
        let new = changed(&mut w);
        let written = w
            .write_slot(Slot::Slot1, &new, &[Edit::Actuation(a())])
            .unwrap_or_else(|e| panic!("{fault:?}: {e}"));
        assert_eq!(written.attempts, 2, "{fault:?}");
        let t = mock(w);
        assert_eq!(t.slot(Slot::Slot1), &new.to_image()[..], "{fault:?}");
        assert_eq!(t.erases(), 2);
    }
}

#[test]
fn three_failures_restore_the_backup_and_stop() {
    let d = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    t.write_faults.extend([
        WriteFault::CorruptChunkUnnoticed(3),
        WriteFault::RefuseChunk(10),
        WriteFault::CorruptChunkUnnoticed(1),
    ]);
    let mut w = writer(t, &d);
    let original = w.backup().image(Slot::Slot1).to_vec();
    let new = changed(&mut w);
    let err = w
        .write_slot(Slot::Slot1, &new, &[Edit::Actuation(a())])
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::WriteFailedRestored {
                index: 1,
                attempts: 3,
                ..
            }
        ),
        "{err}"
    );
    assert!(
        err.to_string().contains(&d.0.display().to_string()),
        "the error names the backup folder"
    );
    assert!(w.stopped().is_some());
    // Stopped: even a harmless write is refused now.
    let same = Profile::parse(&original).unwrap();
    assert!(matches!(
        w.write_slot(Slot::Slot1, &same, &[]),
        Err(Error::WriterStopped(_))
    ));
    let t = mock(w);
    assert_eq!(
        t.slot(Slot::Slot1),
        &original[..],
        "slot holds its backup again"
    );
    assert_eq!(t.erases(), 4, "three tries and one restore");
    // No B2 / 34 after a failed write.
    assert!(
        !t.sent()
            .iter()
            .any(|s| matches!(s, Sent::Output(r) if r[0] == 0xB2 || r[0] == 0x34))
    );
}

#[test]
fn a_failed_restore_is_reported_as_such() {
    let d = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    t.write_faults.extend([WriteFault::RefuseChunk(1); 5]);
    let mut w = writer(t, &d);
    let new = changed(&mut w);
    let err = w
        .write_slot(Slot::Slot1, &new, &[Edit::Actuation(a())])
        .unwrap_err();
    assert!(
        matches!(err, Error::WriteFailedUnrestored { index: 1, .. }),
        "{err}"
    );
    assert!(err.to_string().contains("may be empty or damaged"));
    assert!(w.stopped().is_some());
    assert_eq!(mock(w).erases(), 5, "three tries and two restore tries");
}

#[test]
fn a_restore_that_needs_its_second_try_still_restores() {
    let d = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    t.write_faults.extend([WriteFault::RefuseChunk(1); 4]);
    let mut w = writer(t, &d);
    let original = w.backup().image(Slot::Slot1).to_vec();
    let new = changed(&mut w);
    let err = w
        .write_slot(Slot::Slot1, &new, &[Edit::Actuation(a())])
        .unwrap_err();
    assert!(matches!(err, Error::WriteFailedRestored { .. }), "{err}");
    assert_eq!(mock(w).slot(Slot::Slot1), &original[..]);
}

#[test]
fn remap_and_rename_write_through_the_same_path() {
    let d = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &d);
    let mut p = Profile::parse(w.backup().image(Slot::Slot1)).unwrap();
    p.set_remap(Layer::Normal, a(), 0x05).unwrap();
    p.set_name("remapped").unwrap();
    w.write_slot(Slot::Slot1, &p, &[Edit::Remap(a()), Edit::Rename])
        .unwrap();
    let t = mock(w);
    let back = Profile::parse(t.slot(Slot::Slot1)).unwrap();
    assert_eq!(back.name(), "remapped");
    assert_eq!(back.mapping(Layer::Normal, a()).key_codes[0], 0x05);
}

#[test]
fn an_invalid_slot_is_not_written() {
    // Synthetic slots do not parse: the read-modify-write precondition fails before any erase.
    let d = TempDir::new();
    let mut w = writer(MockTransport::synthetic(), &d);
    let valid = Profile::parse(MockTransport::valid_profiles().slot(Slot::Slot1)).unwrap();
    assert!(matches!(
        w.write_slot(Slot::Slot1, &valid, &[]),
        Err(Error::InvalidSlot { index: 1, .. })
    ));
    assert_eq!(mock(w).erases(), 0);
}

/// `B1` passing proves nothing by itself: a chunk that was stored wrongly while `B1` still answers
/// OK must be caught by the read-back, every time, and end in the restored backup.
#[test]
fn the_read_back_catches_what_b1_misses() {
    let d = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    t.write_faults.extend([
        WriteFault::CorruptChunkUnnoticed(0),
        WriteFault::CorruptChunkUnnoticed(24),
        WriteFault::CorruptChunkUnnoticed(9),
    ]);
    let mut w = writer(t, &d);
    let original = w.backup().image(Slot::Slot1).to_vec();
    let new = changed(&mut w);
    let err = w
        .write_slot(Slot::Slot1, &new, &[Edit::Actuation(a())])
        .unwrap_err();
    assert!(
        matches!(err, Error::WriteFailedRestored { index: 1, .. }),
        "{err}"
    );
    assert!(err.to_string().contains("did not read back"), "{err}");
    assert!(w.stopped().is_some());
    assert_eq!(mock(w).slot(Slot::Slot1), &original[..]);
}

/// Probe sequence used only by the transient SteelSeries recovery test.
static PROBES: AtomicU32 = AtomicU32::new(0);

fn gg_after() -> Option<Vec<String>> {
    Some(if PROBES.fetch_add(1, Ordering::SeqCst) == 3 {
        vec!["SteelSeriesGG.exe".into()]
    } else {
        vec![]
    })
}

/// Even one observation of GG after erase closes the writer. After GG exits, a fresh
/// operator-directed recovery session can verify and restore the original image.
#[test]
fn steelseries_starting_after_the_erase_still_restores() {
    let d = TempDir::new();
    let t = MockTransport::valid_profiles();
    let live = LiveKeyboard::with_mock(Keyboard::new(t, Pacing::NONE), gg_after).unwrap();
    let mut w = FlashWriter::begin(live, &d.0, "t", "t").unwrap();
    let original = w.backup().image(Slot::Slot1).to_vec();
    let new = changed(&mut w);
    PROBES.store(0, Ordering::SeqCst); // allow the current-slot check, attempt gate and erase
    let err = w
        .write_slot(Slot::Slot1, &new, &[Edit::Actuation(a())])
        .unwrap_err();
    assert!(
        matches!(err, Error::WriteFailedUnrestored { index: 1, ref backup, .. } if *backup == d.0),
        "{err}"
    );
    assert!(w.stopped().is_some());
    let t = mock(w);
    assert!(t.flash_closed);
    assert_eq!(
        t.erases(),
        1,
        "no retries even if the next probe would clear"
    );
    assert_eq!(PROBES.load(Ordering::SeqCst), 4);
    let live = LiveKeyboard::with_mock(Keyboard::new(t, Pacing::NONE), no_gg).unwrap();
    let mut recovery = FlashWriter::begin_recovery(live, Slot::Slot1, &d.0).unwrap();
    recovery
        .prepare_restore(Slot::Slot1, &d.0)
        .unwrap()
        .execute()
        .unwrap();
    let t = mock(recovery);
    assert_eq!(t.slot(Slot::Slot1), &original[..]);
    assert_eq!(
        t.erases(),
        2,
        "the failed try and the explicitly requested restore"
    );
}

/// An old `02 00` waiting in the input queue must not be taken for the answer to this erase.
#[test]
fn a_stale_erase_reply_is_not_taken_for_this_erase() {
    let d = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    t.write_faults.push_back(WriteFault::EraseStatus(1));
    let mut w = writer(t, &d);
    let new = changed(&mut w);
    let mut stale = [0u8; 64];
    stale[0] = 0x02;
    w.live().mock_mut().queue_stale(stale);
    let error = w
        .write_slot(Slot::Slot1, &new, &[Edit::Actuation(a())])
        .unwrap_err();
    assert!(matches!(
        error,
        Error::FlashInput {
            received: Some(0x02),
            ..
        }
    ));
    assert_eq!(
        mock(w).erases(),
        0,
        "a queued erase reply blocks the quiet check"
    );
}

/// Flash refuses stray replies because GG's input may be visible on every handle.
#[test]
fn stray_replies_during_a_write_are_skipped() {
    let d = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &d);
    let new = changed(&mut w);
    let mut stray = [0u8; 64];
    stray[0] = 0x90;
    w.live().mock_mut().strays_after_next = vec![stray, stray];
    let error = w
        .write_slot(Slot::Slot1, &new, &[Edit::Actuation(a())])
        .unwrap_err();
    assert!(
        matches!(error, Error::WriteFailedUnrestored { cause, .. } if cause.contains("unexpected input opcode 90"))
    );
    let t = mock(w);
    assert_eq!(t.erases(), 1);
    assert!(
        !t.sent()
            .iter()
            .any(|s| matches!(s, Sent::SetFeature(r) if r[0] == 0x03))
    );
}

/// The slot is written and verified, then `B2` fails: the error must say the slot was written
/// (not "refused" / "nothing was written"), and the session goes on from the new contents.
#[test]
fn a_failed_follow_up_reports_the_slot_as_written() {
    let d = TempDir::new();
    let mut w = writer(MockTransport::valid_profiles(), &d);
    let new = changed(&mut w);
    w.live().mock_mut().fail_command = Some((0xB2, 1));
    let err = w
        .write_slot_with_active(Slot::Slot1, &new, &[Edit::Actuation(a())], Slot::Slot1)
        .unwrap_err();
    assert!(
        matches!(err, Error::WrittenFollowUpFailed { index: 1, .. }),
        "{err}"
    );
    assert!(
        err.to_string().contains("was written and verified"),
        "{err}"
    );
    assert!(w.stopped().is_none(), "the write itself succeeded");
    assert_eq!(w.live().mock_mut().slot(Slot::Slot1), &new.to_image()[..]);
    // The writer knows the slot holds the new profile: the next write builds on it.
    let mut second = new.clone();
    second.set_name("second").unwrap();
    w.write_slot(Slot::Slot1, &second, &[Edit::Rename]).unwrap();
    assert_eq!(mock(w).slot(Slot::Slot1), &second.to_image()[..]);
}

/// The image written always ends in `FF` padding. A slot whose padding holds something else
/// would have bytes changed that no edit owns, so it is refused before any erase.
#[test]
fn a_slot_with_foreign_padding_is_not_written() {
    let d = TempDir::new();
    let mut t = MockTransport::valid_profiles();
    let mut image = t.slot(Slot::Slot1).to_vec();
    *image.last_mut().unwrap() = 0x00;
    t.set_slot(Slot::Slot1, image);
    let mut w = writer(t, &d);
    let same = Profile::parse(w.backup().image(Slot::Slot1)).unwrap();
    assert!(matches!(
        w.write_slot(Slot::Slot1, &same, &[]),
        Err(Error::InvalidSlot { index: 1, .. })
    ));
    assert!(w.stopped().is_none());
    assert_eq!(mock(w).erases(), 0);
}
