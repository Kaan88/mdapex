//! The device thread: the only place the keyboard is touched (DESIGN 7, "Threading"). The UI
//! thread sends a [`Request`] over an `mpsc` channel; the thread answers with
//! [`DeviceResult`]s through a wake closure (in the window, `host::Proxy::send`).
//!
//! The thread can only call the four reads of [`ReadOnly`]: firmware (`90`), layout (`F2`),
//! region (`F5`) and a slot read (`83`). On Windows they are implemented by
//! `mdapex_device::Keyboard`, the read-only session; `LiveKeyboard` and anything that writes RAM
//! or flash is not reachable from here.
//!
//! The keyboard is opened on the thread for each read and closed when the read ends, so input
//! reports that arrive while nothing is read do not pile up in front of the next read's replies,
//! and a cable pulled and plugged back in needs no restart.
//!
//! A read that panics is reported as an error and still ends with `Finished`. A read that never
//! returns (a HID call that blocks) cannot be stopped from here: the window's watchdog reports it
//! and starts a new thread, dropping this one's [`DeviceThread`]; the abandoned thread then sends
//! nothing more and ends when the call returns, if it ever does.

use std::collections::VecDeque;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use mdapex_proto::flash::Slot;

use crate::model::{DeviceInfo, DeviceResult};

/// The reads the GUI needs, and nothing else.
pub trait ReadOnly {
    fn read_firmware(&mut self) -> Result<String, String>;
    fn read_layout(&mut self) -> Result<u8, String>;
    fn read_region(&mut self) -> Result<u8, String>;
    /// The 12500-byte slot image as stored.
    fn read_slot_image(&mut self, slot: Slot) -> Result<Vec<u8>, String>;
}

/// How the thread gets a keyboard. `open` runs on the device thread, so the device itself need
/// not be `Send`.
pub trait Backend: Send + 'static {
    type Device: ReadOnly;
    fn open(&mut self) -> Result<Self::Device, String>;
    /// Asked before each read; a warning to show (SteelSeries software running), or `None`.
    fn warning(&mut self) -> Option<String> {
        None
    }
}

/// What the UI thread asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// Identify the keyboard and read all five slots.
    ReadAll,
}

/// The UI thread's handle. Dropping it abandons the thread: the channel closes, the thread sends
/// no further result and ends at the next one it would have sent (or once the queue is empty).
pub struct DeviceThread {
    tx: Sender<Request>,
    abandoned: Arc<AtomicBool>,
    _thread: JoinHandle<()>,
}

impl Drop for DeviceThread {
    fn drop(&mut self) {
        self.abandoned.store(true, Ordering::SeqCst);
    }
}

impl DeviceThread {
    /// Start the thread. `wake` delivers each result and answers false once nobody listens (the
    /// window is gone), which ends the thread.
    pub fn spawn<B, W>(backend: B, wake: W) -> std::io::Result<DeviceThread>
    where
        B: Backend,
        W: Fn(DeviceResult) -> bool + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let abandoned = Arc::new(AtomicBool::new(false));
        let gone = abandoned.clone();
        let wake = move |r| !gone.load(Ordering::SeqCst) && wake(r);
        let thread = std::thread::Builder::new()
            .name("mdapex-device".into())
            .spawn(move || run(backend, rx, wake))?;
        Ok(DeviceThread {
            tx,
            abandoned,
            _thread: thread,
        })
    }

    /// Queue a request; false if the thread has ended.
    pub fn request(&self, r: Request) -> bool {
        self.tx.send(r).is_ok()
    }
}

fn run<B: Backend, W: Fn(DeviceResult) -> bool>(mut backend: B, rx: Receiver<Request>, wake: W) {
    let mut queue = VecDeque::new();
    while let Some(request) = next_request(&rx, &mut queue) {
        let keep_going = match request {
            Request::ReadAll => guarded(&wake, || read_all(&mut backend, &wake)),
        };
        if !keep_going {
            return;
        }
    }
}

/// The next request to handle, waiting for one when none is queued. Requests that queued up
/// behind it and ask for the same thing are merged into it (one read serves them all); others
/// keep their place.
fn next_request<T: PartialEq>(rx: &Receiver<T>, queue: &mut VecDeque<T>) -> Option<T> {
    let request = match queue.pop_front() {
        Some(r) => r,
        None => rx.recv().ok()?,
    };
    queue.extend(rx.try_iter());
    queue.retain(|r| *r != request);
    Some(request)
}

