//! macOS pieces: ScreenCaptureKit capture, CGEvent input, privacy permissions.

pub mod capture;
pub mod firewall;
pub mod input;
pub mod permissions;

/// Must match `CFBundleIdentifier` in packaging/macos/Info.plist and the signing identifier.
pub const BUNDLE_ID: &str = "io.github.codingsemen.lanes";

use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

/// Keeps macOS from napping Lanes in the background (App Nap would throttle capture and the
/// network when the window is hidden or minimized). Idle system sleep stays allowed.
pub fn stay_responsive() {
    let options = NSActivityOptions::UserInitiatedAllowingIdleSystemSleep | NSActivityOptions::LatencyCritical;
    let reason = NSString::from_str("Lanes shares this Mac with your other PCs");
    let token = NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &reason);
    // The activity lasts as long as the token lives: the whole run.
    std::mem::forget(token);
}

/// Starts a fresh copy of Lanes (after granting Screen Recording, macOS wants a restart) and
/// lets the caller quit. Waits a moment so this copy has released its ports.
pub fn relaunch() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let app = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")).map(|p| p.to_path_buf());
    let target = app.unwrap_or(exe);
    let quoted = format!("'{}'", target.display().to_string().replace('\'', r"'\''"));
    let cmd = if target.extension().is_some_and(|e| e == "app") {
        format!("sleep 1; /usr/bin/open -n {quoted}")
    } else {
        format!("sleep 1; {quoted} &")
    };
    std::process::Command::new("/bin/sh").arg("-c").arg(cmd).spawn().is_ok()
}
