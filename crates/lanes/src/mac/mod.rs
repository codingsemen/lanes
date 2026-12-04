//! macOS pieces: ScreenCaptureKit capture, VideoToolbox encoding, CGEvent input, privacy permissions,
//! virtual screens.

pub mod audio;
pub mod blackhole;
pub mod camera_clients;
pub mod capture;
pub mod decode;
pub mod encode;
pub mod firewall;
pub mod input;
pub mod obs_camera;
pub mod obs_install;
pub mod permissions;
pub mod screens;
pub mod update;
pub mod viewer;
pub mod window_places;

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

/// Every `Lanes….app` in /Applications and ~/Applications (e.g. "Lanes 2.app" when a new copy
/// was dropped next to the old one). macOS treats each copy as its own app with its own permissions.
pub fn installed_copies() -> Vec<std::path::PathBuf> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let dirs = [Some(std::path::PathBuf::from("/Applications")), home.map(|h| h.join("Applications"))];
    let mut out: Vec<_> = dirs
        .into_iter()
        .flatten()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            name.starts_with("Lanes") && name.ends_with(".app") && p.join("Contents/MacOS/lanes").is_file()
        })
        .collect();
    out.sort();
    out
}

/// Moves every copy except the running one to the Bin (~/.Trash, so it can be put back).
pub fn trash_other_copies() -> Result<usize, String> {
    let running = firewall::app_path().ok_or("can't tell which copy is running")?;
    let trash = std::path::PathBuf::from(std::env::var_os("HOME").ok_or("no home folder")?).join(".Trash");
    let mut moved = 0;
    for copy in installed_copies().into_iter().filter(|c| *c != running) {
        let name = copy.file_name().expect("listed by name").to_string_lossy().to_string();
        let mut target = trash.join(&name);
        for i in 2.. {
            if !target.exists() {
                break;
            }
            target = trash.join(format!("{} {i}.app", name.trim_end_matches(".app")));
        }
        std::fs::rename(&copy, &target).map_err(|e| format!("{}: {e}", copy.display()))?;
        moved += 1;
    }
    Ok(moved)
}
