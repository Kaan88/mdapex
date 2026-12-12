//! The validation and framing boundary shared by real HID and tests with a recording sink.

use mdapex_proto::command::{self, FEATURE_LEN, Feature, OUTPUT_LEN, Output};
use std::time::Duration;

use crate::guard::{self, ProcessProbe};
use crate::transport::{
    ExchangeStats, RawIo, ReplyPolicy, exchange_raw_with, reject_pending_flash_input,
};
use crate::write::FlashPermit;
use crate::{Error, Result};

pub(crate) trait HidSink {
    fn write_output(&mut self, report: &[u8; OUTPUT_LEN + 1]) -> Result<()>;
    fn write_feature(&mut self, report: &[u8; FEATURE_LEN + 1]) -> Result<()>;
    fn read_input(&mut self, buf: &mut [u8; OUTPUT_LEN + 1], timeout_ms: i32) -> Result<usize>;
}

pub(crate) struct CheckedHid<I> {
    pub(crate) sink: I,
    pub(crate) write_probe: Option<ProcessProbe>,
}

impl<I: HidSink> CheckedHid<I> {
    fn check_write(&self, command: u8) -> Result<()> {
        if command::READ_ONLY_COMMANDS.contains(&command) {
            return Ok(());
        }
        let probe = self
            .write_probe
            .ok_or_else(|| Error::Refused("a live write session is required".into()))?;
        guard::require_no_steelseries(probe)
    }

    pub(crate) fn set_feature(&mut self, payload: &Feature) -> Result<()> {
        command::validate_feature(payload).map_err(Error::Refused)?;
        self.write_framed_feature(payload, false)
    }

    pub(crate) fn exchange_flash(
        &mut self,
        permit: &FlashPermit,
        payload: &[u8],
        timeout: Duration,
        stats: &mut ExchangeStats,
    ) -> Result<Output> {
        *stats = ExchangeStats::default();
        let payload: &Output = payload
            .try_into()
            .map_err(|_| Error::Refused("flash output payload must be 64 bytes".into()))?;
        permit.validate_output(payload)?;
        exchange_raw_with(
            self,
            payload,
            timeout,
            ReplyPolicy::Flash,
            stats,
            |io, payload| io.write_framed_output(payload, true),
        )
    }

    pub(crate) fn set_flash_feature(&mut self, permit: &FlashPermit, payload: &[u8]) -> Result<()> {
        let payload: &Feature = payload
            .try_into()
            .map_err(|_| Error::Refused("flash feature payload must be 644 bytes".into()))?;
        permit.validate_feature(payload)?;
        self.write_framed_feature(payload, true)
    }

    pub(crate) fn write_exclusive_output(&mut self, payload: &Output) -> Result<()> {
        command::validate_output(payload).map_err(Error::Refused)?;
        self.write_framed_output(payload, true)
    }

    fn write_framed_feature(&mut self, payload: &Feature, flash: bool) -> Result<()> {
        let mut report = [0; FEATURE_LEN + 1];
        report[1..].copy_from_slice(payload);
        self.check_write(payload[0])?;
        if flash {
            reject_pending_flash_input(self, payload[0])?;
        }
        self.sink.write_feature(&report)
    }

    fn write_framed_output(&mut self, payload: &Output, flash: bool) -> Result<()> {
        let mut report = [0; OUTPUT_LEN + 1];
        report[1..].copy_from_slice(payload);
        self.check_write(payload[0])?;
        if flash {
            reject_pending_flash_input(self, payload[0])?;
        }
        self.sink.write_output(&report)
    }
}

impl<I: HidSink> RawIo for CheckedHid<I> {
    fn write_output(&mut self, payload: &Output) -> Result<()> {
        command::validate_output(payload).map_err(Error::Refused)?;
        self.write_framed_output(payload, false)
    }

