//! Injects the client's mouse and keyboard on this Mac with CGEvent.
//!
//! Needs the Accessibility permission (macOS drops the events silently without it; the first
//! session shows macOS's prompt). Keys arrive as PC scan codes and go through `keymap`
//! (Ctrl → ⌘, Windows key → ⌃, Alt → ⌥). Modifier flags are set on every event ourselves, since
//! synthesized key events don't pick up earlier synthesized modifier presses everywhere.

use super::permissions;
use super::window_places::{self, Before, Win};
use crate::keymap::{self, MacModifier};
use lanes_engine::media::InputInjector;
use lanes_engine::{InputEvent, MouseButton};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType,
    CGMouseButton, CGScrollEventUnit,
};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

const DOUBLE_CLICK: Duration = Duration::from_millis(500);
const DOUBLE_CLICK_DISTANCE: f64 = 4.0;
/// The Mac's key codes for C and V.
const C: u16 = 0x08;
const V: u16 = 0x09;

pub struct MacInjector {
    source: Option<CFRetained<CGEventSource>>,
    /// Display bounds in points, numbered like the capturer's displays; read again every so
    /// often (a screen's resolution or arrangement may change during a session).
    displays: Vec<CGRect>,
    displays_read: Instant,
    pos: CGPoint,
    buttons: BTreeSet<u8>,
    keys: BTreeSet<(u16, bool)>,
    /// Held modifier keys by Mac key code.
    modifiers: BTreeMap<u16, MacModifier>,
    last_click: Option<(MouseButton, Instant, CGPoint, i64)>,
    click_count: i64,
    /// Smart Home / End keys held: the Mac key each went down as, and whether with ⌘.
    smart: BTreeMap<u16, (u16, bool)>,
    /// The display the pointer is on, and the one clicked last (a click on another display has
    /// to make that display's window the one typed into).
    display_now: Option<usize>,
    display_clicked: Option<usize>,
    /// Clicks on windows without the keyboard noted in the log so far.
    clicks_noted: u32,
    /// ⌘C and ⌘V noted in the log so far.
    copies_noted: u32,
    /// Clicks whose windows were noted in the log so far.
    stacks_noted: u32,
}

// SAFETY: CGEventSource is an immutable CF object; CGEvent calls are thread-safe.
unsafe impl Send for MacInjector {}

impl MacInjector {
    pub fn new(displays: Vec<CGRect>) -> Self {
        if !permissions::request_accessibility() {
            lanes_core::logging::warn(
                "Accessibility permission missing: remote mouse and keyboard are ignored until Lanes is allowed in \
                 System Settings → Privacy & Security → Accessibility",
            );
        }
        let pos = displays.first().map_or(CGPoint { x: 0.0, y: 0.0 }, |r| r.origin);
        Self {
            source: CGEventSource::new(CGEventSourceStateID::HIDSystemState),
            displays,
            displays_read: Instant::now(),
            pos,
            buttons: BTreeSet::new(),
            keys: BTreeSet::new(),
            modifiers: BTreeMap::new(),
            last_click: None,
            display_now: None,
            display_clicked: None,
            clicks_noted: 0,
            copies_noted: 0,
            stacks_noted: 0,
            click_count: 1,
            smart: BTreeMap::new(),
        }
    }

