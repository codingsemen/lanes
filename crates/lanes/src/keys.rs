//! Windows shortcuts on a Mac: the viewer turns the Windows habits it knows into the Mac's own
//! shortcuts before the keys leave this PC (Ctrl+← → a word back,
//! Alt+Tab → the app switcher, the Windows key alone → Spotlight, …). Off, or when the other PC
//! isn't a Mac, keys go as they are.
//!
//! Everything is said in PC keys, which the Mac reads as Ctrl → ⌘, Alt → ⌥, Windows key → ⌃
//! (see `keymap`). A shortcut's modifiers are put in place just for its key: the Mac's modifiers
//! follow the keys held here again on the next key, or when the key is let go. Alt+Tab keeps ⌘
//! held until Alt is let go, so the app switcher stays open while Tab is pressed again.

// Lane windows (which send keys) are on Windows only so far.
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::{BTreeMap as HashMap, BTreeSet as HashSet};
use std::sync::Mutex;

/// Modifier kinds, as bits.
pub const CTRL: u8 = 1;
pub const ALT: u8 = 2;
pub const SHIFT: u8 = 4;
pub const WIN: u8 = 8;
const KINDS: [u8; 4] = [CTRL, ALT, SHIFT, WIN];

/// A PC key by scan code (set 1) and the E0 prefix.
pub type Key = (u16, bool);

const HOME: Key = (0x47, true);
const END: Key = (0x4F, true);
const LEFT: Key = (0x4B, true);
const RIGHT: Key = (0x4D, true);
const UP: Key = (0x48, true);
const DOWN: Key = (0x50, true);
const DELETE: Key = (0x53, true);
const BACKSPACE: Key = (0x0E, false);
const TAB: Key = (0x0F, false);
const SPACE: Key = (0x39, false);
const F4: Key = (0x3E, false);
const PRINT: Key = (0x37, true);
/// Home and End where the Mac decides: the start or end of the line in a text field (⌘← / ⌘→),
/// else a real Home or End (the top or bottom of a page). Codes no keyboard sends.
pub const SMART_HOME: Key = (0x147, true);
pub const SMART_END: Key = (0x14F, true);

/// The modifier kind of a PC key, if it is one.
fn kind(key: Key) -> Option<u8> {
    match key {
        (0x1D, _) => Some(CTRL),
        (0x38, _) => Some(ALT),
        (0x2A, false) | (0x36, false) => Some(SHIFT),
        (0x5B, true) | (0x5C, true) => Some(WIN),
        _ => None,
    }
}

/// The key that stands for a modifier kind when one is added.
fn default_key(kind: u8) -> Key {
    match kind {
        CTRL => (0x1D, false),
        ALT => (0x38, false),
        SHIFT => (0x2A, false),
        _ => (0x5B, true),
    }
}

/// What a rule matches: a key by position, or by the letter or digit it types here (Windows'
/// virtual key), so Ctrl+Y means the key labeled Y whatever the layout.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Is {
    At(Key),
    Types(u8),
}

struct Rule {
    key: Is,
    /// The modifiers held here (Shift too, unless `keep_shift`).
    held: u8,
    out: Is,
    /// The modifiers the Mac gets (Ctrl = ⌘, Alt = ⌥, Win = ⌃).
    with: u8,
    /// Shift held here stays held (selecting with Shift works).
    keep_shift: bool,
    /// The held modifier stays the new one until it's let go (from, to).
    sticky: Option<(u8, u8)>,
    /// What it does, for the Keys page.
    label: (&'static str, &'static str),
}

const fn rule(key: Is, held: u8, out: Is, with: u8, keep_shift: bool, label: (&'static str, &'static str)) -> Rule {
    Rule { key, held, out, with, keep_shift, sticky: None, label }
}

