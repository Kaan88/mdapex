//! The keyboard session against the mock transport.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use mdapex_device::mock::Sent;
use mdapex_device::{Error, Keyboard, LiveKeyboard, MockTransport, Pacing};
use mdapex_proto::actuation::{ActuationTable, Level};
use mdapex_proto::command::{FEATURE_LEN, READ_ONLY_COMMANDS, ReplyError, Rgb};
use mdapex_proto::flash::Slot;
use mdapex_proto::keys::Key;
use mdapex_proto::oled::Frame;
use mdapex_proto::profile::Profile;

fn kb(t: MockTransport) -> Keyboard<MockTransport> {
    Keyboard::new(t, Pacing::NONE)
}

fn reply(bytes: &[u8]) -> [u8; 64] {
    let mut r = [0u8; 64];
    r[..bytes.len()].copy_from_slice(bytes);
    r
}

#[test]
fn identity_queries() {
    let mut k = kb(MockTransport::synthetic());
    assert_eq!(k.firmware_version().unwrap(), "1.19.7");
    assert_eq!(k.layout().unwrap(), 1);
    assert_eq!(k.region().unwrap(), 1);
}

#[test]
fn reads_with_the_report_id_still_attached() {
    let mut t = MockTransport::synthetic();
    t.report_id_in_reads = true;
    let mut k = kb(t);
    assert_eq!(k.firmware_version().unwrap(), "1.19.7");
}

#[test]
fn stale_input_is_drained_before_the_request() {
    let mut t = MockTransport::synthetic();
    // A stale reply to the very same command must not be taken as the answer.
    t.queue_stale(reply(b"\x90\x00old"));
    t.queue_stale(reply(&[0xF5, 0, 9]));
    let mut k = kb(t);
    assert_eq!(k.firmware_version().unwrap(), "1.19.7");
    assert_eq!(
        k.transport().stats.drained,
        [reply(b"\x90\x00old"), reply(&[0xF5, 0, 9])]
    );
}

#[test]
fn a_few_strays_are_skipped_too_many_fail() {
    let mut t = MockTransport::synthetic();
    t.strays_after_next = vec![reply(&[0x34, 0]), reply(&[0xB2, 0, 1])];
    let mut k = kb(t);
    assert_eq!(k.layout().unwrap(), 1);
    assert_eq!(
        k.transport().stats.strays,
        [reply(&[0x34, 0]), reply(&[0xB2, 0, 1])]
    );

    let mut t = k.into_transport();
    t.strays_after_next = vec![reply(&[0x34, 0]); 5];
    let mut k = kb(t);
    assert!(matches!(
        k.layout(),
        Err(Error::StrayReplies { command: 0xF2, .. })
    ));
}

#[test]
fn missing_reply_times_out() {
    let mut t = MockTransport::synthetic();
    t.drop_next_reply = true;
    let mut k = kb(t);
    assert!(matches!(k.region(), Err(Error::Timeout { command: 0xF5 })));
    // The session is still usable afterwards.
    assert_eq!(k.region().unwrap(), 1);
}

#[test]
fn error_status_is_reported() {
    let mut t = MockTransport::synthetic();
    t.next_status = Some(0x40);
    let mut k = kb(t);
    assert!(matches!(
        k.firmware_version(),
        Err(Error::Reply(ReplyError::Status { status: 0x40, .. }))
    ));
}

#[test]
fn read_slot_is_25_set_get_pairs_and_reassembles() {
    let t = MockTransport::synthetic();
    let mut k = kb(t);
    for slot in Slot::ALL {
        let image = k.read_slot(slot).unwrap();
        assert_eq!(image, k.transport().slot(slot));
    }
    let sent = k.transport().sent();
    assert_eq!(sent.len(), 5 * 25 * 2);
    for pair in sent.chunks(2) {
        assert!(matches!(&pair[0], Sent::SetFeature(r) if r[0] == 0x83 && r[1] == 0x01));
        assert_eq!(pair[1], Sent::GetFeature);
    }
}

