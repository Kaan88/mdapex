//! The application's state as a plain value: what the window shows, changed only by
//! [`AppState::apply`] (a result from the device thread) and a few user choices. No window, no
//! thread, no HID: everything here is tested without a display.
//!
//! Read-only skeleton (DESIGN M7, first step): device status, the five profile slots and the
//! actuation level of each analog key of one slot. Which slot is active is not known (no read-only
//! command reports it), so the model never claims one.

use std::time::Duration;

use mdapex_proto::actuation::Level;
use mdapex_proto::flash::Slot;
use mdapex_proto::keys::Key;
use mdapex_proto::profile::{ParseErrorKind, Profile};

/// The pages of the window, in the order of the selector bar (DESIGN 7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Keys,
    Actuation,
    RapidTrigger,
    RapidTap,
    Lighting,
    Oled,
    Profiles,
}

impl Page {
    pub const ALL: [Page; 7] = [
        Page::Keys,
        Page::Actuation,
        Page::RapidTrigger,
        Page::RapidTap,
        Page::Lighting,
        Page::Oled,
        Page::Profiles,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Page::Keys => "Keys",
            Page::Actuation => "Actuation",
            Page::RapidTrigger => "Rapid trigger",
            Page::RapidTap => "Rapid tap",
            Page::Lighting => "Lighting",
            Page::Oled => "OLED",
            Page::Profiles => "Profiles",
        }
    }

    pub fn labels() -> [&'static str; 7] {
        Page::ALL.map(Page::label)
    }

    pub fn index(self) -> usize {
        Page::ALL
            .iter()
            .position(|&p| p == self)
            .expect("every page is in ALL")
    }

    pub fn from_index(i: usize) -> Option<Page> {
        Page::ALL.get(i).copied()
    }
}

/// What `90`, `F2` and `F5` answered, plus a warning the device thread found (SteelSeries software
/// running, which can mix replies).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub firmware: String,
    pub layout: u8,
    pub region: u8,
    pub warning: Option<String>,
}

/// What the device thread reports, in the order it happens. One read is `Started`, `Info`, up to
/// five `Slot`s, `Finished`; a read that went wrong in an unexpected way (a panic) sends `Failed`
/// before its `Finished`. Errors are text: the model only shows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceResult {
    Started,
    Info(Result<DeviceInfo, String>),
    /// A slot image (12500 bytes as stored, unvalidated) or why it could not be read.
    Slot {
        slot: Slot,
        image: Result<Vec<u8>, String>,
    },
    Failed(String),
    Finished,
}

/// How long a read may go without a result from the device thread before the window gives up on
/// it (DESIGN M7: a pulled cable is reported, not hung). Each result restarts the wait; the
/// longest step, one slot of 25 paced chunks, takes about a second.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// What the window shows when the watchdog runs out.
pub const NO_ANSWER: &str = "the keyboard did not answer";

/// Which device thread the state listens to: results tagged with an older one are dropped.
pub type ThreadId = u64;

/// One analog key's stored actuation. `level` is `None` when the stored thresholds match no known
/// level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyLevel {
    pub key: Key,
    pub level: Option<Level>,
}

/// A slot as far as it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlotState {
    /// Not read (yet, or the read stopped before it).
    Unread,
    /// Parsed: CRC and both schemas good.
    Valid { name: String, levels: Vec<KeyLevel> },
    /// Read but not a usable profile. `crc_ok` is `None` when the CRC was not checked (wrong
    /// length).
    Invalid {
        crc_ok: Option<bool>,
        reason: String,
    },
    /// The read itself failed.
    ReadFailed(String),
}

impl SlotState {
    /// Parse a slot image into what the pages show.
    pub fn from_image(image: &[u8]) -> SlotState {
        match Profile::parse(image) {
            Ok(p) => SlotState::Valid {
                name: p.name(),
                levels: Key::all()
                    .filter(|k| k.is_analog())
                    .map(|key| KeyLevel {
                        key,
                        level: p.actuation(key),
                    })
                    .collect(),
            },
            Err(e) => {
                let crc_ok = match e.kind {
                    ParseErrorKind::Length(_) => None,
                    ParseErrorKind::Crc { .. } => Some(false),
                    // Parse checks the CRC before the schemas.
                    ParseErrorKind::Schema(_) | ParseErrorKind::DeviceSchema(_) => Some(true),
                };
                SlotState::Invalid {
                    crc_ok,
                    reason: e.to_string(),
                }
            }
        }
    }
}