/// Run one request; if it panics, report the panic as an error and send `Finished`, so the
/// window is never left busy. Returns what `f` returns, or after a panic whether `wake` still
/// has a listener.
fn guarded(wake: &impl Fn(DeviceResult) -> bool, f: impl FnOnce() -> bool) -> bool {
    match panic::catch_unwind(AssertUnwindSafe(f)) {
        Ok(keep_going) => keep_going,
        Err(payload) => {
            let what = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown cause");
            wake(DeviceResult::Failed(format!(
                "the read failed unexpectedly ({what})"
            ))) && wake(DeviceResult::Finished)
        }
    }
}

/// One read: `Started`, `Info`, the five slots (stopping at the first failure), `Finished`. The
/// keyboard is opened for this read and closed before `Finished`. Returns false when `wake` says
/// nobody listens.
fn read_all<B: Backend>(backend: &mut B, wake: &(impl Fn(DeviceResult) -> bool + ?Sized)) -> bool {
    if !wake(DeviceResult::Started) {
        return false;
    }
    let warning = backend.warning();
    let mut device = match backend.open() {
        Ok(d) => d,
        Err(e) => return wake(DeviceResult::Info(Err(e))) && wake(DeviceResult::Finished),
    };
    let info = identify(&mut device, warning);
    let ok = info.is_ok();
    if !wake(DeviceResult::Info(info)) {
        return false;
    }
    if ok {
        for slot in Slot::ALL {
            let image = device.read_slot_image(slot);
            let failed = image.is_err();
            if !wake(DeviceResult::Slot { slot, image }) {
                return false;
            }
            if failed {
                break;
            }
        }
    }
    drop(device);
    wake(DeviceResult::Finished)
}

fn identify(d: &mut impl ReadOnly, warning: Option<String>) -> Result<DeviceInfo, String> {
    Ok(DeviceInfo {
        firmware: d.read_firmware()?,
        layout: d.read_layout()?,
        region: d.read_region()?,
        warning,
    })
}

#[cfg(windows)]
mod hid {
    use mdapex_device::{HidTransport, Keyboard, Transport, guard};
    use mdapex_proto::flash::Slot;

    use super::{Backend, ReadOnly};

    impl<T: Transport> ReadOnly for Keyboard<T> {
        fn read_firmware(&mut self) -> Result<String, String> {
            self.firmware_version().map_err(|e| e.to_string())
        }
        fn read_layout(&mut self) -> Result<u8, String> {
            self.layout().map_err(|e| e.to_string())
        }
        fn read_region(&mut self) -> Result<u8, String> {
            self.region().map_err(|e| e.to_string())
        }
        fn read_slot_image(&mut self, slot: Slot) -> Result<Vec<u8>, String> {
            self.read_slot(slot).map_err(|e| e.to_string())
        }
    }

    /// The real keyboard over HID, read-only session.
    pub struct Hid;

    impl Backend for Hid {
        type Device = Keyboard<HidTransport>;

        fn open(&mut self) -> Result<Self::Device, String> {
            Keyboard::open().map_err(|e| e.to_string())
        }