#[test]
fn flash_read_error_status_fails_the_slot() {
    let mut t = MockTransport::synthetic();
    t.next_status = Some(1);
    let mut k = kb(t);
    assert!(k.read_slot(Slot::Slot2).is_err());
}

#[test]
fn only_read_only_commands_are_sent() {
    let mut k = kb(MockTransport::synthetic());
    k.firmware_version().unwrap();
    k.layout().unwrap();
    k.region().unwrap();
    k.read_slot(Slot::Slot4).unwrap();
    for s in k.transport().sent() {
        let cmd = match s {
            Sent::Output(r) => r[0],
            Sent::SetFeature(r) => r[0],
            Sent::GetFeature => continue,
        };
        assert!(READ_ONLY_COMMANDS.contains(&cmd), "sent {cmd:02x}");
    }
}

#[test]
fn fixture_slots_read_back_identically_and_parse() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/local");
    let Some(t) = MockTransport::from_fixtures(&dir) else {
        eprintln!("skipping: fixtures/local/slot_8x.bin not present");
        return;
    };
    let mut k = kb(t);
    for slot in Slot::ALL {
        let image = k.read_slot(slot).unwrap();
        assert_eq!(image, k.transport().slot(slot));
        let p = Profile::parse(&image).unwrap();
        assert_eq!(p.to_image(), image);
    }
}

// ---- the volatile session ------------------------------------------------------------------

fn no_gg() -> Option<Vec<String>> {
    Some(vec![])
}

fn gg_running() -> Option<Vec<String>> {
    Some(vec!["SteelSeriesGG.exe".into()])
}

fn unknown_processes() -> Option<Vec<String>> {
    None
}

fn live(t: MockTransport) -> LiveKeyboard<MockTransport> {
    LiveKeyboard::with_mock(kb(t), no_gg).unwrap()
}

fn sent_commands(t: &MockTransport) -> Vec<u8> {
    t.sent()
        .iter()
        .filter_map(|s| match s {
            Sent::Output(r) => Some(r[0]),
            Sent::SetFeature(r) => Some(r[0]),
            Sent::GetFeature => None,
        })
        .collect()
}

#[test]
fn gate_refuses_when_gg_runs_or_processes_are_unknown() {
    assert!(matches!(
        LiveKeyboard::with_mock(kb(MockTransport::synthetic()), gg_running),
        Err(Error::SteelSeriesRunning(_))
    ));
    assert!(matches!(
        LiveKeyboard::with_mock(kb(MockTransport::synthetic()), unknown_processes),
        Err(Error::ProcessCheckFailed)
    ));
}

#[test]
fn gate_refuses_unknown_firmware() {
    let mut t = MockTransport::synthetic();
    t.firmware = "1.20.0".into();
    assert!(matches!(
        LiveKeyboard::with_mock(kb(t), no_gg),
        Err(Error::UnsupportedFirmware(v)) if v == "1.20.0"
    ));
}

#[test]
fn gate_rechecks_before_every_command() {
    // A session opened while nothing ran; the probe then sees GG before any write.
    static CALLS: AtomicU32 = AtomicU32::new(0);
    fn gg_after_first_check() -> Option<Vec<String>> {
        if CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
            Some(vec![])
        } else {
            Some(vec!["SteelSeriesGGClient.exe".into()])
        }
    }
    let mut k =
        LiveKeyboard::with_mock(kb(MockTransport::valid_profiles()), gg_after_first_check).unwrap();
    assert!(matches!(
        k.clear_volatile(),
        Err(Error::SteelSeriesRunning(_))
    ));
    let table = ActuationTable::uniform(Level::new(18).unwrap());
    assert!(matches!(
        k.set_live_actuation(&table),
        Err(Error::SteelSeriesRunning(_))
    ));
    assert!(matches!(
        k.load_profile(Slot::Slot1),
        Err(Error::SteelSeriesRunning(_))
    ));
    let red_a = (Key::from_name("A").unwrap(), Rgb { r: 255, g: 0, b: 0 });
    assert!(matches!(
        k.set_live_oled(&Frame::blank()),
        Err(Error::SteelSeriesRunning(_))
    ));
    assert!(matches!(
        k.restore_oled(),
        Err(Error::SteelSeriesRunning(_))
    ));
    assert!(matches!(
        k.set_live_rgb(&[red_a]),
        Err(Error::SteelSeriesRunning(_))
    ));
    assert!(matches!(k.clear_rgb(), Err(Error::SteelSeriesRunning(_))));
    let t = k.into_keyboard().into_transport();
    let cmds = sent_commands(&t);
    assert!(cmds.iter().all(|c| [0x90, 0x83].contains(c)), "{cmds:02x?}");
    assert_eq!(t.active, 1);
}

