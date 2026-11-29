//! PC keyboard → Mac keyboard.
//!
//! Clients send PC scan codes (set 1), i.e. physical key positions. A Mac host turns them into
//! macOS virtual key codes, which are positional too, so the Mac's own keyboard layout decides
//! the character (a German PC keyboard on a German Mac types the same letters).
//!
//! Modifiers: **Ctrl → ⌘ Command** (Ctrl+C/V copy and paste, Ctrl+Tab switches apps,
//! Ctrl+Space opens Spotlight, as on the PC), **Windows key → ⌃ Control** (Windows+C stops a
//! command in Terminal), **Alt → ⌥ Option**. The viewer sends the Windows key's shortcuts instead
//! of letting Windows act on them.

/// A modifier as the Mac sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MacModifier {
    Command,
    Control,
    Option,
    Shift,
}

/// What a PC key becomes on the Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacKey {
    /// macOS virtual key code (`kVK_*`).
    pub code: u16,
    pub modifier: Option<MacModifier>,
}

const fn key(code: u16) -> Option<MacKey> {
    Some(MacKey { code, modifier: None })
}

const fn modifier(code: u16, m: MacModifier) -> Option<MacKey> {
    Some(MacKey { code, modifier: Some(m) })
}

/// `None` = no Mac equivalent (the key is ignored).
pub fn pc_to_mac(scancode: u16, extended: bool) -> Option<MacKey> {
    use MacModifier::*;
    if extended {
        return match scancode {
            0x1C => key(0x4C),               // keypad Enter
            0x1D => modifier(0x36, Command), // right Ctrl → right ⌘
            0x35 => key(0x4B),               // keypad /
            0x37 => key(0x69),               // Print Screen → F13
            0x38 => modifier(0x3D, Option),  // right Alt / AltGr → right ⌥
            0x47 => key(0x73),               // Home
            0x48 => key(0x7E),               // Up
            0x49 => key(0x74),               // Page Up
            0x4B => key(0x7B),               // Left
            0x4D => key(0x7C),               // Right
            0x4F => key(0x77),               // End
            0x50 => key(0x7D),               // Down
            0x51 => key(0x79),               // Page Down
            0x52 => key(0x72),               // Insert → Help
            0x53 => key(0x75),               // Delete → forward delete
            0x5B => modifier(0x3B, Control), // left Windows → ⌃
            0x5C => modifier(0x3E, Control), // right Windows → right ⌃
            0x5D => key(0x6E),               // Menu → contextual menu
            _ => None,
        };
    }
    match scancode {
        0x01 => key(0x35), // Esc
        0x02 => key(0x12), // 1
        0x03 => key(0x13),
        0x04 => key(0x14),
        0x05 => key(0x15),
        0x06 => key(0x17),
        0x07 => key(0x16),
        0x08 => key(0x1A),
        0x09 => key(0x1C),
        0x0A => key(0x19),
        0x0B => key(0x1D),               // 0
        0x0C => key(0x1B),               // -
        0x0D => key(0x18),               // =
        0x0E => key(0x33),               // Backspace → delete
        0x0F => key(0x30),               // Tab
        0x10 => key(0x0C),               // Q
        0x11 => key(0x0D),               // W
        0x12 => key(0x0E),               // E
        0x13 => key(0x0F),               // R
        0x14 => key(0x11),               // T
        0x15 => key(0x10),               // Y
        0x16 => key(0x20),               // U
        0x17 => key(0x22),               // I
        0x18 => key(0x1F),               // O
        0x19 => key(0x23),               // P
        0x1A => key(0x21),               // [
        0x1B => key(0x1E),               // ]
        0x1C => key(0x24),               // Enter → Return
        0x1D => modifier(0x37, Command), // left Ctrl → ⌘
        0x1E => key(0x00),               // A
        0x1F => key(0x01),               // S
        0x20 => key(0x02),               // D
        0x21 => key(0x03),               // F
        0x22 => key(0x05),               // G
        0x23 => key(0x04),               // H
        0x24 => key(0x26),               // J
        0x25 => key(0x28),               // K
        0x26 => key(0x25),               // L
        0x27 => key(0x29),               // ;
        0x28 => key(0x27),               // '
        0x29 => key(0x32),               // `
        0x2A => modifier(0x38, Shift),
        0x2B => key(0x2A),              // backslash
        0x2C => key(0x06),              // Z
        0x2D => key(0x07),              // X
        0x2E => key(0x08),              // C
        0x2F => key(0x09),              // V
        0x30 => key(0x0B),              // B
        0x31 => key(0x2D),              // N
        0x32 => key(0x2E),              // M
        0x33 => key(0x2B),              // ,
        0x34 => key(0x2F),              // .
        0x35 => key(0x2C),              // /
        0x36 => modifier(0x3C, Shift),  // right Shift
        0x37 => key(0x43),              // keypad *
        0x38 => modifier(0x3A, Option), // left Alt → ⌥
        0x39 => key(0x31),              // Space
        0x3A => key(0x39),              // Caps Lock
        0x3B => key(0x7A),              // F1
        0x3C => key(0x78),
        0x3D => key(0x63),
        0x3E => key(0x76),
        0x3F => key(0x60),
        0x40 => key(0x61),
        0x41 => key(0x62),
        0x42 => key(0x64),
        0x43 => key(0x65),
        0x44 => key(0x6D), // F10
        0x57 => key(0x67), // F11
        0x58 => key(0x6F), // F12
        0x45 => key(0x47), // Num Lock → keypad clear
        0x46 => key(0x6B), // Scroll Lock → F14
        0x47 => key(0x59), // keypad 7
        0x48 => key(0x5B),
        0x49 => key(0x5C),
        0x4A => key(0x4E), // keypad -
        0x4B => key(0x56),
        0x4C => key(0x57),
        0x4D => key(0x58),
        0x4E => key(0x45), // keypad +
        0x4F => key(0x53),
        0x50 => key(0x54),
        0x51 => key(0x55),
        0x52 => key(0x52), // keypad 0
        0x53 => key(0x41), // keypad .
        0x56 => key(0x0A), // ISO key next to left Shift (< > on German keyboards)
        _ => None,
    }
}