    fn read_input(&mut self, buf: &mut [u8; OUTPUT_LEN + 1], timeout_ms: i32) -> Result<usize> {
        self.sink.read_input(buf, timeout_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{ExchangeStats, exchange_raw};
    use crate::write::with_test_flash_permit;
    use mdapex_proto::actuation::{ActuationTable, Level};
    use mdapex_proto::command::Rgb;
    use mdapex_proto::flash::{CHUNK_LEN, Slot};
    use mdapex_proto::flash_write;
    use mdapex_proto::keys::Key;
    use mdapex_proto::oled::Frame;
    use mdapex_proto::pending;
    use std::cell::Cell;
    use std::time::Duration;

    #[derive(Default)]
    struct Recorder {
        reports: Vec<Vec<u8>>,
        start_gg_on_read: bool,
        echo_output: bool,
        pending_reply: Option<u8>,
        input_after_probe: bool,
    }

    thread_local! {
        static GG_RUNNING: Cell<bool> = const { Cell::new(false) };
        static PROBE_FINISHED: Cell<bool> = const { Cell::new(false) };
    }

    impl HidSink for Recorder {
        fn write_output(&mut self, report: &[u8; OUTPUT_LEN + 1]) -> Result<()> {
            self.reports.push(report.to_vec());
            if self.echo_output {
                self.pending_reply = Some(report[1]);
            }
            Ok(())
        }

        fn write_feature(&mut self, report: &[u8; FEATURE_LEN + 1]) -> Result<()> {
            self.reports.push(report.to_vec());
            Ok(())
        }

        fn read_input(
            &mut self,
            buf: &mut [u8; OUTPUT_LEN + 1],
            _timeout_ms: i32,
        ) -> Result<usize> {
            if self.start_gg_on_read {
                GG_RUNNING.set(true);
            }
            if self.input_after_probe && PROBE_FINISHED.replace(false) {
                buf.fill(0);
                buf[0] = 0x02;
                return Ok(OUTPUT_LEN);
            }
            if let Some(command) = self.pending_reply.take() {
                buf.fill(0);
                buf[0] = command;
                return Ok(OUTPUT_LEN);
            }
            Ok(0)
        }
    }

    fn adapter() -> CheckedHid<Recorder> {
        CheckedHid {
            sink: Recorder::default(),
            write_probe: Some(|| Some(Vec::new())),
        }
    }

    #[test]
    fn checked_hid_frames_every_allowed_shape_for_the_sink() {
        let mut io = adapter();
        let outputs = [
            command::fw_version(),
            command::read_layout(),
            command::read_region(),
            command::load_profile(Slot::Slot4),
            command::set_volatile(false),
            command::oled_stop_direct_write(),
            command::rgb_clear(),
        ];
        for report in outputs {
            io.write_output(&report).unwrap();
            let wire = io.sink.reports.last().unwrap();
            assert_eq!(wire.len(), 65);
            assert_eq!(wire[0], 0);
            assert_eq!(wire[1..], report);
        }

        let features = [
            command::flash_read(Slot::Slot4, 12000),
            command::live_actuation(&ActuationTable::uniform(Level::MIN)),
            command::oled_direct_write(&Frame::blank()),
            command::rgb_direct(&[(
                Key::from_hid(0x04).unwrap(),
                Rgb {
                    r: 0xFF,
                    g: 0,
                    b: 0,
                },
            )])
            .unwrap(),
        ];
        for report in features {
            io.set_feature(&report).unwrap();
            let wire = io.sink.reports.last().unwrap();
            assert_eq!(wire.len(), 645);
            assert_eq!(wire[0], 0);
            assert_eq!(wire[1..], report);
        }
        assert_eq!(io.sink.reports.len(), outputs.len() + features.len());
    }

    #[test]
    fn checked_hid_does_not_call_the_sink_for_forbidden_reports() {
        let mut io = adapter();
        let mut padded_output = command::rgb_clear();
        padded_output[63] = 1;
        for report in [
            flash_write::erase(Slot::Slot1),
            flash_write::validate_profile(Slot::Slot1),
            command::set_volatile(true),
            padded_output,
        ] {
            assert!(matches!(io.write_output(&report), Err(Error::Refused(_))));
            assert!(matches!(
                io.write_exclusive_output(&report),
                Err(Error::Refused(_))
            ));
        }

        let frame = Frame::blank();
        let mut padded_feature = command::oled_direct_write(&frame);
        padded_feature[643] = 1;
        for report in [
            flash_write::write_chunk(Slot::Slot1, 0, &[0; CHUNK_LEN]).unwrap(),
            pending::set_stored_oled_image(&frame),
            padded_feature,
        ] {
            assert!(matches!(io.set_feature(&report), Err(Error::Refused(_))));
        }
        assert!(io.sink.reports.is_empty());
    }

    #[test]
    fn stale_same_opcode_arriving_during_the_probe_never_reaches_the_sink() {
        with_test_flash_permit(Slot::Slot1, |permit| {
            let mut io = CheckedHid {
                sink: Recorder {
                    input_after_probe: true,
                    ..Default::default()
                },
                write_probe: Some(|| {
                    PROBE_FINISHED.set(true);
                    Some(Vec::new())
                }),
            };
            let result = io.exchange_flash(
                permit,
                &flash_write::erase(Slot::Slot1),
                Duration::from_millis(20),
                &mut ExchangeStats::default(),
            );
            assert!(matches!(
                result,
                Err(Error::FlashInput {
                    command: Some(0x02),
                    received: Some(0x02),
                    before_send: true,
                })
            ));
            assert!(io.sink.reports.is_empty());
        });
    }

    #[test]
    fn gated_flash_shapes_frame_exact_bytes_for_the_sink() {
        for slot in Slot::ALL {
            with_test_flash_permit(slot, |permit| {
                let mut io = adapter();
                io.sink.echo_output = true;
                let mut stats = ExchangeStats::default();
                let timeout = Duration::from_millis(20);
                let data = [0xA5; CHUNK_LEN];
                let index = slot.index();
                let file = 0x80 + index;
                let erase = flash_write::erase(slot);
                io.exchange_flash(permit, &erase, timeout, &mut stats)
                    .unwrap();
                let mut expected = [0; OUTPUT_LEN + 1];
                expected[1..4].copy_from_slice(&[0x02, 0x01, file]);
                assert_eq!(io.sink.reports.last().unwrap(), &expected);
                for offset in mdapex_proto::flash::chunk_offsets() {
                    let chunk = flash_write::write_chunk(slot, offset, &data).unwrap();
                    io.set_flash_feature(permit, &chunk).unwrap();
                    let mut expected = [0; FEATURE_LEN + 1];
                    expected[1..6].copy_from_slice(&[0x03, 0x01, file, 0xF4, 0x01]);
                    expected[6..10].copy_from_slice(&offset.to_le_bytes());
                    expected[10..510].copy_from_slice(&data);
                    assert_eq!(io.sink.reports.last().unwrap(), &expected);
                }
                let validate = flash_write::validate_profile(slot);
                io.exchange_flash(permit, &validate, timeout, &mut stats)
                    .unwrap();
                let mut expected = [0; OUTPUT_LEN + 1];
                expected[1..3].copy_from_slice(&[0xB1, index]);
                assert_eq!(io.sink.reports.last().unwrap(), &expected);
                assert_eq!(io.sink.reports.len(), 27);
            });
        }
    }

    #[test]
    fn invalid_flash_shapes_never_reach_the_sink_even_with_a_permit() {
        with_test_flash_permit(Slot::Slot1, |permit| {
            let mut io = adapter();
            let mut stats = ExchangeStats::default();
            let timeout = Duration::from_millis(20);
            let erase = flash_write::erase(Slot::Slot1);
            let validate = flash_write::validate_profile(Slot::Slot1);
            for (original, byte, bad) in [
                (erase, 1, 0x02),
                (erase, 2, 0x02),
                (erase, 2, 0x7F),
                (erase, 2, 0x85),
                (erase, 2, 0x84),
                (erase, 3, 0x01),
                (erase, 63, 0x01),
                (validate, 1, 0x05),
                (validate, 1, 0x04),
                (validate, 2, 0x01),
                (validate, 63, 0x01),
                (validate, 0, 0xB2),
            ] {
                let mut payload = original;
                payload[byte] = bad;
                assert!(matches!(
                    io.exchange_flash(permit, &payload, timeout, &mut stats),
                    Err(Error::Refused(_))
                ));
            }
            for payload in [&erase[..OUTPUT_LEN - 1], &[0; OUTPUT_LEN + 1][..]] {
                assert!(matches!(
                    io.exchange_flash(permit, payload, timeout, &mut stats),
                    Err(Error::Refused(_))
                ));
            }
            let chunk = flash_write::write_chunk(Slot::Slot1, 0, &[0xA5; CHUNK_LEN]).unwrap();
            for (byte, bad) in [
                (1, 0x02),
                (2, 0x02),
                (2, 0x7F),
                (2, 0x85),
                (2, 0x84),
                (3, 0xF3),
                (4, 0),
                (509, 1),
                (643, 1),
                (0, 0x83),
            ] {
                let mut payload = chunk;
                payload[byte] = bad;
                assert!(matches!(
                    io.set_flash_feature(permit, &payload),
                    Err(Error::Refused(_))
                ));
            }
            for offset in [1u32, 12_001, 12_500, u32::MAX] {
                let mut payload = chunk;
                payload[5..9].copy_from_slice(&offset.to_le_bytes());
                assert!(matches!(
                    io.set_flash_feature(permit, &payload),
                    Err(Error::Refused(_))
                ));
            }
            for payload in [&chunk[..FEATURE_LEN - 1], &[0; FEATURE_LEN + 1][..]] {
                assert!(matches!(
                    io.set_flash_feature(permit, payload),
                    Err(Error::Refused(_))
                ));
            }
            assert!(io.sink.reports.is_empty());
        });
    }

    #[test]
    fn flash_rechecks_steelseries_after_input_drain_and_before_each_sink() {
        with_test_flash_permit(Slot::Slot1, |permit| {
            let mut io = CheckedHid {
                sink: Recorder {
                    start_gg_on_read: true,
                    ..Default::default()
                },
                write_probe: Some(|| {
                    Some(if GG_RUNNING.get() {
                        vec!["SteelSeriesGG.exe".into()]
                    } else {
                        vec![]
                    })
                }),
            };
            let timeout = Duration::from_millis(20);
            let mut stats = ExchangeStats::default();
            let slot = Slot::Slot1;
            for command in [
                flash_write::erase(slot),
                flash_write::validate_profile(slot),
            ] {
                GG_RUNNING.set(false);
                assert!(matches!(
                    io.exchange_flash(permit, &command, timeout, &mut stats),
                    Err(Error::SteelSeriesRunning(_))
                ));
            }
            let chunk = flash_write::write_chunk(slot, 0, &[0; CHUNK_LEN]).unwrap();
            assert!(matches!(
                io.set_flash_feature(permit, &chunk),
                Err(Error::SteelSeriesRunning(_))
            ));
            GG_RUNNING.set(false);
            io.write_probe = None;
            assert!(matches!(
                io.set_flash_feature(permit, &chunk),
                Err(Error::Refused(_))
            ));
            assert!(io.sink.reports.is_empty());
        });
    }

    #[test]
    fn checked_hid_probes_after_drain_and_before_either_mutating_sink() {
        let mut io = CheckedHid {
            sink: Recorder {
                start_gg_on_read: true,
                ..Default::default()
            },
            write_probe: Some(|| {
                Some(if GG_RUNNING.get() {
                    vec!["SteelSeriesGG.exe".into()]
                } else {
                    vec![]
                })
            }),
        };
        assert!(matches!(
            exchange_raw(
                &mut io,
                &command::oled_stop_direct_write(),
                Duration::from_millis(20),
                false,
                &mut ExchangeStats::default()
            ),
            Err(Error::SteelSeriesRunning(_))
        ));
        assert!(matches!(
            io.set_feature(&command::oled_direct_write(&Frame::blank())),
            Err(Error::SteelSeriesRunning(_))
        ));
        assert!(io.sink.reports.is_empty());
        GG_RUNNING.set(false);

        io.write_probe = None;
        assert!(matches!(
            io.write_output(&command::rgb_clear()),
            Err(Error::Refused(_))
        ));
        assert!(io.sink.reports.is_empty());
        io.write_output(&command::fw_version()).unwrap();
        assert_eq!(io.sink.reports.len(), 1);
    }
}
