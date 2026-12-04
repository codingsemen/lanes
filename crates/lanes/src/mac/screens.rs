//! Virtual screens: displays that exist only in software, made with `CGVirtualDisplay` (the
//! CoreGraphics class DeskPad and BetterDisplay use; not in Apple's public headers). A lane can
//! then show a screen the Mac doesn't have, at the size the viewer asks for.
//!
//! Screens live as long as Lanes runs (or until removed), so windows moved onto one stay there
//! between sessions. Each slot keeps the same serial number, so macOS remembers its arrangement.

use anyhow::{Result, anyhow, bail};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::msg_send;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2_core_foundation::CGSize;
use objc2_core_graphics::{CGDirectDisplayID, CGGetActiveDisplayList};
use objc2_foundation::{NSArray, NSString};
use std::ffi::CStr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// At most this many virtual screens (lanes go up to 3; the Mac has at least one screen).
pub const MAX: usize = 3;

struct Screen {
    display: Retained<AnyObject>,
    id: CGDirectDisplayID,
    size: (u32, u32),
    /// Refresh rate asked for (60 or 120).
    hz: u32,
}

/// The refresh rate for a lane at `fps` frames per second.
pub fn hz_for(fps: u32) -> u32 {
    if fps > 60 { 120 } else { 60 }
}

struct Screens {
    slots: Vec<Option<Screen>>,
    queue: Option<DispatchRetained<DispatchQueue>>,
    /// The Mac's own screens mirror this virtual screen (they hold no windows then).
    mirrored_onto: Option<CGDirectDisplayID>,
}

// SAFETY: the display objects are only touched while holding the lock; CGVirtualDisplay talks
// to the window server and isn't tied to a thread.
unsafe impl Send for Screens {}

static SCREENS: Mutex<Screens> = Mutex::new(Screens { slots: Vec::new(), queue: None, mirrored_onto: None });

#[repr(C)]
struct ConfigRef(*mut std::ffi::c_void);

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGBeginDisplayConfiguration(config: *mut ConfigRef) -> i32;
    fn CGConfigureDisplayOrigin(config: *mut std::ffi::c_void, display: u32, x: i32, y: i32) -> i32;
    fn CGConfigureDisplayMirrorOfDisplay(config: *mut std::ffi::c_void, display: u32, master: u32) -> i32;
    fn CGCompleteDisplayConfiguration(config: *mut std::ffi::c_void, option: u32) -> i32;
    fn CGCancelDisplayConfiguration(config: *mut std::ffi::c_void) -> i32;
    fn CGDisplayCopyDisplayMode(display: u32) -> *mut std::ffi::c_void;
    fn CGDisplayModeGetRefreshRate(mode: *mut std::ffi::c_void) -> f64;
    fn CGDisplayModeRelease(mode: *mut std::ffi::c_void);
}

/// The refresh rate macOS reports for a display's current mode (None if it reports none).
pub fn refresh_rate(id: CGDirectDisplayID) -> Option<f64> {
    // SAFETY: the mode is checked for null and released after use.
    unsafe {
        let mode = CGDisplayCopyDisplayMode(id);
        if mode.is_null() {
            return None;
        }
        let hz = CGDisplayModeGetRefreshRate(mode);
        CGDisplayModeRelease(mode);
        (hz > 0.0).then_some(hz)
    }
}

fn reported(id: CGDirectDisplayID) -> String {
    refresh_rate(id).map_or("no rate reported".into(), |hz| format!("macOS reports {hz:.0} Hz"))
}

/// Until Lanes quits (or the user logs out); the virtual screens go with Lanes anyway.
const CONFIGURE_FOR_SESSION: u32 = 1;

/// Applies display changes in one configuration.
fn configure(change: impl FnOnce(*mut std::ffi::c_void) -> i32) -> Result<()> {
    let mut config = ConfigRef(std::ptr::null_mut());
    // SAFETY: CoreGraphics' configuration transaction; cancelled when a change fails.
    unsafe {
        let err = CGBeginDisplayConfiguration(&mut config);
        if err != 0 {
            bail!("can't change the screen arrangement ({err})");
        }
        let err = change(config.0);
        if err != 0 {
            CGCancelDisplayConfiguration(config.0);
            bail!("macOS refused the screen arrangement ({err})");
        }
        let err = CGCompleteDisplayConfiguration(config.0, CONFIGURE_FOR_SESSION);
        if err != 0 {
            bail!("macOS refused the screen arrangement ({err})");
        }
    }
    Ok(())
}

