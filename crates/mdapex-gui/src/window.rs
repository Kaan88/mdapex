//! The window, on `mdshared_ui::host` (DESIGN 7). It draws [`AppState`] and turns clicks and keys
//! into model changes and device requests; it never touches HID. Results come back from the
//! device thread as [`Msg::Device`] through the host's proxy.
//!
//! Skeleton: a title row, "Read keyboard" with the device status beside it, the page selector,
//! and the pages as plain text (Profiles and Actuation filled, the others "not yet"). The key-map
//! widget, forms, the single-instance mutex and saved settings are later work.

use std::process::ExitCode;

use mdapex_proto::flash::Slot;
use mdshared_ui::chrome::{self, WinButton};
use mdshared_ui::controls::button::{self, Kind, Look};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::host::{self, App, Button, Config, Cx, Event};
use mdshared_ui::keys::KeyName;
use mdshared_ui::press::{self, Armed};
use mdshared_ui::segments;
use mdshared_ui::theme::{DARK, LIGHT, Palette};
use mdshared_ui::window;

use crate::device::{self, DeviceThread, Request};
use crate::model::{self, AppState, DeviceResult, Page, ThreadId};

pub enum Msg {
    /// A result, tagged with the device thread that sent it.
    Device(ThreadId, DeviceResult),
}

/// The named timer that gives up on a read the keyboard does not answer.
const WATCHDOG: &str = "device-watchdog";

/// Every place a press can land.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Title,
    Caption(WinButton),
    Read,
    Page(usize),
    Slot(Slot),
}

const MARGIN: f32 = 16.0;
const READ: Rect = Rect {
    x: MARGIN,
    y: chrome::TITLE_H + 12.0,
    w: 140.0,
    h: 32.0,
};
const STATUS_X: f32 = READ.x + READ.w + 12.0;
const WARNING_Y: f32 = READ.y + READ.h + 14.0;
const BAR_Y: f32 = WARNING_Y + 18.0;
const CONTENT_Y: f32 = BAR_Y + segments::SEGMENT_H + 20.0;
const LINE_H: f32 = 22.0;
const ROW_H: f32 = 30.0;
const COLUMN_W: f32 = 140.0;
const TEXT: f32 = 13.0;

/// The rectangle of a slot's row on the Profiles page, below its heading line.
fn slot_row(slot: Slot, width: f32) -> Rect {
    let y = CONTENT_Y + LINE_H + 8.0 + slot.index() as f32 * ROW_H;
    Rect::new(MARGIN, y, (width - 2.0 * MARGIN).max(0.0), ROW_H - 2.0)
}

/// The maximize button's rectangle for the system's snap layouts, off the resize band when the
/// window is restored.
fn max_button(w: f32, maximized: bool) -> Rect {
    let mut max = caption(w, WinButton::Max);
    if !maximized {
        max.y += window::EDGE;
        max.h -= window::EDGE;
    }
    max
}

fn caption(w: f32, b: WinButton) -> Rect {
    let n = match b {
        WinButton::Close => 0,
        WinButton::Max => 1,
        WinButton::Min => 2,
    };
    chrome::win_button_rect(w, n)
}

struct Gui {
    state: AppState,
    device: Option<DeviceThread>,
    pal: Palette,
    hover: Option<Target>,
    pressed: Armed<Target>,
    /// The selector's option rectangles from the last frame (they need the painter to measure).
    page_rects: Vec<Rect>,
}

impl Gui {
    fn target(&self, w: f32, x: f32, y: f32) -> Option<Target> {
        if !chrome::NATIVE_FRAME {
            for b in [WinButton::Close, WinButton::Max, WinButton::Min] {
                if caption(w, b).contains(x, y) {
                    return Some(Target::Caption(b));
                }
            }
        }
        if y < chrome::TITLE_H {
            return Some(Target::Title);
        }
        if READ.contains(x, y) {
            return Some(Target::Read);
        }
        if let Some(i) = segments::selector_at(&self.page_rects, x, y) {
            return Some(Target::Page(i));
        }
        if self.state.page == Page::Profiles {
            return Slot::ALL
                .into_iter()
                .find(|&s| slot_row(s, w).contains(x, y))
                .map(Target::Slot);
        }
        None
    }

    /// Start a device thread, abandoning the one before (if any): its results no longer count and
    /// it sends nothing more. False (reported, and nothing is busy) when it could not be started.
    fn start_device(&mut self, cx: &mut Cx<'_, Msg>) -> bool {
        self.device = None;
        let id = self.state.new_thread();
        let proxy = cx.proxy();
        match DeviceThread::spawn(device::Hid, move |r| proxy.send(Msg::Device(id, r))) {
            Ok(d) => self.device = Some(d),
            Err(e) => self
                .state
                .device_lost(format!("could not start the device thread: {e}")),
        }
        self.device.is_some()
    }

    /// Ask the device thread for a read; false when there is none or it has ended.
    fn request_read(&self) -> bool {
        self.device
            .as_ref()
            .is_some_and(|d| d.request(Request::ReadAll))
    }

