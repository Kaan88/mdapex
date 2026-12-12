//! `mdapex dump`: back up all five slots. `mdapex verify-backup`: check a backup folder.

use std::path::{Path, PathBuf};

use mdapex_device::backup::{Backup, BackupError, DeviceInfo, describe_image, slot_file_name};
use mdapex_proto::flash::Slot;

use crate::Result;

pub(crate) fn default_dir() -> Result<PathBuf> {
    // An empty APPDATA would silently turn this into a path relative to the current folder.
    let base = std::env::var_os("APPDATA")
        .filter(|v| !v.is_empty())
        .ok_or("APPDATA is not set; pass --out")?;
    Ok(PathBuf::from(base)
        .join("mdapex")
        .join("backups")
        .join(crate::time::now_stamp()))
}

pub fn run(out: Option<PathBuf>) -> Result<()> {
    let dir = match out {
        Some(d) => d,
        None => default_dir()?,
    };
    if Backup::holds_backup(&dir) {
        return Err(BackupError::Exists(dir).into());
    }

    let mut kb = crate::open()?;
    let device = DeviceInfo {
        firmware: kb.firmware_version()?,
        layout: kb.layout()?,
        region: kb.region()?,
        unit_id: kb.unit_id().map(str::to_owned),
    };
    let mut images: [Vec<u8>; 5] = Default::default();
    for (slot, image) in Slot::ALL.iter().zip(images.iter_mut()) {
        eprint!("reading slot {} ...", slot.index());
        *image = kb.read_slot(*slot)?;
        eprintln!(" done");
    }
    drop(kb);

    let tool = format!("mdapex {}", env!("CARGO_PKG_VERSION"));
    let backup = Backup::create(&dir, images, &device, &crate::time::now_stamp(), &tool)?;
    report(&backup, "their raw bytes are saved anyway")
}

/// Print one line per slot; fail if any slot did not parse.
fn report(backup: &Backup, note: &str) -> Result<()> {
    let mut bad = 0;
    for slot in Slot::ALL {
        let line = describe_image(backup.image(slot));
        if line.starts_with("BAD") {
            bad += 1;
        }
        println!("{}  {line}", slot_file_name(slot));
    }
    println!("backup in {}", backup.dir().display());
    if bad > 0 {
        return Err(format!("{bad} slot(s) did not parse; {note}").into());
    }
    Ok(())
}

/// `mdapex verify-backup <dir>`: the manifest present, every slot file present, 12500 bytes and
/// matching the CRC-32 the manifest recorded, and whether it parses. Reads files only.
pub fn verify(dir: &Path) -> Result<()> {
    let backup = Backup::load(dir)?;
    let info = backup.info();
    println!("written by {}  created {}", info.tool, info.created);
    println!(
        "firmware {}  layout {}  region {}",
        info.device.firmware, info.device.layout, info.device.region
    );
    if let Some(id) = &info.device.unit_id {
        println!("unit {id}");
    }
    report(
        &backup,
        "the files match the manifest, but restoring them would not give a valid profile",
    )
}
