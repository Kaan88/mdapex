//! The real transport: hidapi (pure-Rust Windows backend) on the configuration collection.

use std::time::Duration;

use hidapi::{HidApi, HidDevice};
use mdapex_proto::command::{self, FEATURE_LEN, Feature, OUTPUT_LEN, Output};
use mdapex_proto::{CONFIG_INTERFACE, CONFIG_USAGE, CONFIG_USAGE_PAGE, PID, PID_BOOTLOADER, VID};

use crate::transport::{ExchangeStats, RawIo, Transport, exchange_raw, feature_payload};
use crate::{Error, Result};

/// Reply timeout for the read-only commands (GG's HIDCONFIG uses 10 ms). The erase would need
/// [`Transport::exchange_slow`] with 5 s, but the allow-list here refuses it.
pub const REPLY_TIMEOUT: Duration = Duration::from_millis(500);

/// The keyboard's configuration interface (usage page 0xFFC0, usage 1, USB interface 1).
///
/// Every report is checked against [`command::validate_output`] / [`command::validate_feature`]
/// before it reaches hidapi: only the allow-listed reports can be sent through this type.
pub struct HidTransport {
    device: HidDevice,
    /// Print every report to stderr (set `MDAPEX_TRACE=1`).
    trace: bool,
    last: ExchangeStats,
}

struct Io<'a>(&'a HidDevice);

impl RawIo for Io<'_> {
    fn write_output(&mut self, report: &[u8; OUTPUT_LEN + 1]) -> Result<()> {
        let n = self.0.write(report)?;
        // hidapi's Windows backend returns 0 when WriteFile completes synchronously: the report
        // went out. Anything else short is an error.
        if n != report.len() && n != 0 {
            return Err(Error::Hid(format!("wrote {n} of {} bytes", report.len())));
        }
        Ok(())
    }

    fn read_input(&mut self, buf: &mut [u8; OUTPUT_LEN + 1], timeout_ms: i32) -> Result<usize> {
        Ok(self.0.read_timeout(buf, timeout_ms)?)
    }
}

impl HidTransport {
    /// Find and open the configuration interface. Refuses if the bootloader is present, if the
    /// collection is not on interface 1, or if it is missing; never falls back to another
    /// interface.
    pub(crate) fn open() -> Result<HidTransport> {
        let api = HidApi::new()?;
        if api
            .device_list()
            .any(|d| d.vendor_id() == VID && d.product_id() == PID_BOOTLOADER)
        {
            return Err(Error::Bootloader);
        }
        let ours: Vec<_> = api
            .device_list()
            .filter(|d| d.vendor_id() == VID && d.product_id() == PID)
            .collect();
        let Some(info) = ours
            .iter()
            .find(|d| d.usage_page() == CONFIG_USAGE_PAGE && d.usage() == CONFIG_USAGE)
        else {
            let seen = ours
                .iter()
                .map(|d| {
                    format!(
                        "if {} page {:04x} usage {:04x}",
                        d.interface_number(),
                        d.usage_page(),
                        d.usage()
                    )
                })
                .collect();
            return Err(Error::NotFound { seen });
        };
        if info.interface_number() != CONFIG_INTERFACE {
            return Err(Error::WrongInterface {
                found: info.interface_number(),
            });
        }
        let device = api.open_path(info.path())?;
        let trace = std::env::var_os("MDAPEX_TRACE").is_some_and(|v| v != "0");
        Ok(HidTransport {
            device,
            trace,
            last: ExchangeStats::default(),
        })
    }

    /// What the last [`Transport::exchange`] discarded and how long the reply read was.
    pub fn last_exchange(&self) -> &ExchangeStats {
        &self.last
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl crate::transport::sealed::Sealed for HidTransport {}

impl Transport for HidTransport {
    fn exchange(&mut self, request: &Output) -> Result<Output> {
        self.exchange_slow(request, REPLY_TIMEOUT)
    }

    fn exchange_slow(&mut self, request: &Output, timeout: Duration) -> Result<Output> {
        command::validate_output(request).map_err(Error::Refused)?;
        let r = exchange_raw(&mut Io(&self.device), request, timeout, &mut self.last);
        if self.trace {
            eprintln!("out {}  {:?}", hex(&request[..8]), self.last);
            if let Ok(reply) = &r {
                eprintln!(" in {}", hex(&reply[..16]));
            }
        }
        r
    }

    fn set_feature(&mut self, report: &Feature) -> Result<()> {
        command::validate_feature(report).map_err(Error::Refused)?;
        let mut buf = [0u8; FEATURE_LEN + 1];
        buf[1..].copy_from_slice(report);
        if self.trace {
            eprintln!("set {}", hex(&report[..12]));
        }
        Ok(self.device.send_feature_report(&buf)?)
    }

    fn get_feature(&mut self) -> Result<Feature> {
        let mut buf = [0u8; FEATURE_LEN + 1];
        let n = self.device.get_feature_report(&mut buf)?;
        if self.trace {
            eprintln!("get n={n} {}", hex(&buf[..12]));
        }
        feature_payload(&buf, n)
    }
}
