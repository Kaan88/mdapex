//! The on-disk backup store (DESIGN section 5, step 5).
//!
//! A backup is one folder holding the five slot images as read from the keyboard
//! (`slot0.bin` .. `slot4.bin`, 12500 bytes each, unvalidated so a damaged slot is kept too) and a
//! `manifest.txt` describing them, with a CRC-32 of every byte of each slot file. Rules:
//! - the leaf folder is created new, or must exist and be empty; every file is created with
//!   `create_new`, so nothing that already exists is ever overwritten. A file is read back and
//!   compared after it is written;
//! - the manifest is written last and doubles as the completion marker: a folder without one is
//!   not a backup and does not load;
//! - nothing here deletes files, except a file this module itself just created when writing it
//!   failed part way;
//! - a loaded backup checks every image's length and CRC-32 against the manifest, and
//!   [`Backup::verify`] re-reads the manifest and all five slot files and compares them with
//!   what the session backed up or loaded. Flash writes require the whole backup to verify.
//!
//! The read-back after writing goes through the OS file cache: the file is `sync_all`ed before it
//! is read back, but the read itself may be served from cache, and the directory entry is not
//! fsynced (Windows has no way to fsync a directory). It catches a wrong write, not a disk that
//! loses data after the fact; [`Backup::verify`] right before an erase is the later check.
//!
//! Manifest format (UTF-8 text, one item per line, fields separated by spaces):
//! ```text
//! mdapex 0.1.0 backup
//! created 20261212T000000Z
//! firmware 1.19.7
//! layout 1
//! region 1
//!
//! slot0.bin  12500 bytes  crc32 1a2b3c4d  ok   crc 0badf00d  name "..."
//! ...
//! slot4.bin  12500 bytes  crc32 ...
//! ```
//! `crc32` is the standard CRC-32 (IEEE, as zip and `crc32` print it) of the whole file; what
//! follows it is [`describe_image`], for people only.
//!
//! This module only touches files. It never talks to the keyboard.

use std::fmt;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use mdapex_proto::crc::stm32_crc;
use mdapex_proto::flash::{IMAGE_LEN, Slot};
use mdapex_proto::profile::{CRC_OFFSET, Profile};

/// Name of the manifest file in a backup folder.
pub const MANIFEST: &str = "manifest.txt";
const IDENTITY_PREVIEW: &str = "identity-preview.txt";

/// What went wrong with a backup. Kept apart from [`crate::Error`]: no keyboard is involved.
#[derive(Debug)]
pub enum BackupError {
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The folder already holds slot files or a manifest (a backup, or what an interrupted one
    /// left behind).
    Exists(PathBuf),
    /// The folder exists and holds other files; a backup is only written into an empty folder.
    NotEmpty(PathBuf),
    /// A file did not read back as written, or no longer matches what was recorded when the
    /// backup was made.
    Mismatch(PathBuf),
    /// A slot file has the wrong size.
    Length { path: PathBuf, len: usize },
    /// The folder has no manifest: the backup is incomplete or not a backup.
    ManifestMissing(PathBuf),
    /// The manifest could not be parsed.
    Manifest { path: PathBuf, reason: String },
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackupError::Io { path, source } => write!(f, "{}: {source}", path.display()),
            BackupError::Exists(p) => write!(
                f,
                "{} already holds backup files (a backup, or the remains of an interrupted one); not overwriting, choose another folder",
                p.display()
            ),
            BackupError::NotEmpty(p) => write!(
                f,
                "{} is not empty; a backup is only written into an empty folder",
                p.display()
            ),
            BackupError::Mismatch(p) => write!(
                f,
                "{} does not match what was recorded when the backup was written (changed on disk since, or did not write correctly)",
                p.display()
            ),
            BackupError::Length { path, len } => {
                write!(f, "{} is {len} bytes, expected {IMAGE_LEN}", path.display())
            }
            BackupError::ManifestMissing(p) => {
                write!(
                    f,
                    "{} is missing: the backup is incomplete or this is not a backup folder",
                    p.display()
                )
            }
            BackupError::Manifest { path, reason } => write!(f, "{}: {reason}", path.display()),
        }
    }
}

impl std::error::Error for BackupError {}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> BackupError + '_ {
    move |source| BackupError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// CRC-32 (IEEE 802.3, reflected, polynomial 0xEDB88320), the one zip and `crc32` print.
