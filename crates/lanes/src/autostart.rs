//! Starting Lanes when the user signs in, in the background (Settings, on by default): Windows'
//! per-user Run key, a LaunchAgent on the Mac. Pointed at the Lanes that's running, so a moved or
//! updated copy takes over the next time Lanes starts.

/// The argument a sign-in start passes: no window, only the tray (Windows) or the Dock (Mac).
pub const BACKGROUND: &str = "--background";

/// Makes sign-in start this Lanes (`on`) or nothing. Errors are logged, not shown: it's retried
/// at every start.
pub fn apply(on: bool) {
    if let Err(e) = set(on) {
        lanes_core::logging::warn(format!("start at sign-in: {e}"));
    }
}

#[cfg(windows)]
fn set(on: bool) -> Result<(), String> {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW};
    use windows::core::{HSTRING, w};
    let key = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let name = HSTRING::from(lanes_core::brand::NAME);
    if !on {
        // SAFETY: strings outlive the call.
        let err = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, &name) };
        return if err == ERROR_SUCCESS || err == ERROR_FILE_NOT_FOUND { Ok(()) } else { Err(format!("{err:?}")) };
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let command: Vec<u16> =
        format!("\"{}\" {BACKGROUND}", exe.display()).encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the value is a NUL-terminated UTF-16 string of the given byte length.
    let err = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key,
            &name,
            REG_SZ.0,
            Some(command.as_ptr().cast()),
            (command.len() * 2) as u32,
        )
    };
    if err == ERROR_SUCCESS { Ok(()) } else { Err(format!("{err:?}")) }
}

#[cfg(target_os = "macos")]
fn set(on: bool) -> Result<(), String> {
    let home = std::env::var_os("HOME").ok_or("no home folder")?;
    let plist = std::path::Path::new(&home).join("Library/LaunchAgents/io.github.codingsemen.lanes.plist");
    if !on {
        return match std::fs::remove_file(&plist) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    let app = crate::mac::firewall::app_path().filter(|p| p.extension().is_some_and(|e| e == "app"));
    let Some(app) = app else { return Ok(()) }; // not an app bundle (a development build)
    let text = launch_agent(&app.to_string_lossy());
    if std::fs::read_to_string(&plist).is_ok_and(|t| t == text) {
        return Ok(());
    }
    std::fs::create_dir_all(plist.parent().expect("has a parent")).map_err(|e| e.to_string())?;
    std::fs::write(&plist, text).map_err(|e| e.to_string())
}

/// A LaunchAgent that opens the app in the background at sign-in.
#[cfg(any(test, target_os = "macos"))]
fn launch_agent(app: &str) -> String {
    let esc = app.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>io.github.codingsemen.lanes</string>
  <key>ProgramArguments</key>
  <array>
    <string>/usr/bin/open</string>
    <string>-g</string>
    <string>-a</string>
    <string>{esc}</string>
    <string>--args</string>
    <string>{BACKGROUND}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
</dict>
</plist>
"#
    )
}

#[cfg(not(any(windows, target_os = "macos")))]
fn set(_on: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn launch_agent_opens_the_app_in_the_background() {
        let p = super::launch_agent("/Applications/Lanes & Co.app");
        assert!(p.contains("<string>/Applications/Lanes &amp; Co.app</string>"));
        assert!(p.contains("<string>--background</string>"));
        assert!(p.contains("<key>RunAtLoad</key>\n  <true/>"));
    }
}
