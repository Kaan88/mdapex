//! Checks for other software talking to the keyboard.

/// Executable name prefixes of SteelSeries software that sends commands to the keyboard.
pub const STEELSERIES_PREFIXES: &[&str] = &["steelseriesgg", "steelseriesengine", "steelseriesprism"];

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
    let out = std::process::Command::new("tasklist").args(["/FO", "CSV", "/NH"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut names: Vec<String> = text
        .lines()
        .filter_map(|l| l.split(',').next())
        .map(|n| n.trim_matches('"').to_string())
        .filter(|n| is_steelseries(n))
        .collect();
    names.sort();
    names.dedup();
    Some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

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