/// Covers every byte, unlike the profile's own CRC.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Create `path` (it must not exist yet), write `bytes`, sync, then read it back and compare.
/// Never overwrites: an existing file is an [`BackupError::Io`] with `AlreadyExists`. If anything
/// fails after the file was created, the file is removed again (it is this call's own).
/// The read-back is at OS-cache level; see the module docs.
pub fn write_verified(path: &Path, bytes: &[u8]) -> Result<(), BackupError> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(io(path))?;
    let result = (|| {
        f.write_all(bytes).map_err(io(path))?;
        f.sync_all().map_err(io(path))?;
        if fs::read(path).map_err(io(path))? != bytes {
            return Err(BackupError::Mismatch(path.to_path_buf()));
        }
        Ok(())
    })();
    drop(f);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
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
    /// A USB serial or Windows configuration interface path. Legacy backups omit it.
    pub unit_id: Option<String>,
}

/// How a slot image parsed, one line of the manifest.
pub fn describe_image(image: &[u8]) -> String {
    if image.len() != IMAGE_LEN {
        return format!("BAD  {} bytes", image.len());
    }
    let stored = u32::from_le_bytes(
        image[CRC_OFFSET..CRC_OFFSET + 4]
            .try_into()
            .expect("4 bytes"),
    );
    match Profile::parse(image) {
        Ok(p) => format!("ok   crc {stored:08x}  name {:?}", p.name()),
        Err(e) => {
            let computed = stm32_crc(&image[..CRC_OFFSET]).unwrap_or(0);
            format!("BAD  crc {stored:08x} (computed {computed:08x})  {e}")
        }
    }
}

/// What the manifest records about a backup besides the slot files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestInfo {
    /// The tool that wrote it, e.g. `mdapex 0.1.0`.
    pub tool: String,
    /// When it was made, as given to [`Backup::create`].
    pub created: String,
    pub device: DeviceInfo,
}

/// A backup of all five slots, on disk and in memory.
#[derive(Clone, Debug)]
pub struct Backup {
    dir: PathBuf,
    images: [Vec<u8>; 5],
    /// CRC-32 of each slot file as recorded in the manifest when the backup was made.
    crcs: [u32; 5],
    info: ManifestInfo,
}

fn render_manifest(info: &ManifestInfo, images: &[Vec<u8>; 5]) -> String {
    let mut manifest = format!(
        "{} backup\ncreated {}\nfirmware {}\nlayout {}\nregion {}\n",
        info.tool, info.created, info.device.firmware, info.device.layout, info.device.region
    );
    if let Some(id) = &info.device.unit_id {
        manifest.push_str(&format!("unit_id {id}\n"));
    }
    manifest.push('\n');
    for (slot, image) in Slot::ALL.iter().zip(images) {
        manifest.push_str(&format!(
            "{}  {} bytes  crc32 {:08x}  {}\n",
            slot_file_name(*slot),
            image.len(),
            crc32(image),
            describe_image(image)
        ));
    }
    manifest
}