        /// Same warning as the CLI: reads work while GG runs, but its traffic can mix with ours.
        fn warning(&mut self) -> Option<String> {
            match guard::steelseries_processes() {
                Some(p) if !p.is_empty() => Some(format!(
                    "{} running: reads usually work, but its traffic can mix with ours",
                    p.join(", ")
                )),
                Some(_) => None,
                None => Some("could not list processes to check for SteelSeries GG".into()),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use mdapex_device::mock::Sent;
        use mdapex_device::{Keyboard, MockTransport, Pacing};
        use mdapex_proto::command::READ_ONLY_COMMANDS;

        use std::sync::{Arc, Mutex};

        use super::super::tests::collect;
        use super::super::*;

        /// The mock keyboard; when the read drops it, it hands what it was sent to the test.
        struct Kept {
            keyboard: Option<Keyboard<MockTransport>>,
            closed: Arc<Mutex<Vec<Sent>>>,
        }
        impl Drop for Kept {
            fn drop(&mut self) {
                if let Some(k) = self.keyboard.take() {
                    self.closed
                        .lock()
                        .unwrap()
                        .extend_from_slice(k.into_transport().sent());
                }
            }
        }
        impl ReadOnly for Kept {
            fn read_firmware(&mut self) -> Result<String, String> {
                self.keyboard.as_mut().unwrap().read_firmware()
            }
            fn read_layout(&mut self) -> Result<u8, String> {
                self.keyboard.as_mut().unwrap().read_layout()
            }
            fn read_region(&mut self) -> Result<u8, String> {
                self.keyboard.as_mut().unwrap().read_region()
            }
            fn read_slot_image(&mut self, slot: Slot) -> Result<Vec<u8>, String> {
                self.keyboard.as_mut().unwrap().read_slot_image(slot)
            }
        }

        struct Mock(Arc<Mutex<Vec<Sent>>>);
        impl Backend for Mock {
            type Device = Kept;
            fn open(&mut self) -> Result<Self::Device, String> {
                Ok(Kept {
                    keyboard: Some(Keyboard::new(MockTransport::valid_profiles(), Pacing::NONE)),
                    closed: self.0.clone(),
                })
            }
        }

        #[test]
        fn a_read_against_the_mock_sends_only_read_only_commands() {
            let sent = Arc::new(Mutex::new(Vec::new()));
            let results = collect(|w| read_all(&mut Mock(sent.clone()), w));
            assert_eq!(results.len(), 8);
            let sent = sent.lock().unwrap();
            assert!(
                !sent.is_empty(),
                "the keyboard was closed at the end of the read"
            );
            for s in sent.iter() {
                match s {
                    Sent::Output(r) => assert!(READ_ONLY_COMMANDS.contains(&r[0]), "{r:?}"),
                    Sent::SetFeature(f) => assert_eq!(f[0], 0x83),
                    Sent::GetFeature => {}
                }
            }
        }
    }
}

#[cfg(windows)]
pub use hid::Hid;

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;
    use crate::model::tests::valid_image;
    use crate::model::{AppState, SlotState};

    /// Run `f` with a wake that records every result.
    pub(crate) fn collect(
        f: impl FnOnce(&dyn Fn(DeviceResult) -> bool) -> bool,
    ) -> Vec<DeviceResult> {
        let out = RefCell::new(Vec::new());
        let wake = |r| {
            out.borrow_mut().push(r);
            true
        };
        assert!(f(&wake));
        out.into_inner()
    }

    /// What a fake keyboard was asked, shared with the test.
    type Log = Arc<Mutex<Vec<String>>>;

    /// A fake keyboard: valid slots, and a queue of errors to inject.
    struct Fake {
        log: Log,
        fail_slot: Option<Slot>,
        panic: bool,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.log.lock().unwrap().push("close".into());
        }
    }

    impl ReadOnly for Fake {
        fn read_firmware(&mut self) -> Result<String, String> {
            self.log.lock().unwrap().push("90".into());
            if self.panic {
                panic!("fake keyboard fell over");
            }
            Ok("1.19.7".into())
        }
        fn read_layout(&mut self) -> Result<u8, String> {
            self.log.lock().unwrap().push("F2".into());
            Ok(1)
        }
        fn read_region(&mut self) -> Result<u8, String> {
            self.log.lock().unwrap().push("F5".into());
            Ok(1)
        }
        fn read_slot_image(&mut self, slot: Slot) -> Result<Vec<u8>, String> {
            self.log
                .lock()
                .unwrap()
                .push(format!("83 {}", slot.index()));
            if self.fail_slot == Some(slot) {
                self.fail_slot = None;
                return Err("HID error: device disconnected".into());
            }
            Ok(valid_image(&format!("fake {}", slot.index())))
        }
    }

    struct FakeBackend {
        log: Log,
        /// Results of successive opens: `None` opens, `Some(e)` fails with `e`.
        opens: VecDeque<Option<String>>,
        fail_slot: Option<Slot>,
        /// The next keyboard opened panics in its firmware read.
        panic: bool,
    }

    impl FakeBackend {
        fn new(log: &Log) -> FakeBackend {
            FakeBackend {
                log: log.clone(),
                opens: VecDeque::new(),
                fail_slot: None,
                panic: false,
            }
        }
    }