static RULES: [Rule; 17] = [
    rule(Is::At(HOME), 0, Is::At(SMART_HOME), 0, true, ("Home / End", "Line start / end, page top / bottom")),
    rule(Is::At(END), 0, Is::At(SMART_END), 0, true, ("", "")),
    rule(Is::At(HOME), CTRL, Is::At(UP), CTRL, true, ("Ctrl + Home / End", "Start / end of the text")),
    rule(Is::At(END), CTRL, Is::At(DOWN), CTRL, true, ("", "")),
    rule(Is::At(LEFT), CTRL, Is::At(LEFT), ALT, true, ("Ctrl + ← / →", "Word by word")),
    rule(Is::At(RIGHT), CTRL, Is::At(RIGHT), ALT, true, ("", "")),
    rule(Is::At(UP), CTRL, Is::At(UP), ALT, true, ("", "")),
    rule(Is::At(DOWN), CTRL, Is::At(DOWN), ALT, true, ("", "")),
    rule(Is::At(BACKSPACE), CTRL, Is::At(BACKSPACE), ALT, false, ("Ctrl + Backspace / Del", "Delete a word")),
    rule(Is::At(DELETE), CTRL, Is::At(DELETE), ALT, false, ("", "")),
    rule(Is::Types(b'Y'), CTRL, Is::Types(b'Z'), CTRL | SHIFT, false, ("Ctrl + Y", "Redo")),
    rule(Is::At(TAB), CTRL, Is::At(TAB), WIN, true, ("Ctrl + Tab", "Next tab")),
    Rule {
        key: Is::At(TAB),
        held: ALT,
        out: Is::At(TAB),
        with: CTRL,
        keep_shift: true,
        sticky: Some((ALT, CTRL)),
        label: ("Alt + Tab", "Switch apps"),
    },
    rule(Is::At(F4), ALT, Is::Types(b'Q'), CTRL, false, ("Alt + F4", "Quit the app")),
    rule(Is::At(TAB), WIN, Is::At(UP), WIN, false, ("Win + Tab", "Mission Control")),
    rule(
        Is::Types(b'S'),
        WIN | SHIFT,
        Is::Types(b'4'),
        CTRL | SHIFT,
        false,
        ("Win + Shift + S", "Screenshot of an area"),
    ),
    rule(Is::At(PRINT), 0, Is::Types(b'3'), CTRL | SHIFT, false, ("Print", "Screenshot")),
];

/// The Windows shortcuts that are turned into the Mac's, for the Keys page (keys, what it does).
pub fn shortcuts() -> Vec<(&'static str, &'static str)> {
    let mut list = vec![("Win", "Spotlight")];
    list.extend(RULES.iter().map(|r| r.label).filter(|l| !l.0.is_empty()));
    list.push(("Win + .", "Emoji"));
    list
}

/// One keyboard's state between this PC and the Mac.
pub struct Translator {
    on: bool,
    /// The scan code of the key that types a letter or digit here (Windows' virtual key).
    scancode_of: fn(u8) -> u16,
    /// Modifier keys held here.
    held: HashSet<Key>,
    /// Modifier keys held on the Mac, by kind.
    mac: HashMap<u8, Key>,
    /// A held modifier that counts as another until it's let go (Alt as ⌘ for Alt+Tab).
    sticky: HashMap<u8, u8>,
    /// The Windows key went down and nothing else yet (let go alone: Spotlight).
    win_alone: bool,
    /// Keys held here and the key the Mac got for each.
    sent: HashMap<Key, Key>,
}

/// A key event for the Mac: (scan code, E0, down).
pub type Out = (u16, bool, bool);

impl Translator {
    pub const fn new(scancode_of: fn(u8) -> u16) -> Self {
        Self {
            on: false,
            scancode_of,
            held: HashSet::new(),
            mac: HashMap::new(),
            sticky: HashMap::new(),
            win_alone: false,
            sent: HashMap::new(),
        }
    }

    pub fn set_on(&mut self, on: bool) {
        self.on = on;
    }

    /// Forgets every key (the lane lost the keyboard; the Mac releases everything).
    pub fn reset(&mut self) {
        self.held.clear();
        self.mac.clear();
        self.sticky.clear();
        self.win_alone = false;
        self.sent.clear();
    }

    fn held_kinds(&self) -> u8 {
        self.held.iter().filter_map(|k| kind(*k)).fold(0, |a, b| a | b)
    }

    /// The Mac's modifiers for the keys held here.
    fn resting(&self) -> u8 {
        let mut kinds = 0;
        for k in KINDS {
            if self.held_kinds() & k == 0 || (k == WIN && self.win_alone) {
                continue;
            }
            kinds |= self.sticky.get(&k).copied().unwrap_or(k);
        }
        kinds
    }

    /// Lets go and presses modifiers on the Mac until it holds exactly `kinds` (lets go first).
    fn hold(&mut self, kinds: u8, out: &mut Vec<Out>) {
        for k in KINDS {
            if kinds & k == 0
                && let Some(key) = self.mac.remove(&k)
            {
                out.push((key.0, key.1, false));
            }
        }
        for k in KINDS {
            if kinds & k != 0 && !self.mac.contains_key(&k) {
                // The key held here for it, else the left one.
                let key = self.held.iter().copied().find(|h| kind(*h) == Some(k)).unwrap_or(default_key(k));
                out.push((key.0, key.1, true));
                self.mac.insert(k, key);
            }
        }
    }

