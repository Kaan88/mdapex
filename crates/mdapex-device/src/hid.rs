//! The real transport: hidapi (pure-Rust Windows backend) on the configuration collection.

use std::time::Duration;

use hidapi::{HidApi, HidDevice};
use mdapex_proto::command::{FEATURE_LEN, Feature, OUTPUT_LEN, Output};
use mdapex_proto::{CONFIG_INTERFACE, CONFIG_USAGE, CONFIG_USAGE_PAGE, PID, PID_BOOTLOADER, VID};

use crate::checked_hid::{CheckedHid, HidSink};
use crate::guard;
use crate::transport::{
    ExchangeOptions, ExchangeStats, Transport, exchange_raw, feature_payload, require_quiet_raw,
};
use crate::write::FlashPermit;
use crate::write_lock::WriteLock;
use crate::{Error, Result};

/// Reply timeout for ordinary output commands. Flash erase has its own longer timeout.
pub const REPLY_TIMEOUT: Duration = Duration::from_millis(500);

/// The keyboard's configuration interface (usage page 0xFFC0, usage 1, USB interface 1).
///
/// The checked adapter validates and frames every report before it reaches hidapi.
pub struct HidTransport {
    io: CheckedHid<HidDevice>,
    /// Print every report to stderr (set `MDAPEX_TRACE=1`).
    trace: bool,
    last: ExchangeStats,
    _session_lock: WriteLock,
}

impl HidSink for HidDevice {
    fn write_output(&mut self, report: &[u8; OUTPUT_LEN + 1]) -> Result<()> {
        // The native backend uses synchronous HidD_SetOutputReport (control SET_REPORT).
        // Its separate WriteFile path can return with overlapped output still pending.
        Ok(self.send_output_report(report)?)
    }

    fn write_feature(&mut self, report: &[u8; FEATURE_LEN + 1]) -> Result<()> {
        Ok(self.send_feature_report(report)?)
    }

    fn read_input(&mut self, buf: &mut [u8; OUTPUT_LEN + 1], timeout_ms: i32) -> Result<usize> {
        Ok(self.read_timeout(buf, timeout_ms)?)
    }
}

impl HidTransport {
    /// Find and open the unique configuration collection on interface 1. Refuses if the
    /// bootloader is present or if the configuration collection is ambiguous or missing.
    pub(crate) fn open(session_lock: WriteLock, writable: bool) -> Result<HidTransport> {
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
        let mut config = ours
            .iter()
            .filter(|d| d.usage_page() == CONFIG_USAGE_PAGE && d.usage() == CONFIG_USAGE);
        let Some(info) = config.next() else {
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
        if config.next().is_some() {
            return Err(Error::MultipleKeyboards);
        }
        if info.interface_number() != CONFIG_INTERFACE {
            return Err(Error::WrongInterface {
                found: info.interface_number(),
            });
        }
        // hidapi's windows-native backend always opens with FILE_SHARE_READ | FILE_SHARE_WRITE
        // and has no exclusive-open option. The session lock coordinates mdapex clients.
        let device = api.open_path(info.path())?;
        let trace = std::env::var_os("MDAPEX_TRACE").is_some_and(|v| v != "0");
        Ok(HidTransport {
            io: CheckedHid {
                sink: device,
                // The real adapter uses the OS process probe. Test-injected probes only drive mocks.
                write_probe: writable
                    .then_some(guard::any_steelseries_processes as guard::ProcessProbe),
            },
            trace,
            last: ExchangeStats::default(),
            _session_lock: session_lock,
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

impl crate::transport::sealed::Sealed for HidTransport {
    fn require_flash_quiet(&mut self, duration: Duration) -> Result<()> {
        require_quiet_raw(&mut self.io, duration)
    }

    fn exchange_flash(
        &mut self,
        permit: &FlashPermit,
        request: &Output,
        timeout: Option<Duration>,
    ) -> Result<Output> {
        self.io.exchange_flash(
            permit,
            request,
            timeout.unwrap_or(REPLY_TIMEOUT),
            &mut self.last,
        )
    }

    fn set_flash_feature(&mut self, permit: &FlashPermit, report: &Feature) -> Result<()> {
        self.last = ExchangeStats::default();
        self.io.set_flash_feature(permit, report)
    }
}

impl Transport for HidTransport {
    fn exchange_checked(&mut self, request: &Output, options: ExchangeOptions) -> Result<Output> {
        let r = exchange_raw(
            &mut self.io,
            request,
            options.timeout.unwrap_or(REPLY_TIMEOUT),
            options.observe_trailing,
            &mut self.last,
        );
        if self.trace {
            eprintln!("out {}  {:?}", hex(&request[..8]), self.last);
            if let Ok(reply) = &r {
                eprintln!(" in {}", hex(&reply[..16]));
            }
        }
        r
    }

    fn set_feature_checked(
        &mut self,
        report: &Feature,
        _probe: Option<guard::ProcessProbe>,
    ) -> Result<()> {
        self.last = ExchangeStats::default();
        if self.trace {
            eprintln!("set {}", hex(&report[..12]));
        }
        self.io.set_feature(report)
    }

    fn get_feature(&mut self) -> Result<Feature> {
        let mut buf = [0u8; FEATURE_LEN + 1];
        let n = self.io.sink.get_feature_report(&mut buf)?;
        if self.trace {
            eprintln!("get n={n} {}", hex(&buf[..12]));
        }
        feature_payload(&buf, n)
    }

    fn last_exchange(&self) -> &ExchangeStats {
        &self.last
    }
}
