//! Exclusive Windows configuration transport for flash sessions.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use mdapex_proto::command::{FEATURE_LEN, Feature, OUTPUT_LEN, Output};
use mdapex_proto::{CONFIG_USAGE, CONFIG_USAGE_PAGE};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData, HidD_GetPreparsedData, HidP_GetCaps,
};
use windows_sys::Win32::Foundation::{
    ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, ERROR_SHARING_VIOLATION,
    ERROR_TIMEOUT, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, DeviceIoControl, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};
use windows_sys::Win32::System::Threading::CreateEventW;

use crate::checked_hid::CheckedHid;
use crate::flash_io::{BoundedReports, FlashSink, Pending, Report, Transfer, Wait, finish_pending};
use crate::guard::{ProcessProbe, any_steelseries_processes};
use crate::hid::{REPLY_TIMEOUT, unit_identifier, with_config_interface};
use crate::transport::{
    ExchangeOptions, ExchangeStats, ReplyPolicy, Transport, exchange_raw_with, feature_payload,
    require_quiet_raw,
};
use crate::write::FlashPermit;
use crate::write_lock::WriteLock;
use crate::{Error, Result};

// Windows SDK hidclass.h: FILE_DEVICE_KEYBOARD, function 100, FILE_ANY_ACCESS.
// Feature SET uses METHOD_IN_DIRECT (1). Feature GET uses METHOD_OUT_DIRECT (2).
const IOCTL_HID_SET_FEATURE: u32 = (0x0B << 16) | (100 << 2) | 1;
const IOCTL_HID_GET_FEATURE: u32 = (0x0B << 16) | (100 << 2) | 2;

/// Report transport obtainable on hardware only by opening a flash session.
pub struct FlashHid {
    io: CheckedHid<FlashSink<Win32Reports>>,
    last: ExchangeStats,
    unit_id: String,
    session_lock: Option<WriteLock>,
}

impl FlashHid {
    pub(crate) fn open(lock: WriteLock) -> Result<Self> {
        with_config_interface(|_, info| {
            let path = info
                .path()
                .to_str()
                .map_err(|_| Error::Hid("configuration path is not valid UTF-8".into()))?;
            let device = Win32Reports::open(path)?;
            Ok(Self {
                io: CheckedHid {
                    sink: FlashSink::new(device),
                    write_probe: Some(any_steelseries_processes),
                },
                last: ExchangeStats::default(),
                unit_id: unit_identifier(info)?,
                session_lock: Some(lock),
            })
        })
    }
}

impl crate::transport::sealed::Sealed for FlashHid {
    fn unit_id(&self) -> Option<&str> {
        Some(&self.unit_id)
    }

    fn close_flash(&mut self) {
        self.io.sink.close();
        self.session_lock.take();
    }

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

impl Transport for FlashHid {
    fn exchange_checked(&mut self, request: &Output, options: ExchangeOptions) -> Result<Output> {
        exchange_raw_with(
            &mut self.io,
            request,
            options.timeout.unwrap_or(REPLY_TIMEOUT),
            ReplyPolicy::Flash,
            &mut self.last,
            CheckedHid::write_exclusive_output,
        )
    }

    fn set_feature_checked(
        &mut self,
        report: &Feature,
        _probe: Option<ProcessProbe>,
    ) -> Result<()> {
        self.last = ExchangeStats::default();
        self.io.set_feature(report)
    }

    fn get_feature(&mut self) -> Result<Feature> {
        let mut report = [0; FEATURE_LEN + 1];
        let n = self.io.sink.get_feature(&mut report)?;
        feature_payload(&report, n)
    }

    fn last_exchange(&self) -> &ExchangeStats {
        &self.last
    }
}

struct Win32Reports(OwnedHandle);

impl Win32Reports {
    fn open(path: &str) -> Result<Self> {
        let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
        // SAFETY: the path is NUL-terminated and all optional parameters are null.
        // A zero share mask is mandatory. There is no shared-access fallback.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(open_error(io::Error::last_os_error()));
        }
        // SAFETY: successful CreateFileW transferred an owned handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        validate_caps(&get_caps(&handle)?)?;
        Ok(Self(handle))
    }
}