    impl Backend for FakeBackend {
        type Device = Fake;
        fn open(&mut self) -> Result<Fake, String> {
            self.log.lock().unwrap().push("open".into());
            match self.opens.pop_front().flatten() {
                Some(e) => Err(e),
                None => Ok(Fake {
                    log: self.log.clone(),
                    fail_slot: self.fail_slot.take(),
                    panic: std::mem::take(&mut self.panic),
                }),
            }
        }
        fn warning(&mut self) -> Option<String> {
            Some("GG running".into())
        }
    }

    fn apply_all(results: Vec<DeviceResult>) -> AppState {
        let mut s = AppState::new();
        for r in results {
            s.apply(r);
        }
        s
    }

    #[test]
    fn a_read_identifies_then_reads_five_slots_in_order() {
        let log = Log::default();
        let mut b = FakeBackend::new(&log);
        let r = collect(|w| read_all(&mut b, w));
        assert_eq!(r.first(), Some(&DeviceResult::Started));
        assert_eq!(r.last(), Some(&DeviceResult::Finished));
        assert_eq!(r.len(), 8);
        assert_eq!(
            *log.lock().unwrap(),
            [
                "open", "90", "F2", "F5", "83 0", "83 1", "83 2", "83 3", "83 4", "close"
            ]
        );
        let s = apply_all(r);
        assert!(s.slots.iter().all(|x| matches!(x, SlotState::Valid { .. })));
        assert_eq!(s.warning_line(), Some("GG running"));
    }

    #[test]
    fn each_read_opens_the_keyboard_and_closes_it_before_finished() {
        let log = Log::default();
        let mut b = FakeBackend::new(&log);
        let wake = |r| {
            if r == DeviceResult::Finished {
                log.lock().unwrap().push("finished".into());
            }
            true
        };
        assert!(read_all(&mut b, &wake));
        assert!(read_all(&mut b, &wake));
        let log = log.lock().unwrap();
        assert_eq!(log.iter().filter(|l| *l == "open").count(), 2);
        assert_eq!(log.iter().filter(|l| *l == "close").count(), 2);
        let ends: Vec<&str> = log
            .iter()
            .filter(|l| ["open", "close", "finished"].contains(&l.as_str()))
            .map(String::as_str)
            .collect();
        assert_eq!(
            ends,
            ["open", "close", "finished", "open", "close", "finished"]
        );
    }

    #[test]
    fn an_open_failure_reports_and_reads_no_slot() {
        let log = Log::default();
        let mut b = FakeBackend::new(&log);
        b.opens
            .push_back(Some("no Apex Pro TKL (2022) (USB 1038:1628) found".into()));
        let r = collect(|w| read_all(&mut b, w));
        assert_eq!(r.len(), 3);
        let s = apply_all(r);
        assert_eq!(
            s.status_line(),
            "Error: no Apex Pro TKL (2022) (USB 1038:1628) found"
        );
        assert!(s.can_read());
    }

    #[test]
    fn a_failed_slot_stops_the_read_closes_the_keyboard_and_the_next_read_reopens() {
        let log = Log::default();
        let mut b = FakeBackend::new(&log);
        b.fail_slot = Some(Slot::Slot2);
        let r = collect(|w| read_all(&mut b, w));
        // Started, Info, slots 0..=2, Finished.
        assert_eq!(r.len(), 6);
        assert_eq!(
            log.lock().unwrap().last().map(String::as_str),
            Some("close")
        );
        let s = apply_all(r);
        assert!(matches!(s.slots[2], SlotState::ReadFailed(_)));
        assert_eq!(s.slots[3], SlotState::Unread);
        assert!(s.status_line().contains("slot 2: HID error"));

        let r = collect(|w| read_all(&mut b, w));
        assert_eq!(r.len(), 8);
        assert_eq!(
            log.lock().unwrap().iter().filter(|l| *l == "open").count(),
            2
        );
    }

