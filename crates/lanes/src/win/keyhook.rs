//! Windows' own shortcuts go to the other PC while a lane window is in front: the Windows key
//! (⌃ on a Mac) and everything pressed with it, Alt+Tab, Alt+Esc and Ctrl+Esc. Windows acts on
//! those before any window sees them, so a low-level keyboard hook takes them first and sends
//! them to the lane's session. Ctrl+Alt+Del and Windows+L stay with Windows (it doesn't let
//! anyone take them); Ctrl+Shift+Esc (Task Manager, a way out) is left alone on purpose.
//!
//! The hook alone isn't enough on Windows 11: Explorer's Windows-key shortcuts (Start, Copilot)
//! can act before the hook answers. So the lane with the keyboard also asks Windows for raw
//! keyboard input with "no hotkeys", which turns Explorer's shortcuts off while it's in front.
//!
//! The hook runs on its own thread (Windows drops a hook that answers slowly, and the lane
//! windows' thread also draws), does no file work itself (its notes go to a logging thread), and
//! is put in again whenever a lane window gets the focus: Windows removes a low-level hook without
//! a word if it ever answers too slowly.

use lanes_core::logging;
use lanes_engine::InputEvent;
use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, Once, mpsc};
use tokio::sync::mpsc::UnboundedSender;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_RWIN, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_NOHOTKEYS, RIDEV_REMOVE, RegisterRawInputDevices};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetClassNameW, GetForegroundWindow, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, LLKHF_ALTDOWN,
    LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, MSG, PostMessageW, PostThreadMessageW, SetTimer, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_APP, WM_TIMER,
};

/// The lane window that has the keyboard focus (0: none). Keys go where the focus is, so this,
/// not the "foreground window" (which didn't match the lane in practice), says whose keys these are.
static FOCUSED: AtomicIsize = AtomicIsize::new(0);

/// A line for the keyboard trace in the log (the first 200 of these).
pub fn trace(text: String) {
    static TOLD: AtomicU32 = AtomicU32::new(0);
    if TOLD.fetch_add(1, Ordering::Relaxed) < 400 {
        note(format!("keyboard: {text}"));
    }
}

/// A lane window got the keyboard focus.
pub fn focused(hwnd: HWND) {
    trace(format!(
        "lane {:#x} has the keyboard (hook asked {} times so far)",
        hwnd.0 as isize,
        CALLS.load(Ordering::Relaxed)
    ));
    FOCUSED.store(hwnd.0 as isize, Ordering::Relaxed);
    hotkeys_off(Some(hwnd));
    renew(); // in case Windows dropped the hook
}

/// Turns Explorer's Windows-key shortcuts off while `lane` is in front (raw keyboard input with
/// "no hotkeys" for it), or back on (`None`). Lanes' main window has no use for raw keyboard input.
fn hotkeys_off(lane: Option<HWND>) {
    let device = RAWINPUTDEVICE {
        usUsagePage: 0x01, // generic desktop
        usUsage: 0x06,     // keyboard
        dwFlags: if lane.is_some() { RIDEV_NOHOTKEYS } else { RIDEV_REMOVE },
        hwndTarget: lane.unwrap_or_default(),
    };
    // SAFETY: one plain struct of the size given.
    let done = unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) };
    RAW.store(if done.is_ok() { lane.map_or(0, |h| h.0 as isize) } else { 0 }, Ordering::Relaxed);
    if let Err(e) = done {
        note(format!(
            "keyboard: Windows' shortcuts can't be turned {} ({e})",
            if lane.is_some() { "off" } else { "on" }
        ));
    }
}

/// The lane window that gets raw keyboard input (0: none).
static RAW: AtomicIsize = AtomicIsize::new(0);

/// Whether this lane window gets its keys as raw input. Then they come from there only: with
/// Explorer's shortcuts off, Windows doesn't send a window the press of a key held with the
/// Windows key (Windows+C's C), only its release; raw input has both.
pub fn raw_keys(hwnd: HWND) -> bool {
    RAW.load(Ordering::Relaxed) == hwnd.0 as isize
}

