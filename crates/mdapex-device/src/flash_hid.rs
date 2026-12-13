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
    ERROR_TIMEOUT, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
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
    require_quiet_raw, require_verification_quiet_raw,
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

    fn require_verification_quiet(&mut self, duration: Duration) -> Result<()> {
        require_verification_quiet_raw(&mut self.io, duration)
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
        transfer_with(&SystemIo, self.0.as_raw_handle(), report, timeout)
    }
}

enum NativeReport {
    Write(*const u8, u32),
    Read(*mut u8, u32),
    Ioctl {
        code: u32,
        input: *const std::ffi::c_void,
        input_len: u32,
        output: *mut std::ffi::c_void,
        output_len: u32,
    },
}

/// The raw report calls. The caller keeps the handle, event, OVERLAPPED and report
/// buffers live until successful completion or the blocking cancellation join.
trait NativeIo {
    type Event: AsRawHandle;

    fn create_event(&self) -> io::Result<Self::Event>;
    unsafe fn submit(
        &self,
        handle: HANDLE,
        report: NativeReport,
        overlapped: *mut OVERLAPPED,
    ) -> io::Result<()>;
    unsafe fn result_ex(
        &self,
        handle: HANDLE,
        overlapped: *mut OVERLAPPED,
        millis: u32,
    ) -> io::Result<usize>;
    unsafe fn cancel(&self, handle: HANDLE, overlapped: *mut OVERLAPPED) -> io::Result<()>;
    unsafe fn result(
        &self,
        handle: HANDLE,
        overlapped: *mut OVERLAPPED,
        wait: bool,
    ) -> io::Result<usize>;
}

struct SystemIo;

impl NativeIo for SystemIo {
    type Event = OwnedHandle;

    fn create_event(&self) -> io::Result<OwnedHandle> {
        // SAFETY: default security, a private manual-reset, initially unsignaled event.
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful CreateEventW transferred an owned handle.
        Ok(unsafe { OwnedHandle::from_raw_handle(event) })
    }

    unsafe fn submit(
        &self,
        handle: HANDLE,
        report: NativeReport,
        overlapped: *mut OVERLAPPED,
    ) -> io::Result<()> {
        // SAFETY: the caller keeps the report buffers and fresh OVERLAPPED live. The
        // feature IOCTL buffers follow the installed HidD_SetFeature/GetFeature ABI.
        let submitted = unsafe {
            match report {
                NativeReport::Write(bytes, len) => {
                    WriteFile(handle, bytes, len, null_mut(), overlapped)
                }
                NativeReport::Read(bytes, len) => {
                    ReadFile(handle, bytes, len, null_mut(), overlapped)
                }
                NativeReport::Ioctl {
                    code,
                    input,
                    input_len,
                    output,
                    output_len,
                } => DeviceIoControl(
                    handle,
                    code,
                    input,
                    input_len,
                    output,
                    output_len,
                    null_mut(),
                    overlapped,
                ),
            }
        };
        if submitted == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    unsafe fn result_ex(
        &self,
        handle: HANDLE,
        overlapped: *mut OVERLAPPED,
        millis: u32,
    ) -> io::Result<usize> {
        let mut n = 0;
        // SAFETY: the caller supplied the live handle and OVERLAPPED of this operation.
        if unsafe { GetOverlappedResultEx(handle, overlapped, &mut n, millis, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n as usize)
    }

    unsafe fn cancel(&self, handle: HANDLE, overlapped: *mut OVERLAPPED) -> io::Result<()> {
        // SAFETY: the caller supplied the live handle and this operation's OVERLAPPED.
        if unsafe { CancelIoEx(handle, overlapped) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    unsafe fn result(
        &self,
        handle: HANDLE,
        overlapped: *mut OVERLAPPED,
        wait: bool,
    ) -> io::Result<usize> {
        let mut n = 0;
        // SAFETY: the operation and event are still live. A blocking result settles it
        // before the caller can release the stack OVERLAPPED and report buffer.
        if unsafe { GetOverlappedResult(handle, overlapped, &mut n, i32::from(wait)) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n as usize)
    }
}

fn transfer_with(
    api: &impl NativeIo,
    handle: HANDLE,
    mut report: Report<'_>,
    timeout: Duration,
) -> Result<Transfer> {
    let operation = report.name();
    let deadline = Instant::now() + timeout;
    let event = api
        .create_event()
        .map_err(|error| Error::Hid(format!("{operation} could not create an event ({error})")))?;
    let mut overlapped = OVERLAPPED {
        hEvent: event.as_raw_handle(),
        ..Default::default()
    };
    let native = &raw mut overlapped;
    let raw_report = match &mut report {
        Report::Output(bytes) => NativeReport::Write(bytes.as_ptr(), bytes.len() as u32),
        Report::Input(bytes) => NativeReport::Read(bytes.as_mut_ptr(), bytes.len() as u32),
        Report::FeatureSet(bytes) => NativeReport::Ioctl {
            code: IOCTL_HID_SET_FEATURE,
            input: bytes.as_ptr().cast(),
            input_len: bytes.len() as u32,
            output: null_mut(),
            output_len: 0,
        },
        Report::FeatureGet(bytes) => NativeReport::Ioctl {
            code: IOCTL_HID_GET_FEATURE,
            input: null(),
            input_len: 0,
            output: bytes.as_mut_ptr().cast(),
            output_len: bytes.len() as u32,
        },
    };
    // Arm the guard before submission. The event, OVERLAPPED and borrowed report all
    // outlive it, including if the call unwinds after issuing the operation.
    let mut pending = NativePending {
        api,
        handle,
        overlapped: native,
        active: true,
    };
    // SAFETY: the report and operation storage remain live and unmoved until the guard
    // observes completion. Only this session accesses the handle.
    if let Err(error) = unsafe { api.submit(handle, raw_report, native) }
        && error.raw_os_error() != Some(ERROR_IO_PENDING as i32)
    {
        pending.active = false;
        return Err(Error::Hid(format!(
            "{operation} submission failed ({error})"
        )));
    }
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
            completed_bytes: Some(n),
        });
    }
    result
}

struct NativePending<'a, A: NativeIo> {
    api: &'a A,
    handle: HANDLE,
    overlapped: *mut OVERLAPPED,
    active: bool,
}

