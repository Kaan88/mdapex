//! Firmware key indices and the HID usages they produce by default.
//!
//! The firmware addresses keys by index 0..100. Indices 0..70 are analog (Hall-effect, adjustable
//! actuation), 70..94 are mechanical, 94..100 are the OLED menu keys. Some indices are unused (0).

/// Number of firmware key slots (length of each mapping layer).
pub const NUM_KEYS: usize = 100;
/// Firmware slots for analog keys (length of the per-key actuation arrays).
pub const NUM_ANALOG_SLOTS: usize = 70;
/// Firmware slots for mechanical keys.
pub const NUM_MECHANICAL_SLOTS: usize = 24;
/// First index of the six OLED menu keys, whose mappings are fixed.
pub const FIRST_OLED_KEY: usize = NUM_ANALOG_SLOTS + NUM_MECHANICAL_SLOTS;

/// Default HID usage (keyboard page) of every firmware key index; 0 = no key.
pub const INDEX_TO_HID: [u8; NUM_KEYS] = [
    53, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 45, 46, 137, //
    43, 20, 26, 8, 21, 23, 28, 24, 12, 18, 19, 47, 48, 49, //
    57, 4, 22, 7, 9, 10, 11, 13, 14, 15, 51, 52, 50, 40, //
    225, 100, 29, 27, 6, 25, 5, 17, 16, 54, 55, 56, 135, 229, //
    224, 227, 226, 139, 44, 138, 136, 230, 231, 240, 228, 42, 0, 0, //
    41, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 73, //
    74, 75, 76, 77, 78, 82, 80, 81, 79, 0, 245, 246, 247, 241, //
    254, 255,
];

/// Number of real analog keys (68 of the 70 analog slots are used).
pub const NUM_ANALOG_KEYS: usize = 68;

/// HID usages of the analog keys in ascending order: the order of the keys in the live
/// actuation report (`38 61`). GG's `device-analog-hid-codes` builds the same list (non-zero
/// HIDs of the first 70 indices, sorted), and the captured reports follow it.
pub fn analog_hids_sorted() -> [u8; NUM_ANALOG_KEYS] {
    let mut v: Vec<u8> = Key::all()
        .filter(|k| k.is_analog())
        .map(Key::default_hid)
        .collect();
    v.sort_unstable();
    v.try_into().expect("68 analog keys, checked by a test")
}

/// A firmware key index that exists on this keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key(u8);

impl Key {
    /// Key at a firmware index, if that index is a real key.
    pub fn from_index(index: usize) -> Option<Key> {
        (index < NUM_KEYS && INDEX_TO_HID[index] != 0).then_some(Key(index as u8))
    }

    /// The key whose default output is this HID usage.
    pub fn from_hid(hid: u8) -> Option<Key> {
        if hid == 0 {
            return None;
        }
        INDEX_TO_HID
            .iter()
            .position(|&h| h == hid)
            .map(|i| Key(i as u8))
    }

    /// The key with this display name (case-insensitive), e.g. `A`, `Space`, `LShift`. Names
    /// shared by several keys (the OLED menu keys) and unknown names give `None`.
    pub fn from_name(name: &str) -> Option<Key> {
        let mut found =
            Key::all().filter(|k| k.name().eq_ignore_ascii_case(name) && k.name() != "?");
        let k = found.next()?;
        found.next().is_none().then_some(k)
    }

    /// Every real key, in firmware order.
    pub fn all() -> impl Iterator<Item = Key> {
        (0..NUM_KEYS).filter_map(Key::from_index)
    }

    pub fn index(self) -> usize {
        self.0 as usize
    }

    /// HID usage this key produces when unmapped.
    pub fn default_hid(self) -> u8 {
        INDEX_TO_HID[self.index()]
    }

    /// Whether the key has a Hall-effect switch (adjustable actuation).
    pub fn is_analog(self) -> bool {
        self.index() < NUM_ANALOG_SLOTS
    }

    /// Whether the key is one of the OLED menu keys (mappings fixed by the firmware).
    pub fn is_oled_key(self) -> bool {
        self.index() >= FIRST_OLED_KEY
    }

