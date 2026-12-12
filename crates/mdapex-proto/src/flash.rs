//! The keyboard's flash files, as far as this project touches them: the five profile slots.
//!
//! The flash commands carry a filesystem id and a file id. Other file ids on the same filesystem
//! hold the firmware image, so the file id is a closed enum here: there is no way to name any
//! file but a profile slot.

/// Filesystem id used by every profile-slot command.
pub(crate) const PROFILE_FS: u8 = 0x01;
/// Bytes per flash chunk (read or write).
pub const CHUNK_LEN: usize = 500;
/// Number of chunks in a profile slot.
pub const CHUNKS: usize = 25;
/// Size of a slot as stored and transferred (profile + CRC + `0xFF` padding).
pub const IMAGE_LEN: usize = CHUNK_LEN * CHUNKS;

/// One of the five onboard profile slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Slot {
    Slot0 = 0x80,
    Slot1 = 0x81,
    Slot2 = 0x82,
    Slot3 = 0x83,
    Slot4 = 0x84,
}

impl Slot {
    pub const ALL: [Slot; 5] = [
        Slot::Slot0,
        Slot::Slot1,
        Slot::Slot2,
        Slot::Slot3,
        Slot::Slot4,
    ];

    /// Slot for a profile index 0..=4.
    pub fn from_index(index: u8) -> Option<Slot> {
        Self::ALL.get(index as usize).copied()
    }

    /// Profile index 0..=4, as used by the load (`B2`) and validate (`B1`) commands.
    pub fn index(self) -> u8 {
        self as u8 - 0x80
    }

    /// File id on the flash filesystem.
    pub(crate) fn file_id(self) -> u8 {
        self as u8
    }
}

/// Byte offsets of the chunks of a slot, in transfer order.
pub fn chunk_offsets() -> impl Iterator<Item = u32> {
    (0..CHUNKS as u32).map(|i| i * CHUNK_LEN as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_only_profile_files() {
        for s in Slot::ALL {
            assert!((0x80..=0x84).contains(&s.file_id()));
            assert_eq!(Slot::from_index(s.index()), Some(s));
        }
        assert_eq!(Slot::from_index(5), None);
    }

    #[test]
    fn chunks_cover_the_image() {
        let v: Vec<u32> = chunk_offsets().collect();
        assert_eq!(v.len(), CHUNKS);
        assert_eq!(*v.last().unwrap() as usize + CHUNK_LEN, IMAGE_LEN);
    }
}