fn open_error(error: io::Error) -> Error {
    if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) {
        Error::HidSharingViolation
    } else {
        Error::Hid(format!("exclusive configuration open failed ({error})"))
    }
}

fn get_caps(handle: &OwnedHandle) -> Result<HIDP_CAPS> {
    let mut data = 0;
    // SAFETY: the device handle is live and data is a valid initialized output pointer.
    if !unsafe { HidD_GetPreparsedData(handle.as_raw_handle(), &mut data) } {
        return Err(Error::Hid(format!(
            "HidD_GetPreparsedData failed ({})",
            io::Error::last_os_error()
        )));
    }
    let mut caps = HIDP_CAPS::default();
    // SAFETY: HID returned owned preparsed data. Query it once and free it before returning.
    let status = unsafe {
        let status = HidP_GetCaps(data, &mut caps);
        HidD_FreePreparsedData(data);
        status
    };
    if status != HIDP_STATUS_SUCCESS {
        return Err(Error::Hid(format!(
            "HidP_GetCaps failed (0x{:08X})",
            status as u32
        )));
    }
    Ok(caps)
}

fn validate_caps(caps: &HIDP_CAPS) -> Result<()> {
    if caps.UsagePage != CONFIG_USAGE_PAGE || caps.Usage != CONFIG_USAGE {
        return Err(Error::Hid(
            "exclusive handle does not identify the configuration collection".into(),
        ));
    }
    let actual = (
        caps.InputReportByteLength,
        caps.OutputReportByteLength,
        caps.FeatureReportByteLength,
    );
    let expected = (
        (OUTPUT_LEN + 1) as u16,
        (OUTPUT_LEN + 1) as u16,
        (FEATURE_LEN + 1) as u16,
    );
    if actual != expected {
        return Err(Error::Hid(format!(
            "configuration input/output/feature report lengths are {actual:?}, expected {expected:?}"
        )));
    }
    Ok(())
}

impl BoundedReports for Win32Reports {
    fn transfer(&mut self, report: Report<'_>, timeout: Duration) -> Result<Transfer> {
        let operation = report.name();
        let deadline = Instant::now() + timeout;
        // SAFETY: default security, a private manual-reset, initially unsignaled event.
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return Err(Error::Hid(format!(
                "{operation} could not create an event ({})",
                io::Error::last_os_error()
            )));
        }
        // SAFETY: successful CreateEventW transferred an owned handle.
        let event = unsafe { OwnedHandle::from_raw_handle(event) };
        let mut overlapped = OVERLAPPED {
            hEvent: event.as_raw_handle(),
            ..Default::default()
        };
        let native = &raw mut overlapped;
        let handle = self.0.as_raw_handle();

        // SAFETY: buffers and the fresh OVERLAPPED stay at their current addresses until
        // the completion has been observed. Only this session accesses the handle. The
        // feature IOCTL buffers follow the installed HidD_SetFeature/GetFeature ABI.
        let submitted = unsafe {
            match report {
                Report::Output(bytes) => WriteFile(
                    handle,
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    null_mut(),
                    native,
                ),
                Report::Input(bytes) => ReadFile(
                    handle,
                    bytes.as_mut_ptr(),
                    bytes.len() as u32,
                    null_mut(),
                    native,
                ),
                Report::FeatureSet(bytes) => DeviceIoControl(
                    handle,
                    IOCTL_HID_SET_FEATURE,
                    bytes.as_ptr().cast(),
                    bytes.len() as u32,
                    null_mut(),
                    0,
                    null_mut(),
                    native,
                ),
                Report::FeatureGet(bytes) => DeviceIoControl(
                    handle,
                    IOCTL_HID_GET_FEATURE,
                    null(),
                    0,
                    bytes.as_mut_ptr().cast(),
                    bytes.len() as u32,
                    null_mut(),
                    native,
                ),
            }
        };
        if submitted == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(Error::Hid(format!(
                    "{operation} submission failed ({error})"
                )));
            }
        }
        let mut pending = NativePending {
            handle: &self.0,
            overlapped: native,
            active: true,
        };
        let result = finish_pending(
            &mut pending,
            operation,
            deadline.saturating_duration_since(Instant::now()),
            |error| error.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32),
        );
        if let Ok(Transfer::Complete(n)) = result
            && !timeout.is_zero()
            && Instant::now() > deadline
        {
            return Err(Error::HidDeadline {
                operation,
                completion: format!("completed after the deadline with {n} bytes"),
            });
        }
        result
    }
}

