//! The transport seam: real HID or a mock.

use std::time::{Duration, Instant};

use mdapex_proto::command::{FEATURE_LEN, Feature, OUTPUT_LEN, Output};

use crate::guard::ProcessProbe;
use crate::write::FlashPermit;
use crate::{Error, Result};

pub(crate) mod sealed {
    use super::*;

    /// Only this crate's transports exist. The generic HID session has no flash capabilities.
    pub trait Sealed {
        fn unit_id(&self) -> Option<&str> {
            None
        }

        fn close_flash(&mut self) {}

        fn requires_identity_baseline(&self) -> bool {
            true
        }

        fn require_verification_quiet(&mut self, _duration: Duration) -> Result<()> {
            Err(Error::Refused(
                "flash requires the exclusive transport".into(),
            ))
        }

        fn require_flash_quiet(&mut self, _duration: Duration) -> Result<()> {
            Err(Error::Refused(
                "flash requires the exclusive transport".into(),
            ))
        }

        fn exchange_flash(
            &mut self,
            _permit: &FlashPermit,
            _request: &Output,
            _timeout: Option<Duration>,
        ) -> Result<Output> {
            Err(Error::Refused(
                "flash requires the exclusive transport".into(),
            ))
        }

        fn set_flash_feature(&mut self, _permit: &FlashPermit, _report: &Feature) -> Result<()> {
            Err(Error::Refused(
                "flash requires the exclusive transport".into(),
            ))
        }
    }
}

/// Moves reports to and from the keyboard's configuration interface. Payloads never include the
/// report ID; implementations add and remove it. Sealed: no other implementation can exist.
pub trait Transport: sealed::Sealed {
    /// Send an output report and return the matching reply. Stale input is recorded and skipped.
    fn exchange(&mut self, request: &Output) -> Result<Output> {
        self.exchange_checked(request, ExchangeOptions::default())
    }
    /// [`Transport::exchange`] with a caller-selected reply timeout. Same allow-list.
    fn exchange_slow(&mut self, request: &Output, timeout: Duration) -> Result<Output> {
        self.exchange_checked(
            request,
            ExchangeOptions {
                timeout: Some(timeout),
                ..Default::default()
            },
        )
    }
    /// Send a feature report (SET_REPORT, feature).
    fn set_feature(&mut self, report: &Feature) -> Result<()> {
        self.set_feature_checked(report, None)
    }
    /// Fetch a feature report (GET_REPORT, feature).
    fn get_feature(&mut self) -> Result<Feature>;
    #[doc(hidden)]
    fn exchange_checked(&mut self, request: &Output, options: ExchangeOptions) -> Result<Output>;
    #[doc(hidden)]
    fn set_feature_checked(&mut self, report: &Feature, probe: Option<ProcessProbe>) -> Result<()>;
    /// Raw input observed during the most recent exchange.
    fn last_exchange(&self) -> &ExchangeStats;
}

/// Internal exchange parameters shared by the HID and mock transports.
#[doc(hidden)]
#[derive(Default)]
pub struct ExchangeOptions {
    pub(crate) timeout: Option<Duration>,
    /// The mock's injected probe. Hardware binds the OS probe to the acquired write lock.
    pub(crate) probe: Option<ProcessProbe>,
    pub(crate) observe_trailing: bool,
}

/// Payload of an input report as `read` returned it. Windows puts the report ID (0) in front of
/// unnumbered reports; hidapi's Windows backends strip it when it is 0, giving 64 bytes. A 65-byte
/// read with a leading 0 is the same report with the ID still attached. Every command byte this
/// project sends is non-zero, so a leading 0 can only be the ID.
pub fn input_payload(buf: &[u8], n: usize) -> Result<Output> {
    let data = match n {
        OUTPUT_LEN => &buf[..OUTPUT_LEN],
        m if m == OUTPUT_LEN + 1 && buf[0] == 0 => &buf[1..=OUTPUT_LEN],
        _ => {
            return Err(Error::ReportSize {
                expected: OUTPUT_LEN,
                got: n,
            });
        }
    };
    let mut out = [0u8; OUTPUT_LEN];
    out.copy_from_slice(data);
    Ok(out)
}

