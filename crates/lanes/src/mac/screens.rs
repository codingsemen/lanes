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
}

struct Screens {
    slots: Vec<Option<Screen>>,
    queue: Option<DispatchRetained<DispatchQueue>>,
}

// SAFETY: the display objects are only touched while holding the lock; CGVirtualDisplay talks
// to the window server and isn't tied to a thread.
unsafe impl Send for Screens {}

static SCREENS: Mutex<Screens> = Mutex::new(Screens { slots: Vec::new(), queue: None });

/// The virtual screens' display ids, in slot order.
pub fn ids() -> Vec<CGDirectDisplayID> {
    SCREENS.lock().expect("lock").slots.iter().flatten().map(|s| s.id).collect()
}

/// The virtual screens' sizes in pixels, in slot order.
pub fn sizes() -> Vec<(u32, u32)> {
    SCREENS.lock().expect("lock").slots.iter().flatten().map(|s| s.size).collect()
}

/// Makes sure slot `slot` (0-based) is a screen of `size` pixels, along with every slot before
/// it (new ones get the same size). Returns once macOS lists it among the active displays.
pub fn ensure(slot: usize, size: (u32, u32)) -> Result<CGDirectDisplayID> {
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
    for (i, entry) in screens.slots.iter_mut().enumerate().take(slot + 1) {
        match entry {
            Some(s) if s.size == (w, h) || i != slot => {}
            Some(s) if apply(&s.display, w, h) => {
                lanes_core::logging::info(format!("virtual screen {}: now {w}x{h}", i + 1));
                s.size = (w, h);
                changed.push(s.id);
            }
            existing => {
                // New, or the size doesn't fit the old one's limits: make it again.
                existing.take();
                let s = create(i, w, h, &queue)?;
                lanes_core::logging::info(format!("virtual screen {} added: {w}x{h} (display {})", i + 1, s.id));
                changed.push(s.id);
                *existing = Some(s);
            }
        }
    }
    let id = screens.slots[slot].as_ref().expect("made above").id;
    drop(screens);
    for c in changed {
        wait_active(c)?;
    }
    Ok(id)
}

/// Removes every virtual screen (windows on them move to the remaining screens).
pub fn remove_all() -> usize {
    let mut screens = SCREENS.lock().expect("lock");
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

fn create(slot: usize, w: u32, h: u32, queue: &DispatchQueue) -> Result<Screen> {
    let descriptor_class = class(c"CGVirtualDisplayDescriptor")?;
    let display_class = class(c"CGVirtualDisplay")?;
    // About 110 pixels per inch, like a desktop monitor (macOS uses it for the default scaling).
    let mm = |px: u32| px as f64 * 25.4 / 110.0;
    let name = NSString::from_str(&format!("Lanes Screen {}", slot + 2));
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
        if !apply(&display, w, h) {
            bail!("macOS refused a {w}x{h} virtual screen");
        }
        let id: u32 = msg_send![&*display, displayID];
        if id == 0 {
            bail!("the virtual screen got no display id");
        }
        Ok(Screen { display, id, size: (w, h) })
    }
}

/// Gives the screen one mode, `w`×`h` at 60 Hz, one pixel per point. False if macOS refuses it
/// (e.g. larger than the screen was made for).
fn apply(display: &AnyObject, w: u32, h: u32) -> bool {
    let (Ok(mode_class), Ok(settings_class)) = (class(c"CGVirtualDisplayMode"), class(c"CGVirtualDisplaySettings"))
    else {
        return false;
    };
    // SAFETY: as in `create`; the mode array holds valid objects.
    unsafe {
        let alloc: Allocated<AnyObject> = msg_send![mode_class, alloc];
        let mode: Option<Retained<AnyObject>> = msg_send![alloc, initWithWidth: w, height: h, refreshRate: 60.0f64];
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
        match ensure(0, (1920, 1080)) {
            Ok(id) => {
                assert!(ids().contains(&id));
                assert_eq!(sizes(), vec![(1920, 1080)]);
                let again = ensure(0, (1280, 720)).expect("resize");
                assert_eq!(sizes(), vec![(1280, 720)]);
                assert!(again != 0);
                assert_eq!(remove_all(), 1);
                assert!(ids().is_empty());
            }
            Err(e) => eprintln!("skipped: {e:#}"),
        }
    }
}