/// Parse a manifest into its info and the recorded (length, CRC-32) of each slot file.
fn parse_manifest(
    path: &Path,
    text: &str,
) -> Result<(ManifestInfo, [(usize, u32); 5]), BackupError> {
    let bad = |reason: String| BackupError::Manifest {
        path: path.to_path_buf(),
        reason,
    };
    let mut lines = text.lines();
    let tool = lines
        .next()
        .and_then(|l| l.strip_suffix(" backup"))
        .ok_or_else(|| bad("first line is not \"<tool> backup\"".into()))?
        .to_string();
    let (mut created, mut firmware, mut layout, mut region) = (None, None, None, None);
    let mut unit_id = None;
    let mut slots: [Option<(usize, u32)>; 5] = [None; 5];
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (key, rest) = line.split_once(' ').unwrap_or((line, ""));
        if let Some(slot) = Slot::ALL.iter().find(|s| slot_file_name(**s) == key) {
            let mut f = rest.split_whitespace();
            let (len, unit, tag, crc) = (f.next(), f.next(), f.next(), f.next());
            let (Some(len), Some("bytes"), Some("crc32"), Some(crc)) = (len, unit, tag, crc) else {
                return Err(bad(format!("{key}: expected \"<n> bytes  crc32 <hex>\"")));
            };
            // Strict on purpose: a manifest cut short (crash while it was written) must not parse
            // into a different length or CRC. The CRC is always 8 hex digits, the length digits only.
            if len.is_empty() || !len.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad(format!("{key}: bad length {len:?}")));
            }
            let len: usize = len
                .parse()
                .map_err(|_| bad(format!("{key}: bad length {len:?}")))?;
            if len != IMAGE_LEN {
                return Err(bad(format!(
                    "{key}: recorded as {len} bytes, a slot file is always {IMAGE_LEN}"
                )));
            }
            if crc.len() != 8 || !crc.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(bad(format!(
                    "{key}: bad crc32 {crc:?} (expected 8 hex digits)"
                )));
            }
            let crc = u32::from_str_radix(crc, 16)
                .map_err(|_| bad(format!("{key}: bad crc32 {crc:?}")))?;
            let entry = &mut slots[slot.index() as usize];
            if entry.is_some() {
                return Err(bad(format!("{key} is listed twice")));
            }
            *entry = Some((len, crc));
            continue;
        }
        let value = rest.to_string();
        let seen = match key {
            "created" => created.is_some(),
            "firmware" => firmware.is_some(),
            "layout" => layout.is_some(),
            "region" => region.is_some(),
            "unit_id" => unit_id.is_some(),
            _ => false,
        };
        if seen {
            return Err(bad(format!("{key} is listed twice")));
        }
        match key {
            "created" => created = Some(value),
            "firmware" => firmware = Some(value),
            "layout" => {
                layout = Some(
                    value
                        .parse::<u8>()
                        .map_err(|_| bad(format!("bad layout {value:?}")))?,
                )
            }
            "region" => {
                region = Some(
                    value
                        .parse::<u8>()
                        .map_err(|_| bad(format!("bad region {value:?}")))?,
                )
            }
            "unit_id" => {
                let valid = value
                    .strip_prefix("serial:")
                    .or_else(|| value.strip_prefix("path:"))
                    .is_some_and(|id| {
                        !id.is_empty() && id == id.trim() && !id.chars().any(char::is_control)
                    });
                if !valid {
                    return Err(bad("invalid unit identifier".into()));
                }
                unit_id = Some(value);
            }
            _ => {}
        }
    }
    let missing = |what: &str| bad(format!("no {what} line"));
    let info = ManifestInfo {
        tool,
        created: created.ok_or_else(|| missing("created"))?,
        device: DeviceInfo {
            firmware: firmware.ok_or_else(|| missing("firmware"))?,
            layout: layout.ok_or_else(|| missing("layout"))?,
            region: region.ok_or_else(|| missing("region"))?,
            unit_id,
        },
    };
    let mut out = [(0, 0); 5];
    for (slot, (o, s)) in Slot::ALL.iter().zip(out.iter_mut().zip(slots)) {
        *o = s.ok_or_else(|| missing(&slot_file_name(*slot)))?;
    }
    Ok((info, out))
}

/// Create the leaf folder `dir` (its parents may be created too). An existing `dir` is accepted
/// only if it is an empty folder.
fn create_leaf(dir: &Path) -> Result<(), BackupError> {
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(io(parent))?;
    }
    match fs::create_dir(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            let mut entries = fs::read_dir(dir).map_err(io(dir))?;
            if entries.next().is_some() {
                return Err(BackupError::NotEmpty(dir.to_path_buf()));
            }
            Ok(())
        }
        Err(e) => Err(io(dir)(e)),
    }
}

