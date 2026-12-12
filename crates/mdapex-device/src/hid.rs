//! The verified hidapi path for generic reads and volatile commands.

use std::time::Duration;

use hidapi::{DeviceInfo, HidApi, HidDevice};
use mdapex_proto::command::{FEATURE_LEN, Feature, Output};
use mdapex_proto::{CONFIG_INTERFACE, CONFIG_USAGE, CONFIG_USAGE_PAGE, PID, PID_BOOTLOADER, VID};

use crate::checked_hid::CheckedHid;
use crate::guard;
use crate::legacy_hid::{LegacyHid, LegacyReports};
use crate::transport::{ExchangeOptions, ExchangeStats, Transport, exchange_raw, feature_payload};
use crate::write_lock::WriteLock;
use crate::{Error, Result};

pub const REPLY_TIMEOUT: Duration = Duration::from_millis(500);

/// A shared configuration handle for reads and volatile commands.
pub struct HidTransport {
    io: CheckedHid<LegacyHid<HidDevice>>,
    trace: bool,
    last: ExchangeStats,
    unit_id: String,
    _session_lock: WriteLock,
}

impl LegacyReports for HidDevice {
    fn write(&self, report: &[u8]) -> Result<usize> {
        Ok(HidDevice::write(self, report)?)
    }

    fn set_feature(&self, report: &[u8]) -> Result<()> {
        Ok(self.send_feature_report(report)?)
    }

    fn get_feature(&self, report: &mut [u8]) -> Result<usize> {
        Ok(self.get_feature_report(report)?)
    }

    fn read(&self, report: &mut [u8], timeout_ms: i32) -> Result<usize> {
        Ok(self.read_timeout(report, timeout_ms)?)
    }
}

impl HidTransport {
    pub(crate) fn open(session_lock: WriteLock, writable: bool) -> Result<Self> {
        with_config_interface(|api, info| {
            let device = api.open_path(info.path())?;
            Ok(Self {
                io: CheckedHid {
                    sink: LegacyHid::new(device),
                    write_probe: writable
                        .then_some(guard::any_steelseries_processes as guard::ProcessProbe),
                },
                trace: std::env::var_os("MDAPEX_TRACE").is_some_and(|v| v != "0"),
                last: ExchangeStats::default(),
                unit_id: unit_identifier(info)?,
                _session_lock: session_lock,
            })
        })
    }

    pub fn last_exchange(&self) -> &ExchangeStats {
        &self.last
    }
}

/// Select the unique supported configuration interface. Only the caller opens a report handle.
pub(crate) fn with_config_interface<T>(
    open: impl FnOnce(&HidApi, &DeviceInfo) -> Result<T>,
) -> Result<T> {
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
    open(&api, info)
}

pub(crate) fn unit_identifier(info: &DeviceInfo) -> Result<String> {
    if let Some(serial) = info
        .serial_number()
        .filter(|serial| !serial.trim().is_empty() && !serial.chars().any(char::is_control))
    {
        return Ok(format!("serial:{}", serial.trim()));
    }
    let path = info
        .path()
        .to_str()
        .map_err(|_| Error::Hid("configuration path is not valid UTF-8".into()))?;
    Ok(format!("path:{}", path.to_ascii_lowercase()))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl crate::transport::sealed::Sealed for HidTransport {
    fn unit_id(&self) -> Option<&str> {
        Some(&self.unit_id)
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
        let n = self.io.sink.get_feature(&mut buf)?;
        if self.trace {
            eprintln!("get n={n} {}", hex(&buf[..12]));
        }
        feature_payload(&buf, n)
    }

    fn last_exchange(&self) -> &ExchangeStats {
        &self.last
    }
}