/// Payload of a feature report as `get_feature_report` returned it: the buffer still starts with
/// the report ID (0) and the count includes it, so the data is `buf[1..645]`.
pub fn feature_payload(buf: &[u8], n: usize) -> Result<Feature> {
    if n != FEATURE_LEN + 1 || buf[0] != 0 {
        return Err(Error::ReportSize {
            expected: FEATURE_LEN + 1,
            got: n,
        });
    }
    let mut out = [0u8; FEATURE_LEN];
    out.copy_from_slice(&buf[1..=FEATURE_LEN]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_observation_does_not_finish_early_on_empty_reads() {
        struct NoInput;
        impl RawIo for NoInput {
            fn write_output(&mut self, _: &Output) -> Result<()> {
                panic!("the quiet observation may only read input");
            }
            fn read_input(&mut self, _: &mut [u8; OUTPUT_LEN + 1], _: i32) -> Result<usize> {
                Ok(0)
            }
        }
        let quiet = Duration::from_millis(5);
        let started = Instant::now();
        require_quiet_raw(&mut NoInput, quiet).unwrap();
        assert!(started.elapsed() >= quiet);
    }

    #[test]
    fn input_with_and_without_report_id() {
        let mut stripped = [0u8; 65];
        stripped[0] = 0x90;
        assert_eq!(input_payload(&stripped, 64).unwrap()[0], 0x90);
        let mut with_id = [0u8; 65];
        with_id[1] = 0x90;
        assert_eq!(input_payload(&with_id, 65).unwrap()[0], 0x90);
        assert!(input_payload(&stripped, 65).is_err());
        assert!(input_payload(&stripped, 10).is_err());
    }

    #[test]
    fn feature_keeps_report_id_in_front() {
        let mut buf = [0u8; 645];
        buf[1] = 0x83;
        assert_eq!(feature_payload(&buf, 645).unwrap()[0], 0x83);
        assert!(feature_payload(&buf, 644).is_err());
        buf[0] = 1;
        assert!(feature_payload(&buf, 645).is_err());
    }

    #[test]
    fn trailing_reads_use_a_short_budget_and_preserve_the_matching_reply() {
        struct Io(Vec<i32>);

        impl RawIo for Io {
            fn write_output(&mut self, _report: &Output) -> Result<()> {
                Ok(())
            }

            fn read_input(
                &mut self,
                buf: &mut [u8; OUTPUT_LEN + 1],
                timeout_ms: i32,
            ) -> Result<usize> {
                self.0.push(timeout_ms);
                match self.0.len() {
                    1 => Ok(0), // Pre-send drain.
                    2 => {
                        buf[0] = 0x41;
                        Ok(OUTPUT_LEN)
                    }
                    3 => {
                        buf[..3].copy_from_slice(&[0x1F, 0, 0x81]);
                        Ok(OUTPUT_LEN)
                    }
                    4 => Err(Error::Hid("trailing read failed".into())),
                    _ => panic!("unexpected read"),
                }
            }
        }

        let mut io = Io(Vec::new());
        let mut stats = ExchangeStats::default();
        let command = mdapex_proto::command::rgb_clear();
        let reply = exchange_raw(
            &mut io,
            &command,
            Duration::from_millis(500),
            true,
            &mut stats,
        )
        .unwrap();
        assert_eq!(reply, command);
        assert_eq!(stats.reply_len, OUTPUT_LEN);
        assert_eq!(stats.trailing.len(), 1);
        assert_eq!(stats.trailing[0][..3], [0x1F, 0, 0x81]);
        assert_eq!(
            stats.trailing_error.as_deref(),
            Some("HID error: trailing read failed")
        );
        assert_eq!(io.0.len(), 4);
        assert!(
            io.0[2..].iter().all(|ms| (1..=50).contains(ms)),
            "{:?}",
            io.0
        );
    }
}

/// Raw report I/O underneath [`Transport::exchange`]: what a HID handle offers.
pub(crate) trait RawIo {
    /// Send an output payload after the input queue has been drained.
    fn write_output(&mut self, report: &Output) -> Result<()>;
    /// Read one input report into `buf`; 0 bytes means nothing arrived within `timeout_ms`.
    fn read_input(&mut self, buf: &mut [u8; OUTPUT_LEN + 1], timeout_ms: i32) -> Result<usize>;
}

/// Most stale input reports discarded before a request; more means something else is talking to
/// the keyboard continuously.
pub(crate) const MAX_DRAIN: usize = 32;
/// Most replies to other commands tolerated while waiting for the matching one.
pub(crate) const MAX_STRAYS: usize = 4;
/// Additional time for optional receive diagnostics after a matching reply.
const TRAILING_TIMEOUT: Duration = Duration::from_millis(50);

/// What [`exchange_raw`] saw, for tracing.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExchangeStats {
    /// Raw input read before the request was sent, with report ID if the backend returned it.
    pub drained: Vec<Vec<u8>>,
    /// Raw input read while waiting for the matching reply.
    pub strays: Vec<Vec<u8>>,
    /// Raw input read after the matching reply, when requested, within the diagnostic budget.
    pub trailing: Vec<Vec<u8>>,
    /// Read error during trailing observation. The matching reply remains valid.
    pub trailing_error: Option<String>,
    /// Byte count the read of the matching reply returned (64 or 65, see [`input_payload`]).
    pub reply_len: usize,
    /// The input drain finished and execution reached the output boundary.
    pub(crate) output_attempted: bool,
}

fn too_many(command: u8, reports: &[Vec<u8>]) -> Error {
    let strays = reports
        .iter()
        .map(|r| input_payload(r, r.len()).map_or(0, |p| p[0]))
        .collect();
    Error::StrayReplies { command, strays }
}

fn matches_reply(request: &Output, reply: &Output) -> bool {
    // A status error can lack a sub-command echo. Pass it to the parser for reporting.
    reply[0] == request[0] && (request[..2] != [0x1F, 0x82] || reply[1] != 0 || reply[2] == 0x82)
}