#[test]
fn direct_oled_and_rgb_send_exact_reports() {
    let mut k = live(MockTransport::valid_profiles());
    let mut frame = Frame::blank();
    frame.set(0, 0, true);
    frame.set(127, 39, true);
    k.set_live_oled(&frame).unwrap();
    assert_eq!(k.restore_oled().unwrap(), reply(&[0x1F, 0x00, 0x82]));

    let a = Key::from_name("A").unwrap();
    let esc = Key::from_name("Esc").unwrap();
    k.set_live_rgb(&[
        (
            a,
            Rgb {
                r: 0xFF,
                g: 0x80,
                b: 0x01,
            },
        ),
        (
            esc,
            Rgb {
                r: 0,
                g: 0,
                b: 0xFF,
            },
        ),
    ])
    .unwrap();
    assert_eq!(k.clear_rgb().unwrap(), reply(&[0x41, 0x00]));

    let mut oled = [0; FEATURE_LEN];
    oled[..3].copy_from_slice(&[0x1F, 0x81, 0x80]);
    oled[641] = 0x01;
    let mut rgb = [0; FEATURE_LEN];
    rgb[..10].copy_from_slice(&[0x40, 2, 0x04, 0xFF, 0x80, 0x01, 0x29, 0, 0, 0xFF]);
    let firmware = Sent::Output(reply(&[0x90]));
    let transport = k.into_keyboard().into_transport();
    assert_eq!(
        transport.sent(),
        &[
            firmware.clone(), // Opening the guarded session.
            Sent::SetFeature(Box::new(oled)),
            firmware.clone(),
            Sent::Output(reply(&[0x1F, 0x82])),
            Sent::SetFeature(Box::new(rgb)),
            firmware,
            Sent::Output(reply(&[0x41])),
        ]
    );
    let original = MockTransport::valid_profiles();
    for slot in Slot::ALL {
        assert_eq!(transport.slot(slot), original.slot(slot));
    }
}

#[test]
fn display_output_errors_are_reported_as_maybe_sent() {
    let mut k = live(MockTransport::synthetic());
    k.reader().transport_mut().fail_command = Some((0x1F, 2));
    assert!(matches!(
        k.restore_oled(),
        Err(Error::MaybeSent { cause, .. })
            if matches!(*cause, Error::Reply(ReplyError::Status { command: 0x1F, status: 2 }))
    ));
    k.reader().transport_mut().drop_next_reply = true;
    let err = k.clear_rgb().unwrap_err();
    assert!(
        matches!(&err, Error::MaybeSent { cause, .. } if matches!(**cause, Error::Timeout { command: 0x41 }))
    );
    let message = err.to_string();
    assert!(message.contains("check the lighting before any retry"));
    assert!(!message.contains("reload"));
}

#[test]
fn rgb_clear_reports_nonzero_device_status() {
    let mut k = live(MockTransport::synthetic());
    k.reader().transport_mut().fail_command = Some((0x41, 3));
    assert!(matches!(
        k.clear_rgb(),
        Err(Error::Reply(ReplyError::Status {
            command: 0x41,
            status: 3
        }))
    ));
}

