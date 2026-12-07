//! Windows on Lanes' virtual screens come back there.
//!
//! A virtual screen ends with Lanes (a restart, an update), and macOS moves its windows to the
//! Mac's own screen. Lanes notes every few seconds which windows are on its virtual screens
//! (app, title, place) in `window-places.json`, and when it makes a screen again it moves those
//! windows back (with the Accessibility permission it has for being viewed). A window is found by
//! its app and title, or, when the title changed (a browser's tab), by its size.

use lanes_core::logging;
use objc2_core_foundation::{
    CFArray, CFDictionary, CFNumber, CFNumberType, CFRetained, CFString, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo,
    CGWindowListOption, kCGNullWindowID, kCGWindowAlpha, kCGWindowBounds, kCGWindowLayer, kCGWindowName,
    kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID,
};
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// A window on a virtual screen, its place relative to the screen's top left.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Place {
    /// The app's bundle id (its name if it has none).
    app: String,
    title: String,
    slot: usize,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// How often the windows on the virtual screens are noted.
const NOTE_EVERY: Duration = Duration::from_secs(10);

/// The places noted; written to the file when they change.
static PLACES: Mutex<Option<Vec<Place>>> = Mutex::new(None);

fn file() -> PathBuf {
    lanes_core::store::data_dir().join("window-places.json")
}

fn load() -> Vec<Place> {
    std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Starts noting the windows on the virtual screens (once; after the first screen is made).
pub fn start_noting() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new().name("window-places".into()).spawn(|| {
            loop {
                std::thread::sleep(NOTE_EVERY);
                note();
            }
        });
    });
}

/// Notes the windows on the virtual screens that exist now. Screens that don't exist (yet)
/// keep what was noted for them, so a restart doesn't forget them.
fn note() {
    let screens = super::screens::slots();
    if screens.is_empty() {
        return;
    }
    let now = windows_on(&screens);
    let mut places = PLACES.lock().expect("lock");
    let old = places.get_or_insert_with(load);
    let mut next: Vec<Place> = old.iter().filter(|p| !screens.iter().any(|(s, _)| *s == p.slot)).cloned().collect();
    next.extend(now);
    if next != *old {
        *old = next.clone();
        if let Ok(json) = serde_json::to_vec_pretty(&next) {
            let _ = std::fs::write(file(), json);
        }
    }
}

/// Moves the windows noted for `slot` back onto its screen (just made again), soon.
pub fn restore_later(slot: usize, display: CGDirectDisplayID) {
    let _ = std::thread::Builder::new().name("window-places".into()).spawn(move || {
        // macOS needs a moment before windows can go onto a new screen.
        std::thread::sleep(Duration::from_millis(1500));
        restore(slot, display);
    });
}

fn restore(slot: usize, display: CGDirectDisplayID) {
    let wanted: Vec<Place> =
        PLACES.lock().expect("lock").get_or_insert_with(load).iter().filter(|p| p.slot == slot).cloned().collect();
    if wanted.is_empty() {
        return;
    }
    let screen = CGDisplayBounds(display);
    let virtual_screens = super::screens::slots();
    let mut moved = 0;
    let mut apps: Vec<&str> = wanted.iter().map(|p| p.app.as_str()).collect();
    apps.dedup();
    for app in apps {
        let places: Vec<&Place> = wanted.iter().filter(|p| p.app == app).collect();
        for pid in pids(app) {
            // SAFETY: AX calls on an element made here; released below.
            let element = unsafe { AXUIElementCreateApplication(pid) };
            if element.is_null() {
                continue;
            }
            let mut windows = ax_windows(element);
            // Only windows not on a virtual screen already (the user may have moved some).
            windows.retain(|w| !virtual_screens.iter().any(|(_, r)| contains(r, center(&w.frame))));
            let mut used = vec![false; windows.len()];
            for p in &places {
                // Same title first; else a window of the same size (a browser's title changes).
                let hit = (0..windows.len())
                    .find(|&i| !used[i] && !p.title.is_empty() && windows[i].title == p.title)
                    .or_else(|| {
                        (0..windows.len()).find(|&i| {
                            !used[i]
                                && (windows[i].frame.size.width - p.w).abs() < 3.0
                                && (windows[i].frame.size.height - p.h).abs() < 3.0
                        })
                    });
                if let Some(i) = hit {
                    used[i] = true;
                    // Kept on the screen if it's smaller now than when the window was noted.
                    let x = p.x.min(screen.size.width - 100.0).max(0.0);
                    let y = p.y.min(screen.size.height - 100.0).max(0.0);
                    let to = CGPoint { x: screen.origin.x + x, y: screen.origin.y + y };
                    if set_frame(windows[i].element, to, CGSize { width: p.w, height: p.h }) {
                        moved += 1;
                    }
                }
            }
            for w in windows {
                // SAFETY: copied from the AX list, released once.
                unsafe { CFRelease(w.element.cast_const()) };
            }
            // SAFETY: made above, released once.
            unsafe { CFRelease(element.cast_const()) };
        }
    }
    logging::info(format!("virtual screen {}: {moved} of {} window(s) moved back", slot + 1, wanted.len()));
}