    /// Home or End from Windows shortcuts: in a text field the line's start or end (⌘← / ⌘→),
    /// elsewhere a real Home or End (a page's top or bottom). Decided when the key goes down, and
    /// let go the same way.
    fn smart_key(&mut self, scancode: u16, (arrow, plain): (u16, u16), down: bool) {
        let (code, command) = if down {
            let pick = if window_places::typing() { (arrow, true) } else { (plain, false) };
            self.smart.insert(scancode, pick);
            pick
        } else {
            self.smart.remove(&scancode).unwrap_or((plain, false))
        };
        let Some(e) = CGEvent::new_keyboard_event(self.source.as_deref(), code, down) else { return };
        let flags = if command { self.flags() | CGEventFlags::MaskCommand } else { self.flags() };
        CGEvent::set_flags(Some(&e), flags);
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&e));
    }

    fn flags(&self) -> CGEventFlags {
        let mut f = CGEventFlags::empty();
        for m in self.modifiers.values() {
            f |= match m {
                MacModifier::Command => CGEventFlags::MaskCommand,
                MacModifier::Control => CGEventFlags::MaskControl,
                MacModifier::Option => CGEventFlags::MaskAlternate,
                MacModifier::Shift => CGEventFlags::MaskShift,
            };
        }
        f
    }

    fn post(&self, event: Option<CFRetained<CGEvent>>) {
        let Some(e) = event else { return };
        CGEvent::set_flags(Some(&e), self.flags());
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&e));
    }

    fn mouse_event(&self, kind: CGEventType, button: CGMouseButton) -> Option<CFRetained<CGEvent>> {
        CGEvent::new_mouse_event(self.source.as_deref(), kind, self.pos, button)
    }

    fn move_to(&mut self, p: CGPoint) {
        self.pos = p;
        let (kind, button) = if self.buttons.contains(&0) {
            (CGEventType::LeftMouseDragged, CGMouseButton::Left)
        } else if self.buttons.contains(&1) {
            (CGEventType::RightMouseDragged, CGMouseButton::Right)
        } else if let Some(&b) = self.buttons.iter().next() {
            (CGEventType::OtherMouseDragged, other_button(b))
        } else {
            (CGEventType::MouseMoved, CGMouseButton::Left)
        };
        self.post(self.mouse_event(kind, button));
    }

    fn button(&mut self, button: MouseButton, down: bool) {
        let id = button as u8;
        if down && button == MouseButton::Left && self.display_now != self.display_clicked {
            self.switch_display();
        }
        if down {
            // macOS apps read the click count from the event: count clicks at the same spot.
            let now = Instant::now();
            self.click_count = match self.last_click {
                Some((b, t, p, n))
                    if b == button
                        && now.duration_since(t) < DOUBLE_CLICK
                        && (p.x - self.pos.x).abs() < DOUBLE_CLICK_DISTANCE
                        && (p.y - self.pos.y).abs() < DOUBLE_CLICK_DISTANCE =>
                {
                    n % 3 + 1
                }
                _ => 1,
            };
            self.last_click = Some((button, now, self.pos, self.click_count));
            self.buttons.insert(id);
        } else {
            self.buttons.remove(&id);
        }
        let (kind, cg) = match (button, down) {
            (MouseButton::Left, true) => (CGEventType::LeftMouseDown, CGMouseButton::Left),
            (MouseButton::Left, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left),
            (MouseButton::Right, true) => (CGEventType::RightMouseDown, CGMouseButton::Right),
            (MouseButton::Right, false) => (CGEventType::RightMouseUp, CGMouseButton::Right),
            (_, true) => (CGEventType::OtherMouseDown, other_button(id)),
            (_, false) => (CGEventType::OtherMouseUp, other_button(id)),
        };
        // Which window the click is for, and which has the keyboard, before it happens.
        let watch = if down && button == MouseButton::Left {
            let before = window_places::click_target(self.pos);
            let command = self.modifiers.values().any(|m| *m == MacModifier::Command);
            if self.stacks_noted < 30 {
                self.stacks_noted += 1;
                let name = |w: Option<Win>| w.map_or_else(|| "none".into(), |w| window_places::app_name(w.pid));
                lanes_core::logging::info(format!(
                    "input: click{} on screen {} at ({:.0}, {:.0}), click count {}: window {}, keyboard with {}; there: {}",
                    if self.modifiers.is_empty() {
                        String::new()
                    } else {
                        format!(" with {:?}", self.modifiers.values().collect::<Vec<_>>())
                    },
                    self.display_now.map_or(0, |d| d + 1),
                    self.pos.x,
                    self.pos.y,
                    self.click_count,
                    name(before.at),
                    name(before.keys),
                    before.stack.join(" > ")
                ));
            }
            match before.at {
                // ⌘-click: macOS leaves the keyboard where it is on purpose.
                Some(clicked)
                    if !command && before.keys != Some(clicked) && clicked.pid as u32 != std::process::id() =>
                {
                    Some((clicked, before))
                }
                _ => None,
            }
        } else {
            None
        };
        let event = self.mouse_event(kind, cg);
        if let Some(e) = &event {
            CGEvent::set_integer_value_field(Some(e), CGEventField::MouseEventClickState, self.click_count);
            CGEvent::set_integer_value_field(Some(e), CGEventField::MouseEventButtonNumber, cg.0 as i64);
        }
        self.post(event);
        if let Some((clicked, before)) = watch {
            self.check_keyboard(clicked, before, self.pos);
        }
    }

    /// After a click on a window that didn't have the keyboard, that window should have it
    /// (typing and ⌘C go there). Sometimes it doesn't when the click comes from Lanes (seen with
    /// Citrix Viewer, and across screens): when the keyboard stayed with a window that was there
    /// before, Lanes gives it to the clicked window itself. A window the click opened (a dialog)
    /// keeps it.
    fn check_keyboard(&mut self, clicked: Win, before: Before, at: CGPoint) {
        let display = self.display_now.map_or(0, |d| d + 1);
        let noted = self.clicks_noted < 60;
        if noted {
            self.clicks_noted += 1;
        }
        let _ = std::thread::Builder::new().name("click-keyboard".into()).spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            let after = window_places::keyboard_window();
            let app = window_places::app_name(clicked.pid);
            let name = |w: Option<Win>| w.map_or_else(|| "nothing".into(), |w| window_places::app_name(w.pid));
            let what = if after == Some(clicked) {
                "it took the keyboard".to_string()
            } else if window_places::click_target(at).at != Some(clicked) {
                // The click closed or minimized it (a background window's buttons don't bring
                // their app forward).
                "the window went away".to_string()
            } else if after.is_some_and(|w| !before.windows.contains(&w.number)) {
                format!("a new window of {} took the keyboard", name(after))
            } else if after.is_some_and(|w| w.pid != clicked.pid) && after != before.keys {
                format!("{} took the keyboard", name(after))
            } else {
                let given = window_places::give_keyboard(clicked.pid, at);
                std::thread::sleep(Duration::from_millis(100));
                let now = window_places::keyboard_window() == Some(clicked);
                // Always noted: this is what goes wrong.
                lanes_core::logging::info(format!(
                    "input: a click on {app}'s window (screen {display}) left the keyboard with {}'s{}: Lanes gave it the keyboard ({})",
                    name(after),
                    if after.is_some_and(|w| w.pid == clicked.pid) { " other window" } else { "" },
                    match (given, now) {
                        (_, true) => "worked",
                        (true, false) => "macOS agreed, but it still doesn't have it",
                        (false, false) => "macOS refused",
                    }
                ));
                return;
            };
            if noted {
                lanes_core::logging::info(format!("input: a click on {app}'s window (screen {display}): {what}"));
            }
        });
    }

    /// A click on another display than the last: the pointer arrives there first and the window
    /// server gets a moment to see it.
    fn switch_display(&mut self) {
        self.display_clicked = self.display_now;
        self.post(self.mouse_event(CGEventType::MouseMoved, CGMouseButton::Left));
        std::thread::sleep(Duration::from_millis(30));
    }

    /// ⌘C and ⌘V: which app gets them, and whether ⌘C copied anything (the first few times).
    fn check_copy(&mut self, code: u16) {
        if self.copies_noted >= 40 {
            return;
        }
        self.copies_noted += 1;
        let app = front_app();
        if code == V {
            return lanes_core::logging::info(format!("input: ⌘V to {app}"));
        }
        let count = clipboard_count();
        let _ = std::thread::Builder::new().name("copy-check".into()).spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            lanes_core::logging::info(format!(
                "input: ⌘C to {app}: {}",
                if clipboard_count() != count { "copied" } else { "nothing was copied" }
            ));
        });
    }

    fn wheel(&self, delta: i16, horizontal: bool) {
        // Windows: 120 per notch = 3 lines, positive = up / right. macOS: positive = up / left.
        let (units, amount) = if delta % 120 == 0 {
            (CGScrollEventUnit::Line, delta as i32 / 40)
        } else {
            (CGScrollEventUnit::Pixel, delta as i32 / 3) // touchpads send small steps
        };
        let (y, x) = if horizontal { (0, -amount) } else { (amount, 0) };
        self.post(CGEvent::new_scroll_wheel_event2(self.source.as_deref(), units, 2, y, x, 0));
    }

    fn key(&mut self, scancode: u16, extended: bool, down: bool) {
        if extended && let Some(line_key) = smart_line_key(scancode) {
            self.smart_key(scancode, line_key, down);
            return;
        }
        let Some(k) = keymap::pc_to_mac(scancode, extended) else { return };
        if let Some(m) = k.modifier {
            if down {
                self.modifiers.insert(k.code, m);
            } else {
                self.modifiers.remove(&k.code);
            }
        }
        self.post(CGEvent::new_keyboard_event(self.source.as_deref(), k.code, down));
        let only_command = !self.modifiers.is_empty() && self.modifiers.values().all(|m| *m == MacModifier::Command);
        if down && only_command && (k.code == C || k.code == V) {
            self.check_copy(k.code);
        }
    }
}

