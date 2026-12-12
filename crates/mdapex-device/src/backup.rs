//! The on-disk backup store (DESIGN section 5, step 5).
//!
//! A backup is one folder holding the five slot images as read from the keyboard
//! (`slot0.bin` .. `slot4.bin`, 12500 bytes each, unvalidated so a damaged slot is kept too) and a
//! `manifest.txt` describing them. Rules:
//! - files are written through a temporary file, renamed, then read back and compared;
//! - a folder that already holds a backup is never written into, and nothing here deletes files;
//! - a loaded backup checks every image's length, and [`Backup::verify_slot`] re-reads a slot file
//!   from disk and compares it with the bytes in memory. The flash-write path refuses a slot whose
//!   backup does not verify.
//!
//! This module only touches files. It never talks to the keyboard.

use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use mdapex_proto::crc::stm32_crc;
use mdapex_proto::flash::{IMAGE_LEN, Slot};
use mdapex_proto::profile::{CRC_OFFSET, Profile};

/// Name of the manifest file in a backup folder.
pub const MANIFEST: &str = "manifest.txt";

/// What went wrong with a backup. Kept apart from [`crate::Error`]: no keyboard is involved.
#[derive(Debug)]
pub enum BackupError {
    Io { path: PathBuf, source: std::io::Error },
    /// The folder already holds slot files or a manifest.
    Exists(PathBuf),
    /// A file did not read back as written, or no longer matches the bytes in memory.
    Mismatch(PathBuf),
    /// A slot file has the wrong size.
    Length { path: PathBuf, len: usize },
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackupError::Io { path, source } => write!(f, "{}: {source}", path.display()),
            BackupError::Exists(p) => write!(f, "{} already holds a backup; not overwriting", p.display()),
            BackupError::Mismatch(p) => write!(f, "{} does not match the bytes read from the keyboard", p.display()),
            BackupError::Length { path, len } => {
                write!(f, "{} is {len} bytes, expected {IMAGE_LEN}", path.display())
            }
        }
    }
}

impl std::error::Error for BackupError {}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> BackupError + '_ {
    move |source| BackupError::Io { path: path.to_path_buf(), source }
}

/// Write `bytes` to `path` via a temporary file and a rename, then read it back and compare.
pub fn write_verified(path: &Path, bytes: &[u8]) -> Result<(), BackupError> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = fs::File::create(&tmp).map_err(io(&tmp))?;
        f.write_all(bytes).map_err(io(&tmp))?;
        f.sync_all().map_err(io(&tmp))?;
    }
    fs::rename(&tmp, path).map_err(io(path))?;
    if fs::read(path).map_err(io(path))? != bytes {
        return Err(BackupError::Mismatch(path.to_path_buf()));
    }
    Ok(())
}

/// File name of a slot's image inside a backup folder.
pub fn slot_file_name(slot: Slot) -> String {
    format!("slot{}.bin", slot.index())
}

/// Where the keyboard's identity came from when the backup was made (for the manifest).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub firmware: String,
    pub layout: u8,
    pub region: u8,
}

/// How a slot image parsed, one line of the manifest.
pub fn describe_image(image: &[u8]) -> String {
    if image.len() != IMAGE_LEN {
        return format!("BAD  {} bytes", image.len());
    }
    let stored = u32::from_le_bytes(image[CRC_OFFSET..CRC_OFFSET + 4].try_into().expect("4 bytes"));
    match Profile::parse(image) {
        Ok(p) => format!("ok   crc {stored:08x}  name {:?}", p.name()),
        Err(e) => {
            let computed = stm32_crc(&image[..CRC_OFFSET]).unwrap_or(0);
            format!("BAD  crc {stored:08x} (computed {computed:08x})  {e}")
        }
    }
}

/// A backup of all five slots, on disk and in memory.
#[derive(Clone, Debug)]
pub struct Backup {
    dir: PathBuf,
    images: [Vec<u8>; 5],
}

