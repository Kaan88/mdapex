//! The transport seam: real HID or a mock.

use mdapex_proto::command::{FEATURE_LEN, Feature, OUTPUT_LEN, Output};

use crate::{Error, Result};

pub(crate) mod sealed {
    /// Only this crate's transports ([`crate::HidTransport`], [`crate::MockTransport`]) exist.
    pub trait Sealed {}
}

/// Moves reports to and from the keyboard's configuration interface. Payloads never include the
/// report ID; implementations add and remove it. Sealed: no other implementation can exist.
pub trait Transport: sealed::Sealed {
    /// Send an output report and return the input report that answers it (the one whose first
    /// byte echoes `request[0]`). Stale input queued before the request is discarded.
    fn exchange(&mut self, request: &Output) -> Result<Output>;
    /// [`Transport::exchange`] with a longer reply timeout, for the flash erase (seconds, not
    /// milliseconds). Same checks as `exchange`.
    fn exchange_slow(&mut self, request: &Output, timeout: std::time::Duration) -> Result<Output>;
    /// Send a feature report (SET_REPORT, feature).
    fn set_feature(&mut self, report: &Feature) -> Result<()>;
    /// Fetch a feature report (GET_REPORT, feature).
    fn get_feature(&mut self) -> Result<Feature>;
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
}

/// Raw report I/O underneath [`Transport::exchange`]: what a HID handle offers.
pub(crate) trait RawIo {
    /// Write one output report: 65 bytes, report ID 0 first.
    fn write_output(&mut self, report: &[u8; OUTPUT_LEN + 1]) -> Result<()>;
    /// Read one input report into `buf`; 0 bytes means nothing arrived within `timeout_ms`.
    fn read_input(&mut self, buf: &mut [u8; OUTPUT_LEN + 1], timeout_ms: i32) -> Result<usize>;
}

/// Most stale input reports discarded before a request; more means something else is talking to
/// the keyboard continuously.
pub(crate) const MAX_DRAIN: usize = 32;
/// Most replies to other commands tolerated while waiting for the matching one.
pub(crate) const MAX_STRAYS: usize = 4;

/// What [`exchange_raw`] saw, for tracing.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExchangeStats {
    /// Stale reports discarded before the request was sent (first byte of each).
    pub drained: Vec<u8>,
    /// Replies to other commands discarded after it (first byte of each).
    pub strays: Vec<u8>,
    /// Byte count the read of the matching reply returned (64 or 65, see [`input_payload`]).
    pub reply_len: usize,
}

/// Drain stale input, send `request`, return the reply that echoes `request[0]`.
pub(crate) fn exchange_raw(
    io: &mut impl RawIo,
    request: &Output,
    timeout: std::time::Duration,
    stats: &mut ExchangeStats,
) -> Result<Output> {
    let command = request[0];
    let mut buf = [0u8; OUTPUT_LEN + 1];
    *stats = ExchangeStats::default();
    loop {
        let n = io.read_input(&mut buf, 0)?;
        if n == 0 {
            break;
        }
        stats
            .drained
            .push(input_payload(&buf, n).map(|p| p[0]).unwrap_or(0));
        if stats.drained.len() > MAX_DRAIN {
            return Err(Error::StrayReplies {
                command,
                strays: stats.drained.clone(),
            });
        }
    }
    let mut report = [0u8; OUTPUT_LEN + 1];
    report[1..].copy_from_slice(request);
    io.write_output(&report)?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(Error::Timeout { command });
        }
        let n = io.read_input(&mut buf, left.as_millis().max(1) as i32)?;
        if n == 0 {
            continue;
        }
        let reply = input_payload(&buf, n)?;
        if reply[0] == command {
            stats.reply_len = n;
            return Ok(reply);
        }
        stats.strays.push(reply[0]);
        if stats.strays.len() > MAX_STRAYS {
            return Err(Error::StrayReplies {
                command,
                strays: stats.strays.clone(),
            });
        }
    }
}
