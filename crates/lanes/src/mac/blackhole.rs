//! BlackHole, the free virtual audio device by Existential Audio, as the microphone other apps
//! (Teams, Zoom, …) pick on this Mac: Lanes plays the viewing PC's microphone into it.
//!
//! Lanes doesn't ship BlackHole (it's GPLv3); it installs the makers' own signed and notarized
//! package. With Homebrew that's automatic: Homebrew downloads and checks the package, macOS asks
//! for the password once to install it. Without Homebrew, the makers' page.

use crate::sound::out::{AudioOut, output_device};
use anyhow::Result;
use lanes_engine::media::AudioSink;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The device's name (as Core Audio lists it) and Homebrew's name for its package.
pub const DEVICE: &str = "BlackHole 2ch";
const CASK: &str = "blackhole-2ch";
const DRIVER: &str = "/Library/Audio/Plug-Ins/HAL/BlackHole2ch.driver";
pub const HOMEPAGE: &str = "https://existential.audio/blackhole/";
/// The package's signer, checked before installing.
const SIGNER: &str = "Existential Audio";

/// BlackHole is installed (the driver is there, or Core Audio lists the device).
pub fn installed() -> bool {
    Path::new(DRIVER).exists() || output_device("BlackHole").is_some()
}

/// Homebrew's `brew`, if installed (a Mac app doesn't get the shell's PATH).
pub fn brew() -> Option<PathBuf> {
    ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"].into_iter().map(PathBuf::from).find(|p| p.is_file())
}

/// Downloads BlackHole with Homebrew, checks the package's signature and installs it (macOS asks
/// for an administrator's password). Takes a while: run it off the UI thread.
pub fn install_with_brew(brew: &Path) -> Result<(), String> {
    let run = |args: &[&str]| -> Result<String, String> {
        let out = Command::new(brew)
            .args(args)
            .env("PATH", "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin")
            .env("HOMEBREW_NO_INSTALL_CLEANUP", "1")
            .output()
            .map_err(|e| format!("can't run Homebrew: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("failed");
            return Err(format!("brew {}: {last}", args.join(" ")));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    lanes_core::logging::info("BlackHole: downloading with Homebrew");
    run(&["fetch", "--cask", CASK])?;
    let pkg = run(&["--cache", "--cask", CASK])?;
    let pkg = pkg.lines().last().unwrap_or_default().to_string();
    if !Path::new(&pkg).is_file() {
        return Err(format!("Homebrew didn't leave the package where it said ({pkg})"));
    }
    let check = Command::new("/usr/sbin/pkgutil")
        .args(["--check-signature", &pkg])
        .output()
        .map_err(|e| format!("can't check the package: {e}"))?;
    let report = String::from_utf8_lossy(&check.stdout);
    if !check.status.success() || !report.contains(SIGNER) {
        return Err(format!("the downloaded package isn't signed by {SIGNER}"));
    }
    lanes_core::logging::info(format!("BlackHole: installing {pkg}"));
    // Core Audio picks up the new device after a restart of its daemon (it restarts by itself).
    let script = format!(
        "do shell script \"/usr/sbin/installer -pkg \" & quoted form of \"{}\" & \" -target / && \
         (/usr/bin/killall coreaudiod || true)\" with prompt \"Lanes installs BlackHole, the microphone your \
         PC's voice comes through.\" with administrator privileges",
        applescript_text(&pkg)
    );
    let out = Command::new("/usr/bin/osascript")
        .args(["-e", &script])
        .output()
        .map_err(|e| format!("can't ask for the password: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(if err.contains("-128") {
            "cancelled".into()
        } else {
            format!("installing failed: {}", err.trim())
        });
    }
    // The device appears once Core Audio is back.
    for _ in 0..50 {
        if installed() {
            lanes_core::logging::info("BlackHole: installed");
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    Err("installed, but macOS doesn't list BlackHole yet; restarting the Mac helps".into())
}

/// `s` inside an AppleScript string literal.
fn applescript_text(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Plays the viewer's microphone into BlackHole.
pub struct BlackHoleMic(AudioOut);

impl BlackHoleMic {
    pub fn open() -> Result<Self> {
        if !installed() {
            anyhow::bail!(
                "the Mac needs BlackHole (a free virtual microphone). Open Lanes on the Mac: Settings → \
                 Microphone from your PC"
            );
        }
        Ok(Self(AudioOut::start_on(Some("BlackHole".into()))))
    }
}

/// Three seconds of a 440 Hz tone into BlackHole, to check it in an app's level meter without
/// the PC. Runs on its own thread.
pub fn test_tone() -> Result<()> {
    let mut sink = BlackHoleMic::open()?;
    std::thread::spawn(move || {
        let mut phase = 0u32;
        for _ in 0..300 {
            let mut piece = Vec::with_capacity(960);
            for _ in 0..480 {
                let v = ((phase as f32 / 48_000.0 * 440.0 * std::f32::consts::TAU).sin() * 9000.0) as i16;
                piece.extend([v, v]);
                phase = phase.wrapping_add(1);
            }
            sink.play(&piece);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    });
    Ok(())
}

impl AudioSink for BlackHoleMic {
    fn play(&mut self, samples: &[i16]) {
        self.0.push(samples);
    }

    fn name(&self) -> String {
        format!("\"{DEVICE}\" on the Mac")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_quoted_for_applescript() {
        assert_eq!(applescript_text(r#"/a "b"\c.pkg"#), r#"/a \"b\"\\c.pkg"#);
    }
}