/// When the hook sent each key's last press and release to a lane (ms; 0: never), so the lane
/// window doesn't send it again if Windows delivers it there too (when the hook answered late).
static SENT: [[AtomicU64; 2]; 256] = [const { [const { AtomicU64::new(0) }; 2] }; 256];

/// Whether the hook already sent this key press or release (virtual key `vk`) in the last half
/// second; it counts once (the next one is a new press).
pub fn sent_by_hook(vk: usize, down: bool) -> bool {
    let at = SENT.get(vk).map_or(0, |k| k[down as usize].swap(0, Ordering::Relaxed));
    at != 0 && now_ms().saturating_sub(at) < 500
}

/// A lane window lost it.
pub fn unfocused(hwnd: HWND) {
    trace(format!("lane {:#x} lost the keyboard", hwnd.0 as isize));
    if FOCUSED.compare_exchange(hwnd.0 as isize, 0, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        LOST.store(hwnd.0 as isize, Ordering::Relaxed);
        LOST_AT.store(now_ms(), Ordering::Relaxed);
        hotkeys_off(None);
    }
}

/// How often Windows has asked the hook about a key (for the trace).
static CALLS: AtomicU64 = AtomicU64::new(0);

/// The lane that lost the keyboard last, and when (ms since the hook started).
static LOST: AtomicIsize = AtomicIsize::new(0);
static LOST_AT: AtomicU64 = AtomicU64::new(0);
/// Windows 11 moves the keyboard to its own "Copilot key" frame the moment the Windows key goes
/// down, before any hook sees the key. A lane that lost the keyboard this recently still counts
/// for the Windows key, and gets it back.
const GRACE_MS: u64 = 400;

fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// Asks a lane window to take the keyboard back (its window procedure does it, on its thread).
pub const TAKE_BACK: u32 = WM_APP + 2;

/// Asks the hook thread to put the hook in again.
const RENEW: u32 = WM_APP + 1;
/// The hook thread (for `RENEW`); 0 until it runs.
static THREAD: AtomicU32 = AtomicU32::new(0);
/// Notes for the log, written by their own thread.
static NOTES: Mutex<Option<mpsc::Sender<String>>> = Mutex::new(None);

fn note(text: String) {
    if let Some(tx) = NOTES.lock().expect("lock").as_ref() {
        let _ = tx.send(text);
    }
}

/// Lane windows and where their keys go.
static LANES: Mutex<Vec<(isize, UnboundedSender<InputEvent>)>> = Mutex::new(Vec::new());
/// Keys whose press was taken (their release is taken too, wherever the focus is by then).
static TAKEN: Mutex<[bool; 256]> = Mutex::new([false; 256]);

/// Sends this lane window's shortcuts to `input` while it's in front.
pub fn register(hwnd: HWND, input: UnboundedSender<InputEvent>) {
    static START: Once = Once::new();
    START.call_once(|| {
        let (tx, rx) = mpsc::channel::<String>();
        *NOTES.lock().expect("lock") = Some(tx);
        let _ = std::thread::Builder::new().name("keyboard-log".into()).spawn(move || {
            for text in rx {
                logging::info(text);
            }
        });
        let _ = std::thread::Builder::new().name("keyboard-hook".into()).spawn(run);
    });
    LANES.lock().expect("lock").push((hwnd.0 as isize, input));
}

/// Puts the hook in again: in case Windows dropped it.
fn renew() {
    let thread = THREAD.load(Ordering::Relaxed);
    if thread != 0 {
        // SAFETY: posts a message without pointers to the hook thread.
        let _ = unsafe { PostThreadMessageW(thread, RENEW, WPARAM(0), LPARAM(0)) };
    }
}

pub fn unregister(hwnd: HWND) {
    unfocused(hwnd);
    LANES.lock().expect("lock").retain(|(h, _)| *h != hwnd.0 as isize);
}