impl Backup {
    /// Store five slot images (index order 0..=4, as read from the keyboard) in `dir`, which may
    /// not exist yet or must be an empty folder. Every file is created new (never overwriting) and
    /// read back after writing; the manifest is written last. `created` and `tool` go into the
    /// manifest as given.
    pub fn create(
        dir: &Path,
        images: [Vec<u8>; 5],
        device: &DeviceInfo,
        created: &str,
        tool: &str,
    ) -> Result<Backup, BackupError> {
        for (slot, image) in Slot::ALL.iter().zip(&images) {
            if image.len() != IMAGE_LEN {
                return Err(BackupError::Length {
                    path: dir.join(slot_file_name(*slot)),
                    len: image.len(),
                });
            }
        }
        // The manifest about to be written must read back as exactly this backup. It would not
        // if a field held a line break (the firmware string comes from the keyboard); such a backup
        // would be written "successfully" and then never load. Checked before anything is created.
        let info = ManifestInfo {
            tool: tool.to_string(),
            created: created.to_string(),
            device: device.clone(),
        };
        let manifest = render_manifest(&info, &images);
        let manifest_path = dir.join(MANIFEST);
        let crcs: [u32; 5] = std::array::from_fn(|i| crc32(&images[i]));
        let round_trips = matches!(
            parse_manifest(&manifest_path, &manifest),
            Ok((parsed, recorded)) if parsed == info && recorded.iter().zip(&crcs).all(|(r, c)| *r == (IMAGE_LEN, *c))
        );
        if !round_trips {
            return Err(BackupError::Manifest {
                path: manifest_path,
                reason: "tool, created or firmware text cannot be recorded in a manifest (line break or stray whitespace); nothing was written".into(),
            });
        }
        if Self::holds_backup(dir) {
            return Err(BackupError::Exists(dir.to_path_buf()));
        }
        create_leaf(dir)?;
        for (slot, image) in Slot::ALL.iter().zip(&images) {
            write_verified(&dir.join(slot_file_name(*slot)), image)?;
        }
        write_verified(&manifest_path, manifest.as_bytes())?;
        Ok(Backup {
            dir: dir.to_path_buf(),
            images,
            crcs,
            info,
        })
    }

    /// Whether `dir` already holds any slot file or a manifest. An error while checking counts as
    /// holding a backup (fail closed).
    pub fn holds_backup(dir: &Path) -> bool {
        let present = |p: PathBuf| p.try_exists().unwrap_or(true);
        present(dir.join(MANIFEST))
            || Slot::ALL
                .iter()
                .any(|s| present(dir.join(slot_file_name(*s))))
    }

