//! Getting OBS's virtual camera onto the Mac: Homebrew installs OBS (an app, no password), then
//! OBS starts its virtual camera once so macOS installs the camera extension (macOS asks to
//! allow it). OBS doesn't have to run afterwards.

use std::path::Path;
use std::process::Command;

pub const HOMEPAGE: &str = "https://obsproject.com";

/// Installs OBS with Homebrew and starts its virtual camera once. Takes a while: run it off the
/// UI thread.
pub fn install_with_brew(brew: &Path) -> Result<(), String> {
    lanes_core::logging::info("OBS: installing with Homebrew");
    let out = Command::new(brew)
        .args(["install", "--cask", "obs"])
        .env("PATH", "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin")
        .env("HOMEBREW_NO_INSTALL_CLEANUP", "1")
        .output()
        .map_err(|e| format!("can't run Homebrew: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("failed");
        return Err(format!("brew install --cask obs: {last}"));
    }
    start_virtual_camera()
}

/// Opens OBS with its virtual camera on: the first time, macOS asks to allow OBS's camera
/// extension (System Settings → General → Login Items & Extensions).
pub fn start_virtual_camera() -> Result<(), String> {
    let app = super::obs_camera::obs_app().ok_or("OBS isn't in Applications")?;
    Command::new("/usr/bin/open")
        .arg("-a")
        .arg(&app)
        .args(["--args", "--startvirtualcam", "--minimize-to-tray"])
        .status()
        .map_err(|e| format!("can't start OBS: {e}"))?;
    lanes_core::logging::info("OBS: started with its virtual camera");
    Ok(())
}