fn run() {
    // SAFETY: the hook procedure is 'static; this thread pumps messages for as long as the
    // process runs (a low-level hook is called through its installing thread's message loop).
    unsafe {
        let install = || -> Option<HHOOK> {
            let module = GetModuleHandleW(None).ok().map(|m| m.into());
            match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), module, 0) {
                Ok(h) => Some(h),
                Err(e) => {
                    logging::warn(format!("keyboard: Windows' shortcuts stay on this PC ({e})"));
                    None
                }
            }
        };
        let mut current = install();
        if current.is_some() {
            logging::info("keyboard: the Windows key's shortcuts go to the lane window in front");
        }
        THREAD.store(GetCurrentThreadId(), Ordering::Relaxed);
        // Windows waits for the hook on every key: it must never wait behind video work.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        // Low-level hooks run newest first, and other programs (Windows' Copilot shortcut, for
        // one) put in their own: while a lane has the keyboard, Lanes' hook is put in again every
        // half second so it stays the newest and sees the Windows key first.
        let _ = SetTimer(None, 0, 500, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let due = msg.message == RENEW || (msg.message == WM_TIMER && FOCUSED.load(Ordering::Relaxed) != 0);
            if due {
                // The new hook goes in before the old one comes out: no key slips past.
                let old = current.take();
                current = install();
                if let Some(h) = old {
                    let _ = UnhookWindowsHookEx(h);
                }
            }
        }
    }
}

/// Whether a key press goes to the other PC instead of Windows (`win`: a Windows key is held).
fn takes(vk: u16, win: bool, alt: bool, ctrl: bool, shift: bool) -> bool {
    let is = |k: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| vk == k.0;
    is(VK_LWIN) || is(VK_RWIN) || win || (alt && (is(VK_TAB) || is(VK_ESCAPE))) || (ctrl && !shift && is(VK_ESCAPE))
}

unsafe extern "system" fn hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    CALLS.fetch_add(1, Ordering::Relaxed);
    if code >= 0 {
        // SAFETY: for WH_KEYBOARD_LL, lparam points to a KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        // Keys sent by other software (a keyboard tool, a remapper) count too.
        if k.vkCode < 256 {
            let (vk, up) = (k.vkCode as usize, k.flags.0 & LLKHF_UP.0 != 0);
            let (scancode, extended) = (k.scanCode as u16, k.flags.0 & LLKHF_EXTENDED.0 != 0);
            let mut taken = TAKEN.lock().expect("lock");
            let target = if up {
                std::mem::take(&mut taken[vk]).then(|| foreground_lane().or_else(any_lane)).flatten()
            } else {
                // SAFETY: plain key state reads.
                let held = |k: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| unsafe {
                    GetAsyncKeyState(k.0 as i32) < 0
                };
                let win = taken[VK_LWIN.0 as usize] || taken[VK_RWIN.0 as usize];
                let alt = k.flags.0 & LLKHF_ALTDOWN.0 != 0;
                let is_win = vk == VK_LWIN.0 as usize || vk == VK_RWIN.0 as usize;
                foreground_lane()
                    .or_else(|| if is_win { just_lost() } else { None })
                    .filter(|_| taken[vk] || takes(vk as u16, win, alt, held(VK_CONTROL), held(VK_SHIFT)))
                    .inspect(|_| taken[vk] = true)
            };
            // A trace of the keys that matter here (the Windows keys, C, Tab, Space; the first
            // 200), to see what Windows does around them. No other keys are noted.
            static TOLD: AtomicU32 = AtomicU32::new(0);
            let traced = [VK_LWIN.0, VK_RWIN.0, b'C' as u16, VK_TAB.0, 0x20];
            // Only around the lanes: while one has the keyboard or lost it in the last 2 s (typing
            // in other apps isn't noted).
            let near_lane =
                FOCUSED.load(Ordering::Relaxed) != 0 || now_ms().saturating_sub(LOST_AT.load(Ordering::Relaxed)) < 2000;
            if traced.contains(&(vk as u16)) && near_lane && TOLD.fetch_add(1, Ordering::Relaxed) < 200 {
                // SAFETY: plain Win32 calls; the class name goes into a local buffer.
                let (front, class) = unsafe {
                    let front = GetForegroundWindow();
                    let mut buf = [0u16; 64];
                    let n = GetClassNameW(front, &mut buf).max(0) as usize;
                    (front.0 as isize, String::from_utf16_lossy(&buf[..n]))
                };
                let name = match vk as u16 {
                    v if v == VK_LWIN.0 => "Win",
                    v if v == VK_RWIN.0 => "RWin",
                    v if v == b'C' as u16 => "C",
                    v if v == VK_TAB.0 => "Tab",
                    _ => "Space",
                };
                // How long after the key Windows asked the hook (it acts on its own after a while).
                // SAFETY: a plain clock read.
                let late = unsafe { GetTickCount() }.wrapping_sub(k.time);
                note(format!(
                    "keyboard: {name} {} ({late} ms after the key): lane with the focus {:#x}, in front {front:#x} ({class}){}, to the Mac {}",
                    if up { "up" } else { "down" },
                    FOCUSED.load(Ordering::Relaxed),
                    if k.flags.0 & LLKHF_INJECTED.0 != 0 { ", from other software" } else { "" },
                    target.is_some()
                ));
            }
            if let Some(input) = target {
                SENT[vk][!up as usize].store(now_ms().max(1), Ordering::Relaxed);
                to_lane(&input, scancode, extended, vk, !up);
                return LRESULT(1); // Windows doesn't see it
            }
        }
    }
    // SAFETY: passes the event on as every hook must.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Sends a key to a lane's session, as a Windows shortcut turned into the Mac's where that's on.
