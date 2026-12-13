//! Exclusive Windows configuration transport for flash sessions.

use std::ffi::c_void;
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
use windows_sys::core::BOOL;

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

struct SystemIo;

// Generate the forwarding methods from the raw signatures so SystemIo passes the
// same arguments, in the same order, as the test implementation receives.
macro_rules! native_calls {
    ($( $method:ident => $system:ident($($arg:ident: $ty:ty),+); )+) => {
        /// Callers keep the handle, event, OVERLAPPED and buffers live until completion.
        trait NativeIo {
            type Event: AsRawHandle;

            fn create_event(&self) -> io::Result<Self::Event>;
            fn last_error(&self) -> io::Error;
            $(
                #[allow(clippy::too_many_arguments)]
                unsafe fn $method(&self, $($arg: $ty),+) -> BOOL;
            )+
        }

        impl NativeIo for SystemIo {
            type Event = OwnedHandle;

            fn create_event(&self) -> io::Result<OwnedHandle> {
                create_event()
            }

            fn last_error(&self) -> io::Error {
                io::Error::last_os_error()
            }

            $(
                unsafe fn $method(&self, $($arg: $ty),+) -> BOOL {
                    // SAFETY: the caller satisfies the requirements of this raw Win32 call.
                    unsafe { $system($($arg),+) }
                }
            )+
        }
    };
}

native_calls! {
    write_file => WriteFile(handle: HANDLE, buffer: *const u8, len: u32,
        transferred: *mut u32, overlapped: *mut OVERLAPPED);
    read_file => ReadFile(handle: HANDLE, buffer: *mut u8, len: u32,
        transferred: *mut u32, overlapped: *mut OVERLAPPED);
    device_io_control => DeviceIoControl(handle: HANDLE, code: u32,
        input: *const c_void, input_len: u32, output: *mut c_void, output_len: u32,
        transferred: *mut u32, overlapped: *mut OVERLAPPED);
    cancel_io_ex => CancelIoEx(handle: HANDLE, overlapped: *const OVERLAPPED);
    get_overlapped_result => GetOverlappedResult(handle: HANDLE, overlapped: *const OVERLAPPED,
        transferred: *mut u32, wait: BOOL);
    get_overlapped_result_ex => GetOverlappedResultEx(handle: HANDLE, overlapped: *const OVERLAPPED,
        transferred: *mut u32, millis: u32, alertable: BOOL);
}