impl Backup {
    /// Store five slot images (index order 0..=4, as read from the keyboard) in `dir`, which may
    /// not exist yet but must not already hold a backup. Every file is read back after writing.
    /// `created` and `tool` go into the manifest as given.
    pub fn create(
        dir: &Path,
        images: [Vec<u8>; 5],
        device: &DeviceInfo,
        created: &str,
        tool: &str,
    ) -> Result<Backup, BackupError> {
        for (slot, image) in Slot::ALL.iter().zip(&images) {
            if image.len() != IMAGE_LEN {
                return Err(BackupError::Length { path: dir.join(slot_file_name(*slot)), len: image.len() });
            }
        }
        if Self::holds_backup(dir) {
            return Err(BackupError::Exists(dir.to_path_buf()));
        }
        fs::create_dir_all(dir).map_err(io(dir))?;
        let mut manifest = format!(
            "{tool} backup\ncreated {created}\nfirmware {}\nlayout {}\nregion {}\n\n",
            device.firmware, device.layout, device.region
        );
        for (slot, image) in Slot::ALL.iter().zip(&images) {
            let name = slot_file_name(*slot);
            write_verified(&dir.join(&name), image)?;
            manifest.push_str(&format!("{name}  {} bytes  {}\n", image.len(), describe_image(image)));
        }
        write_verified(&dir.join(MANIFEST), manifest.as_bytes())?;
        Ok(Backup { dir: dir.to_path_buf(), images })
    }

    /// Whether `dir` already holds any slot file or a manifest.
    pub fn holds_backup(dir: &Path) -> bool {
        dir.join(MANIFEST).exists() || Slot::ALL.iter().any(|s| dir.join(slot_file_name(*s)).exists())
    }