/// Mac keyboard → PC keyboard, for a Mac viewing a PC: the same table the other way round
/// (⌘ → Ctrl, ⌃ → Windows key, ⌥ → Alt; keys by position). `None`: no PC key for it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn mac_to_pc(code: u16) -> Option<(u16, bool)> {
    static TABLE: std::sync::OnceLock<std::collections::HashMap<u16, (u16, bool)>> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = std::collections::HashMap::new();
        // Plain keys first, so where two PC keys give one Mac key (keypad Enter and Enter don't,
        // but Ctrl and right Ctrl do), the plain one wins.
        for extended in [false, true] {
            for sc in 0..0x80u16 {
                if let Some(k) = pc_to_mac(sc, extended) {
                    t.entry(k.code).or_insert((sc, extended));
                }
            }
        }
        // Mac keys whose PC twin the table above leaves out.
        t.insert(0x36, (0x1D, true)); // right ⌘ → right Ctrl
        t.insert(0x3E, (0x5C, true)); // right ⌃ → right Windows key
        t.insert(0x3B, (0x5B, true)); // ⌃ → Windows key
        t.insert(0x37, (0x1D, false)); // ⌘ → Ctrl
        t
    });
    table.get(&code).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_keys_go_back_to_the_same_pc_keys() {
        assert_eq!(mac_to_pc(0x08), Some((0x2E, false)), "C");
        assert_eq!(mac_to_pc(0x37), Some((0x1D, false)), "⌘ → Ctrl");
        assert_eq!(mac_to_pc(0x36), Some((0x1D, true)), "right ⌘ → right Ctrl");
        assert_eq!(mac_to_pc(0x3B), Some((0x5B, true)), "⌃ → Windows key");
        assert_eq!(mac_to_pc(0x3A), Some((0x38, false)), "⌥ → Alt");
        assert_eq!(mac_to_pc(0x7B), Some((0x4B, true)), "←");
        assert_eq!(mac_to_pc(0x24), Some((0x1C, false)), "Return → Enter");
        assert_eq!(mac_to_pc(0x4C), Some((0x1C, true)), "keypad Enter");
        assert_eq!(mac_to_pc(0x33), Some((0x0E, false)), "delete → Backspace");
        // Every PC key the Mac knows comes back as itself (modifiers aside).
        for extended in [false, true] {
            for sc in 0..0x80u16 {
                if let Some(k) = pc_to_mac(sc, extended)
                    && k.modifier.is_none()
                {
                    assert_eq!(mac_to_pc(k.code), Some((sc, extended)), "{sc:#x} {extended}");
                }
            }
        }
    }

    #[test]
    fn letters_and_shortcut_modifiers() {
        assert_eq!(pc_to_mac(0x2E, false), Some(MacKey { code: 0x08, modifier: None }), "C");
        assert_eq!(
            pc_to_mac(0x5B, true),
            Some(MacKey { code: 0x3B, modifier: Some(MacModifier::Control) }),
            "Windows → ⌃"
        );
        assert_eq!(pc_to_mac(0x5C, true).unwrap().modifier, Some(MacModifier::Control), "right Windows → ⌃");
        assert_eq!(
            pc_to_mac(0x1D, false),
            Some(MacKey { code: 0x37, modifier: Some(MacModifier::Command) }),
            "Ctrl → ⌘"
        );
        assert_eq!(pc_to_mac(0x1D, true).unwrap().modifier, Some(MacModifier::Command), "right Ctrl → ⌘");
        assert_eq!(pc_to_mac(0x38, false).unwrap().modifier, Some(MacModifier::Option));
        assert_eq!(pc_to_mac(0x2A, false).unwrap().modifier, Some(MacModifier::Shift));
    }

    #[test]
    fn extended_keys_differ_from_keypad() {
        assert_eq!(pc_to_mac(0x48, true).unwrap().code, 0x7E, "arrow up");
        assert_eq!(pc_to_mac(0x48, false).unwrap().code, 0x5B, "keypad 8");
        assert_eq!(pc_to_mac(0x53, true).unwrap().code, 0x75, "Delete → forward delete");
        assert_eq!(pc_to_mac(0x1C, true).unwrap().code, 0x4C, "keypad Enter");
    }

    #[test]
    fn every_main_block_key_is_mapped_once() {
        let mut seen = std::collections::BTreeSet::new();
        for sc in 0x01..=0x58 {
            if let Some(k) = pc_to_mac(sc, false) {
                assert!(seen.insert(k.code), "Mac code {:#x} used twice (scancode {sc:#x})", k.code);
            }
        }
        for sc in 0x02..=0x35 {
            assert!(pc_to_mac(sc, false).is_some(), "scancode {sc:#x} unmapped");
        }
        assert_eq!(pc_to_mac(0x7F, false), None);
    }
}
