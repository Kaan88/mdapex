//! Actuation depth: the firmware stores a pair of Hall-sensor thresholds `(h, l)` per key; the
//! user sees a level 1..=40 meaning `level × 0.1 mm`. The mapping is a table, not a formula
//! (levels 1 and 2 are not monotonic).

use crate::keys::{Key, NUM_ANALOG_KEYS, analog_hids_sorted};
use crate::profile::Profile;

/// `(l, h)` threshold pairs for levels 1..=40, in order.
const PAIRS: [(u8, u8); 40] = [
    (5, 5),
    (4, 5),
    (5, 6),
    (6, 8),
    (8, 10),
    (10, 12),
    (12, 14),
    (14, 16),
    (16, 18),
    (18, 21),
    (21, 24),
    (24, 27),
    (27, 30),
    (29, 33),
    (33, 36),
    (36, 39),
    (40, 43),
    (42, 47),
    (47, 52),
    (52, 57),
    (57, 62),
    (62, 68),
    (68, 74),
    (74, 81),
    (81, 88),
    (87, 95),
    (95, 104),
    (104, 114),
    (114, 124),
    (123, 134),
    (134, 147),
    (147, 161),
    (161, 175),
    (174, 189),
    (189, 197),
    (197, 206),
    (206, 215),
    (215, 224),
    (217, 224),
    (219, 224),
];

/// An actuation depth, level 1..=40 (0.1 mm .. 4.0 mm).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Level(u8);

impl Level {
    pub const MIN: Level = Level(1);
    pub const MAX: Level = Level(40);

    pub fn new(level: u8) -> Option<Level> {
        (1..=40).contains(&level).then_some(Level(level))
    }

    pub fn get(self) -> u8 {
        self.0
    }

    /// Depth in millimetres.
    pub fn mm(self) -> f32 {
        self.0 as f32 / 10.0
    }

    /// Thresholds as stored: `(h, l)`.
    pub fn thresholds(self) -> (u8, u8) {
        let (l, h) = PAIRS[self.0 as usize - 1];
        (h, l)
    }

    /// Level for stored thresholds `(h, l)`, including the two legacy pairs GG accepts.
    pub fn from_thresholds(h: u8, l: u8) -> Option<Level> {
        // GG replaces (l 62, h 57) with (l 52, h 57); and maps the old default pair (46, 50) to 1.8 mm.
        let (l, h) = match (l, h) {
            (62, 57) => (52, 57),
            (46, 50) => return Some(Level(18)),
            other => other,
        };
        PAIRS
            .iter()
            .position(|&p| p == (l, h))
            .map(|i| Level(i as u8 + 1))
    }
}

/// The actuation level of every analog key, as the live actuation report (`38 61`) carries it:
/// all 68 keys, always. GG never sends a subset (its `hall_thresholds` struct has a constant key
/// count), so neither does this crate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActuationTable {
    /// Levels in [`analog_hids_sorted`] order.
    levels: [Level; NUM_ANALOG_KEYS],
}

impl ActuationTable {
    /// Every analog key at the same level.
    pub fn uniform(level: Level) -> ActuationTable {
        ActuationTable {
            levels: [level; NUM_ANALOG_KEYS],
        }
    }

    /// The levels stored in a profile. Fails with the first key whose stored thresholds match
    /// no known level, rather than guessing.
    pub fn from_profile(profile: &Profile) -> Result<ActuationTable, Key> {
        let mut t = ActuationTable::uniform(Level::MIN);
        for (i, hid) in analog_hids_sorted().into_iter().enumerate() {
            let key = Key::from_hid(hid).expect("analog HIDs come from the key table");
            t.levels[i] = profile.actuation(key).ok_or(key)?;
        }
        Ok(t)
    }

    fn position(key: Key) -> Option<usize> {
        if !key.is_analog() {
            return None;
        }
        analog_hids_sorted()
            .iter()
            .position(|&h| h == key.default_hid())
    }

    /// Level of an analog key; `None` for other keys.
    pub fn get(&self, key: Key) -> Option<Level> {
        Self::position(key).map(|i| self.levels[i])
    }

    /// Set the level of an analog key. Returns `false` (and changes nothing) for other keys.
    pub fn set(&mut self, key: Key, level: Level) -> bool {
        match Self::position(key) {
            Some(i) => {
                self.levels[i] = level;
                true
            }
            None => false,
        }
    }

    /// `(hid, h, l)` per key, in report order.
    pub fn triples(&self) -> impl Iterator<Item = (u8, u8, u8)> + '_ {
        analog_hids_sorted()
            .into_iter()
            .zip(self.levels)
            .map(|(hid, lv)| {
                let (h, l) = lv.thresholds();
                (hid, h, l)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_set_get_only_analog_keys() {
        let mut t = ActuationTable::uniform(Level::new(18).unwrap());
        let a = Key::from_hid(0x04).unwrap();
        let esc = Key::from_hid(0x29).unwrap();
        assert!(t.set(a, Level::new(20).unwrap()));
        assert_eq!(t.get(a), Level::new(20));
        assert!(!t.set(esc, Level::MAX));
        assert_eq!(t.get(esc), None);
        assert_eq!(t.triples().count(), NUM_ANALOG_KEYS);
        assert_eq!(t.triples().next(), Some((0x04, 57, 52)));
    }

    #[test]
    fn captured_values() {
        // Seen on the wire and in saved profiles.
        assert_eq!(Level::from_thresholds(21, 18).unwrap().get(), 10);
        assert_eq!(Level::from_thresholds(47, 42).unwrap().get(), 18);
        assert_eq!(Level::from_thresholds(57, 52).unwrap().get(), 20);
    }

    #[test]
    fn round_trip_all_levels() {
        for n in 1..=40 {
            let lv = Level::new(n).unwrap();
            let (h, l) = lv.thresholds();
            assert_eq!(Level::from_thresholds(h, l), Some(lv));
        }
    }

    #[test]
    fn out_of_range() {
        assert_eq!(Level::new(0), None);
        assert_eq!(Level::new(41), None);
        assert_eq!(Level::from_thresholds(0, 0), None);
    }
}