pub fn to_lane(input: &UnboundedSender<InputEvent>, scancode: u16, extended: bool, vk: usize, down: bool) {
    for (scancode, extended, down) in crate::keys::key((scancode, extended), vk as u8, down) {
        let _ = input.send(InputEvent::Key { scancode, extended, down });
    }
}

/// The session of the lane window with the keyboard focus, if one has it.
fn foreground_lane() -> Option<UnboundedSender<InputEvent>> {
    let focused = FOCUSED.load(Ordering::Relaxed);
    if focused == 0 {
        return None;
    }
    LANES.lock().expect("lock").iter().find(|(h, _)| *h == focused).map(|(_, tx)| tx.clone())
}

/// The lane that lost the keyboard within the grace time (to Windows' own frame, as the Windows
/// key went down): it's asked to take the keyboard back, and its session gets the key.
fn just_lost() -> Option<UnboundedSender<InputEvent>> {
    let lost = LOST.load(Ordering::Relaxed);
    if lost == 0 || now_ms().saturating_sub(LOST_AT.load(Ordering::Relaxed)) > GRACE_MS {
        return None;
    }
    let tx = LANES.lock().expect("lock").iter().find(|(h, _)| *h == lost).map(|(_, tx)| tx.clone())?;
    // SAFETY: posts a message without pointers to one of Lanes' own windows.
    let _ = unsafe { PostMessageW(Some(HWND(lost as *mut _)), TAKE_BACK, WPARAM(0), LPARAM(0)) };
    note(format!("keyboard: lane {lost:#x} lost the keyboard to the Windows key; taking it back"));
    Some(tx)
}

/// Any lane's session (a release after the focus moved away still goes where its press went).
fn any_lane() -> Option<UnboundedSender<InputEvent>> {
    LANES.lock().expect("lock").first().map(|(_, tx)| tx.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_shortcuts_are_taken_and_task_manager_is_not() {
        let (lwin, tab, esc, c) = (VK_LWIN.0, VK_TAB.0, VK_ESCAPE.0, b'C' as u16);
        assert!(takes(lwin, false, false, false, false), "the Windows key itself");
        assert!(takes(c, true, false, false, false), "Windows+C");
        assert!(takes(tab, false, true, false, false), "Alt+Tab");
        assert!(takes(esc, false, false, true, false), "Ctrl+Esc");
        assert!(!takes(esc, false, false, true, true), "Ctrl+Shift+Esc stays");
        assert!(!takes(c, false, false, true, false), "Ctrl+C goes the normal way");
        assert!(!takes(tab, false, false, false, false));
    }
}
