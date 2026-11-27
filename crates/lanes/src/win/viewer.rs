//! Lane windows: one window per lane (borderless fullscreen on its monitor by default), drawing
//! decoded frames and forwarding mouse and keyboard to the other PC.
//!
//! Threads: network/decoder threads write the newest frame into a shared slot and invalidate the
//! window; the UI thread paints it. Session events wake the app (`Wake`), whose `logic()` pumps
//! them on the UI thread, where the windows live.
//!
//! Hotkey: Ctrl+Alt+Shift+Q disconnects. All other keys (Alt+F4, Alt+Tab is OS-reserved) go to the host.

use crate::controller::{ClientSession, SessionUpdate, Viewer, Wake};
use crate::win;
use anyhow::Result;
use lanes_core::brand;
use lanes_core::geometry::{self, Rect};
use lanes_core::logging;
use lanes_core::settings::Settings;
use lanes_engine::client::{self, ClientConfig, Ended};
use lanes_engine::media::{BgraFrame, FrameSink, SessionStats};
use lanes_engine::{InputEvent, MouseButton, Welcome};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLACK_BRUSH, BeginPaint, COLORONCOLOR, DIB_RGB_COLORS, EndPaint, FillRect,
    GetStockObject, HALFTONE, HBRUSH, InvalidateRect, PAINTSTRUCT, SRCCOPY, SetBrushOrgEx, SetStretchBltMode,
    StretchDIBits,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, IDC_ARROW, LoadCursorW,
    RegisterClassExW, SW_SHOW, SetForegroundWindow, ShowWindow, WINDOW_EX_STYLE, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND,
    WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSEXW, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::{HSTRING, w};

const CLASS: windows::core::PCWSTR = w!("LanesLaneWindow");

enum UiEvent {
    Welcome(Welcome),
    Pairing(u32),
    Notice(String),
    Ended(Result<Ended, String>),
}

/// State shared between session threads and the UI thread.
struct Shared {
    wake: Wake,
    frames: Mutex<HashMap<u8, (isize, Option<BgraFrame>)>>,
    events: Mutex<Vec<UiEvent>>,
    stats: Mutex<SessionStats>,
    disconnect: AtomicBool,
    /// Drawing time, summed between log lines: (total µs, frames, last "frame → window" sizes).
    paint: Mutex<(u64, u32, String)>,
}

impl Shared {
    fn push(&self, e: UiEvent) {
        self.events.lock().expect("lock").push(e);
        (self.wake)();
    }
}

struct Sink(Arc<Shared>);

impl FrameSink for Sink {
    fn on_welcome(&self, w: &Welcome) {
        self.0.push(UiEvent::Welcome(w.clone()));
    }
    fn on_frame(&self, desktop: u8, frame: BgraFrame) {
        let mut frames = self.0.frames.lock().expect("lock");
        let slot = frames.entry(desktop).or_insert((0, None));
        slot.1 = Some(frame);
        if slot.0 != 0 {
            // SAFETY: InvalidateRect may be called from any thread; a stale handle just fails.
            let _ = unsafe { InvalidateRect(Some(HWND(slot.0 as *mut _)), None, false) };
        }
    }
    fn on_notice(&self, m: &str) {
        self.0.push(UiEvent::Notice(m.to_string()));
    }
    fn on_pairing(&self, code: u32) {
        self.0.push(UiEvent::Pairing(code));
    }
    fn on_stats(&self, s: &SessionStats) {
        *self.0.stats.lock().expect("lock") = *s;
    }
}

/// Per-window context, owned by the UI thread.
struct LaneWindow {
    desktop: u8,
    shared: Arc<Shared>,
    input: mpsc::UnboundedSender<InputEvent>,
    frame_size: (u32, u32),
}

thread_local! {
    static VIEWERS: RefCell<HashMap<isize, LaneWindow>> = RefCell::new(HashMap::new());
}

pub struct WinViewer;

impl Viewer for WinViewer {
    fn start(
        &self,
        rt: &tokio::runtime::Handle,
        settings: &Settings,
        cfg: ClientConfig,
        wake: Wake,
    ) -> Box<dyn ClientSession> {
        Box::new(LaneSession::start(rt, settings, cfg, wake))
    }
}