    /// Run the watchdog while a read is under way, restarting its wait; stop it otherwise.
    fn watch(&self, cx: &mut Cx<'_, Msg>) {
        if self.state.watching() {
            let at = cx.now() + model::ANSWER_TIMEOUT;
            cx.timer_at(WATCHDOG, at);
        } else {
            cx.cancel_timer(WATCHDOG);
        }
    }

    fn read(&mut self, cx: &mut Cx<'_, Msg>) {
        if !self.state.begin_read() {
            return;
        }
        // No thread (it could not be started before) or it has ended: start one and ask that
        // one, so the press still reads. The read stays busy unless that fails too.
        if !self.request_read() && self.start_device(cx) && !self.request_read() {
            self.state.device_lost("the device thread stopped".into());
        }
        self.watch(cx);
        cx.request_redraw_all();
    }

    fn page(&mut self, cx: &mut Cx<'_, Msg>, i: usize) {
        if let Some(p) = Page::from_index(i)
            && self.state.select_page(p)
        {
            cx.request_redraw_all();
        }
    }

    fn slot(&mut self, cx: &mut Cx<'_, Msg>, slot: Slot) {
        if self.state.select_slot(slot) {
            cx.request_redraw_all();
        }
    }

    fn let_go(&mut self, cx: &mut Cx<'_, Msg>) {
        if press::let_go_all(&mut [&mut self.pressed]) {
            cx.request_redraw_all();
        }
    }

    fn draw_page(&self, p: &mut Painter, w: f32, h: f32) {
        let pal = &self.pal;
        let max = (w - 2.0 * MARGIN).max(0.0);
        let first = CONTENT_Y + LINE_H / 2.0;
        match self.state.page {
            Page::Profiles => {
                let head = "Onboard profiles. Which slot is active is not known yet. \
                            Click a slot to show it on the Actuation page.";
                p.text(Face::Ui, TEXT, MARGIN, first, head, pal.muted, max);
                for slot in Slot::ALL {
                    let r = slot_row(slot, w);
                    if slot == self.state.shown_slot {
                        p.fill(r, pal.on);
                    } else if self.hover == Some(Target::Slot(slot)) {
                        p.fill(r, pal.hover);
                    }
                    let line = self.state.slot_line(slot);
                    p.text(
                        Face::Ui,
                        TEXT,
                        r.x + 8.0,
                        r.cy(),
                        &line,
                        pal.text,
                        r.w - 16.0,
                    );
                }
            }
            Page::Actuation => {
                let head = self.state.actuation_heading();
                p.text(Face::Semibold, TEXT, MARGIN, first, &head, pal.text, max);
                let top = CONTENT_Y + LINE_H + 8.0;
                let rows = (((h - top - MARGIN) / LINE_H).floor() as usize).max(1);
                for (i, e) in self.state.actuation_entries().iter().enumerate() {
                    let x = MARGIN + (i / rows) as f32 * COLUMN_W;
                    let y = top + (i % rows) as f32 * LINE_H + LINE_H / 2.0;
                    p.text(Face::Ui, TEXT, x, y, e, pal.text, COLUMN_W - 8.0);
                }
            }
            other => {
                let line = format!(
                    "{}: not yet. This page comes in a later step.",
                    other.label()
                );
                p.text(Face::Ui, TEXT, MARGIN, first, &line, pal.muted, max);
            }
        }
    }
}

impl App for Gui {
    type Message = Msg;

    fn start(&mut self, cx: &mut Cx<'_, Msg>) {
        let _ = self.start_device(cx);
        // The toolkit asks for the maximize button here as well as in `draw` (host/cx.rs).
        if !chrome::NATIVE_FRAME {
            let w = cx.size().0;
            cx.set_maximize_button(Some(max_button(w, cx.maximized())));
        }
    }

