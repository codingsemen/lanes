//! Lane windows: one window per lane (borderless fullscreen on its monitor by default), drawing
//! decoded frames and forwarding mouse and keyboard to the other PC.
//!
//! Threads: network/decoder threads write the newest frame into a shared slot and invalidate the
//! window; the UI thread paints it. Session events wake the app (`Wake`), whose `logic()` pumps
//! them on the UI thread, where the windows live.
//!
//! Hotkey: Ctrl+Alt+Shift+Q disconnects. All other keys (Alt+F4, Alt+Tab is OS-reserved) go to the host.
//!
//! Overlay: a small button in each lane window (drag it anywhere; it lights up under the mouse).
//! Clicking it opens a menu: lanes, resolution and frame rate for this PC, the other PC's
//! pointer, stats, disconnect. Choices go to the controller, which saves them and reconnects.

use crate::controller::{ClientSession, OverlayChoice, SessionUpdate, Viewer, Wake};
use crate::win;
use anyhow::Result;
use lanes_core::brand;
use lanes_core::geometry::{self, Rect};
use lanes_core::logging;
use lanes_core::settings::{FRAME_RATES, RESOLUTIONS, Settings};
use lanes_engine::client::{self, ClientConfig, Ended};
use lanes_engine::media::{BgraFrame, FrameSink, SessionStats};
use lanes_engine::{InputEvent, MouseButton, Welcome};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLACK_BRUSH, BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    COLORONCOLOR, ClientToScreen, CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DIB_RGB_COLORS,
    DeleteObject, EndPaint, ExcludeClipRect, FW_SEMIBOLD, FillRect, GetStockObject, HALFTONE, HBRUSH, HDC, HGDIOBJ,
    InvalidateRect, LineTo, MoveToEx, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, RoundRect, SRCCOPY, SelectClipRgn,
    SelectObject, SetBkMode, SetBrushOrgEx, SetStretchBltMode, SetTextColor, StretchDIBits, TRANSPARENT, TextOutW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL,
    VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, HMENU, MENU_ITEM_FLAGS, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, PostMessageW, TPM_NONOTIFY, TPM_RETURNCMD, TrackPopupMenu, WM_APP,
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
/// Posted to a lane window to open the overlay menu (outside the window procedure's borrow,
/// so the other windows keep painting while the menu is open).
const WM_LANES_MENU: u32 = WM_APP + 1;
/// winuser.h (not in the windows crate's features we use).
const WM_MOUSELEAVE: u32 = 0x02A3;
/// The overlay button's size and its distance from the window's corner, in pixels.
const BUTTON: i32 = 36;
const BUTTON_MARGIN: i32 = 16;

/// What the overlay menu shows as chosen (fixed for a session: a change reconnects).
struct MenuState {
    lanes: u8,
    max_height: u32,
    fps: Option<u32>,
    show_cursor: bool,
    /// Viewing a PC from the list (choices are saved for it); `false` for a typed address.
    known_host: bool,
}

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
    menu: MenuState,
    host_name: Mutex<String>,
    /// Choices made in the overlay menu, for the controller.
    choices: Mutex<Vec<OverlayChoice>>,
    show_stats: AtomicBool,
}

impl Shared {
    /// Repaints every lane window (stats changed, stats shown or hidden).
    fn invalidate_all(&self) {
        for slot in self.frames.lock().expect("lock").values() {
            if slot.0 != 0 {
                // SAFETY: may be called from any thread; a stale handle just fails.
                let _ = unsafe { InvalidateRect(Some(HWND(slot.0 as *mut _)), None, false) };
            }
        }
    }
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
        *self.0.host_name.lock().expect("lock") = w.host_name.clone();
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
        if self.0.show_stats.load(Ordering::Relaxed) {
            self.0.invalidate_all();
        }
    }
}

/// Dragging the overlay button.
struct Drag {
    /// Where it was grabbed, relative to its corner.
    grab: (i32, i32),
    /// Where the press started.
    start: (i32, i32),
    /// A press without moving opens the menu.
    moved: bool,
}