fn create_event() -> io::Result<OwnedHandle> {
    // SAFETY: default security, a private manual-reset, initially unsignaled event.
    let event = unsafe { CreateEventW(null(), 1, 0, null()) };
    if event.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful CreateEventW transferred an owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(event) })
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
    // Arm the guard before submission. The event, OVERLAPPED and borrowed report all
    // outlive it, including if the call unwinds after issuing the operation.
    let mut pending = NativePending {
        api,
        handle,
        overlapped: native,
        active: true,
    };
    // SAFETY: the report and operation storage remain live and unmoved until the guard
    // observes completion. The feature buffers follow the HidD_SetFeature/GetFeature ABI.
    let submitted = unsafe {
        match &mut report {
            Report::Output(bytes) => api.write_file(
                handle,
                bytes.as_ptr(),
                bytes.len() as u32,
                null_mut(),
                native,
            ),
            Report::Input(bytes) => api.read_file(
                handle,
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                null_mut(),
                native,
            ),
            Report::FeatureSet(bytes) => api.device_io_control(
                handle,
                IOCTL_HID_SET_FEATURE,
                bytes.as_ptr().cast(),
                bytes.len() as u32,
                null_mut(),
                0,
                null_mut(),
                native,
            ),
            Report::FeatureGet(bytes) => api.device_io_control(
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
        let error = api.last_error();
        if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
            pending.active = false;
            return Err(Error::Hid(format!(
                "{operation} submission failed ({error})"
            )));
        }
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
        let mut n = 0;
        // SAFETY: transfer_with keeps the handle, buffers and event alive through settlement.
        let complete = unsafe {
            self.api
                .get_overlapped_result_ex(self.handle, self.overlapped, &mut n, millis, 0)
        };
        if complete != 0 {
            self.active = false;
            return Wait::Complete(n as usize);
        }
        let error = self.api.last_error();
        if matches!(
            error.raw_os_error().map(|code| code as u32),
            Some(WAIT_TIMEOUT | ERROR_TIMEOUT | ERROR_IO_INCOMPLETE)
        ) {
            Wait::Deadline
        } else {
            Wait::Failed(error)
        }
    }

    fn cancel(&mut self) -> io::Result<()> {
        // SAFETY: this operation is guarded and its storage remains live.
        if unsafe { self.api.cancel_io_ex(self.handle, self.overlapped) } == 0 {
            Err(self.api.last_error())
        } else {
            Ok(())
        }
    }

    fn join(&mut self) -> io::Result<usize> {
        loop {
            let mut n = 0;
            // SAFETY: the blocking result settles the operation before its storage is released.
            let complete = unsafe {
                self.api
                    .get_overlapped_result(self.handle, self.overlapped, &mut n, 1)
            };
            if complete != 0 {
                self.active = false;
                return Ok(n as usize);
            }
            let error = self.api.last_error();
            if matches!(
                error.raw_os_error().map(|code| code as u32),
                Some(ERROR_IO_INCOMPLETE | ERROR_IO_PENDING)
            ) {
                continue;
            }
            self.active = false;
            return Err(error);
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
        Input,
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
        waits: RefCell<Vec<u32>>,
        event_live: Cell<bool>,
        overlapped: Cell<*const OVERLAPPED>,
        expected_buffer: Cell<*const u8>,
        read_buffer: Cell<*mut u8>,
        get_report_id: u8,
        error: Cell<i32>,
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
                waits: RefCell::new(Vec::new()),
                event_live: Cell::new(false),
                overlapped: Cell::new(null()),
                expected_buffer: Cell::new(null()),
                read_buffer: Cell::new(null_mut()),
                get_report_id: 0,
                error: Cell::new(0),
            }
        }

        fn observe(&self, action: &'static str, handle: HANDLE, overlapped: *const OVERLAPPED) {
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

        fn observe_submission(&self, handle: HANDLE, overlapped: *mut OVERLAPPED) {
            assert!(self.overlapped.replace(overlapped).is_null(), "submit once");
            self.observe("submit", handle, overlapped);
        }

        fn submit_result(&self) -> BOOL {
            match self.completion {
                Completion::Immediate(_) => 1,
                Completion::PanicInSubmit => panic!("after native submission"),
                _ => self.fail(ERROR_IO_PENDING),
            }
        }

        fn fail(&self, code: u32) -> BOOL {
            self.error.set(code as i32);
            0
        }

        fn complete_input(&self) {
            let buffer = self.read_buffer.get();
            assert!(!buffer.is_null());
            // SAFETY: the buffer is still borrowed by transfer_with and has 65 bytes.
            unsafe { *buffer.add(1) = 0xB1 };
        }
    }

    impl<'a> NativeIo for &'a FakeIo {
        type Event = FakeEvent<'a>;

        fn create_event(&self) -> io::Result<Self::Event> {
            assert!(!self.event_live.replace(true));
            self.trace.borrow_mut().push("create event");
            Ok(FakeEvent(self))
        }

        fn last_error(&self) -> io::Error {
            io::Error::from_raw_os_error(self.error.get())
        }

        unsafe fn write_file(
            &self,
            handle: HANDLE,
            buffer: *const u8,
            len: u32,
            transferred: *mut u32,
            overlapped: *mut OVERLAPPED,
        ) -> BOOL {
            self.observe_submission(handle, overlapped);
            assert!(matches!(self.expected, ExpectedReport::Output));
            assert_eq!(buffer, self.expected_buffer.get());
            assert_eq!(len, 65);
            assert!(transferred.is_null());
            // SAFETY: transfer_with passed the live 65-byte output buffer.
            assert_eq!(unsafe { std::slice::from_raw_parts(buffer, 2) }, [0, 0x02]);
            self.submit_result()
        }

        unsafe fn read_file(
            &self,
            handle: HANDLE,
            buffer: *mut u8,
            len: u32,
            transferred: *mut u32,
            overlapped: *mut OVERLAPPED,
        ) -> BOOL {
            self.observe_submission(handle, overlapped);
            assert!(matches!(self.expected, ExpectedReport::Input));
            assert_eq!(buffer.cast_const(), self.expected_buffer.get());
            assert_eq!(len, 65);
            assert!(transferred.is_null());
            self.read_buffer.set(buffer);
            if matches!(self.completion, Completion::Immediate(_)) {
                self.complete_input();
            }
            self.submit_result()
        }

        unsafe fn device_io_control(
            &self,
            handle: HANDLE,
            code: u32,
            input: *const c_void,
            input_len: u32,
            output: *mut c_void,
            output_len: u32,
            transferred: *mut u32,
            overlapped: *mut OVERLAPPED,
        ) -> BOOL {
            self.observe_submission(handle, overlapped);
            assert!(transferred.is_null());
            match self.expected {
                ExpectedReport::Set => {
                    assert_eq!(code, 0x000B_0191);
                    assert_eq!(input.cast::<u8>(), self.expected_buffer.get());
                    assert_eq!(input_len, 645);
                    assert!(output.is_null());
                    assert_eq!(output_len, 0);
                    // SAFETY: transfer_with passed the live 645-byte input buffer.
                    assert_eq!(
                        unsafe { std::slice::from_raw_parts(input.cast::<u8>(), 2) },
                        [0, 0x03]
                    );
                }
                ExpectedReport::Get => {
                    assert_eq!(code, 0x000B_0192);
                    assert!(input.is_null());
                    assert_eq!(input_len, 0);
                    assert_eq!(output_len, 645);
                    let output = output.cast::<u8>();
                    assert_eq!(output.cast_const(), self.expected_buffer.get());
                    // SAFETY: transfer_with passed initialized, live feature GET storage.
                    assert_eq!(unsafe { *output }, 0);
                    self.read_buffer.set(output);
                }
                _ => panic!("unexpected DeviceIoControl call"),
            }
            self.submit_result()
        }

        unsafe fn get_overlapped_result_ex(
            &self,
            handle: HANDLE,
            overlapped: *const OVERLAPPED,
            transferred: *mut u32,
            millis: u32,
            alertable: BOOL,
        ) -> BOOL {
            self.observe("wait", handle, overlapped);
            assert!(!transferred.is_null());
            assert!(millis <= 1000);
            assert_eq!(alertable, 0);
            self.waits.borrow_mut().push(millis);
            match self.completion {
                Completion::Immediate(n) | Completion::Pending(n) => {
                    if matches!(self.expected, ExpectedReport::Input) {
                        self.complete_input();
                    }
                    if matches!(self.expected, ExpectedReport::Get) {
                        let buffer = self.read_buffer.get();
                        // SAFETY: transfer_with still holds the 645-byte feature GET buffer.
                        unsafe {
                            *buffer = self.get_report_id;
                            *buffer.add(1) = 0x83;
                        }
                    }
                    // SAFETY: transfer_with supplied a live byte-count out parameter.
                    unsafe { *transferred = n as u32 };
                    1
                }
                Completion::PanicInWait => panic!("before completion"),
                _ => self.fail(WAIT_TIMEOUT),
            }
        }

        unsafe fn cancel_io_ex(&self, handle: HANDLE, overlapped: *const OVERLAPPED) -> BOOL {
            self.observe("cancel", handle, overlapped);
            if self.completion == Completion::Race {
                self.fail(1168)
            } else {
                1
            }
        }

        unsafe fn get_overlapped_result(
            &self,
            handle: HANDLE,
            overlapped: *const OVERLAPPED,
            transferred: *mut u32,
            wait: BOOL,
        ) -> BOOL {
            assert_eq!(wait, 1);
            assert!(!transferred.is_null());
            self.observe("join", handle, overlapped);
            let buffer = self.read_buffer.get();
            if matches!(self.expected, ExpectedReport::Get) && !buffer.is_null() {
                // SAFETY: even after a panic, transfer_with still holds the borrowed
                // feature GET buffer until the pending guard observes completion.
                unsafe { *buffer.add(1) = 0x83 };
            }
            if self.completion == Completion::Race {
                let n = if matches!(self.expected, ExpectedReport::Input) {
                    self.complete_input();
                    65
                } else {
                    644
                };
                // SAFETY: the pending guard supplied a live byte-count out parameter.
                unsafe { *transferred = n };
                return 1;
            }
            self.fail(ERROR_OPERATION_ABORTED)
        }
    }

    impl BoundedReports for &FakeIo {
        fn transfer(&mut self, report: Report<'_>, timeout: Duration) -> Result<Transfer> {
            let buffer = match &report {
                Report::Output(bytes) => bytes.as_ptr(),
                Report::Input(bytes) => bytes.as_ptr(),
                Report::FeatureSet(bytes) => bytes.as_ptr(),
                Report::FeatureGet(bytes) => bytes.as_ptr(),
            };
            self.expected_buffer.set(buffer);
            transfer_with(self, fake_handle(), report, timeout)
        }
    }

    #[test]
    fn win32_seam_passes_exact_set_and_get_ioctl_arguments_once() {
        let api = FakeIo::new(ExpectedReport::Set, Completion::Immediate(644));
        let mut sink = FlashSink::new(&api);
        let mut set = [0; FEATURE_LEN + 1];
        set[1] = 0x03;
        sink.write_feature(&set).unwrap();
        assert_eq!(
            *api.trace.borrow(),
            ["create event", "submit", "wait", "drop event"]
        );

        let api = FakeIo::new(ExpectedReport::Get, Completion::Pending(644));
        let mut get = [0; FEATURE_LEN + 1];
        assert_eq!(FlashSink::new(&api).get_feature(&mut get).unwrap(), 645);
        assert_eq!(&get[..2], &[0, 0x83]);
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
                expected: 644,
                got: 643
            })
        ));
    }

    #[test]
    fn win32_seam_rejects_feature_set_counts_other_than_644() {
        let mut set = [0; FEATURE_LEN + 1];
        set[1] = 0x03;
        for count in [0, 643, 645] {
            let api = FakeIo::new(ExpectedReport::Set, Completion::Pending(count));
            assert!(matches!(
                FlashSink::new(&api).write_feature(&set),
                Err(Error::ReportSize { expected: 644, got }) if got == count
            ));
        }
    }

    #[test]
    fn win32_seam_rejects_feature_get_counts_other_than_644() {
        for count in [0, 643, 645] {
            let api = FakeIo::new(ExpectedReport::Get, Completion::Pending(count));
            assert!(matches!(
                FlashSink::new(&api).get_feature(&mut [0; FEATURE_LEN + 1]),
                Err(Error::ReportSize { expected: 644, got }) if got == count
            ));
        }
    }

    #[test]
    fn win32_seam_rejects_a_numbered_feature_reply_even_with_a_full_count() {
        let mut api = FakeIo::new(ExpectedReport::Get, Completion::Pending(644));
        api.get_report_id = 1;
        let err = FlashSink::new(&api)
            .get_feature(&mut [0; FEATURE_LEN + 1])
            .unwrap_err();
        assert!(matches!(err, Error::UnexpectedFeatureReportId { got: 1 }));
        assert_eq!(
            err.to_string(),
            "feature GET returned report ID 0x01, expected 0x00"
        );
    }

    #[test]
    fn win32_seam_accepts_full_writefile_completions() {
        let mut output = [0; OUTPUT_LEN + 1];
        output[1] = 0x02;
        for completion in [Completion::Immediate(65), Completion::Pending(65)] {
            let api = FakeIo::new(ExpectedReport::Output, completion);
            FlashSink::new(&api).write_output(&output).unwrap();
            assert_eq!(
                *api.trace.borrow(),
                ["create event", "submit", "wait", "drop event"]
            );
        }
    }

    #[test]
    fn win32_seam_reads_exactly_one_input_report_on_immediate_or_pending_completion() {
        for completion in [Completion::Immediate(65), Completion::Pending(65)] {
            let api = FakeIo::new(ExpectedReport::Input, completion);
            let mut buffer = [0; OUTPUT_LEN + 1];
            assert_eq!(
                FlashSink::new(&api).read_input(&mut buffer, 50).unwrap(),
                65
            );
            assert_eq!(&buffer[..2], &[0, 0xB1]);
            assert_eq!(
                *api.trace.borrow(),
                ["create event", "submit", "wait", "drop event"]
            );
        }
    }

    #[test]
    fn win32_seam_rejects_a_short_input_completion() {
        let api = FakeIo::new(ExpectedReport::Input, Completion::Pending(64));
        let mut buffer = [0; OUTPUT_LEN + 1];
        assert!(matches!(
            FlashSink::new(&api).read_input(&mut buffer, 50),
            Err(Error::UnexpectedFlashPacket(bytes)) if bytes.len() == 64 && bytes[1] == 0xB1
        ));
    }

    #[test]
    fn win32_seam_cancels_and_joins_an_empty_zero_time_input_poll() {
        let api = FakeIo::new(ExpectedReport::Input, Completion::Cancel);
        let mut buffer = [0; OUTPUT_LEN + 1];
        assert_eq!(FlashSink::new(&api).read_input(&mut buffer, 0).unwrap(), 0);
        assert_eq!(buffer, [0; OUTPUT_LEN + 1]);
        assert_eq!(*api.waits.borrow(), [0]);
        assert_eq!(
            *api.trace.borrow(),
            [
                "create event",
                "submit",
                "wait",
                "cancel",
                "join",
                "drop event"
            ]
        );
    }

    #[test]
    fn win32_seam_reports_input_that_completes_during_zero_time_poll_cancellation() {
        let api = FakeIo::new(ExpectedReport::Input, Completion::Race);
        let mut buffer = [0; OUTPUT_LEN + 1];
        let error = FlashSink::new(&api).read_input(&mut buffer, 0).unwrap_err();
        assert!(
            matches!(
                &error,
                Error::HidDeadline { completion, completed_bytes: Some(65), .. }
                    if completion.contains("Interrupt input") && completion.contains("[00, B1")
            ),
            "{error}"
        );
        assert_eq!(*api.waits.borrow(), [0]);
        assert_eq!(
            *api.trace.borrow(),
            [
                "create event",
                "submit",
                "wait",
                "cancel",
                "join",
                "drop event"
            ]
        );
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
                    matches!(attempt.unwrap(), Err(Error::HidDeadline { completion, completed_bytes: Some(644), .. }) if completion.contains("completed after the deadline"))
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