/// Everything the window shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppState {
    pub page: Page,
    /// A read is under way; "Read keyboard" is off until it finishes.
    pub busy: bool,
    pub info: Option<DeviceInfo>,
    /// The last error (opening, identifying, or a slot read). Cleared when a read starts.
    pub error: Option<String>,
    pub slots: [SlotState; 5],
    /// The slot the Actuation page shows (chosen on the Profiles page). Not the active slot:
    /// that one is unknown.
    pub shown_slot: Slot,
    /// The device thread whose results count ([`AppState::new_thread`]).
    pub thread: ThreadId,
}

impl Default for AppState {
    fn default() -> Self {
        AppState::new()
    }
}

impl AppState {
    pub fn new() -> AppState {
        AppState {
            page: Page::Profiles,
            busy: false,
            info: None,
            error: None,
            slots: std::array::from_fn(|_| SlotState::Unread),
            shown_slot: Slot::Slot0,
            thread: 0,
        }
    }

    /// A new device thread replaces the old one: from now on only results tagged with the id
    /// returned here count, so a thread that was given up on cannot change the state any more.
    pub fn new_thread(&mut self) -> ThreadId {
        self.thread += 1;
        self.thread
    }

    /// [`apply`](Self::apply) a result from device thread `thread`. Returns false (and changes
    /// nothing) when that thread was replaced.
    pub fn apply_from(&mut self, thread: ThreadId, r: DeviceResult) -> bool {
        if thread != self.thread {
            return false;
        }
        self.apply(r);
        true
    }

    /// Whether the watchdog should run: exactly while a read is under way. The window restarts it
    /// at each result of the current thread and stops it when this turns false.
    pub fn watching(&self) -> bool {
        self.busy
    }

    /// The watchdog ran out: the keyboard did not answer within [`ANSWER_TIMEOUT`]. Reports it
    /// and ends the read. Returns true when a read was under way, in which case the window starts
    /// a new device thread ([`new_thread`](Self::new_thread)) and abandons the stuck one; false
    /// (nothing changed) for a watchdog that came after the read had ended.
    pub fn no_answer(&mut self) -> bool {
        if !self.busy {
            return false;
        }
        self.busy = false;
        self.error = Some(NO_ANSWER.into());
        true
    }

    /// Fold one result from the device thread into the state.
    pub fn apply(&mut self, r: DeviceResult) {
        match r {
            DeviceResult::Started => {
                self.busy = true;
                self.error = None;
                self.info = None;
                self.slots = std::array::from_fn(|_| SlotState::Unread);
            }
            DeviceResult::Info(Ok(info)) => self.info = Some(info),
            DeviceResult::Info(Err(e)) => {
                self.info = None;
                self.error = Some(e);
            }
            DeviceResult::Slot { slot, image } => {
                let state = match image {
                    Ok(bytes) => SlotState::from_image(&bytes),
                    Err(e) => {
                        self.error = Some(format!("slot {}: {e}", slot.index()));
                        SlotState::ReadFailed(e)
                    }
                };
                self.slots[slot.index() as usize] = state;
            }
            DeviceResult::Failed(e) => self.error = Some(e),
            DeviceResult::Finished => self.busy = false,
        }
    }

    pub fn can_read(&self) -> bool {
        !self.busy
    }

    /// Start of a read the user asked for: marks the state busy at once, so a second click does
    /// nothing, before the device thread's `Started` arrives. Returns false (and changes nothing)
    /// while a read is under way.
    pub fn begin_read(&mut self) -> bool {
        if self.busy {
            return false;
        }
        self.busy = true;
        true
    }

    /// There is no device thread to answer (it could not be started, or a new one ended at
    /// once): nothing is busy any more, and `why` is the error shown.
    pub fn device_lost(&mut self, why: String) {
        self.busy = false;
        self.error = Some(why);
    }

    pub fn select_page(&mut self, page: Page) -> bool {
        let changed = self.page != page;
        self.page = page;
        changed
    }

    pub fn select_slot(&mut self, slot: Slot) -> bool {
        let changed = self.shown_slot != slot;
        self.shown_slot = slot;
        changed
    }

    /// The device line at the top of every page.
    pub fn status_line(&self) -> String {
        let mut s = match (&self.info, &self.error, self.busy) {
            (Some(i), _, _) => {
                format!(
                    "Firmware {}, layout {}, region {}",
                    i.firmware, i.layout, i.region
                )
            }
            (None, Some(e), _) => format!("Error: {e}"),
            (None, None, true) => "Reading the keyboard...".into(),
            (None, None, false) => "Not read yet. Press \"Read keyboard\" (F5).".into(),
        };
        if self.info.is_some() {
            if let Some(e) = &self.error {
                s += &format!(". Error: {e}");
            } else if self.busy {
                s += ". Reading...";
            }
        }
        s
    }

