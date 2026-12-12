//! The validation and framing boundary shared by real HID and tests with a recording sink.

use mdapex_proto::command::{self, FEATURE_LEN, Feature, OUTPUT_LEN, Output};

use crate::guard::{self, ProcessProbe};
use crate::transport::RawIo;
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
        let mut report = [0; FEATURE_LEN + 1];
        report[1..].copy_from_slice(payload);
        self.check_write(payload[0])?;
        self.sink.write_feature(&report)
    }
}

impl<I: HidSink> RawIo for CheckedHid<I> {
    fn write_output(&mut self, payload: &Output) -> Result<()> {
        command::validate_output(payload).map_err(Error::Refused)?;
        let mut report = [0; OUTPUT_LEN + 1];
        report[1..].copy_from_slice(payload);
        self.check_write(payload[0])?;
        self.sink.write_output(&report)
    }

    fn read_input(&mut self, buf: &mut [u8; OUTPUT_LEN + 1], timeout_ms: i32) -> Result<usize> {
        self.sink.read_input(buf, timeout_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{ExchangeStats, exchange_raw};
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
    }

    thread_local! {
        static GG_RUNNING: Cell<bool> = const { Cell::new(false) };
    }

    impl HidSink for Recorder {
        fn write_output(&mut self, report: &[u8; OUTPUT_LEN + 1]) -> Result<()> {
            self.reports.push(report.to_vec());
            Ok(())
        }

        fn write_feature(&mut self, report: &[u8; FEATURE_LEN + 1]) -> Result<()> {
            self.reports.push(report.to_vec());
            Ok(())
        }

        fn read_input(
            &mut self,
            _buf: &mut [u8; OUTPUT_LEN + 1],
            _timeout_ms: i32,
        ) -> Result<usize> {
            if self.start_gg_on_read {
                GG_RUNNING.set(true);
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