/// A normal window on screen: macOS's number for it and its app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Win {
    pub number: i64,
    pub pid: i32,
}

/// What a click meets, read just before it.
pub struct Before {
    /// The normal window at the click (None: a menu, the Dock, the menu bar, a panel above
    /// apps, or the desktop).
    pub at: Option<Win>,
    /// The window that has the keyboard (the app in front's frontmost normal window).
    pub keys: Option<Win>,
    /// Every normal window on screen.
    pub windows: Vec<i64>,
    /// The windows at the click, front to back (the first few; for the log).
    pub stack: Vec<String>,
}

/// What a click at `p` (global coordinates) meets.
pub fn click_target(p: CGPoint) -> Before {
    scan(Some(p))
}

/// The window that has the keyboard now.
pub fn keyboard_window() -> Option<Win> {
    scan(None).keys
}

fn scan(p: Option<CGPoint>) -> Before {
    let front = front_pid();
    let mut out = Before { at: None, keys: None, windows: Vec::new(), stack: Vec::new() };
    let option = CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(option, kCGNullWindowID) else { return out };
    let mut at_done = p.is_none();
    // Front to back.
    for i in 0..list.count() {
        // SAFETY: the list holds window dictionaries; keys and value types as documented.
        let dict = unsafe { &*(list.value_at_index(i) as *const CFDictionary) };
        let (layer, pid, number_, alpha, bounds) = unsafe {
            (
                number(dict, kCGWindowLayer),
                number(dict, kCGWindowOwnerPID),
                number(dict, kCGWindowNumber),
                float(dict, kCGWindowAlpha),
                rect(dict, kCGWindowBounds),
            )
        };
        let (Some(pid), Some(n), Some(bounds)) = (pid, number_, bounds) else { continue };
        let win = Win { number: n, pid: pid as i32 };
        let visible = alpha.is_none_or(|a| a > 0.0);
        // Invisible windows and tiny helpers don't count.
        let normal = layer == Some(0) && visible && bounds.size.width >= 50.0 && bounds.size.height >= 50.0;
        let here = p.is_some_and(|p| contains(&bounds, p));
        if here && out.stack.len() < 5 {
            // SAFETY: a valid key; the value, if any, is a CFString.
            let owner = unsafe { string(dict, kCGWindowOwnerName) }.unwrap_or_default();
            out.stack.push(format!(
                "{owner} (layer {}, {:.0}x{:.0}, alpha {:.2})",
                layer.unwrap_or(-1),
                bounds.size.width,
                bounds.size.height,
                alpha.unwrap_or(1.0)
            ));
        }
        // Not what's clicked: small things above everything (the pointer, a recording
        // indicator), and windows above apps that cover a whole screen but let clicks through
        // (the Dock's, BetterDisplay's, screen dimmers). Menus and the menu bar are smaller.
        let small = bounds.size.width < 50.0 && bounds.size.height < 50.0;
        let screen_sized = bounds.size.width >= 1000.0 && bounds.size.height >= 700.0;
        let overlay = layer != Some(0) && (small || screen_sized);
        if !at_done && visible && here && !overlay {
            at_done = true;
            out.at = normal.then_some(win);
        }
        if normal {
            if out.keys.is_none() && Some(win.pid) == front {
                out.keys = Some(win);
            }
            if p.is_some() {
                out.windows.push(n);
            }
        }
    }
    out
}

