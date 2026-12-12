//! Terminal handling for the generic hidapi WriteFile path.

use mdapex_proto::command::{FEATURE_LEN, OUTPUT_LEN};

use crate::checked_hid::HidSink;
use crate::{Error, Result};

pub(crate) trait LegacyReports {
    fn write(&self, report: &[u8]) -> Result<usize>;
    fn set_feature(&self, report: &[u8]) -> Result<()>;
    fn get_feature(&self, report: &mut [u8]) -> Result<usize>;
    fn read(&self, report: &mut [u8], timeout_ms: i32) -> Result<usize>;
}

pub(crate) struct LegacyHid<D>(Option<D>);

impl<D: LegacyReports> LegacyHid<D> {
    pub(crate) fn new(device: D) -> Self {
        Self(Some(device))
    }

    fn device(&self) -> Result<&D> {
        self.0.as_ref().ok_or(Error::HidSessionClosed)
    }

    pub(crate) fn get_feature(&self, report: &mut [u8; FEATURE_LEN + 1]) -> Result<usize> {
        self.device()?.get_feature(report)
    }
}

impl<D: LegacyReports> HidSink for LegacyHid<D> {
    fn write_output(&mut self, report: &[u8; OUTPUT_LEN + 1]) -> Result<()> {
        let result = self.device()?.write(report).and_then(|n| {
            // hidapi returns 0 when WriteFile completed synchronously.
            if n == 0 || n == report.len() {
                Ok(())
            } else {
                Err(Error::Hid(format!("wrote {n} of {} bytes", report.len())))
            }
        });
        if result.is_err() {
            // The Windows native backend owns the buffer and pending output. Drop the
            // handle immediately, invoking its cancellation and completion cleanup.
            self.0.take();
        }
        result
    }

    fn write_feature(&mut self, report: &[u8; FEATURE_LEN + 1]) -> Result<()> {
        self.device()?.set_feature(report)
    }

    fn read_input(&mut self, buf: &mut [u8; OUTPUT_LEN + 1], timeout_ms: i32) -> Result<usize> {
        self.device()?.read(buf, timeout_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Device<'a>(&'a Cell<usize>, &'a Cell<bool>, Option<usize>);

    impl Drop for Device<'_> {
        fn drop(&mut self) {
            self.1.set(true);
        }
    }

    impl LegacyReports for Device<'_> {
        fn write(&self, report: &[u8]) -> Result<usize> {
            assert_eq!(report.len(), 65);
            assert_eq!(&report[..2], &[0, 0x90]);
            self.0.set(self.0.get() + 1);
            self.2
                .ok_or_else(|| Error::Hid("simulated write timeout or I/O error".into()))
        }

        fn set_feature(&self, _: &[u8]) -> Result<()> {
            panic!("the failed handle must not send features")
        }

        fn get_feature(&self, _: &mut [u8]) -> Result<usize> {
            panic!("the failed handle must not issue feature GET")
        }

        fn read(&self, _: &mut [u8], _: i32) -> Result<usize> {
            panic!("the failed handle must not read")
        }
    }

    #[test]
    fn failed_or_short_output_drops_the_handle_and_disallows_all_later_io() {
        for reported in [None, Some(12)] {
            let writes = Cell::new(0);
            let dropped = Cell::new(false);
            let mut io = LegacyHid::new(Device(&writes, &dropped, reported));
            let mut output = [0; OUTPUT_LEN + 1];
            output[1] = 0x90;
            assert!(matches!(io.write_output(&output), Err(Error::Hid(_))));
            assert!(dropped.get());
            assert!(matches!(
                io.write_output(&output),
                Err(Error::HidSessionClosed)
            ));
            assert!(matches!(
                io.write_feature(&[0; FEATURE_LEN + 1]),
                Err(Error::HidSessionClosed)
            ));
            assert!(matches!(
                io.get_feature(&mut [0; FEATURE_LEN + 1]),
                Err(Error::HidSessionClosed)
            ));
            assert!(matches!(
                io.read_input(&mut [0; OUTPUT_LEN + 1], 0),
                Err(Error::HidSessionClosed)
            ));
            assert_eq!(writes.get(), 1);
        }
    }

    #[test]
    fn generic_hid_accepts_the_native_synchronous_and_pending_success_counts() {
        for reported in [0, OUTPUT_LEN + 1] {
            let writes = Cell::new(0);
            let dropped = Cell::new(false);
            let mut io = LegacyHid::new(Device(&writes, &dropped, Some(reported)));
            let mut output = [0; OUTPUT_LEN + 1];
            output[1] = 0x90;
            io.write_output(&output).unwrap();
            io.write_output(&output).unwrap();
            assert_eq!(writes.get(), 2);
            assert!(!dropped.get());
        }
    }
}