    fn event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        let w = cx.size().0;
        if press::is_lost(&event) {
            self.let_go(cx);
        }
        match event {
            Event::PointerMove { x, y } => {
                let t = self.target(w, x, y);
                if t != self.hover {
                    self.hover = t;
                    cx.request_redraw_all();
                }
            }
            Event::PointerLeave => {
                if self.hover.take().is_some() {
                    cx.request_redraw_all();
                }
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                clicks,
            } => match self.target(w, x, y) {
                Some(Target::Title) if clicks == 2 => cx.title_double_click(),
                Some(Target::Title) => cx.drag_window(),
                Some(t) => {
                    self.pressed.press(t);
                    cx.request_redraw_all();
                }
                None => {}
            },
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                cx.request_redraw_all();
                let Some(t) = self.pressed.release(self.target(w, x, y).as_ref()) else {
                    return;
                };
                match t {
                    Target::Caption(WinButton::Close) => cx.exit(),
                    Target::Caption(WinButton::Max) => cx.toggle_maximize(),
                    Target::Caption(WinButton::Min) => cx.minimize(),
                    Target::Read => self.read(cx),
                    Target::Page(i) => self.page(cx, i),
                    Target::Slot(s) => self.slot(cx, s),
                    Target::Title => {}
                }
            }
            Event::Key(k) if !k.mods.alt => match k.name {
                Some(KeyName::F(5)) if !k.repeat => self.read(cx),
                Some(ref n @ (KeyName::Left | KeyName::Right | KeyName::Home | KeyName::End)) => {
                    let count = Page::ALL.len();
                    if let Some(i) = segments::selector_key(Some(self.state.page.index()), count, n)
                    {
                        self.page(cx, i);
                    }
                }
                Some(KeyName::Up | KeyName::Down) if self.state.page == Page::Profiles => {
                    let i = self.state.shown_slot.index();
                    let next = if k.name == Some(KeyName::Up) {
                        i.checked_sub(1)
                    } else {
                        Some(i + 1)
                    };
                    if let Some(s) = next.and_then(Slot::from_index) {
                        self.slot(cx, s);
                    }
                }
                _ => {}
            },
            Event::Theme { dark } => {
                self.pal = if dark { DARK } else { LIGHT };
                cx.set_dark(dark);
                cx.request_redraw_all();
            }
            Event::Focus(_) => cx.request_redraw_all(),
            Event::CloseRequested => cx.exit(),
            _ => {}
        }
    }

    fn message(&mut self, cx: &mut Cx<'_, Msg>, message: Msg) {
        match message {
            Msg::Device(thread, r) => {
                if self.state.apply_from(thread, r) {
                    self.watch(cx);
                    cx.request_redraw_all();
                }
            }
        }
    }

    fn timer_fired(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        if name == WATCHDOG && self.state.no_answer() {
            // The HID call may never return: leave that thread behind and start afresh.
            let _ = self.start_device(cx);
            cx.request_redraw_all();
        }
    }

    fn draw(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, damage: Rect) {
        let pal = self.pal;
        let (w, h) = cx.size();
        p.fill(damage, pal.page);

        let title = Rect::new(0.0, 0.0, w, chrome::TITLE_H);
        p.fill(title, pal.title);
        let title_x = if chrome::NATIVE_FRAME {
            chrome::TABS_LEFT
        } else {
            MARGIN
        };
        let ink = if cx.focused() { pal.text } else { pal.muted };
        p.text(
            Face::Semibold,
            TEXT,
            title_x,
            title.cy(),
            cx.title(),
            ink,
            300.0,
        );
        if !chrome::NATIVE_FRAME {
            for b in [WinButton::Min, WinButton::Max, WinButton::Close] {
                let t = Target::Caption(b);
                chrome::draw_win_button(
                    p,
                    &pal,
                    b,
                    caption(w, b),
                    cx.maximized(),
                    self.hover == Some(t),
                    self.pressed.is(&t),
                );
            }
            let max = max_button(w, cx.maximized());
            cx.set_maximize_button(Some(max));
        }

        let over = self.hover == Some(Target::Read);
        let look = Look {
            hovered: over,
            pressed: over && self.pressed.is(&Target::Read),
            disabled: !self.state.can_read(),
            ..Look::default()
        };
        button::draw(p, &pal, READ, "Read keyboard", Kind::Primary, look);
        let status = self.state.status_line();
        let ink = if self.state.error.is_some() {
            pal.danger
        } else {
            pal.text
        };
        p.text(
            Face::Ui,
            TEXT,
            STATUS_X,
            READ.cy(),
            &status,
            ink,
            (w - STATUS_X - MARGIN).max(0.0),
        );
        let warn = self
            .state
            .warning_line()
            .unwrap_or("Read-only: nothing is written to the keyboard.");
        p.text(
            Face::Ui,
            12.0,
            MARGIN,
            WARNING_Y,
            warn,
            pal.muted,
            (w - 2.0 * MARGIN).max(0.0),
        );

        let labels = Page::labels();
        let bar = Rect::new(
            MARGIN,
            BAR_Y,
            segments::bar_width(p, &labels),
            segments::SEGMENT_H,
        );
        let hovered = match self.hover {
            Some(Target::Page(i)) => Some(i),
            _ => None,
        };
        self.page_rects = segments::draw_selector(
            p,
            &pal,
            bar,
            &labels,
            Some(self.state.page.index()),
            hovered,
        );

        self.draw_page(p, w, h);
    }
}

pub fn run() -> ExitCode {
    let dark = mdshared_ui::platform::system_is_dark();
    let app = Gui {
        state: AppState::new(),
        device: None,
        pal: if dark { DARK } else { LIGHT },
        hover: None,
        pressed: Armed::new(),
        page_rects: Vec::new(),
    };
    let config = Config::new("mdapex")
        .size(980.0, 640.0)
        // Tall enough for the Actuation page's list (68 keys in four columns of 17 rows, the
        // most that fit side by side at the least width); lower, its last columns would fall
        // off the right edge.
        .min_size(720.0, 600.0)
        .app_id("mdapex-gui")
        .dark(dark)
        // PORTING rule 10: MDSHARED_BACKGROUND=1 keeps a test run's window in the background.
        .background_from_env();
    match host::run(config, app) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mdapex-gui: {e}");
            ExitCode::FAILURE
        }
    }
}