/// Drain stale input, send `request`, and wait for the matching reply.
pub(crate) fn exchange_raw(
    io: &mut impl RawIo,
    request: &Output,
    timeout: Duration,
    observe_trailing: bool,
    stats: &mut ExchangeStats,
) -> Result<Output> {
    exchange_raw_with(
        io,
        request,
        timeout,
        ReplyPolicy::Ordinary { observe_trailing },
        stats,
        RawIo::write_output,
    )
}

pub(crate) enum ReplyPolicy {
    Ordinary { observe_trailing: bool },
    Flash,
}

/// Fail on unsolicited traffic, including input queued before the observation started.
pub(crate) fn require_quiet_raw(io: &mut impl RawIo, duration: Duration) -> Result<()> {
    if let Some(bytes) = quiet_input(io, duration)? {
        return Err(Error::FlashInput {
            command: None,
            received: input_payload(&bytes, bytes.len())
                .ok()
                .map(|report| report[0]),
            before_send: true,
        });
    }
    Ok(())
}

pub(crate) fn require_verification_quiet_raw(
    io: &mut impl RawIo,
    duration: Duration,
) -> Result<()> {
    match quiet_input(io, duration)? {
        Some(bytes) => Err(Error::UnexpectedFlashPacket(bytes)),
        None => Ok(()),
    }
}

fn quiet_input(io: &mut impl RawIo, duration: Duration) -> Result<Option<Vec<u8>>> {
    let mut buf = [0u8; OUTPUT_LEN + 1];
    let deadline = Instant::now() + duration;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout_ms = if duration.is_zero() {
            0
        } else {
            remaining.as_millis().max(1) as i32
        };
        let n = io.read_input(&mut buf, timeout_ms)?;
        if n != 0 {
            return Ok(Some(buf[..n.min(buf.len())].to_vec()));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
    }
}

/// Check again after the process probe, which can take longer than the initial input drain.
pub(crate) fn reject_pending_flash_input(io: &mut impl RawIo, command: u8) -> Result<()> {
    let mut buf = [0u8; OUTPUT_LEN + 1];
    let n = io
        .read_input(&mut buf, 0)
        .map_err(|cause| Error::FlashInputCheck {
            command,
            cause: Box::new(cause),
        })?;
    if n == 0 {
        return Ok(());
    }
    Err(Error::FlashInput {
        command: Some(command),
        received: input_payload(&buf, n).ok().map(|report| report[0]),
        before_send: true,
    })
}

pub(crate) fn exchange_raw_with<I: RawIo>(
    io: &mut I,
    request: &Output,
    timeout: Duration,
    policy: ReplyPolicy,
    stats: &mut ExchangeStats,
    write_output: impl FnOnce(&mut I, &Output) -> Result<()>,
) -> Result<Output> {
    let command = request[0];
    let mut buf = [0u8; OUTPUT_LEN + 1];
    *stats = ExchangeStats::default();
    loop {
        let n = io.read_input(&mut buf, 0)?;
        if n == 0 {
            break;
        }
        stats.drained.push(buf[..n.min(buf.len())].to_vec());
        if matches!(policy, ReplyPolicy::Flash) {
            return Err(Error::FlashInput {
                command: Some(command),
                received: input_payload(&buf, n).ok().map(|report| report[0]),
                before_send: true,
            });
        }
        if stats.drained.len() > MAX_DRAIN {
            return Err(too_many(command, &stats.drained));
        }
    }
    stats.output_attempted = true;
    write_output(io, request)?;
    let deadline = Instant::now() + timeout;
    let reply = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Error::Timeout { command });
        }
        let n = io.read_input(&mut buf, left.as_millis().max(1) as i32)?;
        if n == 0 {
            continue;
        }
        match input_payload(&buf, n) {
            Ok(reply) if matches_reply(request, &reply) => {
                stats.reply_len = n;
                break reply;
            }
            result => {
                stats.strays.push(buf[..n.min(buf.len())].to_vec());
                if matches!(policy, ReplyPolicy::Flash) {
                    return Err(Error::FlashInput {
                        command: Some(command),
                        received: result.ok().map(|report| report[0]),
                        before_send: false,
                    });
                }
                result?;
            }
        }
        if stats.strays.len() > MAX_STRAYS {
            return Err(too_many(command, &stats.strays));
        }
    };
    if matches!(
        policy,
        ReplyPolicy::Ordinary {
            observe_trailing: true
        }
    ) {
        let deadline = Instant::now() + TRAILING_TIMEOUT;
        while stats.trailing.len() < MAX_DRAIN {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match io.read_input(&mut buf, left.as_millis().max(1) as i32) {
                Ok(0) => break,
                Ok(n) => stats.trailing.push(buf[..n.min(buf.len())].to_vec()),
                Err(e) => {
                    stats.trailing_error = Some(e.to_string());
                    break;
                }
            }
        }
    }
    Ok(reply)
}
