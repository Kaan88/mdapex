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

#[cfg(windows)]
fn process_names() -> Option<Vec<String>> {
    // Full path: a bare "tasklist" would resolve through the current directory first.
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let exe = std::path::PathBuf::from(root)
        .join("System32")
        .join("tasklist.exe");
    // CREATE_NO_WINDOW: a GUI-subsystem caller (mdapex-gui) would otherwise flash a console.
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new(exe)
        .args(["/FO", "CSV", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let names: Vec<String> = text
        .lines()
        .filter_map(|l| l.split(',').next())
        .map(|n| n.trim_matches('"').to_string())
        .filter(|n| !n.is_empty())
        .collect();
    // tasklist always lists at least itself and the System process; an empty list means the
    // output was not what this parser expects.
    (!names.is_empty()).then_some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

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