    /// Load a backup folder. The manifest must exist and parse; every slot file must exist, be
    /// 12500 bytes and match the CRC-32 recorded in the manifest. The images are not required to
    /// parse as profiles (a damaged slot's backup is still its backup).
    pub fn load(dir: &Path) -> Result<Backup, BackupError> {
        let manifest_path = dir.join(MANIFEST);
        let text = match fs::read(&manifest_path) {
            Ok(b) => String::from_utf8(b).map_err(|_| BackupError::Manifest {
                path: manifest_path.clone(),
                reason: "not UTF-8".into(),
            })?,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(BackupError::ManifestMissing(manifest_path));
            }
            Err(e) => return Err(io(&manifest_path)(e)),
        };
        let (info, recorded) = parse_manifest(&manifest_path, &text)?;
        let mut images: [Vec<u8>; 5] = Default::default();
        let mut crcs = [0u32; 5];
        for (slot, ((image, crc), (len, want))) in Slot::ALL
            .iter()
            .zip(images.iter_mut().zip(crcs.iter_mut()).zip(recorded))
        {
            let path = dir.join(slot_file_name(*slot));
            let bytes = fs::read(&path).map_err(io(&path))?;
            debug_assert_eq!(
                len, IMAGE_LEN,
                "parse_manifest only accepts the slot length"
            );
            if bytes.len() != IMAGE_LEN {
                return Err(BackupError::Length {
                    path,
                    len: bytes.len(),
                });
            }
            if crc32(&bytes) != want {
                return Err(BackupError::Mismatch(path));
            }
            *image = bytes;
            *crc = want;
        }
        Ok(Backup {
            dir: dir.to_path_buf(),
            images,
            crcs,
            info,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// What the manifest records: tool, creation time, firmware, layout, region.
    pub fn info(&self) -> &ManifestInfo {
        &self.info
    }

    /// The image of one slot, as it was read from the keyboard.
    pub fn image(&self, slot: Slot) -> &[u8] {
        &self.images[slot.index() as usize]
    }

    /// CRC-32 of one slot's file, as recorded when the backup was made.
    pub fn slot_crc32(&self, slot: Slot) -> u32 {
        self.crcs[slot.index() as usize]
    }

    /// Path of one slot's file.
    pub fn slot_path(&self, slot: Slot) -> PathBuf {
        self.dir.join(slot_file_name(slot))
    }

    /// Write once and read back a sidecar, binding this dry run to the slot and folder.
    pub(crate) fn record_preview(&self, slot: Slot) -> Result<(), BackupError> {
        let path = self.dir.join(IDENTITY_PREVIEW);
        write_verified(&path, self.preview_contents(slot)?.as_bytes())
    }

    pub(crate) fn verify_preview(&self, slot: Slot) -> Result<(), BackupError> {
        let path = self.dir.join(IDENTITY_PREVIEW);
        let recorded = fs::read(&path).map_err(io(&path))?;
        if recorded != self.preview_contents(slot)?.as_bytes() {
            return Err(BackupError::Manifest {
                path,
                reason: format!(
                    "identity preview does not name slot {} in this backup folder",
                    slot.index()
                ),
            });
        }
        Ok(())
    }

    fn preview_contents(&self, slot: Slot) -> Result<String, BackupError> {
        let dir = self.dir.canonicalize().map_err(io(&self.dir))?;
        let folder = dir.to_str().ok_or_else(|| BackupError::Manifest {
            path: self.dir.join(IDENTITY_PREVIEW),
            reason: "backup folder path is not valid Unicode".into(),
        })?;
        Ok(format!("slot {}\nfolder {folder}\n", slot.index()))
    }

    /// Re-read the manifest and all five slot files, check their CRCs, and require the same
    /// metadata and bytes as the backup this session recorded or loaded.
    pub fn verify(&self) -> Result<(), BackupError> {
        let on_disk = Self::load(&self.dir)?;
        if self.info != on_disk.info || self.crcs != on_disk.crcs {
            return Err(BackupError::Mismatch(self.dir.join(MANIFEST)));
        }
        for slot in Slot::ALL {
            if self.image(slot) != on_disk.image(slot) {
                return Err(BackupError::Mismatch(self.slot_path(slot)));
            }
        }
        Ok(())
    }

    /// Read the slot's file again and require it to match what was recorded when the backup was
    /// made: its CRC-32 from the manifest and the image in memory (which itself was checked
    /// against the manifest by [`Backup::load`], or written by [`Backup::create`]).
    pub fn verify_slot(&self, slot: Slot) -> Result<(), BackupError> {
        let path = self.slot_path(slot);
        let on_disk = fs::read(&path).map_err(io(&path))?;
        if on_disk.len() != IMAGE_LEN {
            return Err(BackupError::Length {
                path,
                len: on_disk.len(),
            });
        }
        if crc32(&on_disk) != self.slot_crc32(slot) || on_disk != self.image(slot) {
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
            let p =
                std::env::temp_dir().join(format!("mdapex-test-{tag}-{}-{n}", std::process::id()));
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
        DeviceInfo {
            firmware: "1.19.7".into(),
            layout: 1,
            region: 1,
            unit_id: None,
        }
    }

    #[test]
    fn create_then_load_round_trips() {
        let t = TempDir::new("roundtrip");
        let mock = MockTransport::valid_profiles();
        let b = Backup::create(
            &t.0,
            images(&mock),
            &info(),
            "20261212T000000Z",
            "mdapex 0.1.0",
        )
        .unwrap();
        let loaded = Backup::load(&t.0).unwrap();
        for s in Slot::ALL {
            assert_eq!(loaded.image(s), mock.slot(s));
            assert_eq!(b.image(s), mock.slot(s));
            loaded.verify_slot(s).unwrap();
        }
        let manifest = fs::read_to_string(t.0.join(MANIFEST)).unwrap();
        assert!(manifest.contains("firmware 1.19.7"));
        assert!(
            manifest.contains("slot4.bin  12500 bytes  crc32 ") && manifest.contains("  ok   crc")
        );
        assert!(manifest.contains("name \"mock 4\""));
        // No temporary files are left behind.
        assert!(
            fs::read_dir(&t.0).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp"))
        );
    }

    #[test]
    fn invalid_slots_are_kept_and_marked() {
        let t = TempDir::new("invalid");
        let mock = MockTransport::synthetic();
        Backup::create(&t.0, images(&mock), &info(), "now", "mdapex").unwrap();
        let manifest = fs::read_to_string(t.0.join(MANIFEST)).unwrap();
        assert_eq!(manifest.matches("BAD  crc").count(), 5);
        assert_eq!(
            Backup::load(&t.0).unwrap().image(Slot::Slot2),
            mock.slot(Slot::Slot2)
        );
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
        assert!(matches!(
            Backup::create(&t.0, imgs, &info(), "1", "mdapex"),
            Err(BackupError::Length { .. })
        ));
        assert!(!t.0.exists(), "nothing is created for a refused backup");

        let t2 = TempDir::new("length-load");
        Backup::create(
            &t2.0,
            images(&MockTransport::valid_profiles()),
            &info(),
            "1",
            "mdapex",
        )
        .unwrap();
        fs::write(t2.0.join("slot1.bin"), [0u8; 100]).unwrap();
        assert!(matches!(
            Backup::load(&t2.0),
            Err(BackupError::Length { .. })
        ));
    }

    #[test]
    fn verify_catches_a_changed_or_missing_file() {
        let t = TempDir::new("verify");
        let b = Backup::create(
            &t.0,
            images(&MockTransport::valid_profiles()),
            &info(),
            "1",
            "mdapex",
        )
        .unwrap();
        let mut bytes = fs::read(b.slot_path(Slot::Slot1)).unwrap();
        bytes[100] ^= 1;
        fs::write(b.slot_path(Slot::Slot1), &bytes).unwrap();
        assert!(matches!(
            b.verify_slot(Slot::Slot1),
            Err(BackupError::Mismatch(_))
        ));
        b.verify_slot(Slot::Slot0).unwrap();
        fs::remove_file(b.slot_path(Slot::Slot2)).unwrap();
        assert!(matches!(
            b.verify_slot(Slot::Slot2),
            Err(BackupError::Io { .. })
        ));
    }

    #[test]
    fn missing_folder_does_not_load() {
        let t = TempDir::new("missing");
        assert!(matches!(
            Backup::load(&t.0),
            Err(BackupError::ManifestMissing(_))
        ));
    }

    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(&[]), 0);
    }

    #[test]
    fn manifest_records_info_and_crc32() {
        let t = TempDir::new("manifest-info");
        let mock = MockTransport::valid_profiles();
        Backup::create(
            &t.0,
            images(&mock),
            &info(),
            "20261212T000000Z",
            "mdapex 0.1.0",
        )
        .unwrap();
        let manifest = fs::read_to_string(t.0.join(MANIFEST)).unwrap();
        let crc = crc32(mock.slot(Slot::Slot3));
        assert!(manifest.contains(&format!(
            "slot3.bin  12500 bytes  crc32 {crc:08x}  ok   crc"
        )));
        let loaded = Backup::load(&t.0).unwrap();
        assert_eq!(loaded.info().tool, "mdapex 0.1.0");
        assert_eq!(loaded.info().created, "20261212T000000Z");
        assert_eq!(loaded.info().device, info());
        assert_eq!(loaded.slot_crc32(Slot::Slot3), crc);
    }

    #[test]
    fn a_replaced_but_valid_slot_file_is_detected() {
        let t = TempDir::new("replaced");
        let mock = MockTransport::valid_profiles();
        let b = Backup::create(&t.0, images(&mock), &info(), "1", "mdapex").unwrap();
        // Another slot's image is a valid profile too, and the right length.
        assert!(Profile::parse(mock.slot(Slot::Slot0)).is_ok());
        assert_ne!(mock.slot(Slot::Slot0), mock.slot(Slot::Slot1));
        fs::write(b.slot_path(Slot::Slot1), mock.slot(Slot::Slot0)).unwrap();
        assert!(
            matches!(Backup::load(&t.0), Err(BackupError::Mismatch(p)) if p == b.slot_path(Slot::Slot1))
        );
        assert!(matches!(
            b.verify_slot(Slot::Slot1),
            Err(BackupError::Mismatch(_))
        ));
        b.verify_slot(Slot::Slot0).unwrap();
    }

    #[test]
    fn a_change_past_the_profile_crc_is_detected() {
        let t = TempDir::new("past-crc");
        let b = Backup::create(
            &t.0,
            images(&MockTransport::valid_profiles()),
            &info(),
            "1",
            "mdapex",
        )
        .unwrap();
        let mut bytes = fs::read(b.slot_path(Slot::Slot2)).unwrap();
        bytes[IMAGE_LEN - 1] ^= 0x80;
        fs::write(b.slot_path(Slot::Slot2), &bytes).unwrap();
        assert!(matches!(Backup::load(&t.0), Err(BackupError::Mismatch(_))));
        assert!(matches!(
            b.verify_slot(Slot::Slot2),
            Err(BackupError::Mismatch(_))
        ));
    }

    #[test]
    fn a_loaded_backup_verifies_against_the_manifest_not_just_the_last_read() {
        let t = TempDir::new("load-verify");
        Backup::create(
            &t.0,
            images(&MockTransport::valid_profiles()),
            &info(),
            "1",
            "mdapex",
        )
        .unwrap();
        let loaded = Backup::load(&t.0).unwrap();
        loaded.verify_slot(Slot::Slot4).unwrap();
        let mut bytes = fs::read(loaded.slot_path(Slot::Slot4)).unwrap();
        bytes[5000] ^= 1;
        fs::write(loaded.slot_path(Slot::Slot4), &bytes).unwrap();
        assert!(matches!(
            loaded.verify_slot(Slot::Slot4),
            Err(BackupError::Mismatch(_))
        ));
    }

    #[test]
    fn a_missing_or_broken_manifest_does_not_load() {
        let t = TempDir::new("no-manifest");
        Backup::create(
            &t.0,
            images(&MockTransport::valid_profiles()),
            &info(),
            "1",
            "mdapex",
        )
        .unwrap();
        let text = fs::read_to_string(t.0.join(MANIFEST)).unwrap();
        fs::remove_file(t.0.join(MANIFEST)).unwrap();
        assert!(matches!(
            Backup::load(&t.0),
            Err(BackupError::ManifestMissing(_))
        ));
        // A manifest that lost a slot line, or whose crc32 was edited, does not load either.
        let without_slot2: String = text
            .lines()
            .filter(|l| !l.starts_with("slot2.bin"))
            .map(|l| format!("{l}\n"))
            .collect();
        fs::write(t.0.join(MANIFEST), without_slot2).unwrap();
        assert!(matches!(
            Backup::load(&t.0),
            Err(BackupError::Manifest { .. })
        ));
        let crc = format!(
            "crc32 {:08x}",
            crc32(&fs::read(t.0.join("slot0.bin")).unwrap())
        );
        fs::write(t.0.join(MANIFEST), text.replace(&crc, "crc32 00000000")).unwrap();
        assert!(matches!(Backup::load(&t.0), Err(BackupError::Mismatch(_))));
        fs::write(t.0.join(MANIFEST), &text).unwrap();
        Backup::load(&t.0).unwrap();
    }

    #[test]
    fn a_manifest_cut_short_never_parses_into_something_else() {
        let t = TempDir::new("truncated");
        Backup::create(
            &t.0,
            images(&MockTransport::valid_profiles()),
            &info(),
            "20261212T000000Z",
            "mdapex 0.1.0",
        )
        .unwrap();
        let path = t.0.join(MANIFEST);
        let text = fs::read_to_string(&path).unwrap();
        let full = parse_manifest(&path, &text).unwrap();
        // Every prefix (a write that stopped part way) fails to parse, or parses to the same thing.
        for cut in 0..text.len() {
            if let Ok(got) = parse_manifest(&path, &text[..cut]) {
                assert_eq!(got, full, "prefix of {cut} bytes parsed differently");
            }
        }
        // And one cut inside the last CRC does not load.
        let at = text.rfind("crc32 ").unwrap() + "crc32 ".len() + 4;
        fs::write(&path, &text[..at]).unwrap();
        assert!(matches!(
            Backup::load(&t.0),
            Err(BackupError::Manifest { .. })
        ));
    }

    #[test]
    fn manifest_parsing_is_strict() {
        let t = TempDir::new("strict");
        Backup::create(
            &t.0,
            images(&MockTransport::valid_profiles()),
            &info(),
            "1",
            "mdapex",
        )
        .unwrap();
        let path = t.0.join(MANIFEST);
        let text = fs::read_to_string(&path).unwrap();
        let reason = |edited: String| match parse_manifest(&path, &edited) {
            Err(BackupError::Manifest { reason, .. }) => reason,
            other => panic!("expected a manifest error, got {other:?}"),
        };
        // A wrong recorded length is the manifest's fault, and the message says so (it used to
        // report the 12500-byte file as "12500 bytes, expected 12500").
        let r = reason(text.replacen("slot1.bin  12500 bytes", "slot1.bin  100 bytes", 1));
        assert!(r.contains("slot1.bin") && r.contains("100"), "{r}");
        fs::write(
            &path,
            text.replacen("slot1.bin  12500 bytes", "slot1.bin  100 bytes", 1),
        )
        .unwrap();
        assert!(matches!(
            Backup::load(&t.0),
            Err(BackupError::Manifest { .. })
        ));
        // Signs and short CRCs are not numbers here.
        reason(text.replacen("12500 bytes", "+12500 bytes", 1));
        let crc = format!("{:08x}", crc32(&fs::read(t.0.join("slot0.bin")).unwrap()));
        reason(text.replacen(&crc, &format!("+{}", &crc[1..]), 1));
        reason(text.replacen(&crc, &crc[..7], 1));
        // A header line given twice is ambiguous.
        assert!(reason(format!("{text}firmware 9.9.9\n")).contains("twice"));
        // CRLF line ends (a manifest opened and saved in an editor) still parse.
        assert_eq!(
            parse_manifest(&path, &text.replace('\n', "\r\n")).unwrap(),
            parse_manifest(&path, &text).unwrap()
        );
    }

    #[test]
    fn create_refuses_text_that_would_not_read_back() {
        let mock = MockTransport::valid_profiles();
        for (firmware, created, tool) in [
            (
                "1.19.7\nslot0.bin  12500 bytes  crc32 00000000",
                "1",
                "mdapex",
            ),
            ("1.19.7\r", "1", "mdapex"),
            ("1.19.7", "1\nfirmware 0", "mdapex"),
            ("1.19.7", "1", "mdapex\n"),
        ] {
            let t = TempDir::new("injection");
            let device = DeviceInfo {
                firmware: firmware.into(),
                layout: 1,
                region: 1,
                unit_id: None,
            };
            assert!(
                matches!(
                    Backup::create(&t.0, images(&mock), &device, created, tool),
                    Err(BackupError::Manifest { .. })
                ),
                "{firmware:?} {created:?} {tool:?}"
            );
            assert!(!t.0.exists(), "nothing is created for a refused backup");
        }
        // Spaces inside a value are fine.
        let t = TempDir::new("spaces");
        let device = DeviceInfo {
            firmware: "1.19.7 beta 2".into(),
            layout: 1,
            region: 1,
            unit_id: None,
        };
        Backup::create(&t.0, images(&mock), &device, "now and then", "mdapex 0.1.0").unwrap();
        assert_eq!(Backup::load(&t.0).unwrap().info().device, device);
    }

    #[test]
    fn an_interrupted_backup_is_not_a_backup_and_is_not_reused() {
        // Slot files without a manifest: what a crash before the last file leaves.
        let t = TempDir::new("interrupted");
        let mock = MockTransport::valid_profiles();
        fs::create_dir_all(&t.0).unwrap();
        for s in [Slot::Slot0, Slot::Slot1] {
            fs::write(t.0.join(slot_file_name(s)), mock.slot(s)).unwrap();
        }
        assert!(matches!(
            Backup::load(&t.0),
            Err(BackupError::ManifestMissing(_))
        ));
        let err = Backup::create(&t.0, images(&mock), &info(), "1", "mdapex").unwrap_err();
        assert!(matches!(err, BackupError::Exists(_)));
        assert!(err.to_string().contains("interrupted"), "{err}");
        assert_eq!(fs::read_dir(&t.0).unwrap().count(), 2);
    }

    #[test]
    fn create_refuses_a_non_empty_folder_and_never_overwrites() {
        let t = TempDir::new("non-empty");
        fs::create_dir_all(&t.0).unwrap();
        fs::write(t.0.join("notes.txt"), b"keep me").unwrap();
        let mock = MockTransport::valid_profiles();
        assert!(matches!(
            Backup::create(&t.0, images(&mock), &info(), "1", "mdapex"),
            Err(BackupError::NotEmpty(_))
        ));
        assert_eq!(fs::read(t.0.join("notes.txt")).unwrap(), b"keep me");
        assert_eq!(fs::read_dir(&t.0).unwrap().count(), 1);

        // An existing empty folder is fine.
        let t2 = TempDir::new("empty");
        fs::create_dir_all(&t2.0).unwrap();
        Backup::create(&t2.0, images(&mock), &info(), "1", "mdapex").unwrap();
        Backup::load(&t2.0).unwrap();

        // write_verified never replaces a file, and leaves it as it was.
        let p = t.0.join("notes.txt");
        let err = write_verified(&p, b"new").unwrap_err();
        assert!(
            matches!(err, BackupError::Io { ref source, .. } if source.kind() == ErrorKind::AlreadyExists)
        );
        assert_eq!(fs::read(&p).unwrap(), b"keep me");
    }
}