pub struct LaneSession {
    shared: Arc<Shared>,
    stop: watch::Sender<bool>,
    input: mpsc::UnboundedSender<InputEvent>,
    windows: Vec<HWND>,
    settings: Settings,
    paint_logged: Instant,
}

impl LaneSession {
    fn start(rt: &tokio::runtime::Handle, settings: &Settings, cfg: ClientConfig, wake: Wake) -> Self {
        register_class();
        let shared = Arc::new(Shared {
            wake,
            frames: Mutex::default(),
            events: Mutex::default(),
            stats: Mutex::default(),
            disconnect: AtomicBool::new(false),
            paint: Mutex::default(),
        });
        let (input, input_rx) = mpsc::unbounded_channel();
        let (stop, stop_rx) = watch::channel(false);
        let sink = Arc::new(Sink(shared.clone()));
        let done = shared.clone();
        rt.spawn(async move {
            let r = client::run(cfg, sink, input_rx, stop_rx).await;
            done.push(UiEvent::Ended(r.map_err(|e| format!("{e:#}"))));
        });
        Self { shared, stop, input, windows: Vec::new(), settings: settings.clone(), paint_logged: Instant::now() }
    }
}

impl ClientSession for LaneSession {
    fn stats(&self) -> SessionStats {
        *self.shared.stats.lock().expect("lock")
    }

    fn pump(&mut self) -> Vec<SessionUpdate> {
        let mut out = Vec::new();
        if self.paint_logged.elapsed() >= Duration::from_secs(5) {
            self.paint_logged = Instant::now();
            let (us, n, sizes) = std::mem::take(&mut *self.shared.paint.lock().expect("lock"));
            if n > 0 {
                logging::info(format!(
                    "lane windows: drawing {:.1} ms per frame ({sizes})",
                    us as f64 / n as f64 / 1000.0
                ));
            }
        }
        if self.shared.disconnect.swap(false, Ordering::Relaxed) {
            out.push(SessionUpdate::DisconnectRequested);
        }
        let events = std::mem::take(&mut *self.shared.events.lock().expect("lock"));
        for e in events {
            match e {
                UiEvent::Welcome(w) => {
                    self.open_windows(&w);
                    out.push(SessionUpdate::Connected { host: w.host_name.clone(), lanes: w.desktops.len() });
                }
                UiEvent::Pairing(code) => out.push(SessionUpdate::Pairing { code }),
                UiEvent::Notice(m) => out.push(SessionUpdate::Notice(m)),
                UiEvent::Ended(r) => {
                    self.close_windows();
                    out.push(SessionUpdate::Ended(match r {
                        Ok(Ended::Local) => "disconnected".into(),
                        Ok(Ended::Remote(why)) => format!("The other PC ended the session: {why}"),
                        Err(e) => e,
                    }));
                }
            }
        }
        out
    }

    /// Ends the session and closes its windows.
    fn stop(&mut self) {
        let _ = self.stop.send(true);
        self.close_windows();
    }
}

impl LaneSession {
    fn open_windows(&mut self, w: &Welcome) {
        let mut monitors = win::monitors();
        geometry::sort_left_to_right(&mut monitors);
        for (i, d) in w.desktops.iter().enumerate() {
            let idx = (d.desktop as usize).saturating_sub(1);
            let wanted = self.settings.desktops.get(idx).and_then(|p| p.monitor);
            let name = self
                .settings
                .desktops
                .get(idx)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| format!("Desktop {}", d.desktop));
            let Some(mon) = geometry::target_monitor(&monitors, idx, wanted) else { continue };
            let title = format!("{name} · {} · {}", w.host_name, brand::NAME);
            match create_window(&title, mon.rect, self.settings.client.fullscreen) {
                Ok(hwnd) => {
                    self.shared.frames.lock().expect("lock").entry(d.desktop).or_insert((0, None)).0 = hwnd.0 as isize;
                    VIEWERS.with(|v| {
                        v.borrow_mut().insert(
                            hwnd.0 as isize,
                            LaneWindow {
                                desktop: d.desktop,
                                shared: self.shared.clone(),
                                input: self.input.clone(),
                                frame_size: (d.width, d.height),
                            },
                        )
                    });
                    // SAFETY: freshly created window on this thread.
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_SHOW);
                        if i == 0 {
                            let _ = SetForegroundWindow(hwnd);
                            let _ = SetFocus(Some(hwnd));
                        }
                    }
                    self.windows.push(hwnd);
                }
                Err(e) => logging::error(format!("desktop {}: cannot open window: {e:#}", d.desktop)),
            }
        }
    }

    fn close_windows(&mut self) {
        for hwnd in self.windows.drain(..) {
            VIEWERS.with(|v| v.borrow_mut().remove(&(hwnd.0 as isize)));
            // SAFETY: window owned by this thread.
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        for slot in self.shared.frames.lock().expect("lock").values_mut() {
            slot.0 = 0;
        }
    }
}

