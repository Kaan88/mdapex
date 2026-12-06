//! The keyboard session against the mock transport.

use std::path::PathBuf;

use mdapex_device::mock::Sent;
use mdapex_device::{Error, Keyboard, MockTransport, Pacing};
use mdapex_proto::command::{BUILT_COMMANDS, ReplyError};
use mdapex_proto::flash::Slot;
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
    assert_eq!(k.transport().stats.drained, vec![0x90, 0xF5]);
}

#[test]
fn a_few_strays_are_skipped_too_many_fail() {
    let mut t = MockTransport::synthetic();
    t.strays_after_next = vec![reply(&[0x34, 0]), reply(&[0xB2, 0, 1])];
    let mut k = kb(t);
    assert_eq!(k.layout().unwrap(), 1);
    assert_eq!(k.transport().stats.strays, vec![0x34, 0xB2]);

    let mut t = k.into_transport();
    t.strays_after_next = vec![reply(&[0x34, 0]); 5];
    let mut k = kb(t);
    assert!(matches!(k.layout(), Err(Error::StrayReplies { command: 0xF2, .. })));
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
    assert!(matches!(k.firmware_version(), Err(Error::Reply(ReplyError::Status { status: 0x40, .. }))));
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
        assert!(BUILT_COMMANDS.contains(&cmd), "sent {cmd:02x}");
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