    /// The warning line (SteelSeries software running), if any.
    pub fn warning_line(&self) -> Option<&str> {
        self.info.as_ref()?.warning.as_deref()
    }

    /// One line of the Profiles page.
    pub fn slot_line(&self, slot: Slot) -> String {
        let n = slot.index();
        match &self.slots[n as usize] {
            SlotState::Unread if self.busy => format!("Slot {n}: reading..."),
            SlotState::Unread => format!("Slot {n}: not read"),
            SlotState::Valid { name, .. } => {
                format!("Slot {n}: \"{name}\", CRC ok, active: unknown")
            }
            SlotState::Invalid { crc_ok, reason } => {
                let crc = match crc_ok {
                    Some(true) => "CRC ok",
                    Some(false) => "CRC bad",
                    None => "CRC not checked",
                };
                format!("Slot {n}: not a valid profile, {crc} ({reason})")
            }
            SlotState::ReadFailed(e) => format!("Slot {n}: read failed ({e})"),
        }
    }

    /// The heading of the Actuation page, and its entries: one per analog key of the shown slot,
    /// `"<key> <mm>"`. No entries when the slot is not a valid profile.
    pub fn actuation_heading(&self) -> String {
        let n = self.shown_slot.index();
        match &self.slots[n as usize] {
            SlotState::Valid { name, .. } => {
                format!("Slot {n} (\"{name}\"): stored actuation of each analog key")
            }
            _ => format!("Slot {n}: nothing to show (choose a valid slot on the Profiles page)"),
        }
    }