    pub fn name(self) -> &'static str {
        hid_name(self.default_hid())
    }
}

/// Short display name of a HID keyboard-page usage.
pub fn hid_name(hid: u8) -> &'static str {
    const LETTERS: [&str; 26] = [
        "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R",
        "S", "T", "U", "V", "W", "X", "Y", "Z",
    ];
    const DIGITS: [&str; 10] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"];
    const FKEYS: [&str; 12] = [
        "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
    ];
    match hid {
        0x04..=0x1D => LETTERS[(hid - 0x04) as usize],
        0x1E..=0x27 => DIGITS[(hid - 0x1E) as usize],
        0x3A..=0x45 => FKEYS[(hid - 0x3A) as usize],
        0x00 => "(none)",
        0x28 => "Enter",
        0x29 => "Esc",
        0x2A => "Backspace",
        0x2B => "Tab",
        0x2C => "Space",
        0x2D => "-",
        0x2E => "=",
        0x2F => "[",
        0x30 => "]",
        0x31 => "\\",
        0x32 => "#",
        0x33 => ";",
        0x34 => "'",
        0x35 => "`",
        0x36 => ",",
        0x37 => ".",
        0x38 => "/",
        0x39 => "CapsLock",
        0x46 => "PrintScreen",
        0x47 => "ScrollLock",
        0x48 => "Pause",
        0x49 => "Insert",
        0x4A => "Home",
        0x4B => "PageUp",
        0x4C => "Delete",
        0x4D => "End",
        0x4E => "PageDown",
        0x4F => "Right",
        0x50 => "Left",
        0x51 => "Down",
        0x52 => "Up",
        0x64 => "ISO\\",
        0x65 => "Menu",
        0x87 => "Intl1",
        0x88 => "Intl2",
        0x89 => "Intl3",
        0x8A => "Intl4",
        0x8B => "Intl5",
        0xE0 => "LCtrl",
        0xE1 => "LShift",
        0xE2 => "LAlt",
        0xE3 => "LWin",
        0xE4 => "RCtrl",
        0xE5 => "RShift",
        0xE6 => "RAlt",
        0xE7 => "RWin",
        0xF0 => "Fn",
        0xF1 | 0xF5..=0xF7 | 0xFE | 0xFF => "OLED key",
        _ => "?",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_is_index_29_and_analog() {
        let a = Key::from_hid(0x04).unwrap();
        assert_eq!(a.index(), 29);
        assert!(a.is_analog());
        assert_eq!(a.name(), "A");
    }

    #[test]
    fn oled_keys_are_the_last_six() {
        let oled: Vec<usize> = Key::all()
            .filter(|k| k.is_oled_key())
            .map(Key::index)
            .collect();
        assert_eq!(oled, vec![94, 95, 96, 97, 98, 99]);
    }

    #[test]
    fn unused_indices_are_not_keys() {
        assert_eq!(Key::from_index(68), None);
        assert_eq!(Key::from_index(93), None);
        assert_eq!(Key::from_index(NUM_KEYS), None);
        assert_eq!(Key::from_hid(0), None);
    }

    #[test]
    fn analog_order_is_68_sorted_hids() {
        let h = analog_hids_sorted();
        assert_eq!(h.len(), NUM_ANALOG_KEYS);
        assert!(h.windows(2).all(|w| w[0] < w[1]));
        // First and last entries of the captured `38 61` reports.
        assert_eq!((h[0], h[NUM_ANALOG_KEYS - 1]), (0x04, 0xF0));
        assert!(!h.contains(&0x29), "Esc is mechanical");
    }

    #[test]
    fn names_resolve_to_one_key() {
        assert_eq!(Key::from_name("a"), Key::from_hid(0x04));
        assert_eq!(Key::from_name("LShift"), Key::from_hid(0xE1));
        assert_eq!(Key::from_name("OLED key"), None);
        assert_eq!(Key::from_name("?"), None);
        assert_eq!(Key::from_name("nope"), None);
    }

    #[test]
    fn hid_codes_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for k in Key::all() {
            assert!(
                seen.insert(k.default_hid()),
                "duplicate {}",
                k.default_hid()
            );
        }
    }
}