impl Drop for LaneSession {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        self.close_windows();
    }
}

fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: class struct is fully initialized; the window procedure is 'static.
        unsafe {
            let instance = GetModuleHandleW(None).unwrap_or_default();
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&class);
        }
    });
}

fn create_window(title: &str, monitor: Rect, fullscreen: bool) -> Result<HWND> {
    let (style, r) = if fullscreen {
        (WS_POPUP | WS_VISIBLE, monitor)
    } else {
        let (w, h) = (monitor.width() * 3 / 4, monitor.height() * 3 / 4);
        (
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            Rect::new(monitor.left + (monitor.width() - w) / 2, monitor.top + (monitor.height() - h) / 2, w, h),
        )
    };
    // SAFETY: class registered above; strings outlive the call.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW | WINDOW_EX_STYLE(0),
            CLASS,
            &HSTRING::from(title),
            style,
            r.left,
            r.top,
            r.width(),
            r.height(),
            None,
            None,
            GetModuleHandleW(None).ok().map(|h| h.into()),
            None,
        )?
    };
    Ok(hwnd)
}

fn client_rect(hwnd: HWND) -> Rect {
    let mut r = RECT::default();
    // SAFETY: valid out pointer.
    let _ = unsafe { GetClientRect(hwnd, &mut r) };
    Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

fn key_down(vk: u16) -> bool {
    // SAFETY: plain Win32 call.
    unsafe { GetKeyState(vk as i32) < 0 }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // try_borrow: Win32 calls inside `handle` (SetCapture, ReleaseCapture) send messages
    // synchronously, re-entering this procedure; those nested messages get default handling.
    let handled = VIEWERS.with(|v| {
        let mut v = v.try_borrow_mut().ok()?;
        let viewer = v.get_mut(&(hwnd.0 as isize))?;
        handle(viewer, hwnd, msg, wparam, lparam)
    });
    // SAFETY: default processing for everything we did not handle.
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}

fn handle(v: &mut LaneWindow, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let send = |e: InputEvent| {
        let _ = v.input.send(e);
    };
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    let video = || geometry::fit(v.frame_size.0, v.frame_size.1, client_rect(hwnd));
    let move_to = |x: i32, y: i32| {
        let (nx, ny) = geometry::normalize_point(x, y, video());
        InputEvent::MouseMove { desktop: v.desktop, x: nx, y: ny }
    };
    let button = |b: MouseButton, down: bool| {
        // SAFETY: capture belongs to this thread's window.
        unsafe {
            if down {
                SetCapture(hwnd);
            } else {
                let _ = ReleaseCapture();
            }
        }
        send(move_to(x, y));
        send(InputEvent::MouseButton { button: b, down });
        Some(LRESULT(0))
    };
    match msg {
        WM_PAINT => {
            paint(v, hwnd);
            Some(LRESULT(0))
        }
        WM_ERASEBKGND => Some(LRESULT(1)),
        WM_MOUSEMOVE => {
            send(move_to(x, y));
            Some(LRESULT(0))
        }
        WM_LBUTTONDOWN => button(MouseButton::Left, true),
        WM_LBUTTONUP => button(MouseButton::Left, false),
        WM_RBUTTONDOWN => button(MouseButton::Right, true),
        WM_RBUTTONUP => button(MouseButton::Right, false),
        WM_MBUTTONDOWN => button(MouseButton::Middle, true),
        WM_MBUTTONUP => button(MouseButton::Middle, false),
        WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let b = if (wparam.0 >> 16) & 0xFFFF == 1 { MouseButton::X1 } else { MouseButton::X2 };
            button(b, msg == WM_XBUTTONDOWN);
            Some(LRESULT(1))
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            send(InputEvent::Wheel { delta: ((wparam.0 >> 16) & 0xFFFF) as i16, horizontal: msg == WM_MOUSEHWHEEL });
            Some(LRESULT(0))
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            if down && wparam.0 == 'Q' as usize && key_down(VK_CONTROL.0) && key_down(VK_MENU.0) && key_down(VK_SHIFT.0)
            {
                v.shared.disconnect.store(true, Ordering::Relaxed);
                (v.shared.wake)();
                return Some(LRESULT(0));
            }
            let scancode = ((lparam.0 >> 16) & 0xFF) as u16;
            let extended = (lparam.0 >> 24) & 1 == 1;
            send(InputEvent::Key { scancode, extended, down });
            Some(LRESULT(0)) // never let Windows act on keys locally (Alt menu, Alt+F4)
        }
        WM_SYSCHAR => Some(LRESULT(0)),
        WM_KILLFOCUS => {
            send(InputEvent::ReleaseAll);
            None
        }
        WM_CLOSE => {
            v.shared.disconnect.store(true, Ordering::Relaxed);
            (v.shared.wake)();
            Some(LRESULT(0))
        }
        WM_DESTROY => None,
        _ => None,
    }
}

