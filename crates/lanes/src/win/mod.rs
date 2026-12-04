//! Windows-only pieces: screen capture, input injection, lane windows, tray, small Win32 helpers.

pub mod camera;
pub mod capture;
pub mod decode;
pub mod draw;
pub mod encode;
pub mod input;
pub mod keyhook;
pub mod render;
pub mod tray;
pub mod viewer;

use lanes_core::geometry::{Monitor, Rect};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SW_RESTORE, SetForegroundWindow, ShowWindow};
use windows::core::{BOOL, HSTRING};

/// Lets `println!` reach the terminal that started this GUI-subsystem exe.
pub fn attach_parent_console() {
    // SAFETY: plain Win32 call without pointers.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// Physical pixel coordinates everywhere (capture, input, window placement).
pub fn set_dpi_aware() {
    // SAFETY: plain Win32 call; fails harmlessly if already set.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Brings an already running instance's window to the front (it may be hidden in the tray).
pub fn focus_existing_window(title: &str) {
    // SAFETY: plain Win32 calls; a missing window is fine.
    unsafe {
        if let Ok(hwnd) = FindWindowW(None, &HSTRING::from(title)) {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

/// Named mutex guarding against a second tray instance.
pub struct SingleInstance(HANDLE);

impl SingleInstance {
    /// None: Lanes already runs.
    pub fn acquire(name: &str) -> Option<Self> {
        let name = HSTRING::from(name);
        // SAFETY: name outlives the call; the handle is closed in Drop or right below.
        unsafe {
            let handle = CreateMutexW(None, true, &name).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self(handle))
        }
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Local monitors (unsorted).
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn collect(hmon: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the &mut Vec passed below and lives for the whole enumeration.
        let out = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: info is a correctly sized MONITORINFO.
        if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
            let r = info.rcMonitor;
            out.push(Monitor {
                rect: Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
                primary: info.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
            });
        }
        true.into()
    }
    let mut out: Vec<Monitor> = Vec::new();
    // SAFETY: callback only dereferences `out`, which outlives the call.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut out as *mut _ as isize)) };
    out
}