    fn key_of(&self, is: Is) -> Key {
        match is {
            Is::At(k) => k,
            Is::Types(c) => ((self.scancode_of)(c), false),
        }
    }

    /// A mouse button goes down: the Mac's modifiers follow the keys held here (Ctrl+click is ⌘-click).
    pub fn click(&mut self) -> Vec<Out> {
        let mut out = Vec::new();
        if self.on {
            self.win_alone = false;
            let rest = self.resting();
            self.hold(rest, &mut out);
        }
        out
    }

    /// A key here (`vk`: Windows' virtual key, for letters and digits); what the Mac gets.
    pub fn key(&mut self, key: Key, vk: u8, down: bool) -> Vec<Out> {
        if !self.on {
            return vec![(key.0, key.1, down)];
        }
        let mut out = Vec::new();
        if let Some(k) = kind(key) {
            if down {
                if !self.held.insert(key) {
                    return out; // a held modifier repeating
                }
                if k == WIN {
                    self.win_alone = true; // sent with the next key, or Spotlight when let go
                }
            } else {
                self.held.remove(&key);
                if self.held_kinds() & k == 0 {
                    self.sticky.remove(&k);
                    if k == WIN && std::mem::take(&mut self.win_alone) {
                        // The Windows key alone: Spotlight (⌘Space).
                        self.hold(CTRL, &mut out);
                        out.push((SPACE.0, SPACE.1, true));
                        out.push((SPACE.0, SPACE.1, false));
                    }
                }
            }
            let rest = self.resting();
            self.hold(rest, &mut out);
            return out;
        }
        if !down {
            let sent = self.sent.remove(&key).unwrap_or(key);
            out.push((sent.0, sent.1, false));
            let rest = self.resting();
            self.hold(rest, &mut out);
            return out;
        }
        self.win_alone = false;
        let held = self.held_kinds();
        let types = |c: u8| vk == c;
        let hit = RULES.iter().find(|r| {
            let matches = match r.key {
                Is::At(k) => k == key,
                Is::Types(c) => types(c),
            };
            let mods = if r.keep_shift { held & !SHIFT } else { held };
            matches && mods == r.held
        });
        let (sent, kinds) = match hit {
            Some(r) => {
                if let Some((from, to)) = r.sticky {
                    self.sticky.insert(from, to);
                }
                (self.key_of(r.out), r.with | if r.keep_shift { held & SHIFT } else { 0 })
            }
            // Win + . → the emoji picker (⌃⌘Space).
            None if held == WIN && vk == 0xBE => (SPACE, CTRL | WIN),
            None => (key, self.resting()),
        };
        self.hold(kinds, &mut out);
        out.push((sent.0, sent.1, true));
        self.sent.insert(key, sent);
        out
    }
}

/// The keyboard of this PC's lanes (one keyboard, whichever lane has it).
static KEYS: Mutex<Translator> = Mutex::new(Translator::new(scancode_of));

/// Turns Windows shortcuts into the Mac's for the session starting (`on`: wanted and the other
/// PC is a Mac).
pub fn set_windows_shortcuts(on: bool) {
    let mut t = KEYS.lock().expect("lock");
    if t.on != on {
        lanes_core::logging::info(if on {
            "keys: Windows shortcuts are turned into the Mac's"
        } else {
            "keys: keys go to the other PC as they are"
        });
    }
    t.reset();
    t.set_on(on);
}

/// A key in a lane: the key events for the Mac.
pub fn key(key: Key, vk: u8, down: bool) -> Vec<Out> {
    KEYS.lock().expect("lock").key(key, vk, down)
}

/// A mouse button went down in a lane: the modifier events for the Mac first.
pub fn click() -> Vec<Out> {
    KEYS.lock().expect("lock").click()
}

/// The lane lost the keyboard (the Mac lets go of everything itself).
pub fn reset() {
    KEYS.lock().expect("lock").reset();
}

#[cfg(windows)]
fn scancode_of(vk: u8) -> u16 {
    use windows::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC, MapVirtualKeyW};
    // SAFETY: a plain lookup in this PC's keyboard layout.
    unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 }
}

/// A US layout (tests, and platforms without a lane window).
#[cfg(not(windows))]
fn scancode_of(vk: u8) -> u16 {
    us_scancode(vk)
}

