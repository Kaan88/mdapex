//! Deadline and report-size policy for the exclusive HID sink.

use std::io;
use std::time::Duration;

use mdapex_proto::command::{FEATURE_LEN, OUTPUT_LEN};

use crate::checked_hid::HidSink;
use crate::{Error, Result};

pub(crate) const TRANSFER_TIMEOUT: Duration = Duration::from_secs(1);

pub(crate) enum Report<'a> {
    Output(&'a [u8; OUTPUT_LEN + 1]),
    Input(&'a mut [u8; OUTPUT_LEN + 1]),
    FeatureSet(&'a [u8; FEATURE_LEN + 1]),
    FeatureGet(&'a mut [u8; FEATURE_LEN + 1]),
}

impl Report<'_> {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Output(_) => "output WriteFile",
            Self::Input(_) => "input ReadFile",
            Self::FeatureSet(_) => "feature SET",
            Self::FeatureGet(_) => "feature GET",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Transfer {
    Complete(usize),
    CanceledAtDeadline,
}

pub(crate) trait BoundedReports {
    fn transfer(&mut self, report: Report<'_>, timeout: Duration) -> Result<Transfer>;
}

pub(crate) enum Wait {
    Complete(usize),
    Deadline,
    Failed(io::Error),
}

/// The concrete operation keeps its buffers live until join or successful completion.
pub(crate) trait Pending {
    fn wait(&mut self, timeout: Duration) -> Wait;
    fn cancel(&mut self) -> io::Result<()>;
    fn join(&mut self) -> io::Result<usize>;
}

pub(crate) fn finish_pending(
    io: &mut impl Pending,
    name: &'static str,
    timeout: Duration,
    canceled: impl Fn(&io::Error) -> bool,
) -> Result<Transfer> {
    let wait = io.wait(timeout);
    if let Wait::Complete(n) = wait {
        return Ok(Transfer::Complete(n));
    }

    // CancelIoEx is a request. The I/O owns the buffer until the completion is observed,
    // even when cancellation returns "not found" because it already completed.
    let cancel = io.cancel();
    let completion = io.join();
    if let Wait::Failed(error) = wait {
        return Err(Error::Hid(format!(
            "{name} wait failed ({error}). Cancellation {cancel:?}. Completion {completion:?}"
        )));
    }
    if cancel.is_ok() && completion.as_ref().is_err_and(canceled) {
        return Ok(Transfer::CanceledAtDeadline);
    }
    Err(Error::HidDeadline {
        operation: name,
        completed_bytes: completion.as_ref().ok().copied(),
        completion: match completion {
            Ok(n) => format!("completed after the deadline with {n} bytes"),
            Err(error) => format!("cancellation {cancel:?}, completion {error}"),
        },
    })
}

pub(crate) struct FlashSink<D>(Option<D>);

impl<D: BoundedReports> FlashSink<D> {
    pub(crate) fn new(device: D) -> Self {
        Self(Some(device))
    }

    pub(crate) fn close(&mut self) {
        self.0.take();
    }

    fn transfer(&mut self, report: Report<'_>, timeout: Duration) -> Result<Transfer> {
        self.0
            .as_mut()
            .ok_or(Error::HidSessionClosed)?
            .transfer(report, timeout)
    }

    fn require_complete(&mut self, report: Report<'_>) -> Result<usize> {
        let operation = report.name();
        match self.transfer(report, TRANSFER_TIMEOUT)? {
            Transfer::Complete(n) => Ok(n),
            Transfer::CanceledAtDeadline => Err(Error::HidDeadline {
                operation,
                completion: "cancellation completed".into(),
                completed_bytes: None,
            }),
        }
    }

    pub(crate) fn get_feature(&mut self, report: &mut [u8; FEATURE_LEN + 1]) -> Result<usize> {
        // The unnumbered feature IOCTL counts the payload. The buffer retains ID 00.
        fixed_size(
            self.require_complete(Report::FeatureGet(report))?,
            FEATURE_LEN,
        )?;
        if report[0] != 0 {
            return Err(Error::Hid(format!(
                "feature GET returned report ID 0x{:02X}, expected 0x00",
                report[0]
            )));
        }
        Ok(report.len())
    }
}

impl<D: BoundedReports> HidSink for FlashSink<D> {
    fn write_output(&mut self, report: &[u8; OUTPUT_LEN + 1]) -> Result<()> {
        fixed_size(
            self.require_complete(Report::Output(report))?,
            OUTPUT_LEN + 1,
        )
    }

    fn write_feature(&mut self, report: &[u8; FEATURE_LEN + 1]) -> Result<()> {
        // On the Apex, IOCTL_HID_SET_FEATURE reports the payload count even without an output buffer.
        fixed_size(
            self.require_complete(Report::FeatureSet(report))?,
            FEATURE_LEN,
        )
    }

    fn read_input(&mut self, buf: &mut [u8; OUTPUT_LEN + 1], timeout_ms: i32) -> Result<usize> {
        let timeout = Duration::from_millis(timeout_ms.max(0) as u64);
        let transfer = self
            .transfer(Report::Input(buf), timeout)
            .map_err(|error| match error {
                Error::HidDeadline {
                    operation,
                    completion,
                    completed_bytes: Some(n),
                } if n > 0 => Error::HidDeadline {
                    operation,
                    completion: format!(
                        "{completion}. Interrupt input [{:02X?}]",
                        &buf[..n.min(buf.len())]
                    ),
                    completed_bytes: Some(n),
                },
                error => error,
            })?;
        match transfer {
            // Empty polls and expired reply waits have no pending buffers after cancellation.
            Transfer::CanceledAtDeadline => Ok(0),
            Transfer::Complete(n) => {
                if n != OUTPUT_LEN + 1 || buf[0] != 0 {
                    return Err(Error::UnexpectedFlashPacket(
                        buf[..n.min(buf.len())].to_vec(),
                    ));
                }
                Ok(n)
            }
        }
    }
}

pub(crate) fn fixed_size(got: usize, expected: usize) -> Result<()> {
    if got != expected {
        return Err(Error::ReportSize { expected, got });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct PendingMock(Vec<&'static str>, Option<usize>, bool);

    impl Pending for PendingMock {
        fn wait(&mut self, timeout: Duration) -> Wait {
            assert_eq!(timeout, TRANSFER_TIMEOUT);
            self.0.push("wait");
            if self.2 {
                Wait::Failed(io::Error::other("wait failed"))
            } else {
                Wait::Deadline
            }
        }

        fn cancel(&mut self) -> io::Result<()> {
            self.0.push("cancel");
            if self.1.is_some() {
                Err(io::Error::from_raw_os_error(1168))
            } else {
                Ok(())
            }
        }

        fn join(&mut self) -> io::Result<usize> {
            self.0.push("join");
            self.1.ok_or_else(|| io::Error::from_raw_os_error(995))
        }
    }

    #[test]
    fn timeout_observes_completion_even_if_io_won_the_cancel_race() {
        for (completed, wait_failed) in [(None, false), (Some(65), false), (None, true)] {
            let mut io = PendingMock(Vec::new(), completed, wait_failed);
            let result = finish_pending(&mut io, "output", TRANSFER_TIMEOUT, |e| {
                e.raw_os_error() == Some(995)
            });
            match (completed, wait_failed) {
                (_, true) => assert!(matches!(result, Err(Error::Hid(_)))),
                (Some(_), false) => {
                    assert!(matches!(result, Err(Error::HidDeadline { completion, .. })
                    if completion.contains("completed after the deadline")))
                }
                (None, false) => assert_eq!(result.unwrap(), Transfer::CanceledAtDeadline),
            }
            assert_eq!(io.0, ["wait", "cancel", "join"]);
        }
    }

    #[test]
    fn completion_within_deadline_leaves_no_pending_cleanup() {
        struct Completed;
        impl Pending for Completed {
            fn wait(&mut self, _: Duration) -> Wait {
                Wait::Complete(65)
            }
            fn cancel(&mut self) -> io::Result<()> {
                panic!("already completed")
            }
            fn join(&mut self) -> io::Result<usize> {
                panic!("already completed")
            }
        }
        assert_eq!(
            finish_pending(&mut Completed, "output", TRANSFER_TIMEOUT, |_| false).unwrap(),
            Transfer::Complete(65)
        );
    }

    #[test]
    fn interrupt_input_completed_during_cancellation_is_reported_in_hex() {
        struct LateInput;
        impl BoundedReports for LateInput {
            fn transfer(&mut self, report: Report<'_>, _: Duration) -> Result<Transfer> {
                let Report::Input(buf) = report else {
                    panic!("expected an input poll")
                };
                buf[..4].copy_from_slice(&[0, 0xB1, 0, 0xAB]);
                Err(Error::HidDeadline {
                    operation: "input ReadFile",
                    completion: "completed after the deadline".into(),
                    completed_bytes: Some(buf.len()),
                })
            }
        }
        let error = FlashSink::new(LateInput)
            .read_input(&mut [0; OUTPUT_LEN + 1], 0)
            .unwrap_err();
        assert!(
            matches!(error, Error::HidDeadline { completion, .. } if completion.contains("[00, B1, 00, AB"))
        );
    }

    struct Reports(Vec<(&'static str, Duration)>);

    impl BoundedReports for Reports {
        fn transfer(&mut self, report: Report<'_>, timeout: Duration) -> Result<Transfer> {
            self.0.push((report.name(), timeout));
            Ok(match report {
                Report::Output(bytes) => {
                    assert_eq!(bytes.len(), 65);
                    assert_eq!(bytes[..4], [0, 0x02, 1, 0x81]);
                    Transfer::Complete(bytes.len())
                }
                Report::FeatureSet(bytes) => {
                    assert_eq!(bytes.len(), 645);
                    assert_eq!(bytes[..3], [0, 0x03, 1]);
                    Transfer::Complete(644)
                }
                Report::FeatureGet(bytes) => {
                    assert_eq!(bytes.len(), 645);
                    assert_eq!(bytes[0], 0);
                    bytes[1] = 0x83;
                    Transfer::Complete(644)
                }
                Report::Input(bytes) => {
                    assert_eq!(bytes.len(), 65);
                    Transfer::CanceledAtDeadline
                }
            })
        }
    }

    #[test]
    fn exclusive_sink_uses_fixed_report_sizes_and_bounded_calls() {
        let mut sink = FlashSink::new(Reports(Vec::new()));
        let mut out = [0; 65];
        out[..4].copy_from_slice(&[0, 0x02, 1, 0x81]);
        sink.write_output(&out).unwrap();
        let mut set = [0; 645];
        set[..3].copy_from_slice(&[0, 0x03, 1]);
        sink.write_feature(&set).unwrap();
        let mut get = [0; 645];
        assert_eq!(sink.get_feature(&mut get).unwrap(), 645);
        assert_eq!(get[..2], [0, 0x83]);
        assert_eq!(sink.read_input(&mut [0; 65], 17).unwrap(), 0);
        assert_eq!(
            sink.0.as_ref().unwrap().0,
            [
                ("output WriteFile", TRANSFER_TIMEOUT),
                ("feature SET", TRANSFER_TIMEOUT),
                ("feature GET", TRANSFER_TIMEOUT),
                ("input ReadFile", Duration::from_millis(17)),
            ]
        );
        sink.close();
        assert!(matches!(
            sink.write_output(&out),
            Err(Error::HidSessionClosed)
        ));
    }
}
