//! Injects the client's mouse and keyboard on this Mac with CGEvent.
//!
//! Needs the Accessibility permission (macOS drops the events silently without it; the first
//! session shows macOS's prompt). Keys arrive as PC scan codes and go through `keymap`
//! (Ctrl → ⌘, Windows key → ⌃, Alt → ⌥). Modifier flags are set on every event ourselves, since
//! synthesized key events don't pick up earlier synthesized modifier presses everywhere.

use super::permissions;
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
    /// The display the pointer is on, and the one clicked last (a click on another display has
    /// to make that display's window the one typed into).
    display_now: Option<usize>,
    display_clicked: Option<usize>,
    /// Clicks on another display noted in the log so far.
    switches_noted: u32,
    /// Clicks whose app Lanes brought to the front, noted in the log so far.
    fronts_noted: u32,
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
            switches_noted: 0,
            fronts_noted: 0,
            click_count: 1,
        }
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
        let event = self.mouse_event(kind, cg);
        if let Some(e) = &event {
            CGEvent::set_integer_value_field(Some(e), CGEventField::MouseEventClickState, self.click_count);
            CGEvent::set_integer_value_field(Some(e), CGEventField::MouseEventButtonNumber, cg.0 as i64);
        }
        self.post(event);
        if down && button == MouseButton::Left {
            self.check_front(self.pos);
        }
    }

    /// After a click on a window, its app should be in front (typing and ⌘C go there). Some
    /// apps keep the front when a click comes from Lanes (seen with Citrix Viewer): then Lanes
    /// brings the clicked app to the front itself.
    fn check_front(&mut self, at: CGPoint) {
        let Some(owner) = super::window_places::owner_at(at) else { return };
        if owner as u32 == std::process::id() {
            return;
        }
        let noted = self.fronts_noted < 50;
        if noted {
            self.fronts_noted += 1;
        }
        let _ = std::thread::Builder::new().name("click-front".into()).spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            let front = super::window_places::front_pid();
            if front == Some(owner) {
                return;
            }
            let ok = super::window_places::bring_to_front(owner);
            if noted {
                lanes_core::logging::info(format!(
                    "input: a click on {}'s window left {} in front: {}",
                    super::window_places::app_name(owner),
                    front.map_or_else(|| "nothing".into(), super::window_places::app_name),
                    if ok { "brought it to the front" } else { "couldn't bring it to the front" }
                ));
            }
        });
    }

    /// A click on another display than the last: the window there should take the keyboard.
    /// The pointer arrives there first and the window server gets a moment to see it, and the
    /// log notes which app is in front before and after (the first few times).
    fn switch_display(&mut self) {
        self.display_clicked = self.display_now;
        let p = self.pos;
        self.post(self.mouse_event(CGEventType::MouseMoved, CGMouseButton::Left));
        std::thread::sleep(Duration::from_millis(30));
        self.pos = p;
        if self.switches_noted < 20 {
            self.switches_noted += 1;
            let before = front_app();
            let display = self.display_now;
            let _ = std::thread::Builder::new().name("click-check".into()).spawn(move || {
                std::thread::sleep(Duration::from_millis(400));
                lanes_core::logging::info(format!(
                    "input: click on display {} at ({:.0}, {:.0}): in front before {before}, after {}",
                    display.map_or(0, |d| d + 1),
                    p.x,
                    p.y,
                    front_app()
                ));
            });
        }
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
        let Some(k) = keymap::pc_to_mac(scancode, extended) else { return };
        if let Some(m) = k.modifier {
            if down {
                self.modifiers.insert(k.code, m);
            } else {
                self.modifiers.remove(&k.code);
            }
        }
        self.post(CGEvent::new_keyboard_event(self.source.as_deref(), k.code, down));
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

/// The app in front (whose window takes the keyboard), by name.
fn front_app() -> String {
    objc2_app_kit::NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .and_then(|a| a.localizedName())
        .map_or_else(|| "?".into(), |n| n.to_string())
}