impl<A: NativeIo> Pending for NativePending<'_, A> {
    fn wait(&mut self, timeout: Duration) -> Wait {
        let millis = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: transfer_with keeps the handle, buffers and event alive through settlement.
        match unsafe { self.api.result_ex(self.handle, self.overlapped, millis) } {
            Ok(n) => {
                self.active = false;
                Wait::Complete(n)
            }
            Err(error)
                if error.raw_os_error().is_some_and(|code| {
                    matches!(
                        code as u32,
                        WAIT_TIMEOUT | ERROR_TIMEOUT | ERROR_IO_INCOMPLETE
                    )
                }) =>
            {
                Wait::Deadline
            }
            Err(error) => Wait::Failed(error),
        }
    }

    fn cancel(&mut self) -> io::Result<()> {
        // SAFETY: this operation is guarded and its storage remains live.
        unsafe { self.api.cancel(self.handle, self.overlapped) }
    }

    fn join(&mut self) -> io::Result<usize> {
        loop {
            // SAFETY: this operation is guarded and its storage remains live.
            let result = unsafe { self.api.result(self.handle, self.overlapped, true) };
            if result.as_ref().is_err_and(|error| {
                error.raw_os_error().is_some_and(|code| {
                    matches!(code as u32, ERROR_IO_INCOMPLETE | ERROR_IO_PENDING)
                })
            }) {
                continue;
            }
            self.active = false;
            return result;
        }
    }
}