/// A pending operation is joined before retaining access to its caller's buffer.
struct NativePending<'a> {
    handle: &'a OwnedHandle,
    overlapped: *mut OVERLAPPED,
    active: bool,
}

impl Pending for NativePending<'_> {
    fn wait(&mut self, timeout: Duration) -> Wait {
        let mut n = 0;
        let millis = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: the handle is live. The submitted operation and its event remain live.
        if unsafe {
            GetOverlappedResultEx(
                self.handle.as_raw_handle(),
                self.overlapped,
                &mut n,
                millis,
                0,
            )
        } != 0
        {
            self.active = false;
            return Wait::Complete(n as usize);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error().is_some_and(|code| {
            matches!(
                code as u32,
                WAIT_TIMEOUT | ERROR_TIMEOUT | ERROR_IO_INCOMPLETE
            )
        }) {
            Wait::Deadline
        } else {
            Wait::Failed(error)
        }
    }

    fn cancel(&mut self) -> io::Result<()> {
        // SAFETY: cancellation targets only this operation on the live handle.
        if unsafe { CancelIoEx(self.handle.as_raw_handle(), self.overlapped) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn join(&mut self) -> io::Result<usize> {
        loop {
            let mut n = 0;
            // SAFETY: the submitted operation is still live. bWait=TRUE observes completion
            // before the kernel may lose access to the stack OVERLAPPED and report buffer.
            if unsafe {
                GetOverlappedResult(self.handle.as_raw_handle(), self.overlapped, &mut n, 1)
            } != 0
            {
                self.active = false;
                return Ok(n as usize);
            }
            let error = io::Error::last_os_error();
            if error
                .raw_os_error()
                .is_some_and(|code| matches!(code as u32, ERROR_IO_INCOMPLETE | ERROR_IO_PENDING))
            {
                continue;
            }
            self.active = false;
            return Err(error);
        }
    }
}

impl Drop for NativePending<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.cancel();
            let _ = self.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharing_violation_reports_competing_client() {
        let error = open_error(io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION as i32));
        assert!(matches!(error, Error::HidSharingViolation));
        assert!(error.to_string().contains("configuration interface open"));
    }

    #[test]
    fn exclusive_caps_require_all_three_lengths_and_configuration_usage() {
        let good = HIDP_CAPS {
            UsagePage: CONFIG_USAGE_PAGE,
            Usage: CONFIG_USAGE,
            InputReportByteLength: 65,
            OutputReportByteLength: 65,
            FeatureReportByteLength: 645,
            ..Default::default()
        };
        validate_caps(&good).unwrap();
        for caps in [
            HIDP_CAPS {
                InputReportByteLength: 64,
                ..good
            },
            HIDP_CAPS {
                OutputReportByteLength: 645,
                ..good
            },
            HIDP_CAPS {
                FeatureReportByteLength: 644,
                ..good
            },
            HIDP_CAPS { Usage: 0, ..good },
        ] {
            assert!(validate_caps(&caps).is_err());
        }
    }
}
