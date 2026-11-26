//! The two macOS privacy permissions Lanes needs to share this Mac.
//!
//! - **Screen Recording**: to capture the screen (ScreenCaptureKit). macOS asks once; after
//!   allowing it in System Settings, Lanes has to be restarted.
//! - **Accessibility**: to move the mouse and type (CGEvent). Without it, events are dropped
//!   silently, so we check before injecting.

use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_foundation::{NSDictionary, NSNumber, NSString};
use std::ffi::c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
}

pub const SCREEN_RECORDING_PANE: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";
pub const ACCESSIBILITY_PANE: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

pub const SCREEN_RECORDING_MISSING: &str = "This Mac doesn't allow Lanes to record the screen yet. Allow Lanes in \
     System Settings → Privacy & Security → Screen & System Audio Recording, then restart Lanes.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub screen_recording: bool,
    pub accessibility: bool,
}

pub fn status() -> Status {
    // SAFETY: plain queries without arguments.
    Status { screen_recording: CGPreflightScreenCaptureAccess(), accessibility: unsafe { AXIsProcessTrusted() } }
}

/// Shows macOS's own Screen Recording prompt (only the first time; afterwards it's a no-op).
pub fn request_screen_recording() -> bool {
    CGRequestScreenCaptureAccess()
}

/// Shows macOS's Accessibility prompt if Lanes isn't trusted yet. Returns whether it is.
pub fn request_accessibility() -> bool {
    // kAXTrustedCheckOptionPrompt's value; NSDictionary is toll-free bridged to CFDictionary.
    let key = NSString::from_str("AXTrustedCheckOptionPrompt");
    let options = NSDictionary::from_slices(&[&*key], &[&*NSNumber::new_bool(true)]);
    // SAFETY: `options` is a valid dictionary for the duration of the call.
    unsafe { AXIsProcessTrustedWithOptions(objc2::rc::Retained::as_ptr(&options).cast()) }
}

/// Removes Lanes' entries from both lists, so macOS asks again. Needed when System Settings shows
/// "Lanes" as allowed but that entry belongs to a differently signed (older) build.
pub fn reset() -> bool {
    ["ScreenCapture", "Accessibility"].iter().all(|service| {
        std::process::Command::new("/usr/bin/tccutil")
            .args(["reset", service, super::BUNDLE_ID])
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// Opens a System Settings pane (one of the `*_PANE` URLs).
pub fn open_settings(pane: &str) {
    let _ = std::process::Command::new("/usr/bin/open").arg(pane).spawn();
}
