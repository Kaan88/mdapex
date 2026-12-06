//! `mdapex dump`: back up all five slots.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use mdapex_proto::crc::stm32_crc;
use mdapex_proto::flash::Slot;
use mdapex_proto::profile::{CRC_OFFSET, Profile};

use crate::Result;

fn default_dir() -> Result<PathBuf> {
    let base = std::env::var_os("APPDATA").ok_or("APPDATA is not set; pass --out")?;
    Ok(PathBuf::from(base).join("mdapex").join("backups").join(crate::time::now_stamp()))
}

/// Write via a temporary file and rename, then read back and compare.
pub fn write_verified(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    if fs::read(path)? != bytes {
        return Err(format!("{} did not read back identically", path.display()).into());
    }
    Ok(())
}

fn slot_file(dir: &Path, slot: Slot) -> PathBuf {
    dir.join(format!("slot{}.bin", slot.index()))
}

pub fn run(out: Option<PathBuf>) -> Result<()> {
    let dir = match out {
        Some(d) => d,
        None => default_dir()?,
    };
    if Slot::ALL.iter().any(|s| slot_file(&dir, *s).exists()) || dir.join("manifest.txt").exists() {
        return Err(format!("{} already holds a backup; not overwriting", dir.display()).into());
    }

    let mut kb = crate::open()?;
    let fw = kb.firmware_version()?;
    let layout = kb.layout()?;
    let region = kb.region()?;
    let mut images = Vec::new();
    for slot in Slot::ALL {
        eprint!("reading slot {} ...", slot.index());
        let image = kb.read_slot(slot)?;
        eprintln!(" done");
        images.push((slot, image));
    }
    drop(kb);

    fs::create_dir_all(&dir)?;
    let mut manifest = format!(
        "mdapex {} dump\ncreated {}\nfirmware {fw}\nlayout {layout}\nregion {region}\n\n",
        env!("CARGO_PKG_VERSION"),
        crate::time::now_stamp()
    );
    let mut bad = 0;
    for (slot, image) in &images {
        let file = slot_file(&dir, *slot);
        write_verified(&file, image)?;
        let stored = u32::from_le_bytes(image[CRC_OFFSET..CRC_OFFSET + 4].try_into()?);
        let line = match Profile::parse(image) {
            Ok(p) => format!("ok   crc {stored:08x}  name {:?}", p.name()),
            Err(e) => {
                bad += 1;
                let computed = stm32_crc(&image[..CRC_OFFSET]).unwrap_or(0);
                format!("BAD  crc {stored:08x} (computed {computed:08x})  {e}")
            }
        };
        let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
        println!("{name}  {line}");
        manifest.push_str(&format!("{name}  {} bytes  {line}\n", image.len()));
    }
    write_verified(&dir.join("manifest.txt"), manifest.as_bytes())?;
    println!("backup in {}", dir.display());
    if bad > 0 {
        return Err(format!("{bad} slot(s) did not parse; their raw bytes are saved anyway").into());
    }
    Ok(())
}
