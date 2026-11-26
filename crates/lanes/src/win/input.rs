//! Injects the client's mouse and keyboard on the host with SendInput.
//! Note: without admin rights, input cannot reach elevated windows (Windows UIPI).

use lanes_core::geometry::{Rect, denormalize_point};
use lanes_engine::media::InputInjector;
use lanes_engine::{InputEvent, MouseButton};
use std::collections::BTreeSet;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    KEYEVENTF_SCANCODE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

pub struct WinInjector {
    displays: Vec<Rect>,
    keys: BTreeSet<(u16, bool)>,
    buttons: BTreeSet<u8>,
}

impl WinInjector {
    pub fn new(displays: Vec<Rect>) -> Self {
        Self { displays, keys: BTreeSet::new(), buttons: BTreeSet::new() }
    }

    fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT { dx, dy, mouseData: data as _, dwFlags: flags, time: 0, dwExtraInfo: 0 },
            },
        };
        // SAFETY: one fully initialized INPUT.
        unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    }

    fn key(scancode: u16, extended: bool, down: bool) {
        let mut flags = KEYEVENTF_SCANCODE;
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: scancode,
                    dwFlags: flags as KEYBD_EVENT_FLAGS,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        // SAFETY: one fully initialized INPUT.
        unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    }

    fn button(button: MouseButton, down: bool) {
        let (flags, data) = match (button, down) {
            (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (MouseButton::X1, true) => (MOUSEEVENTF_XDOWN, 1),
            (MouseButton::X1, false) => (MOUSEEVENTF_XUP, 1),
            (MouseButton::X2, true) => (MOUSEEVENTF_XDOWN, 2),
            (MouseButton::X2, false) => (MOUSEEVENTF_XUP, 2),
        };
        Self::mouse(flags, 0, 0, data);
    }
}

fn button_id(b: MouseButton) -> u8 {
    b as u8
}

fn button_from_id(id: u8) -> MouseButton {
    [MouseButton::Left, MouseButton::Right, MouseButton::Middle, MouseButton::X1, MouseButton::X2][id as usize]
}

impl InputInjector for WinInjector {
    fn inject(&mut self, event: &InputEvent, display: Option<u32>) {
        match *event {
            InputEvent::MouseMove { x, y, .. } => {
                let Some(rect) = display.and_then(|d| self.displays.get(d as usize)) else { return };
                let (px, py) = denormalize_point(x, y, *rect);
                // SAFETY: plain Win32 calls.
                let (vx, vy, vw, vh) = unsafe {
                    (
                        GetSystemMetrics(SM_XVIRTUALSCREEN),
                        GetSystemMetrics(SM_YVIRTUALSCREEN),
                        GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2),
                        GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2),
                    )
                };
                let ax = ((px - vx) as i64 * 65535 / (vw as i64 - 1)) as i32;
                let ay = ((py - vy) as i64 * 65535 / (vh as i64 - 1)) as i32;
                Self::mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, ax, ay, 0);
            }
            InputEvent::MouseButton { button, down } => {
                if down {
                    self.buttons.insert(button_id(button));
                } else {
                    self.buttons.remove(&button_id(button));
                }
                Self::button(button, down);
            }
            InputEvent::Wheel { delta, horizontal } => {
                Self::mouse(if horizontal { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL }, 0, 0, delta as i32);
            }
            InputEvent::Key { scancode, extended, down } => {
                if down {
                    self.keys.insert((scancode, extended));
                } else {
                    self.keys.remove(&(scancode, extended));
                }
                Self::key(scancode, extended, down);
            }
            InputEvent::ReleaseAll => {
                for (scancode, extended) in std::mem::take(&mut self.keys) {
                    Self::key(scancode, extended, false);
                }
                for id in std::mem::take(&mut self.buttons) {
                    Self::button(button_from_id(id), false);
                }
            }
        }
    }
}