/// The display of virtual screen `slot`, if it exists.
pub fn id(slot: usize) -> Option<CGDirectDisplayID> {
    SCREENS.lock().expect("lock").slots.get(slot)?.as_ref().map(|s| s.id)
}

/// Makes the Mac's own screens (`own`) mirror `onto`, so lane 1's virtual screen is the main one
/// and nothing lands on the Mac's own screen. Done once; undone by `unmirror`.
pub fn mirror_own_onto(onto: CGDirectDisplayID, own: &[CGDirectDisplayID]) -> Result<()> {
    let mut screens = SCREENS.lock().expect("lock");
    if screens.mirrored_onto == Some(onto) {
        return Ok(());
    }
    configure(|c| {
        own.iter()
            // SAFETY: valid configuration and display ids.
            .map(|&d| unsafe { CGConfigureDisplayMirrorOfDisplay(c, d, onto) })
            .find(|&e| e != 0)
            .unwrap_or(0)
    })?;
    screens.mirrored_onto = Some(onto);
    lanes_core::logging::info(format!("the Mac's own screen mirrors virtual screen {onto}"));
    Ok(())
}

/// The Mac's own screens show their own desktops again.
pub fn unmirror(own: &[CGDirectDisplayID]) {
    let mut screens = SCREENS.lock().expect("lock");
    if screens.mirrored_onto.take().is_none() {
        return;
    }
    // SAFETY: valid configuration and display ids; 0 = mirror nothing.
    let r = configure(|c| {
        own.iter().map(|&d| unsafe { CGConfigureDisplayMirrorOfDisplay(c, d, 0) }).find(|&e| e != 0).unwrap_or(0)
    });
    if let Err(e) = r {
        lanes_core::logging::warn(format!("{e:#}"));
    }
}

/// Puts virtual screen `id` where its lane's monitor is on the viewer, next to `anchor` (lane 1's
/// screen): left, right, above or below it, after any screen already on that side (`taken`).
/// Returns where it went.
pub fn arrange(
    id: CGDirectDisplayID,
    anchor: objc2_core_foundation::CGRect,
    place: (i32, i32),
    taken: &[objc2_core_foundation::CGRect],
) -> Result<(i32, i32)> {
    let me = objc2_core_graphics::CGDisplayBounds(id);
    let (w, h) = (me.size.width as i32, me.size.height as i32);
    let (ax, ay, aw, ah) =
        (anchor.origin.x as i32, anchor.origin.y as i32, anchor.size.width as i32, anchor.size.height as i32);
    let (dx, dy) = place;
    let mut at = if dx < 0 {
        (ax - w, ay)
    } else if dx > 0 {
        (ax + aw, ay)
    } else if dy < 0 {
        (ax, ay - h)
    } else {
        (ax, ay + ah)
    };
    // Beyond screens already on that side.
    for r in taken {
        let (rx, ry, rw, rh) = (r.origin.x as i32, r.origin.y as i32, r.size.width as i32, r.size.height as i32);
        let overlaps = at.0 < rx + rw && rx < at.0 + w && at.1 < ry + rh && ry < at.1 + h;
        if overlaps {
            at = if dx < 0 {
                (rx - w, at.1)
            } else if dx > 0 {
                (rx + rw, at.1)
            } else if dy < 0 {
                (at.0, ry - h)
            } else {
                (at.0, ry + rh)
            };
        }
    }
    if (me.origin.x as i32, me.origin.y as i32) != at {
        // SAFETY: valid configuration and display id.
        configure(|c| unsafe { CGConfigureDisplayOrigin(c, id, at.0, at.1) })?;
        lanes_core::logging::info(format!("virtual screen {id} placed at {},{}", at.0, at.1));
    }
    Ok(at)
}

/// The virtual screens' display ids, in slot order.
pub fn ids() -> Vec<CGDirectDisplayID> {
    SCREENS.lock().expect("lock").slots.iter().flatten().map(|s| s.id).collect()
}

/// The virtual screens that exist: (slot, bounds in points).
pub fn slots() -> Vec<(usize, objc2_core_foundation::CGRect)> {
    SCREENS
        .lock()
        .expect("lock")
        .slots
        .iter()
        .enumerate()
        .filter_map(|(i, s)| s.as_ref().map(|s| (i, objc2_core_graphics::CGDisplayBounds(s.id))))
        .collect()
}

/// The virtual screens' sizes in pixels, in slot order.
pub fn sizes() -> Vec<(u32, u32)> {
    SCREENS.lock().expect("lock").slots.iter().flatten().map(|s| s.size).collect()
}