#[test]
fn oled_restore_waits_for_82_and_surfaces_same_opcode_status_errors() {
    let mut k = live(MockTransport::synthetic());
    let stray = reply(&[0x1F, 0, 0x81, 0xD7]);
    k.reader().transport_mut().strays_after_next = vec![stray];
    assert_eq!(k.restore_oled().unwrap(), reply(&[0x1F, 0, 0x82]));
    assert_eq!(k.last_exchange().strays, [stray]);

    k.reader().transport_mut().strays_after_next = vec![reply(&[0x1F, 2])];
    assert!(
        matches!(k.restore_oled(), Err(Error::MaybeSent { cause, .. })
        if matches!(*cause, Error::Reply(ReplyError::Status { command: 0x1F, status: 2 })))
    );
}

#[test]
fn display_writes_keep_full_input_before_during_and_after_the_reply() {
    let mut k = live(MockTransport::synthetic());
    let a = Key::from_name("A").unwrap();
    for opcode in [0x1F, 0x40, 0x41] {
        let before = reply(&[opcode, 0, 0x81]);
        let during = reply(&[0xF2, 0, 0x10]);
        let mut after = reply(&[opcode, 0, 0x82]);
        after[63] = 0x98;
        let t = k.reader().transport_mut();
        t.report_id_in_reads = opcode == 0x41;
        t.strays_after_next = vec![during];
        t.trailing_after_next = vec![after];
        match opcode {
            0x1F => {
                t.input_after_live_feature = vec![before];
                k.set_live_oled(&Frame::blank()).unwrap();
            }
            0x40 => {
                t.input_after_live_feature = vec![before];
                k.set_live_rgb(&[(
                    a,
                    Rgb {
                        r: 0xFF,
                        g: 0,
                        b: 0,
                    },
                )])
                .unwrap();
            }
            0x41 => {
                t.queue_stale(before);
                k.clear_rgb().unwrap();
            }
            _ => unreachable!(),
        }
        let wire = |report| {
            let mut bytes = Vec::new();
            if opcode == 0x41 {
                bytes.push(0);
            }
            bytes.extend(report);
            bytes
        };
        let stats = k.last_exchange();
        assert_eq!(stats.drained, [wire(before)]);
        assert_eq!(stats.strays, [wire(during)]);
        assert_eq!(stats.trailing, [wire(after)]);
    }
}

#[test]
fn failed_display_liveness_retains_input_and_calls_for_read_only_recovery() {
    let mut k = live(MockTransport::synthetic());
    let reply_to_feature = reply(&[0x1F, 0, 0x81]);
    let t = k.reader().transport_mut();
    t.input_after_live_feature = vec![reply_to_feature];
    t.drop_next_reply = true;
    let err = k.set_live_oled(&Frame::blank()).unwrap_err();
    assert!(
        matches!(&err, Error::MaybeSent { cause, .. } if matches!(**cause, Error::Timeout { command: 0x90 }))
    );
    assert_eq!(k.last_exchange().drained, [reply_to_feature]);
    let message = err.to_string();
    assert!(message.contains("liveness check failed"));
    assert!(message.contains("read-only `mdapex dump`"));
    assert!(!message.contains("oled-restore"));
    assert!(!message.contains("reload"));
}

#[test]
fn clear_volatile_returns_the_raw_reply() {
    let mut t = MockTransport::synthetic();
    t.volatile = true;
    let mut k = live(t);
    assert_eq!(&k.clear_volatile().unwrap()[..2], &[0x34, 0x00]);
    let t = k.into_keyboard().into_transport();
    assert!(!t.volatile);
    assert_eq!(sent_commands(&t), vec![0x90, 0x34]);
}

#[test]
fn volatile_error_status_is_reported_as_maybe_sent() {
    let mut t = MockTransport::synthetic();
    t.fail_command = Some((0x34, 2));
    let mut k = live(t);
    let e = k.clear_volatile().unwrap_err();
    assert!(
        matches!(
            e,
            Error::MaybeSent { ref cause, .. }
                if matches!(**cause, Error::Reply(ReplyError::Status { command: 0x34, status: 2 }))
        ),
        "{e}"
    );
}

#[test]
fn load_refuses_a_slot_that_is_not_a_profile() {
    // Synthetic slots have no valid CRC: the slot is read, nothing is loaded.
    let mut k = live(MockTransport::synthetic());
    assert!(matches!(
        k.load_profile(Slot::Slot1),
        Err(Error::InvalidSlot { index: 1, .. })
    ));
    let t = k.into_keyboard().into_transport();
    assert!(!sent_commands(&t).contains(&0xB2));
}

