//! The macOS application firewall (System Settings → Network → Firewall). When it's on, an app
//! that isn't signed by an Apple developer account only receives connections after it's added
//! with "Allow incoming connections". Otherwise this Mac can talk to your PCs but they can't reach
//! it: they see it, but connecting fails and the Mac sees no one.

use std::path::PathBuf;
use std::process::Command;

const TOOL: &str = "/usr/libexec/ApplicationFirewall/socketfilterfw";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub enabled: bool,
    /// "Block all incoming connections" is on: nothing but basic services gets through.
    pub block_all: bool,
    /// Lanes is in the list with "Allow incoming connections".
    pub lanes_allowed: bool,
}

impl Status {
    pub fn blocks_lanes(&self) -> bool {
        self.enabled && (self.block_all || !self.lanes_allowed)
    }
}

fn query(args: &[&str]) -> String {
    Command::new(TOOL)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase())
        .unwrap_or_default()
}

/// The app bundle (or the bare binary when not run from one).
pub fn app_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")).map(PathBuf::from).unwrap_or(exe))
}

pub fn status() -> Status {
    let global = query(&["--getglobalstate"]);
    let enabled = global.contains("enabled") || global.contains("state = 1") || global.contains("state = 2");
    let block_all = query(&["--getblockall"]).contains("enabled") || global.contains("state = 2");
    let app = app_path().map(|p| query(&["--getappblocked", &p.to_string_lossy()])).unwrap_or_default();
    // "The application ... is permitted" / "... is blocked" / "... is not part of the firewall".
    let lanes_allowed = app.contains("permitted") || app.contains("allow");
    Status { enabled, block_all, lanes_allowed }
}

/// Adds Lanes to the firewall with "Allow incoming connections". macOS asks for an administrator
/// password. Returns an error text for the user if it didn't work (e.g. managed by IT).
pub fn allow_lanes() -> Result<(), String> {
    let app = app_path().ok_or("can't find Lanes on disk")?;
    let app = app.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(
        "do shell script \"{TOOL} --add \\\"{app}\\\" && {TOOL} --unblockapp \\\"{app}\\\"\" with administrator privileges"
    );
    let out = Command::new("/usr/bin/osascript").arg("-e").arg(script).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.contains("-128") { "cancelled".into() } else { err })
    }
}
