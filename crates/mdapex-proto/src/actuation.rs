//! Actuation depth: the firmware stores a pair of Hall-sensor thresholds `(h, l)` per key; the
//! user sees a level 1..=40 meaning `level × 0.1 mm`. The mapping is a table, not a formula
//! (levels 1 and 2 are not monotonic).

/// `(l, h)` threshold pairs for levels 1..=40, in order.
const PAIRS: [(u8, u8); 40] = [
    (5, 5), (4, 5), (5, 6), (6, 8), (8, 10), (10, 12), (12, 14), (14, 16), (16, 18), (18, 21),
    (21, 24), (24, 27), (27, 30), (29, 33), (33, 36), (36, 39), (40, 43), (42, 47), (47, 52), (52, 57),
    (57, 62), (62, 68), (68, 74), (74, 81), (81, 88), (87, 95), (95, 104), (104, 114), (114, 124), (123, 134),
    (134, 147), (147, 161), (161, 175), (174, 189), (189, 197), (197, 206), (206, 215), (215, 224), (217, 224), (219, 224),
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
        PAIRS.iter().position(|&p| p == (l, h)).map(|i| Level(i as u8 + 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