fn paint(v: &mut LaneWindow, hwnd: HWND) {
    let started = Instant::now();
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: BeginPaint/EndPaint are paired; the frame buffer stays locked while drawing.
    unsafe {
        let hdc = BeginPaint(hwnd, &mut ps);
        let area = client_rect(hwnd);
        let frames = v.shared.frames.lock().expect("lock");
        let black = HBRUSH(GetStockObject(BLACK_BRUSH).0);
        match frames.get(&v.desktop).and_then(|s| s.1.as_ref()) {
            Some(f) => {
                v.frame_size = (f.width, f.height);
                let dst = geometry::fit(f.width, f.height, area);
                for bar in bars(area, dst) {
                    FillRect(hdc, &RECT { left: bar.left, top: bar.top, right: bar.right, bottom: bar.bottom }, black);
                }
                let scaled = (dst.width(), dst.height()) != (f.width as i32, f.height as i32);
                SetStretchBltMode(hdc, if scaled { HALFTONE } else { COLORONCOLOR });
                let _ = SetBrushOrgEx(hdc, 0, 0, None);
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: f.width as i32,
                        biHeight: -(f.height as i32), // top-down
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                StretchDIBits(
                    hdc,
                    dst.left,
                    dst.top,
                    dst.width(),
                    dst.height(),
                    0,
                    0,
                    f.width as i32,
                    f.height as i32,
                    Some(f.data.as_ptr() as *const _),
                    &info,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
            }
            None => {
                FillRect(hdc, &RECT { left: area.left, top: area.top, right: area.right, bottom: area.bottom }, black);
            }
        }
        let sizes = frames
            .get(&v.desktop)
            .and_then(|s| s.1.as_ref())
            .map(|f| format!("{}x{} → {}x{}", f.width, f.height, area.width(), area.height()));
        drop(frames);
        let _ = EndPaint(hwnd, &ps);
        if let Some(sizes) = sizes {
            let mut p = v.shared.paint.lock().expect("lock");
            p.0 += started.elapsed().as_micros() as u64;
            p.1 += 1;
            p.2 = sizes;
        }
    }
}

/// Areas of `area` not covered by `video` (letterbox bars).
fn bars(area: Rect, video: Rect) -> Vec<Rect> {
    [
        Rect { left: area.left, top: area.top, right: area.right, bottom: video.top },
        Rect { left: area.left, top: video.bottom, right: area.right, bottom: area.bottom },
        Rect { left: area.left, top: video.top, right: video.left, bottom: video.bottom },
        Rect { left: video.right, top: video.top, right: area.right, bottom: video.bottom },
    ]
    .into_iter()
    .filter(|r| r.width() > 0 && r.height() > 0)
    .collect()
}
