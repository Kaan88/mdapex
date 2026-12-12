//! The device thread: the only place the keyboard is touched (DESIGN 7, "Threading"). The UI
//! thread sends a [`Request`] over an `mpsc` channel; the thread answers with
//! [`DeviceResult`]s through a wake closure (in the window, `host::Proxy::send`).
//!
//! The thread can only call the four reads of [`ReadOnly`]: firmware (`90`), layout (`F2`),
//! region (`F5`) and a slot read (`83`). On Windows they are implemented by
//! `mdapex_device::Keyboard`, the read-only session; `LiveKeyboard` and anything that writes RAM
//! or flash is not reachable from here.
//!
//! The keyboard is opened on the thread at the first read and kept open; any error drops it, so
//! the next read opens it again (a cable pulled and plugged back in needs no restart).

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

/// The UI thread's handle. Dropping it closes the channel and the thread ends after the request it
/// is working on.
pub struct DeviceThread {
    tx: Sender<Request>,
    _thread: JoinHandle<()>,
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
        let thread = std::thread::Builder::new()
            .name("mdapex-device".into())
            .spawn(move || run(backend, rx, wake))?;
        Ok(DeviceThread {
            tx,
            _thread: thread,
        })
    }

    /// Queue a request; false if the thread has ended.
    pub fn request(&self, r: Request) -> bool {
        self.tx.send(r).is_ok()
    }
}

fn run<B: Backend, W: Fn(DeviceResult) -> bool>(mut backend: B, rx: Receiver<Request>, wake: W) {
    let mut device: Option<B::Device> = None;
    while let Ok(request) = rx.recv() {
        // Requests that queued up while a read ran ask for the same thing: one read serves all.
        while rx.try_recv().is_ok() {}
        let keep_going = match request {
            Request::ReadAll => read_all(&mut backend, &mut device, &wake),
        };
        if !keep_going {
            return;
        }
    }
}

/// One read: `Started`, `Info`, the five slots (stopping at the first failure), `Finished`.
/// Returns false when `wake` says nobody listens.
fn read_all<B: Backend>(
    backend: &mut B,
    device: &mut Option<B::Device>,
    wake: &(impl Fn(DeviceResult) -> bool + ?Sized),
) -> bool {
    if !wake(DeviceResult::Started) {
        return false;
    }
    let warning = backend.warning();
    let info = match device {
        Some(d) => identify(d, warning),
        None => match backend.open() {
            Ok(d) => identify(device.insert(d), warning),
            Err(e) => Err(e),
        },
    };
    let ok = info.is_ok();
    if !ok {
        *device = None;
    }
    if !wake(DeviceResult::Info(info)) {
        return false;
    }
    if let (true, Some(d)) = (ok, device.as_mut()) {
        for slot in Slot::ALL {
            let image = d.read_slot_image(slot);
            let failed = image.is_err();
            if !wake(DeviceResult::Slot { slot, image }) {
                return false;
            }
            if failed {
                *device = None;
                break;
            }
        }
    }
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

        use super::super::tests::collect;
        use super::super::*;

        struct Mock;
        impl Backend for Mock {
            type Device = Keyboard<MockTransport>;
            fn open(&mut self) -> Result<Self::Device, String> {
                Ok(Keyboard::new(MockTransport::valid_profiles(), Pacing::NONE))
            }
        }

        #[test]
        fn a_read_against_the_mock_sends_only_read_only_commands() {
            let mut device = None;
            let results = collect(|w| read_all(&mut Mock, &mut device, w));
            assert_eq!(results.len(), 8);
            let sent = device.unwrap().into_transport();
            for s in sent.sent() {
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
    }

    impl ReadOnly for Fake {
        fn read_firmware(&mut self) -> Result<String, String> {
            self.log.lock().unwrap().push("90".into());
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
    }

    impl FakeBackend {
        fn new(log: &Log) -> FakeBackend {
            FakeBackend {
                log: log.clone(),
                opens: VecDeque::new(),
                fail_slot: None,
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
        let mut device = None;
        let r = collect(|w| read_all(&mut b, &mut device, w));
        assert_eq!(r.first(), Some(&DeviceResult::Started));
        assert_eq!(r.last(), Some(&DeviceResult::Finished));
        assert_eq!(r.len(), 8);
        assert_eq!(
            *log.lock().unwrap(),
            [
                "open", "90", "F2", "F5", "83 0", "83 1", "83 2", "83 3", "83 4"
            ]
        );
        let s = apply_all(r);
        assert!(s.slots.iter().all(|x| matches!(x, SlotState::Valid { .. })));
        assert_eq!(s.warning_line(), Some("GG running"));
        assert!(device.is_some(), "kept open for the next read");
    }

    #[test]
    fn a_second_read_reuses_the_open_keyboard() {
        let log = Log::default();
        let mut b = FakeBackend::new(&log);
        let mut device = None;
        collect(|w| read_all(&mut b, &mut device, w));
        collect(|w| read_all(&mut b, &mut device, w));
        assert_eq!(
            log.lock().unwrap().iter().filter(|l| *l == "open").count(),
            1
        );
    }

    #[test]
    fn an_open_failure_reports_and_reads_no_slot() {
        let log = Log::default();
        let mut b = FakeBackend::new(&log);
        b.opens
            .push_back(Some("no Apex Pro TKL (2022) (USB 1038:1628) found".into()));
        let mut device = None;
        let r = collect(|w| read_all(&mut b, &mut device, w));
        assert_eq!(r.len(), 3);
        assert!(device.is_none());
        let s = apply_all(r);
        assert_eq!(
            s.status_line(),
            "Error: no Apex Pro TKL (2022) (USB 1038:1628) found"
        );
        assert!(s.can_read());
    }

    #[test]
    fn a_failed_slot_stops_the_read_drops_the_keyboard_and_the_next_read_reopens() {
        let log = Log::default();
        let mut b = FakeBackend::new(&log);
        b.fail_slot = Some(Slot::Slot2);
        let mut device = None;
        let r = collect(|w| read_all(&mut b, &mut device, w));
        // Started, Info, slots 0..=2, Finished.
        assert_eq!(r.len(), 6);
        assert!(device.is_none());
        let s = apply_all(r);
        assert!(matches!(s.slots[2], SlotState::ReadFailed(_)));
        assert_eq!(s.slots[3], SlotState::Unread);
        assert!(s.status_line().contains("slot 2: HID error"));

        let r = collect(|w| read_all(&mut b, &mut device, w));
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
}