    pub fn actuation_entries(&self) -> Vec<String> {
        match &self.slots[self.shown_slot.index() as usize] {
            SlotState::Valid { levels, .. } => levels
                .iter()
                .map(|kl| match kl.level {
                    Some(l) => format!("{} {:.1} mm", kl.key.name(), l.mm()),
                    None => format!("{} unknown", kl.key.name()),
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use mdapex_proto::flash::IMAGE_LEN;
    use mdapex_proto::profile::{CRC_OFFSET, PROFILE_LEN};

    /// A minimal valid slot image (schema 3 / 8, CRC right), every analog key at 1.8 mm, as
    /// mdapex-device's `MockTransport::valid_profiles` builds it.
    pub(crate) fn valid_image(name: &str) -> Vec<u8> {
        let mut p = vec![0u8; PROFILE_LEN];
        p[0..4].copy_from_slice(&3u32.to_le_bytes());
        p[4..4 + name.len()].copy_from_slice(name.as_bytes());
        p[1080..1084].copy_from_slice(&8u32.to_le_bytes());
        p[1084..1154].fill(47);
        p[1154..1224].fill(42);
        let crc = mdapex_proto::crc::stm32_crc(&p[..CRC_OFFSET]).unwrap();
        p[CRC_OFFSET..].copy_from_slice(&crc.to_le_bytes());
        p.resize(IMAGE_LEN, 0xFF);
        p
    }

    fn info() -> DeviceInfo {
        DeviceInfo {
            firmware: "1.19.7".into(),
            layout: 1,
            region: 2,
            warning: None,
        }
    }

    #[test]
    fn pages_are_the_seven_of_the_design_in_order() {
        assert_eq!(
            Page::labels(),
            [
                "Keys",
                "Actuation",
                "Rapid trigger",
                "Rapid tap",
                "Lighting",
                "OLED",
                "Profiles"
            ]
        );
        for (i, p) in Page::ALL.iter().enumerate() {
            assert_eq!(p.index(), i);
            assert_eq!(Page::from_index(i), Some(*p));
        }
        assert_eq!(Page::from_index(7), None);
    }

    #[test]
    fn a_fresh_state_says_nothing_was_read() {
        let s = AppState::new();
        assert!(s.can_read());
        assert!(s.status_line().starts_with("Not read yet"));
        assert_eq!(s.slot_line(Slot::Slot3), "Slot 3: not read");
        assert!(s.actuation_entries().is_empty());
    }

    #[test]
    fn a_whole_read_fills_status_and_slots() {
        let mut s = AppState::new();
        assert!(s.begin_read());
        assert!(!s.begin_read(), "a second click while busy does nothing");
        s.apply(DeviceResult::Started);
        assert_eq!(s.slot_line(Slot::Slot0), "Slot 0: reading...");
        s.apply(DeviceResult::Info(Ok(info())));
        assert_eq!(
            s.status_line(),
            "Firmware 1.19.7, layout 1, region 2. Reading..."
        );
        for slot in Slot::ALL {
            let name = format!("mock {}", slot.index());
            s.apply(DeviceResult::Slot {
                slot,
                image: Ok(valid_image(&name)),
            });
        }
        s.apply(DeviceResult::Finished);
        assert!(s.can_read());
        assert_eq!(s.status_line(), "Firmware 1.19.7, layout 1, region 2");
        assert_eq!(
            s.slot_line(Slot::Slot4),
            "Slot 4: \"mock 4\", CRC ok, active: unknown"
        );
        let e = s.actuation_entries();
        assert_eq!(e.len(), mdapex_proto::keys::NUM_ANALOG_KEYS);
        assert!(e.iter().all(|l| l.ends_with(" 1.8 mm")), "{e:?}");
        assert!(e.contains(&"A 1.8 mm".to_string()), "{e:?}");
    }

    #[test]
    fn a_damaged_slot_shows_crc_bad_and_the_others_still_show() {
        let mut s = AppState::new();
        s.apply(DeviceResult::Started);
        let mut bad = valid_image("broken");
        bad[100] ^= 1;
        s.apply(DeviceResult::Slot {
            slot: Slot::Slot1,
            image: Ok(bad),
        });
        s.apply(DeviceResult::Slot {
            slot: Slot::Slot2,
            image: Ok(valid_image("fine")),
        });
        assert!(
            s.slot_line(Slot::Slot1).contains("CRC bad"),
            "{}",
            s.slot_line(Slot::Slot1)
        );
        assert!(s.slot_line(Slot::Slot2).contains("\"fine\""));
        s.select_slot(Slot::Slot1);
        assert!(s.actuation_entries().is_empty());
        assert!(s.actuation_heading().contains("nothing to show"));
    }

    #[test]
    fn a_wrong_schema_has_a_good_crc_and_a_short_image_none() {
        let mut img = valid_image("x");
        img[0] = 4;
        let crc = mdapex_proto::crc::stm32_crc(&img[..CRC_OFFSET]).unwrap();
        img[CRC_OFFSET..PROFILE_LEN].copy_from_slice(&crc.to_le_bytes());
        assert!(matches!(
            SlotState::from_image(&img),
            SlotState::Invalid {
                crc_ok: Some(true),
                ..
            }
        ));
        assert!(matches!(
            SlotState::from_image(&[0; 10]),
            SlotState::Invalid { crc_ok: None, .. }
        ));
    }

    #[test]
    fn unknown_thresholds_read_as_unknown() {
        let mut img = valid_image("odd");
        // First analog key's thresholds to a pair that is no level.
        img[1084] = 1;
        img[1154] = 200;
        let crc = mdapex_proto::crc::stm32_crc(&img[..CRC_OFFSET]).unwrap();
        img[CRC_OFFSET..PROFILE_LEN].copy_from_slice(&crc.to_le_bytes());
        let mut s = AppState::new();
        s.apply(DeviceResult::Slot {
            slot: Slot::Slot0,
            image: Ok(img),
        });
        assert_eq!(
            s.actuation_entries()
                .iter()
                .filter(|e| e.ends_with("unknown"))
                .count(),
            1
        );
    }

    #[test]
    fn an_open_error_is_the_status_and_a_new_read_clears_it() {
        let mut s = AppState::new();
        s.apply(DeviceResult::Started);
        s.apply(DeviceResult::Info(Err(
            "no Apex Pro TKL (2022) (USB 1038:1628) found".into(),
        )));
        s.apply(DeviceResult::Finished);
        assert_eq!(
            s.status_line(),
            "Error: no Apex Pro TKL (2022) (USB 1038:1628) found"
        );
        s.apply(DeviceResult::Started);
        assert_eq!(s.status_line(), "Reading the keyboard...");
    }

    #[test]
    fn a_pulled_cable_mid_read_is_reported_and_unread_slots_stay_unread() {
        let mut s = AppState::new();
        s.apply(DeviceResult::Started);
        s.apply(DeviceResult::Info(Ok(info())));
        s.apply(DeviceResult::Slot {
            slot: Slot::Slot0,
            image: Ok(valid_image("a")),
        });
        s.apply(DeviceResult::Slot {
            slot: Slot::Slot1,
            image: Err("HID error: gone".into()),
        });
        s.apply(DeviceResult::Finished);
        assert!(
            s.status_line().ends_with("Error: slot 1: HID error: gone"),
            "{}",
            s.status_line()
        );
        assert_eq!(
            s.slot_line(Slot::Slot1),
            "Slot 1: read failed (HID error: gone)"
        );
        assert_eq!(s.slot_line(Slot::Slot2), "Slot 2: not read");
        assert!(s.can_read());
    }

    #[test]
    fn the_warning_comes_from_the_info() {
        let mut s = AppState::new();
        assert_eq!(s.warning_line(), None);
        s.apply(DeviceResult::Info(Ok(DeviceInfo {
            warning: Some("GG running".into()),
            ..info()
        })));
        assert_eq!(s.warning_line(), Some("GG running"));
    }

    #[test]
    fn selecting_reports_whether_anything_changed() {
        let mut s = AppState::new();
        assert!(!s.select_page(Page::Profiles));
        assert!(s.select_page(Page::Keys));
        assert!(!s.select_slot(Slot::Slot0));
        assert!(s.select_slot(Slot::Slot2));
        s.begin_read();
        s.device_lost("the device thread stopped".into());
        assert!(s.can_read());
        assert!(!s.watching(), "no watchdog for a read nobody will answer");
        assert!(s.status_line().contains("device thread stopped"));
    }

    #[test]
    fn a_read_asked_of_a_replacement_thread_stays_busy_until_it_finishes() {
        // The press found no thread: the window starts one and asks it, without ending the read.
        let mut s = AppState::new();
        let first = s.new_thread();
        assert!(s.begin_read());
        let second = s.new_thread();
        assert!(s.watching(), "the watchdog covers the replacement's read");
        assert!(!s.begin_read());
        assert!(!s.apply_from(first, DeviceResult::Finished));
        assert!(s.apply_from(second, DeviceResult::Started));
        assert!(s.apply_from(second, DeviceResult::Info(Ok(info()))));
        assert!(s.apply_from(second, DeviceResult::Finished));
        assert!(s.can_read());
        assert_eq!(s.error, None);
        // No thread could be started at all: the reason is shown and nothing is busy.
        assert!(s.begin_read());
        s.device_lost("could not start the device thread: out of memory".into());
        assert!(s.can_read() && !s.watching());
        assert_eq!(
            s.status_line(),
            "Firmware 1.19.7, layout 1, region 2. Error: could not start the device thread: out of memory"
        );
    }

    #[test]
    fn a_failed_read_keeps_what_was_read_and_shows_the_error() {
        let mut s = AppState::new();
        s.apply(DeviceResult::Started);
        s.apply(DeviceResult::Info(Ok(info())));
        s.apply(DeviceResult::Failed(
            "the read failed unexpectedly (boom)".into(),
        ));
        s.apply(DeviceResult::Finished);
        assert!(s.can_read());
        assert_eq!(
            s.status_line(),
            "Firmware 1.19.7, layout 1, region 2. Error: the read failed unexpectedly (boom)"
        );
    }

    #[test]
    fn the_watchdog_runs_while_busy_and_reports_no_answer() {
        let mut s = AppState::new();
        let first = s.new_thread();
        assert!(!s.watching());
        assert!(
            !s.no_answer(),
            "a watchdog after the read ended changes nothing"
        );
        assert_eq!(s.error, None);
        assert!(s.begin_read());
        assert!(s.watching());
        assert!(s.apply_from(first, DeviceResult::Started));
        assert!(s.apply_from(first, DeviceResult::Info(Ok(info()))));
        assert!(s.watching());
        // The keyboard stops answering mid-read.
        assert!(s.no_answer());
        assert!(!s.watching());
        assert!(s.can_read());
        assert!(
            s.status_line()
                .ends_with("Error: the keyboard did not answer"),
            "{}",
            s.status_line()
        );
        assert_eq!(s.slot_line(Slot::Slot0), "Slot 0: not read");
        // The window replaces the thread; the stuck one's late results are dropped.
        let second = s.new_thread();
        assert_ne!(first, second);
        assert!(!s.apply_from(
            first,
            DeviceResult::Slot {
                slot: Slot::Slot0,
                image: Ok(valid_image("late"))
            }
        ));
        assert!(!s.apply_from(first, DeviceResult::Finished));
        assert_eq!(s.slots[0], SlotState::Unread);
        assert!(s.status_line().contains("did not answer"));
        // A new read on the new thread works and clears the error.
        assert!(s.begin_read());
        assert!(
            !s.apply_from(first, DeviceResult::Finished),
            "a stale Finished does not end it"
        );
        assert!(s.watching());
        assert!(s.apply_from(second, DeviceResult::Started));
        assert_eq!(s.error, None);
        assert!(s.apply_from(second, DeviceResult::Finished));
        assert!(!s.watching());
    }
}