/// CGMouseButton numbers: 0 left, 1 right, 2 middle, 3 back, 4 forward.
fn other_button(id: u8) -> CGMouseButton {
    CGMouseButton(id as u32)
}

impl InputInjector for MacInjector {
    fn inject(&mut self, event: &InputEvent, display: Option<u32>) {
        match *event {
            InputEvent::MouseMove { x, y, .. } => {
                if self.displays_read.elapsed() > Duration::from_millis(500) {
                    self.displays = super::capture::displays().into_iter().map(|(_, r)| r).collect();
                    self.displays_read = Instant::now();
                }
                let index = display.map(super::capture::display_index);
                let Some(r) = index.and_then(|d| self.displays.get(d)) else { return };
                self.display_now = index;
                let p = CGPoint {
                    x: r.origin.x + x as f64 / 65535.0 * (r.size.width - 1.0).max(0.0),
                    y: r.origin.y + y as f64 / 65535.0 * (r.size.height - 1.0).max(0.0),
                };
                self.move_to(p);
            }
            InputEvent::MouseButton { button, down } => self.button(button, down),
            InputEvent::Wheel { delta, horizontal } => self.wheel(delta, horizontal),
            InputEvent::Key { scancode, extended, down } => {
                if down {
                    self.keys.insert((scancode, extended));
                } else {
                    self.keys.remove(&(scancode, extended));
                }
                self.key(scancode, extended, down);
            }
            InputEvent::ReleaseAll => {
                for (scancode, extended) in std::mem::take(&mut self.keys) {
                    self.key(scancode, extended, false);
                }
                self.modifiers.clear();
                for id in std::mem::take(&mut self.buttons) {
                    let b =
                        [MouseButton::Left, MouseButton::Right, MouseButton::Middle, MouseButton::X1, MouseButton::X2]
                            [id as usize];
                    self.button(b, false);
                }
            }
        }
    }
}

/// The clipboard's change count (changes with every copy).
fn clipboard_count() -> isize {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    // SAFETY: NSPasteboard's shared clipboard and its change count (an NSInteger).
    unsafe {
        let board: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        if board.is_null() { 0 } else { msg_send![board, changeCount] }
    }
}

/// The app in front (whose window takes the keyboard), by name.
fn front_app() -> String {
    objc2_app_kit::NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .and_then(|a| a.localizedName())
        .map_or_else(|| "?".into(), |n| n.to_string())
}

/// The Mac keys for a smart Home / End scan code (see `keys::SMART_HOME`): the arrow for the
/// line's end in a text field, and the plain key elsewhere.
fn smart_line_key(scancode: u16) -> Option<(u16, u16)> {
    match (scancode, true) {
        crate::keys::SMART_HOME => Some((0x7B, 0x73)), // ← or Home
        crate::keys::SMART_END => Some((0x7C, 0x77)),  // → or End
        _ => None,
    }
}
