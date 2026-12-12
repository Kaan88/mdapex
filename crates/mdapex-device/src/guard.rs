//! Checks for other software talking to the keyboard.

use crate::{Error, Result};

/// Executable name prefixes of SteelSeries software that sends commands to the keyboard.
pub const STEELSERIES_PREFIXES: &[&str] =
    &["steelseriesgg", "steelseriesengine", "steelseriesprism"];

/// Whether a process image name belongs to SteelSeries GG / Engine / Prism.
pub fn is_steelseries(image_name: &str) -> bool {
    let lower = image_name.to_ascii_lowercase();
    STEELSERIES_PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// Names of running SteelSeries GG / Engine / Prism processes, deduplicated and sorted.
/// Reads are still possible while they run (GG only talks to the keyboard at start-up and when
/// saving), but replies can get mixed up; writes must refuse.
///
/// Returns `None` if the process list could not be read.
pub fn steelseries_processes() -> Option<Vec<String>> {
    let mut names: Vec<String> = process_names()?
        .into_iter()
        .filter(|n| is_steelseries(n))
        .collect();
    names.sort();
    names.dedup();
    Some(names)
}

/// Lists the names of running processes that could talk to the keyboard; `None` if the list
/// could not be read. The real one is [`steelseries_processes`]; tests pass a fake.
pub type ProcessProbe = fn() -> Option<Vec<String>>;

/// Whether a process image name is any SteelSeries program. Stricter than [`is_steelseries`]:
/// used before writes, where a false refusal costs a retry and a false pass can corrupt state.
pub fn is_any_steelseries(image_name: &str) -> bool {
    image_name.to_ascii_lowercase().starts_with("steelseries")
}

/// Names of running SteelSeries processes of any kind (GG, GGClient, GGEZ, Engine, Prism,
/// Sonar ...), deduplicated and sorted. `None` if the process list could not be read.
pub fn any_steelseries_processes() -> Option<Vec<String>> {
    let mut names: Vec<String> = process_names()?
        .into_iter()
        .filter(|n| is_any_steelseries(n))
        .collect();
    names.sort();
    names.dedup();
    Some(names)
}

/// The write gate's process check: **refuses** (an error, not a warning) when any SteelSeries
/// process is running, and also when the process list cannot be read (fail closed).
pub fn require_no_steelseries(probe: ProcessProbe) -> Result<()> {
    match probe() {
        None => Err(Error::ProcessCheckFailed),
        Some(p) if !p.is_empty() => Err(Error::SteelSeriesRunning(p)),
        Some(_) => Ok(()),
    }
}

/// No process lister off Windows: `None`, so the write gate refuses (fail closed).
#[cfg(not(windows))]
fn process_names() -> Option<Vec<String>> {
    None
}

#[cfg(any(windows, test))]
fn bounded_probe<T: Send + 'static>(
    busy: &'static std::sync::atomic::AtomicBool,
    timeout: std::time::Duration,
    probe: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    use std::sync::atomic::Ordering;
    use std::time::Instant;
    let deadline = Instant::now() + timeout;
    if busy.swap(true, Ordering::AcqRel) {
        return None;
    }
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    if std::thread::Builder::new()
        .name("mdapex-process-probe".into())
        .spawn(move || {
            let result = probe();
            busy.store(false, Ordering::Release);
            let _ = send.send(result);
        })
        .is_err()
    {
        busy.store(false, Ordering::Release);
        return None;
    }
    let remaining = deadline.checked_duration_since(Instant::now())?;
    let result = receive.recv_timeout(remaining).ok().flatten();
    (Instant::now() <= deadline).then_some(result).flatten()
}

#[cfg(windows)]
fn process_names() -> Option<Vec<String>> {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;
    static BUSY: AtomicBool = AtomicBool::new(false);
    bounded_probe(&BUSY, Duration::from_millis(500), windows::process_names)
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, GetLastError, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    pub(super) fn process_names() -> Option<Vec<String>> {
        // SAFETY: flags select the process snapshot and the returned handle is owned on success.
        let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: the successful API call transfers ownership of the handle.
        let _snapshot = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        // SAFETY: the snapshot is open and entry is a writable structure with its size set.
        if unsafe { Process32FirstW(handle, &mut entry) } == 0 {
            return None;
        }
        let mut names = Vec::new();
        loop {
            let end = entry.szExeFile.iter().position(|&word| word == 0)?;
            names.push(String::from_utf16_lossy(&entry.szExeFile[..end]));
            // SAFETY: same live handle and size-initialized structure as Process32FirstW.
            if unsafe { Process32NextW(handle, &mut entry) } == 0 {
                // SAFETY: GetLastError reads the immediately preceding API call's thread status.
                return (unsafe { GetLastError() } == ERROR_NO_MORE_FILES).then_some(names);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_process_probe_times_out_and_refuses_a_second_worker() {
        use std::sync::{atomic::AtomicBool, mpsc};
        use std::time::Duration;
        static BUSY: AtomicBool = AtomicBool::new(false);
        let (release, wait) = mpsc::channel::<bool>();
        let observed = bounded_probe(&BUSY, Duration::from_millis(20), move || {
            Some(wait.recv().unwrap())
        });
        assert_eq!(observed, None);
        assert_eq!(
            bounded_probe::<()>(&BUSY, Duration::from_millis(20), || panic!(
                "extra probe worker"
            )),
            None
        );
        release.send(true).unwrap();
    }

    #[test]
    fn write_gate_refuses_steelseries_and_unknown() {
        assert!(require_no_steelseries(|| Some(vec![])).is_ok());
        assert!(matches!(
            require_no_steelseries(|| Some(vec!["SteelSeriesGGClient.exe".into()])),
            Err(Error::SteelSeriesRunning(p)) if p == ["SteelSeriesGGClient.exe"]
        ));
        assert!(matches!(
            require_no_steelseries(|| None),
            Err(Error::ProcessCheckFailed)
        ));
        assert!(is_any_steelseries("SteelSeriesGGEZ.exe"));
        assert!(is_any_steelseries("SteelSeriesSonar.exe"));
        assert!(!is_any_steelseries("explorer.exe"));
    }

    #[cfg(not(windows))]
    #[test]
    fn off_windows_the_probe_fails_closed() {
        assert_eq!(steelseries_processes(), None);
        assert_eq!(any_steelseries_processes(), None);
        assert!(matches!(
            require_no_steelseries(any_steelseries_processes),
            Err(Error::ProcessCheckFailed)
        ));
    }

    #[test]
    fn matches_steelseries_images_only() {
        assert!(is_steelseries("SteelSeriesGG.exe"));
        assert!(is_steelseries("SteelSeriesGGClient.exe"));
        assert!(is_steelseries("SteelSeriesEngine.exe"));
        assert!(is_steelseries("steelseriesprism.exe"));
        assert!(!is_steelseries("explorer.exe"));
        assert!(!is_steelseries("SteelSeriesSonar.exe"));
    }
}