#[cfg_attr(windows, allow(dead_code))]
fn us_scancode(vk: u8) -> u16 {
    let row = |s: &str, first: u16| s.find(vk as char).map(|i| first + i as u16);
    row("1234567890", 0x02)
        .or_else(|| row("QWERTYUIOP", 0x10))
        .or_else(|| row("ASDFGHJKL", 0x1E))
        .or_else(|| row("ZXCVBNM", 0x2C))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LCTRL: Key = (0x1D, false);
    const LALT: Key = (0x38, false);
    const LSHIFT: Key = (0x2A, false);
    const LWIN: Key = (0x5B, true);

    fn on() -> Translator {
        let mut t = Translator::new(us_scancode);
        t.set_on(true);
        t
    }

    fn tap(t: &mut Translator, key: Key, vk: u8) -> Vec<Out> {
        let mut out = t.key(key, vk, true);
        out.extend(t.key(key, vk, false));
        out
    }

    const fn d(k: Key) -> Out {
        (k.0, k.1, true)
    }
    const fn u(k: Key) -> Out {
        (k.0, k.1, false)
    }

    #[test]
    fn off_passes_keys_through() {
        let mut t = Translator::new(us_scancode);
        assert_eq!(t.key(LWIN, 0x5B, true), vec![d(LWIN)]);
        assert_eq!(t.key(HOME, 0x24, true), vec![d(HOME)]);
    }

    #[test]
    fn home_and_end_let_the_mac_decide_and_select_with_shift() {
        let mut t = on();
        assert_eq!(tap(&mut t, HOME, 0x24), vec![d(SMART_HOME), u(SMART_HOME)]);
        assert_eq!(t.key(LSHIFT, 0x10, true), vec![d(LSHIFT)]);
        assert_eq!(tap(&mut t, END, 0x23), vec![d(SMART_END), u(SMART_END)], "Shift stays held");
    }

    #[test]
    fn ctrl_arrow_jumps_words_and_ctrl_c_still_copies() {
        let mut t = on();
        assert_eq!(t.key(LCTRL, 0x11, true), vec![d(LCTRL)]);
        assert_eq!(t.key(LEFT, 0x25, true), vec![u(LCTRL), d(LALT), d(LEFT)]);
        assert_eq!(t.key(LEFT, 0x25, false), vec![u(LEFT), u(LALT), d(LCTRL)]);
        let c = (0x2E, false);
        assert_eq!(tap(&mut t, c, b'C'), vec![d(c), u(c)], "⌘C");
        assert_eq!(t.key(LCTRL, 0x11, false), vec![u(LCTRL)]);
    }

    #[test]
    fn alt_tab_keeps_the_app_switcher_open_until_alt_is_let_go() {
        let mut t = on();
        assert_eq!(t.key(LALT, 0x12, true), vec![d(LALT)]);
        assert_eq!(tap(&mut t, TAB, 0x09), vec![u(LALT), d(LCTRL), d(TAB), u(TAB)]);
        assert_eq!(tap(&mut t, TAB, 0x09), vec![d(TAB), u(TAB)]);
        assert_eq!(t.key(LALT, 0x12, false), vec![u(LCTRL)]);
    }

    #[test]
    fn the_windows_key_alone_opens_spotlight_and_with_c_is_control() {
        let mut t = on();
        assert_eq!(t.key(LWIN, 0x5B, true), vec![]);
        assert_eq!(t.key(LWIN, 0x5B, false), vec![d(LCTRL), d(SPACE), u(SPACE), u(LCTRL)]);
        let c = (0x2E, false);
        assert_eq!(t.key(LWIN, 0x5B, true), vec![]);
        assert_eq!(tap(&mut t, c, b'C'), vec![d(LWIN), d(c), u(c)], "⌃C");
        assert_eq!(t.key(LWIN, 0x5B, false), vec![u(LWIN)]);
    }

    #[test]
    fn redo_and_screenshots_use_the_letters_typed_here() {
        let mut t = on();
        t.key(LCTRL, 0x11, true);
        let y = (0x15, false);
        let z = (0x2C, false);
        assert_eq!(tap(&mut t, y, b'Y'), vec![d(LSHIFT), d(z), u(z), u(LSHIFT)]);
        t.key(LCTRL, 0x11, false);
        let three = (0x04, false);
        assert_eq!(tap(&mut t, PRINT, 0x2C), vec![d(LCTRL), d(LSHIFT), d(three), u(three), u(LCTRL), u(LSHIFT)]);
    }

    #[test]
    fn a_click_gets_the_modifiers_held_here() {
        let mut t = on();
        t.key(LCTRL, 0x11, true);
        t.key(LEFT, 0x25, true); // ⌥← while Ctrl is held
        assert_eq!(t.click(), vec![u(LALT), d(LCTRL)]);
    }
}