/// Gives the keyboard to the window at `p` of app `pid`: the app comes to the front and the
/// window becomes its main window, raised above the app's others (through Accessibility).
pub fn give_keyboard(pid: i32, p: CGPoint) -> bool {
    let (window_attr, main, raise) = (attr("AXWindow"), attr("AXMain"), attr("AXRaise"));
    let front = bring_to_front(pid);
    // SAFETY: AX elements made or copied here (+1) and released once; attribute names are
    // CFStrings that live through the calls.
    unsafe {
        let app = AXUIElementCreateApplication(pid);
        if app.is_null() {
            return front;
        }
        // A hung app mustn't hold this up for AX's 6 s default.
        AXUIElementSetMessagingTimeout(app, 0.5);
        let mut element: AxElement = std::ptr::null_mut();
        let mut raised = false;
        if AXUIElementCopyElementAtPosition(app, p.x as f32, p.y as f32, &mut element) == 0 && !element.is_null() {
            let mut window: *const c_void = std::ptr::null();
            let window =
                if AXUIElementCopyAttributeValue(element, cf(&window_attr), &mut window) == 0 && !window.is_null() {
                    CFRelease(element.cast_const());
                    window as AxElement
                } else {
                    element // the window itself
                };
            let yes = objc2_core_foundation::CFBoolean::new(true);
            AXUIElementSetAttributeValue(window, cf(&main), (yes as *const objc2_core_foundation::CFBoolean).cast());
            raised = AXUIElementPerformAction(window, cf(&raise)) == 0;
            CFRelease(window.cast_const());
        }
        CFRelease(app.cast_const());
        front && raised
    }
}

/// The process id of the app in front.
pub fn front_pid() -> Option<i32> {
    objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier())
}

pub fn app_name(pid: i32) -> String {
    objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|a| a.localizedName())
        .map_or_else(|| format!("process {pid}"), |n| n.to_string())
}

/// Brings an app to the front through Accessibility (works when the click didn't).
pub fn bring_to_front(pid: i32) -> bool {
    let frontmost = attr("AXFrontmost");
    // SAFETY: an AX element made and released here; kCFBooleanTrue is a valid static.
    unsafe {
        let app = AXUIElementCreateApplication(pid);
        if app.is_null() {
            return false;
        }
        let yes = objc2_core_foundation::CFBoolean::new(true);
        let ok =
            AXUIElementSetAttributeValue(app, cf(&frontmost), (yes as *const objc2_core_foundation::CFBoolean).cast())
                == 0;
        CFRelease(app.cast_const());
        ok
    }
}

fn center(r: &CGRect) -> CGPoint {
    CGPoint { x: r.origin.x + r.size.width / 2.0, y: r.origin.y + r.size.height / 2.0 }
}

fn contains(r: &CGRect, p: CGPoint) -> bool {
    p.x >= r.origin.x && p.x < r.origin.x + r.size.width && p.y >= r.origin.y && p.y < r.origin.y + r.size.height
}

/// Normal windows (layer 0) of other apps whose middle is on a virtual screen.
fn windows_on(screens: &[(usize, CGRect)]) -> Vec<Place> {
    let own = std::process::id() as i64;
    let option = CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(option, kCGNullWindowID) else { return Vec::new() };
    let mut out = Vec::new();
    for i in 0..list.count() {
        // SAFETY: the list holds window dictionaries.
        let dict = unsafe { &*(list.value_at_index(i) as *const CFDictionary) };
        // SAFETY: the keys are valid statics; values are read by their documented types.
        let (layer, pid, owner, title, bounds) = unsafe {
            (
                number(dict, kCGWindowLayer),
                number(dict, kCGWindowOwnerPID),
                string(dict, kCGWindowOwnerName),
                string(dict, kCGWindowName),
                rect(dict, kCGWindowBounds),
            )
        };
        let (Some(0), Some(pid), Some(frame)) = (layer, pid, bounds) else { continue };
        if pid == own || frame.size.width < 50.0 || frame.size.height < 50.0 {
            continue;
        }
        let Some((slot, screen)) = screens.iter().find(|(_, r)| contains(r, center(&frame))) else { continue };
        out.push(Place {
            app: bundle_id(pid as i32).unwrap_or_else(|| owner.unwrap_or_default()),
            title: title.unwrap_or_default(),
            slot: *slot,
            x: frame.origin.x - screen.origin.x,
            y: frame.origin.y - screen.origin.y,
            w: frame.size.width,
            h: frame.size.height,
        });
    }
    out
}