    #[test]
    fn the_thread_answers_through_the_wake_and_ends_when_nobody_listens() {
        let log = Log::default();
        let (tx, rx) = mpsc::channel();
        let t = DeviceThread::spawn(FakeBackend::new(&log), move |r| tx.send(r).is_ok()).unwrap();
        assert!(t.request(Request::ReadAll));
        let mut got = Vec::new();
        loop {
            let r = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("a result within 5 s");
            let done = r == DeviceResult::Finished;
            got.push(r);
            if done {
                break;
            }
        }
        assert_eq!(got.len(), 8);
        // The receiver goes away: the next read's first wake fails and the thread ends, after
        // which requests are refused.
        drop(rx);
        assert!(t.request(Request::ReadAll));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while t.request(Request::ReadAll) {
            assert!(std::time::Instant::now() < deadline, "thread did not end");
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_panicking_read_reports_an_error_and_still_finishes() {
        let log = Log::default();
        let mut b = FakeBackend::new(&log);
        b.panic = true;
        let r = collect(|w| guarded(&w, || read_all(&mut b, w)));
        assert_eq!(r.first(), Some(&DeviceResult::Started));
        assert_eq!(r.last(), Some(&DeviceResult::Finished));
        assert!(
            matches!(&r[r.len() - 2], DeviceResult::Failed(e) if e.contains("fake keyboard fell over")),
            "{r:?}"
        );
        assert_eq!(
            log.lock().unwrap().last().map(String::as_str),
            Some("close"),
            "unwinding closed it"
        );
        let mut s = AppState::new();
        assert!(s.begin_read());
        for x in r {
            s.apply(x);
        }
        assert!(s.can_read());
        assert!(
            s.status_line().contains("failed unexpectedly"),
            "{}",
            s.status_line()
        );
        // The next read works.
        assert_eq!(collect(|w| guarded(&w, || read_all(&mut b, w))).len(), 8);
    }

    #[test]
    fn the_thread_survives_a_panic() {
        let log = Log::default();
        let mut b = FakeBackend::new(&log);
        b.panic = true;
        let (tx, rx) = mpsc::channel();
        let t = DeviceThread::spawn(b, move |r| tx.send(r).is_ok()).unwrap();
        for expected_len in [3, 8] {
            assert!(t.request(Request::ReadAll));
            let mut n = 0;
            loop {
                let r = rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("a result within 5 s");
                n += 1;
                if r == DeviceResult::Finished {
                    break;
                }
            }
            assert_eq!(n, expected_len);
        }
    }

    #[test]
    fn only_equal_requests_are_merged() {
        let (tx, rx) = mpsc::channel();
        let mut queue = VecDeque::new();
        for r in [1, 1, 2, 1, 3, 2] {
            tx.send(r).unwrap();
        }
        assert_eq!(next_request(&rx, &mut queue), Some(1));
        // The other 1s were merged into it; 2 and 3 keep their order.
        assert_eq!(next_request(&rx, &mut queue), Some(2));
        assert_eq!(next_request(&rx, &mut queue), Some(3));
        tx.send(3).unwrap();
        assert_eq!(next_request(&rx, &mut queue), Some(3));
        drop(tx);
        assert_eq!(next_request(&rx, &mut queue), None);
    }

    #[test]
    fn a_dropped_handle_sends_nothing_more() {
        // A keyboard whose slot read blocks until the test lets it go, like a HID call that
        // hangs.
        struct Hangs(Arc<Mutex<()>>, Log);
        impl ReadOnly for Hangs {
            fn read_firmware(&mut self) -> Result<String, String> {
                Ok("1.19.7".into())
            }
            fn read_layout(&mut self) -> Result<u8, String> {
                Ok(1)
            }
            fn read_region(&mut self) -> Result<u8, String> {
                Ok(1)
            }
            fn read_slot_image(&mut self, slot: Slot) -> Result<Vec<u8>, String> {
                self.1.lock().unwrap().push(format!("83 {}", slot.index()));
                drop(self.0.lock().unwrap());
                Ok(valid_image("late"))
            }
        }
        struct Stuck(Arc<Mutex<()>>, Log);
        impl Backend for Stuck {
            type Device = Hangs;
            fn open(&mut self) -> Result<Hangs, String> {
                Ok(Hangs(self.0.clone(), self.1.clone()))
            }
        }
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().unwrap();
        let log = Log::default();
        let (tx, rx) = mpsc::channel();
        let t = DeviceThread::spawn(Stuck(gate.clone(), log.clone()), move |r| {
            tx.send(r).is_ok()
        })
        .unwrap();
        assert!(t.request(Request::ReadAll));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok(DeviceResult::Started)
        );
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok(DeviceResult::Info(Ok(_)))
        ));
        // The window gives up on it, then the stuck call returns.
        drop(t);
        drop(held);
        // Nothing more arrives, no other slot is read, and the thread ends (dropping the sender).
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert_eq!(*log.lock().unwrap(), ["83 0"]);
    }
}