#[test]
fn load_a_valid_slot() {
    let mut k = live(MockTransport::valid_profiles());
    let reply = k.load_profile(Slot::Slot3).unwrap();
    assert_eq!(&reply[..3], &[0xB2, 0x00, 0x03]);
    let t = k.into_keyboard().into_transport();
    assert_eq!(t.active, 3);
    // 90 (gate), 25 slot reads, then exactly one B2.
    let cmds = sent_commands(&t);
    assert_eq!(cmds.iter().filter(|&&c| c == 0x83).count(), 25);
    assert_eq!(cmds.last(), Some(&0xB2));
}

#[test]
fn load_reply_error_status_is_reported() {
    let mut t = MockTransport::valid_profiles();
    t.fail_command = Some((0xB2, 1));
    let mut k = live(t);
    assert!(matches!(
        k.load_profile(Slot::Slot2),
        Err(Error::MaybeSent { .. })
    ));
    assert_eq!(
        k.reader().transport().active,
        1,
        "a failed load changes nothing in the model"
    );
}

#[test]
fn dropped_load_reply_is_maybe_sent() {
    let mut k = live(MockTransport::valid_profiles());
    k.reader().transport_mut().drop_next_reply = true; // the B2's reply never comes
    let e = k.load_profile(Slot::Slot1).unwrap_err();
    assert!(
        matches!(e, Error::MaybeSent { ref cause, .. } if matches!(**cause, Error::Timeout { command: 0xB2 })),
        "{e}"
    );
}

#[test]
fn live_actuation_without_reply_is_followed_by_a_firmware_query() {
    let mut k = live(MockTransport::synthetic());
    k.set_live_actuation(&ActuationTable::uniform(Level::new(18).unwrap()))
        .unwrap();
    let t = k.into_keyboard().into_transport();
    assert_eq!(sent_commands(&t), vec![0x90, 0x38, 0x90]);
    assert!(t.live_actuation.is_some());
}

#[test]
fn live_actuation_then_reload_drops_the_live_change() {
    let mut k = live(MockTransport::valid_profiles());
    let base = Profile::parse(&k.reader().read_slot(Slot::Slot1).unwrap()).unwrap();
    let mut table = ActuationTable::from_profile(&base).unwrap();
    let a = Key::from_name("A").unwrap();
    assert!(table.set(a, Level::new(20).unwrap()));
    k.set_live_actuation(&table).unwrap();
    let report = k.reader().transport().live_actuation.clone().unwrap();
    assert_eq!(
        &report[..10],
        &[0x38, 0x61, 0x44, 0x00, 0x04, 57, 52, 0x05, 47, 42]
    );
    assert_eq!(
        &k.load_profile(Slot::Slot1).unwrap()[..3],
        &[0xB2, 0x00, 0x01]
    );
    let t = k.into_keyboard().into_transport();
    assert!(t.live_actuation.is_none(), "B2 drops live changes");
    let cmds = sent_commands(&t);
    assert!(
        cmds.iter().all(|c| [0x90, 0x83, 0x38, 0xB2].contains(c)),
        "{cmds:02x?}"
    );
}

#[test]
fn fixture_profiles_give_the_captured_live_report() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/local");
    let Some(t) = MockTransport::from_fixtures(&dir) else {
        eprintln!("skipping: fixtures/local/slot_8x.bin not present");
        return;
    };
    let mut k = live(t);
    let base = Profile::parse(&k.reader().read_slot(Slot::Slot1).unwrap()).unwrap();
    let mut table = ActuationTable::from_profile(&base).unwrap();
    table.set(Key::from_name("A").unwrap(), Level::new(20).unwrap());
    k.set_live_actuation(&table).unwrap();
    assert_eq!(
        &k.reader().transport().live_actuation.as_ref().unwrap()[..7],
        &[0x38, 0x61, 0x44, 0x00, 0x04, 57, 52]
    );
}