/// # Safety
/// `key` must be a valid CFString; the value, if any, must be a CFNumber.
unsafe fn number(dict: &CFDictionary, key: &CFString) -> Option<i64> {
    // SAFETY: as the caller ensures.
    unsafe {
        let v = dict.value((key as *const CFString).cast());
        if v.is_null() {
            return None;
        }
        let mut n = 0i64;
        (*(v as *const CFNumber)).value(CFNumberType::SInt64Type, (&mut n as *mut i64).cast()).then_some(n)
    }
}

/// # Safety
/// `key` must be a valid CFString; the value, if any, must be a CFNumber.
unsafe fn float(dict: &CFDictionary, key: &CFString) -> Option<f64> {
    // SAFETY: as the caller ensures.
    unsafe {
        let v = dict.value((key as *const CFString).cast());
        if v.is_null() {
            return None;
        }
        let mut n = 0f64;
        (*(v as *const CFNumber)).value(CFNumberType::Float64Type, (&mut n as *mut f64).cast()).then_some(n)
    }
}

/// # Safety
/// `key` must be a valid CFString; the value, if any, must be a CFString.
unsafe fn string(dict: &CFDictionary, key: &CFString) -> Option<String> {
    // SAFETY: as the caller ensures.
    unsafe {
        let v = dict.value((key as *const CFString).cast());
        (!v.is_null()).then(|| (*(v as *const CFString)).to_string())
    }
}

/// # Safety
/// `key` must be a valid CFString; the value, if any, must be a rectangle dictionary.
unsafe fn rect(dict: &CFDictionary, key: &CFString) -> Option<CGRect> {
    // SAFETY: as the caller ensures.
    unsafe {
        let v = dict.value((key as *const CFString).cast());
        if v.is_null() {
            return None;
        }
        let mut r = CGRect::default();
        CGRectMakeWithDictionaryRepresentation(Some(&*(v as *const CFDictionary)), &mut r).then_some(r)
    }
}

fn bundle_id(pid: i32) -> Option<String> {
    objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?
        .bundleIdentifier()
        .map(|b| b.to_string())
}

/// The running processes of an app (by bundle id, or by name).
fn pids(app: &str) -> Vec<i32> {
    let apps = objc2_app_kit::NSWorkspace::sharedWorkspace().runningApplications();
    apps.iter()
        .filter(|a| {
            a.bundleIdentifier().is_some_and(|b| b.to_string() == app)
                || a.localizedName().is_some_and(|n| n.to_string() == app)
        })
        .map(|a| a.processIdentifier())
        .collect()
}

// ---- Accessibility (HIServices) ----

type AxElement = *mut c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> AxElement;
    fn AXUIElementCopyAttributeValue(element: AxElement, attribute: *const c_void, value: *mut *const c_void) -> i32;
    fn AXUIElementSetAttributeValue(element: AxElement, attribute: *const c_void, value: *const c_void) -> i32;
    fn AXValueCreate(kind: u32, value: *const c_void) -> *const c_void;
    fn AXValueGetValue(value: *const c_void, kind: u32, out: *mut c_void) -> bool;
    fn AXUIElementCopyElementAtPosition(element: AxElement, x: f32, y: f32, out: *mut AxElement) -> i32;
    fn AXUIElementPerformAction(element: AxElement, action: *const c_void) -> i32;
    fn AXUIElementSetMessagingTimeout(element: AxElement, seconds: f32) -> i32;
    fn AXUIElementCreateSystemWide() -> AxElement;
}