/// Makes sure slot `slot` (0-based) is a screen of `size` pixels at `hz` (60 or 120), along with
/// every slot before it (new ones get the same size, at 60 Hz). A screen macOS won't run at
/// 120 Hz runs at 60. Returns once macOS lists it among the active displays.
pub fn ensure(slot: usize, size: (u32, u32), hz: u32) -> Result<CGDirectDisplayID> {
    if slot >= MAX {
        bail!("Lanes makes at most {MAX} virtual screens");
    }
    let (w, h) = (size.0.clamp(640, 7680) & !1, size.1.clamp(480, 4320) & !1);
    let mut screens = SCREENS.lock().expect("lock");
    let queue = screens.queue.get_or_insert_with(|| DispatchQueue::new("lanes.screens", None)).clone();
    if screens.slots.len() <= slot {
        screens.slots.resize_with(slot + 1, || None);
    }
    let mut changed = Vec::new();
    let mut added = Vec::new();
    for (i, entry) in screens.slots.iter_mut().enumerate().take(slot + 1) {
        let hz = if i == slot { hz } else { 60 };
        // Reshaped in place where macOS takes the new mode.
        let reshaped = match entry {
            Some(s) if (s.size == (w, h) && s.hz == hz) || i != slot => continue,
            Some(s) => apply_or_60(&s.display, w, h, hz).map(|got| {
                (s.size, s.hz) = ((w, h), got);
                lanes_core::logging::info(format!(
                    "virtual screen {}: now {w}x{h} at {got} Hz ({})",
                    i + 1,
                    reported(s.id)
                ));
                s.id
            }),
            None => None,
        };
        if let Some(id) = reshaped {
            changed.push(id);
            continue;
        }
        // New, or the size doesn't fit the old one's limits: make it again.
        entry.take();
        let s = create(i, w, h, hz, &queue)?;
        lanes_core::logging::info(format!(
            "virtual screen {} added: {w}x{h} at {} Hz (display {}, {})",
            i + 1,
            s.hz,
            s.id,
            reported(s.id)
        ));
        changed.push(s.id);
        added.push((i, s.id));
        *entry = Some(s);
    }
    let id = screens.slots[slot].as_ref().expect("made above").id;
    drop(screens);
    for c in changed {
        wait_active(c)?;
    }
    // Windows that were on a screen before it ended (Lanes restarted) go back onto it.
    for (i, display) in added {
        super::window_places::restore_later(i, display);
    }
    super::window_places::start_noting();
    Ok(id)
}

/// A virtual screen of its own for measuring, not one of the lanes' (so a session isn't
/// disturbed). It goes away when dropped.
pub struct Probe {
    _screen: Screen,
    pub id: CGDirectDisplayID,
}

// SAFETY: as for `Screens`: the display object isn't tied to a thread.
unsafe impl Send for Probe {}

/// A `w`×`h` screen at `hz`, once macOS lists it among the active displays.
pub fn probe(size: (u32, u32), hz: u32) -> Result<Probe> {
    let queue =
        SCREENS.lock().expect("lock").queue.get_or_insert_with(|| DispatchQueue::new("lanes.screens", None)).clone();
    let screen = create(MAX, size.0 & !1, size.1 & !1, hz, &queue)?;
    let id = screen.id;
    wait_active(id)?;
    Ok(Probe { _screen: screen, id })
}

/// Removes every virtual screen (windows on them move to the remaining screens).
pub fn remove_all() -> usize {
    let mut screens = SCREENS.lock().expect("lock");
    screens.mirrored_onto = None; // mirroring ends with the screen
    let n = screens.slots.iter().flatten().count();
    screens.slots.clear();
    if n > 0 {
        lanes_core::logging::info(format!("removed {n} virtual screen(s)"));
    }
    n
}

fn class(name: &CStr) -> Result<&'static AnyClass> {
    AnyClass::get(name)
        .ok_or_else(|| anyhow!("this macOS has no {} (virtual screens need macOS 11+)", name.to_string_lossy()))
}