impl<A: NativeIo> Drop for NativePending<'_, A> {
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

    use std::cell::{Cell, RefCell};
    use std::os::windows::io::RawHandle;

    use crate::checked_hid::HidSink;

    #[derive(Clone, Copy)]
    enum ExpectedReport {
        Set,
        Get,
        Output,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Completion {
        Immediate(usize),
        Pending(usize),
        Cancel,
        Race,
        PanicInSubmit,
        PanicInWait,
    }

    struct FakeIo {
        expected: ExpectedReport,
        completion: Completion,
        trace: RefCell<Vec<&'static str>>,
        event_live: Cell<bool>,
        overlapped: Cell<*mut OVERLAPPED>,
        get_buffer: Cell<*mut u8>,
    }

    struct FakeEvent<'a>(&'a FakeIo);

    fn fake_handle() -> HANDLE {
        std::ptr::without_provenance_mut(2)
    }

    impl AsRawHandle for FakeEvent<'_> {
        fn as_raw_handle(&self) -> RawHandle {
            std::ptr::without_provenance_mut(1)
        }
    }

    impl Drop for FakeEvent<'_> {
        fn drop(&mut self) {
            self.0.event_live.set(false);
            self.0.trace.borrow_mut().push("drop event");
        }
    }

    impl FakeIo {
        fn new(expected: ExpectedReport, completion: Completion) -> Self {
            Self {
                expected,
                completion,
                trace: RefCell::new(Vec::new()),
                event_live: Cell::new(false),
                overlapped: Cell::new(null_mut()),
                get_buffer: Cell::new(null_mut()),
            }
        }

        fn observe(&self, action: &'static str, handle: HANDLE, overlapped: *mut OVERLAPPED) {
            assert_eq!(handle, fake_handle());
            assert_eq!(overlapped, self.overlapped.get());
            assert!(self.event_live.get());
            // SAFETY: this pointer refers to the current test operation's live OVERLAPPED.
            assert_eq!(
                unsafe { (*overlapped).hEvent },
                std::ptr::without_provenance_mut(1)
            );
            self.trace.borrow_mut().push(action);
        }
    }

    impl<'a> NativeIo for &'a FakeIo {
        type Event = FakeEvent<'a>;

        fn create_event(&self) -> io::Result<Self::Event> {
            assert!(!self.event_live.replace(true));
            self.trace.borrow_mut().push("create event");
            Ok(FakeEvent(self))
        }

        unsafe fn submit(
            &self,
            handle: HANDLE,
            report: NativeReport,
            overlapped: *mut OVERLAPPED,
        ) -> io::Result<()> {
            assert!(self.overlapped.replace(overlapped).is_null(), "submit once");
            self.observe("submit", handle, overlapped);
            match (self.expected, report) {
                (
                    ExpectedReport::Set,
                    NativeReport::Ioctl {
                        code,
                        input,
                        input_len,
                        output,
                        output_len,
                    },
                ) => {
                    assert_eq!(code, 0x000B_0191);
                    assert_eq!(input_len, 645);
                    assert!(output.is_null());
                    assert_eq!(output_len, 0);
                    // SAFETY: transfer_with passed the live 645-byte input buffer.
                    assert_eq!(
                        unsafe { std::slice::from_raw_parts(input.cast::<u8>(), 2) },
                        [0, 0x03]
                    );
                }
                (
                    ExpectedReport::Get,
                    NativeReport::Ioctl {
                        code,
                        input,
                        input_len,
                        output,
                        output_len,
                    },
                ) => {
                    assert_eq!(code, 0x000B_0192);
                    assert!(input.is_null());
                    assert_eq!(input_len, 0);
                    assert_eq!(output_len, 645);
                    let output = output.cast::<u8>();
                    // SAFETY: transfer_with passed initialized, live feature GET storage.
                    assert_eq!(unsafe { *output }, 0);
                    self.get_buffer.set(output);
                }
                (ExpectedReport::Output, NativeReport::Write(bytes, len)) => {
                    assert_eq!(len, 65);
                    // SAFETY: transfer_with passed the live 65-byte output buffer.
                    assert_eq!(unsafe { std::slice::from_raw_parts(bytes, 2) }, [0, 0x02]);
                }
                _ => panic!("unexpected raw report call"),
            }
            match self.completion {
                Completion::Immediate(_) => Ok(()),
                Completion::PanicInSubmit => panic!("after native submission"),
                _ => Err(io::Error::from_raw_os_error(ERROR_IO_PENDING as i32)),
            }
        }

        unsafe fn result_ex(
            &self,
            handle: HANDLE,
            overlapped: *mut OVERLAPPED,
            millis: u32,
        ) -> io::Result<usize> {
            self.observe("wait", handle, overlapped);
            assert!(millis <= 1000);
            match self.completion {
                Completion::Immediate(n) | Completion::Pending(n) => Ok(n),
                Completion::PanicInWait => panic!("before completion"),
                _ => Err(io::Error::from_raw_os_error(WAIT_TIMEOUT as i32)),
            }
        }

        unsafe fn cancel(&self, handle: HANDLE, overlapped: *mut OVERLAPPED) -> io::Result<()> {
            self.observe("cancel", handle, overlapped);
            if self.completion == Completion::Race {
                return Err(io::Error::from_raw_os_error(1168));
            }
            Ok(())
        }

        unsafe fn result(
            &self,
            handle: HANDLE,
            overlapped: *mut OVERLAPPED,
            wait: bool,
        ) -> io::Result<usize> {
            assert!(wait);
            self.observe("join", handle, overlapped);
            let output = self.get_buffer.get();
            if !output.is_null() {
                // SAFETY: transfer_with still holds the borrowed feature GET buffer while
                // collecting completion, even when the earlier call panicked.
                unsafe { *output.add(1) = 0x83 };
            }
            if self.completion == Completion::Race {
                return Ok(645);
            }
            Err(io::Error::from_raw_os_error(ERROR_OPERATION_ABORTED as i32))
        }
    }

    impl BoundedReports for &FakeIo {
        fn transfer(&mut self, report: Report<'_>, timeout: Duration) -> Result<Transfer> {
            transfer_with(self, fake_handle(), report, timeout)
        }
    }

    #[test]
    fn win32_seam_passes_exact_set_and_get_ioctl_arguments_once() {
        let api = FakeIo::new(ExpectedReport::Set, Completion::Immediate(0));
        let mut sink = FlashSink::new(&api);
        let mut set = [0; FEATURE_LEN + 1];
        set[1] = 0x03;
        sink.write_feature(&set).unwrap();
        assert_eq!(
            *api.trace.borrow(),
            ["create event", "submit", "wait", "drop event"]
        );

        let api = FakeIo::new(ExpectedReport::Get, Completion::Pending(644));
        assert_eq!(
            FlashSink::new(&api)
                .get_feature(&mut [0; FEATURE_LEN + 1])
                .unwrap(),
            645
        );
        assert_eq!(
            *api.trace.borrow(),
            ["create event", "submit", "wait", "drop event"]
        );
    }

    #[test]
    fn win32_seam_refuses_short_output_and_feature_get_completions() {
        let api = FakeIo::new(ExpectedReport::Output, Completion::Immediate(64));
        let mut output = [0; OUTPUT_LEN + 1];
        output[1] = 0x02;
        assert!(matches!(
            FlashSink::new(&api).write_output(&output),
            Err(Error::ReportSize {
                expected: 65,
                got: 64
            })
        ));
        let api = FakeIo::new(ExpectedReport::Get, Completion::Pending(643));
        assert!(matches!(
            FlashSink::new(&api).get_feature(&mut [0; FEATURE_LEN + 1]),
            Err(Error::ReportSize {
                expected: 645,
                got: 643
            })
        ));
    }

    #[test]
    fn win32_seam_waits_for_cancellation_before_releasing_event_and_buffer() {
        for mode in [
            Completion::Cancel,
            Completion::Race,
            Completion::PanicInSubmit,
            Completion::PanicInWait,
        ] {
            let api = FakeIo::new(ExpectedReport::Get, mode);
            let mut buffer = [0; FEATURE_LEN + 1];
            let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                FlashSink::new(&api).get_feature(&mut buffer)
            }));
            match mode {
                Completion::Cancel => assert!(
                    matches!(attempt.unwrap(), Err(Error::HidDeadline { completion, .. }) if completion.contains("cancellation completed"))
                ),
                Completion::Race => assert!(
                    matches!(attempt.unwrap(), Err(Error::HidDeadline { completion, .. }) if completion.contains("completed after the deadline"))
                ),
                _ => assert!(attempt.is_err()),
            }
            let mut trace = vec!["create event", "submit"];
            if mode != Completion::PanicInSubmit {
                trace.push("wait");
            }
            trace.extend(["cancel", "join", "drop event"]);
            assert_eq!(*api.trace.borrow(), trace);
            assert_eq!(buffer[1], 0x83);
            assert!(!api.event_live.get());
        }
    }
}