/// Whether the focused element takes typed text (a text field, a text area, a search box): there
/// Home and End go to the line's ends, elsewhere to the top and bottom. Asks the app at most
/// 50 ms (an app that doesn't answer counts as "not typing").
pub fn typing() -> bool {
    let (focused, role, subrole) = (attr("AXFocusedUIElement"), attr("AXRole"), attr("AXSubrole"));
    // SAFETY: AX copies return +1 references, each released below.
    unsafe {
        let system = AXUIElementCreateSystemWide();
        if system.is_null() {
            return false;
        }
        AXUIElementSetMessagingTimeout(system, 0.05);
        let mut element: *const c_void = std::ptr::null();
        let found = AXUIElementCopyAttributeValue(system, cf(&focused), &mut element) == 0 && !element.is_null();
        CFRelease(system.cast_const());
        if !found {
            return false;
        }
        let read = |name: &CFRetained<CFString>| {
            let mut v: *const c_void = std::ptr::null();
            if AXUIElementCopyAttributeValue(element as AxElement, cf(name), &mut v) == 0 && !v.is_null() {
                let s = (*(v as *const CFString)).to_string();
                CFRelease(v);
                s
            } else {
                String::new()
            }
        };
        let (r, sr) = (read(&role), read(&subrole));
        CFRelease(element);
        matches!(r.as_str(), "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField")
            || matches!(sr.as_str(), "AXSearchField" | "AXSecureTextField")
    }
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
    fn CFRetain(cf: *const c_void) -> *const c_void;
}

const AX_POINT: u32 = 1;
const AX_SIZE: u32 = 2;

struct AxWindow {
    element: AxElement,
    title: String,
    frame: CGRect,
}

fn attr(name: &'static str) -> CFRetained<CFString> {
    CFString::from_static_str(name)
}

fn cf(s: &CFRetained<CFString>) -> *const c_void {
    CFRetained::as_ptr(s).as_ptr().cast_const().cast()
}

/// An app's windows with their titles and frames (each element retained: release it).
fn ax_windows(app: AxElement) -> Vec<AxWindow> {
    let (windows, title, position, size) = (attr("AXWindows"), attr("AXTitle"), attr("AXPosition"), attr("AXSize"));
    let mut out = Vec::new();
    // SAFETY: AX copies return +1 references (released below); the array holds AX elements.
    unsafe {
        let mut list: *const c_void = std::ptr::null();
        if AXUIElementCopyAttributeValue(app, cf(&windows), &mut list) != 0 || list.is_null() {
            return out;
        }
        let array = &*(list as *const CFArray);
        for i in 0..array.count() {
            let w = array.value_at_index(i) as AxElement;
            let mut v: *const c_void = std::ptr::null();
            let name = if AXUIElementCopyAttributeValue(w, cf(&title), &mut v) == 0 && !v.is_null() {
                let s = (*(v as *const CFString)).to_string();
                CFRelease(v);
                s
            } else {
                String::new()
            };
            let mut frame = CGRect::default();
            if AXUIElementCopyAttributeValue(w, cf(&position), &mut v) == 0 && !v.is_null() {
                AXValueGetValue(v, AX_POINT, (&mut frame.origin as *mut CGPoint).cast());
                CFRelease(v);
            }
            if AXUIElementCopyAttributeValue(w, cf(&size), &mut v) == 0 && !v.is_null() {
                AXValueGetValue(v, AX_SIZE, (&mut frame.size as *mut CGSize).cast());
                CFRelease(v);
            }
            CFRetain(w.cast_const());
            out.push(AxWindow { element: w, title: name, frame });
        }
        CFRelease(list);
    }
    out
}

/// Moves and sizes a window; true if it moved.
fn set_frame(window: AxElement, to: CGPoint, size: CGSize) -> bool {
    let (position, size_attr) = (attr("AXPosition"), attr("AXSize"));
    // SAFETY: AX values made here and released; the window element is valid.
    unsafe {
        let p = AXValueCreate(AX_POINT, (&to as *const CGPoint).cast());
        let moved = !p.is_null() && AXUIElementSetAttributeValue(window, cf(&position), p) == 0;
        if !p.is_null() {
            CFRelease(p);
        }
        let s = AXValueCreate(AX_SIZE, (&size as *const CGSize).cast());
        if !s.is_null() {
            AXUIElementSetAttributeValue(window, cf(&size_attr), s);
            CFRelease(s);
        }
        moved
    }
}