fn create(slot: usize, w: u32, h: u32, hz: u32, queue: &DispatchQueue) -> Result<Screen> {
    let descriptor_class = class(c"CGVirtualDisplayDescriptor")?;
    let display_class = class(c"CGVirtualDisplay")?;
    // About 110 pixels per inch, like a desktop monitor (macOS uses it for the default scaling).
    let mm = |px: u32| px as f64 * 25.4 / 110.0;
    let name =
        NSString::from_str(&if slot < MAX { format!("Lanes Screen {}", slot + 2) } else { "Lanes Check".into() });
    // SAFETY: CGVirtualDisplayDescriptor/CGVirtualDisplay have these properties and initializer
    // (same use as DeskPad); every argument is a plain value or a valid object.
    unsafe {
        let descriptor: Retained<AnyObject> = msg_send![descriptor_class, new];
        let _: () = msg_send![&*descriptor, setDispatchQueue: queue];
        let _: () = msg_send![&*descriptor, setName: &*name];
        let _: () = msg_send![&*descriptor, setMaxPixelsWide: w];
        let _: () = msg_send![&*descriptor, setMaxPixelsHigh: h];
        let _: () = msg_send![&*descriptor, setSizeInMillimeters: CGSize::new(mm(w), mm(h))];
        let _: () = msg_send![&*descriptor, setVendorID: 0x4c4eu32];
        let _: () = msg_send![&*descriptor, setProductID: 0x4c53u32];
        let _: () = msg_send![&*descriptor, setSerialNum: slot as u32 + 1];
        let alloc: Allocated<AnyObject> = msg_send![display_class, alloc];
        let display: Option<Retained<AnyObject>> = msg_send![alloc, initWithDescriptor: &*descriptor];
        let display = display.ok_or_else(|| anyhow!("macOS refused to make a virtual screen"))?;
        let Some(hz) = apply_or_60(&display, w, h, hz) else {
            bail!("macOS refused a {w}x{h} virtual screen");
        };
        let id: u32 = msg_send![&*display, displayID];
        if id == 0 {
            bail!("the virtual screen got no display id");
        }
        Ok(Screen { display, id, size: (w, h), hz })
    }
}

/// `apply` at `hz`, else at 60 Hz. The rate it took, or None if macOS refused both.
fn apply_or_60(display: &AnyObject, w: u32, h: u32, hz: u32) -> Option<u32> {
    if apply(display, w, h, hz) {
        return Some(hz);
    }
    if hz != 60 {
        lanes_core::logging::warn(format!("macOS refused a {w}x{h} virtual screen at {hz} Hz, using 60 Hz"));
        return apply(display, w, h, 60).then_some(60);
    }
    None
}

/// Gives the screen one mode, `w`×`h` at `hz`, one pixel per point. False if macOS refuses it
/// (e.g. larger than the screen was made for).
fn apply(display: &AnyObject, w: u32, h: u32, hz: u32) -> bool {
    let (Ok(mode_class), Ok(settings_class)) = (class(c"CGVirtualDisplayMode"), class(c"CGVirtualDisplaySettings"))
    else {
        return false;
    };
    // SAFETY: as in `create`; the mode array holds valid objects.
    unsafe {
        let alloc: Allocated<AnyObject> = msg_send![mode_class, alloc];
        let mode: Option<Retained<AnyObject>> = msg_send![alloc, initWithWidth: w, height: h, refreshRate: hz as f64];
        let Some(mode) = mode else { return false };
        let settings: Retained<AnyObject> = msg_send![settings_class, new];
        let _: () = msg_send![&*settings, setHiDPI: 0u32];
        let modes = NSArray::from_retained_slice(&[mode]);
        let _: () = msg_send![&*settings, setModes: &*modes];
        msg_send![display, applySettings: &*settings]
    }
}

/// Waits (up to 3 s) until the display is among the active ones.
fn wait_active(id: CGDirectDisplayID) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        let mut ids = [0 as CGDirectDisplayID; 16];
        let mut n = 0u32;
        // SAFETY: a buffer of 16 ids and a valid count pointer.
        let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
        if err.0 == 0 && ids[..n as usize].contains(&id) {
            return Ok(());
        }
        if Instant::now() > until {
            bail!("the virtual screen didn't show up");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a window server (a logged-in Mac); skips itself without one.
    #[test]
    fn a_virtual_screen_appears_and_goes() {
        match ensure(0, (1920, 1080), 60) {
            Ok(id) => {
                assert!(ids().contains(&id));
                assert_eq!(sizes(), vec![(1920, 1080)]);
                let again = ensure(0, (1280, 720), 60).expect("resize");
                assert_eq!(sizes(), vec![(1280, 720)]);
                assert!(again != 0);
                assert_eq!(remove_all(), 1);
                assert!(ids().is_empty());
            }
            Err(e) => eprintln!("skipped: {e:#}"),
        }
    }
}