    /// Load a backup folder. Every slot file must exist and be 12500 bytes; the images are not
    /// required to parse (a damaged slot's backup is still its backup).
    pub fn load(dir: &Path) -> Result<Backup, BackupError> {
        let mut images: [Vec<u8>; 5] = Default::default();
        for (slot, image) in Slot::ALL.iter().zip(images.iter_mut()) {
            let path = dir.join(slot_file_name(*slot));
            let bytes = fs::read(&path).map_err(io(&path))?;
            if bytes.len() != IMAGE_LEN {
                return Err(BackupError::Length { path, len: bytes.len() });
            }
            *image = bytes;
        }
        Ok(Backup { dir: dir.to_path_buf(), images })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The image of one slot, as it was read from the keyboard.
    pub fn image(&self, slot: Slot) -> &[u8] {
        &self.images[slot.index() as usize]
    }

    /// Path of one slot's file.
    pub fn slot_path(&self, slot: Slot) -> PathBuf {
        self.dir.join(slot_file_name(slot))
    }

    /// Read the slot's file again and require it to equal the image in memory. The write path
    /// calls this right before it erases that slot.
    pub fn verify_slot(&self, slot: Slot) -> Result<(), BackupError> {
        let path = self.slot_path(slot);
        let on_disk = fs::read(&path).map_err(io(&path))?;
        if on_disk != self.image(slot) {
            return Err(BackupError::Mismatch(path));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MockTransport;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let n = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let p = std::env::temp_dir().join(format!("mdapex-test-{tag}-{}-{n}", std::process::id()));
            TempDir(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn images(mock: &MockTransport) -> [Vec<u8>; 5] {
        std::array::from_fn(|i| mock.slot(Slot::ALL[i]).to_vec())
    }

    fn info() -> DeviceInfo {
        DeviceInfo { firmware: "1.19.7".into(), layout: 1, region: 1 }
    }

    #[test]
    fn create_then_load_round_trips() {
        let t = TempDir::new("roundtrip");
        let mock = MockTransport::valid_profiles();
        let b = Backup::create(&t.0, images(&mock), &info(), "20261212T000000Z", "mdapex 0.1.0").unwrap();
        let loaded = Backup::load(&t.0).unwrap();
        for s in Slot::ALL {
            assert_eq!(loaded.image(s), mock.slot(s));
            assert_eq!(b.image(s), mock.slot(s));
            loaded.verify_slot(s).unwrap();
        }
        let manifest = fs::read_to_string(t.0.join(MANIFEST)).unwrap();
        assert!(manifest.contains("firmware 1.19.7"));
        assert!(manifest.contains("slot4.bin  12500 bytes  ok   crc"));
        assert!(manifest.contains("name \"mock 4\""));
        // No temporary files are left behind.
        assert!(fs::read_dir(&t.0).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
    }

    #[test]
    fn invalid_slots_are_kept_and_marked() {
        let t = TempDir::new("invalid");
        let mock = MockTransport::synthetic();
        Backup::create(&t.0, images(&mock), &info(), "now", "mdapex").unwrap();
        let manifest = fs::read_to_string(t.0.join(MANIFEST)).unwrap();
        assert_eq!(manifest.matches("BAD  crc").count(), 5);
        assert_eq!(Backup::load(&t.0).unwrap().image(Slot::Slot2), mock.slot(Slot::Slot2));
    }

    #[test]
    fn never_writes_into_an_existing_backup() {
        let t = TempDir::new("exists");
        let mock = MockTransport::valid_profiles();
        Backup::create(&t.0, images(&mock), &info(), "1", "mdapex").unwrap();
        let before = fs::read(t.0.join("slot0.bin")).unwrap();
        let other = MockTransport::synthetic();
        assert!(matches!(
            Backup::create(&t.0, images(&other), &info(), "2", "mdapex"),
            Err(BackupError::Exists(_))
        ));
        assert_eq!(fs::read(t.0.join("slot0.bin")).unwrap(), before);
        // A lone manifest also counts as a backup.
        let t2 = TempDir::new("manifest-only");
        fs::create_dir_all(&t2.0).unwrap();
        fs::write(t2.0.join(MANIFEST), b"x").unwrap();
        assert!(Backup::holds_backup(&t2.0));
        assert!(Backup::create(&t2.0, images(&mock), &info(), "3", "mdapex").is_err());
    }

    #[test]
    fn wrong_lengths_are_refused() {
        let t = TempDir::new("length");
        let mut imgs = images(&MockTransport::valid_profiles());
        imgs[3].pop();
        assert!(matches!(Backup::create(&t.0, imgs, &info(), "1", "mdapex"), Err(BackupError::Length { .. })));
        assert!(!t.0.exists(), "nothing is created for a refused backup");

        let t2 = TempDir::new("length-load");
        Backup::create(&t2.0, images(&MockTransport::valid_profiles()), &info(), "1", "mdapex").unwrap();
        fs::write(t2.0.join("slot1.bin"), [0u8; 100]).unwrap();
        assert!(matches!(Backup::load(&t2.0), Err(BackupError::Length { .. })));
    }

    #[test]
    fn verify_catches_a_changed_or_missing_file() {
        let t = TempDir::new("verify");
        let b = Backup::create(&t.0, images(&MockTransport::valid_profiles()), &info(), "1", "mdapex").unwrap();
        let mut bytes = fs::read(b.slot_path(Slot::Slot1)).unwrap();
        bytes[100] ^= 1;
        fs::write(b.slot_path(Slot::Slot1), &bytes).unwrap();
        assert!(matches!(b.verify_slot(Slot::Slot1), Err(BackupError::Mismatch(_))));
        b.verify_slot(Slot::Slot0).unwrap();
        fs::remove_file(b.slot_path(Slot::Slot2)).unwrap();
        assert!(matches!(b.verify_slot(Slot::Slot2), Err(BackupError::Io { .. })));
    }

    #[test]
    fn missing_folder_does_not_load() {
        let t = TempDir::new("missing");
        assert!(matches!(Backup::load(&t.0), Err(BackupError::Io { .. })));
    }
}