/// Per-window context, owned by the UI thread.
struct LaneWindow {
    desktop: u8,
    shared: Arc<Shared>,
    input: mpsc::UnboundedSender<InputEvent>,
    frame_size: (u32, u32),
    /// The overlay button, in client coordinates.
    button: Rect,
    hover: bool,
    drag: Option<Drag>,
    /// Asked Windows for WM_MOUSELEAVE.
    tracking: bool,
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
        let host = cfg.expected_host.map(|fp| lanes_engine::trust::hex(&fp));
        let prefs = host.as_deref().map(|h| settings.host_prefs(h)).unwrap_or_default();
        let menu = MenuState {
            lanes: settings.lanes_for(host.as_deref()),
            max_height: prefs.max_height,
            fps: prefs.fps,
            show_cursor: settings.client.show_host_cursor,
            known_host: host.is_some(),
        };
        let shared = Arc::new(Shared {
            wake,
            frames: Mutex::default(),
            events: Mutex::default(),
            stats: Mutex::default(),
            disconnect: AtomicBool::new(false),
            paint: Mutex::default(),
            menu,
            host_name: Mutex::default(),
            choices: Mutex::default(),
            show_stats: AtomicBool::new(false),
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
        out.extend(
            std::mem::take(&mut *self.shared.choices.lock().expect("lock")).into_iter().map(SessionUpdate::Overlay),
        );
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
                                button: Rect::new(BUTTON_MARGIN, BUTTON_MARGIN, BUTTON, BUTTON),
                                hover: false,
                                drag: None,
                                tracking: false,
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
    if msg == WM_LANES_MENU {
        overlay_menu(hwnd);
        return LRESULT(0);
    }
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
            if let Some(Drag { grab, start, moved }) = &mut v.drag {
                // Dragging the overlay button: keep it inside the window.
                let area = client_rect(hwnd);
                let nx = (x - grab.0).clamp(0, (area.width() - BUTTON).max(0));
                let ny = (y - grab.1).clamp(0, (area.height() - BUTTON).max(0));
                *moved |= (x - start.0).abs() + (y - start.1).abs() > 3;
                let old = v.button;
                v.button = Rect::new(nx, ny, BUTTON, BUTTON);
                invalidate(hwnd, old);
                invalidate(hwnd, v.button);
                return Some(LRESULT(0));
            }
            if !v.tracking {
                let mut t = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: valid struct for this thread's window.
                v.tracking = unsafe { TrackMouseEvent(&mut t) }.is_ok();
            }
            let over = contains(v.button, x, y);
            if over != v.hover {
                v.hover = over;
                invalidate(hwnd, v.button);
            }
            if !over {
                send(move_to(x, y));
            }
            Some(LRESULT(0))
        }
        WM_MOUSELEAVE => {
            v.tracking = false;
            if v.hover {
                v.hover = false;
                invalidate(hwnd, v.button);
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONDOWN if contains(v.button, x, y) => {
            // SAFETY: capture belongs to this thread's window.
            unsafe { SetCapture(hwnd) };
            v.drag = Some(Drag { grab: (x - v.button.left, y - v.button.top), start: (x, y), moved: false });
            Some(LRESULT(0))
        }
        WM_LBUTTONUP if v.drag.is_some() => {
            let moved = v.drag.take().expect("checked").moved;
            // SAFETY: plain Win32 calls on this thread's window.
            unsafe {
                let _ = ReleaseCapture();
                if !moved {
                    let _ = PostMessageW(Some(hwnd), WM_LANES_MENU, WPARAM(0), LPARAM(0));
                }
            }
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
        // The overlay is drawn last; keep the picture out of its area so it doesn't flicker.
        let stats = v.shared.show_stats.load(Ordering::Relaxed).then(|| stats_box(&v.shared, v.button, area));
        let b = v.button;
        ExcludeClipRect(hdc, b.left, b.top, b.right, b.bottom);
        if let Some((r, _)) = &stats {
            ExcludeClipRect(hdc, r.left, r.top, r.right, r.bottom);
        }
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
        SelectClipRgn(hdc, None);
        draw_button(hdc, v.button, v.hover || v.drag.is_some());
        if let Some((r, text)) = stats {
            draw_stats(hdc, r, &text);
        }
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

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn invalidate(hwnd: HWND, r: Rect) {
    let rect = RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
    // SAFETY: this thread's window; the rect outlives the call.
    let _ = unsafe { InvalidateRect(Some(hwnd), Some(&rect), false) };
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

/// The overlay button: dark and quiet, lit (accent border, cyan glyph) under the mouse.
///
/// # Safety
/// `hdc` must be a valid device context.
unsafe fn draw_button(hdc: HDC, r: Rect, lit: bool) {
    let (fill, border, glyph) = if lit {
        (rgb(0x23, 0x2B, 0x3B), rgb(0x7C, 0x5C, 0xFF), rgb(0x22, 0xD3, 0xEE))
    } else {
        (rgb(0x12, 0x17, 0x22), rgb(0x3A, 0x44, 0x5A), rgb(0x8A, 0x94, 0xA7))
    };
    // SAFETY: objects are selected, used and deleted within this function.
    unsafe {
        let brush = CreateSolidBrush(fill);
        let pen = CreatePen(PS_SOLID, if lit { 2 } else { 1 }, border);
        let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
        let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, 12, 12);
        // Three slanted lanes, like the logo.
        let lane = CreatePen(PS_SOLID, 2, glyph);
        SelectObject(hdc, HGDIOBJ(lane.0));
        for i in 0..3 {
            let x = r.left + 10 + i * 6;
            let _ = MoveToEx(hdc, x, r.bottom - 10, None);
            let _ = LineTo(hdc, x + 4, r.top + 10);
        }
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
        let _ = DeleteObject(HGDIOBJ(lane.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

/// Where the stats line goes (next to the button, inside the window) and what it says.
fn stats_box(shared: &Shared, button: Rect, area: Rect) -> (Rect, String) {
    let s = *shared.stats.lock().expect("lock");
    let mut text = format!("{:.0} fps · {:.1} ms · decode {:.1} ms", s.fps, s.rtt_ms, s.decode_ms);
    if s.encode_ms > 0.0 {
        text += &format!(" · encode {:.1} ms", s.encode_ms);
    }
    text += &format!(" · {:.1} Mbit/s", s.kbps / 1000.0);
    let width = text.chars().count() as i32 * 7 + 24;
    let mut left = button.right + 8;
    if left + width > area.right {
        left = (button.left - 8 - width).max(0);
    }
    (Rect::new(left, button.top + 4, width, BUTTON - 8), text)
}

/// # Safety
/// `hdc` must be a valid device context.
unsafe fn draw_stats(hdc: HDC, r: Rect, text: &str) {
    // SAFETY: objects are selected, used and deleted within this function.
    unsafe {
        let brush = CreateSolidBrush(rgb(0x12, 0x17, 0x22));
        let pen = CreatePen(PS_SOLID, 1, rgb(0x27, 0x30, 0x43));
        let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
        let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, 10, 10);
        let font = CreateFontW(
            -13,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        );
        let old_font = SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, rgb(0xE8, 0xEC, 0xF3));
        let wide: Vec<u16> = text.encode_utf16().collect();
        let _ = TextOutW(hdc, r.left + 12, r.top + (r.height() - 16) / 2, &wide);
        SelectObject(hdc, old_font);
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

/// The overlay menu, under the button. Runs its own message loop until a choice is made.
fn overlay_menu(hwnd: HWND) {
    let Some((shared, button)) =
        VIEWERS.with(|v| v.borrow().get(&(hwnd.0 as isize)).map(|w| (w.shared.clone(), w.button)))
    else {
        return;
    };
    const ID_LANES: usize = 100;
    const ID_RESOLUTION: usize = 200;
    const ID_FPS: usize = 300;
    const ID_CURSOR: usize = 400;
    const ID_STATS: usize = 401;
    const ID_DISCONNECT: usize = 402;
    let m = &shared.menu;
    let stats = *shared.stats.lock().expect("lock");
    let host = shared.host_name.lock().expect("lock").clone();
    let showing_stats = shared.show_stats.load(Ordering::Relaxed);
    let check = |on: bool| if on { MF_CHECKED } else { MENU_ITEM_FLAGS(0) };
    // Saved per PC: only for PCs from the list (not for a typed address).
    let per_pc = if m.known_host { MF_STRING } else { MF_GRAYED };
    // SAFETY: menus are created, shown and destroyed here, on this window's thread.
    let cmd = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let item = |menu: HMENU, flags: MENU_ITEM_FLAGS, id: usize, text: &str| {
            let _ = AppendMenuW(menu, flags, id, &HSTRING::from(text));
        };
        item(menu, MF_GRAYED, 0, &format!("{host} · {:.0} fps · {:.1} ms", stats.fps, stats.rtt_ms));
        item(menu, MF_SEPARATOR, 0, "");
        if let Ok(sub) = CreatePopupMenu() {
            for n in 1..=3u8 {
                let label = format!("{n} lane{}", if n == 1 { "" } else { "s" });
                item(sub, MF_STRING | check(n == m.lanes), ID_LANES + n as usize, &label);
            }
            item(menu, MF_POPUP | per_pc, sub.0 as usize, &format!("Lanes: {}", m.lanes));
        }
        if let Ok(sub) = CreatePopupMenu() {
            for (i, &h) in RESOLUTIONS.iter().enumerate() {
                item(sub, MF_STRING | check(h == m.max_height), ID_RESOLUTION + i, &resolution_label(h));
            }
            item(menu, MF_POPUP | per_pc, sub.0 as usize, &format!("Resolution: {}", resolution_label(m.max_height)));
        }
        if let Ok(sub) = CreatePopupMenu() {
            item(sub, MF_STRING | check(m.fps.is_none()), ID_FPS, &fps_label(None));
            for (i, &f) in FRAME_RATES.iter().enumerate() {
                item(sub, MF_STRING | check(m.fps == Some(f)), ID_FPS + 1 + i, &fps_label(Some(f)));
            }
            item(menu, MF_POPUP | per_pc, sub.0 as usize, &format!("Frame rate: {}", fps_label(m.fps)));
        }
        item(menu, MF_SEPARATOR, 0, "");
        item(menu, MF_STRING | check(m.show_cursor), ID_CURSOR, "Show the other PC's pointer");
        item(menu, MF_STRING | check(showing_stats), ID_STATS, "Show stats");
        item(menu, MF_SEPARATOR, 0, "");
        item(menu, MF_STRING, ID_DISCONNECT, "Disconnect\tCtrl+Alt+Shift+Q");
        let mut pt = POINT { x: button.left, y: button.bottom + 4 };
        let _ = ClientToScreen(hwnd, &mut pt);
        let _ = SetForegroundWindow(hwnd); // so the menu closes when clicking elsewhere
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, None, hwnd, None).0 as usize;
        let _ = DestroyMenu(menu);
        cmd
    };
    let choice = match cmd {
        0 => return,
        ID_DISCONNECT => {
            shared.disconnect.store(true, Ordering::Relaxed);
            (shared.wake)();
            return;
        }
        ID_STATS => {
            shared.show_stats.store(!showing_stats, Ordering::Relaxed);
            shared.invalidate_all();
            return;
        }
        ID_CURSOR => OverlayChoice::ShowHostCursor(!m.show_cursor),
        c if (ID_LANES + 1..=ID_LANES + 3).contains(&c) => OverlayChoice::Lanes((c - ID_LANES) as u8),
        c if (ID_RESOLUTION..ID_RESOLUTION + RESOLUTIONS.len()).contains(&c) => {
            OverlayChoice::MaxHeight(RESOLUTIONS[c - ID_RESOLUTION])
        }
        ID_FPS => OverlayChoice::Fps(None),
        c if (ID_FPS + 1..=ID_FPS + FRAME_RATES.len()).contains(&c) => {
            OverlayChoice::Fps(Some(FRAME_RATES[c - ID_FPS - 1]))
        }
        _ => return,
    };
    shared.choices.lock().expect("lock").push(choice);
    (shared.wake)();
}

fn resolution_label(height: u32) -> String {
    if height == 0 { "Full size".into() } else { format!("{height}p") }
}

fn fps_label(fps: Option<u32>) -> String {
    fps.map_or("Auto".into(), |f| format!("{f} fps"))
}
