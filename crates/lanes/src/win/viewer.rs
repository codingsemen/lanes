//! Lane windows: one window per lane (borderless fullscreen on its monitor by default), drawing
//! decoded frames and forwarding mouse and keyboard to the other PC.
//!
//! Threads: network/decoder threads write the newest frame into a shared slot and invalidate the
//! window; the UI thread paints it. Session events wake the app (`Wake`), whose `logic()` pumps
//! them on the UI thread, where the windows live.
//!
//! Hotkeys: Ctrl+Alt+Shift+Q disconnects, Ctrl+Alt+Shift+F switches full screen. All other keys
//! (Alt+F4, Alt+Tab is OS-reserved) go to the host.
//!
//! Overlay: a small button in each lane window (drag it anywhere; it lights up under the mouse).
//! Clicking it opens a menu: lanes, resolution and frame rate for this PC, the other PC's
//! pointer, stats, disconnect. Choices go to the controller, which saves them and reconnects.

use super::{decode, draw, render};
use crate::controller::{ClientSession, OverlayChoice, SessionUpdate, Viewer, Wake};
use crate::win;
use anyhow::Result;
use lanes_core::brand;
use lanes_core::geometry::{self, Rect};
use lanes_core::logging;
use lanes_core::settings::{
    CodecPref, DecoderPref, EncoderPref, FRAME_RATES, Pacing, RESOLUTIONS, Settings, VIRTUAL_SIZES, VirtualScreens,
};
use lanes_engine::client::{self, ClientConfig, Ended};
use lanes_engine::codec::{DecoderFactory, VideoDecoder, software_decoder};
use lanes_engine::media::{BgraFrame, FrameSink, SessionStats};
use lanes_engine::{InputEvent, MouseButton, Welcome};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLACK_BRUSH, BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    COLORONCOLOR, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteObject, EndPaint,
    ExcludeClipRect, FW_SEMIBOLD, FillRect, GetStockObject, GetTextExtentPoint32W, HALFTONE, HBRUSH, HDC, HGDIOBJ,
    InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, SelectClipRgn, SelectObject, SetBkMode, SetBrushOrgEx,
    SetStretchBltMode, SetTextColor, StretchDIBits, TRANSPARENT, TextOutW, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL,
    VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Input::{GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTHEADER, RID_INPUT, RIM_TYPEKEYBOARD};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_STYLE, GetClientRect,
    GetWindowPlacement, HWND_TOP, IDC_ARROW, KillTimer, LoadCursorW, LoadIconW, RI_KEY_BREAK, RI_KEY_E0, RI_KEY_E1,
    RegisterClassExW, SIZE_MAXIMIZED, SIZE_RESTORED, SW_SHOW, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SWP_FRAMECHANGED,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    SetWindowPlacement, SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WINDOWPLACEMENT, WM_ACTIVATE,
    WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_INPUT, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETFOCUS, WM_SIZE, WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WM_XBUTTONDOWN, WM_XBUTTONUP,
    WNDCLASSEXW, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::{HSTRING, PCWSTR, w};

const CLASS: windows::core::PCWSTR = w!("LanesLaneWindow");
/// winuser.h (not in the windows crate's features we use).
const WM_MOUSELEAVE: u32 = 0x02A3;
/// The overlay button's size and its distance from the window's corner, in pixels.
const BUTTON: i32 = 36;
const BUTTON_MARGIN: i32 = 16;
/// Draws again after a picture was dropped (Windows wasn't ready to show it).
const REDRAW_TIMER: usize = 0x4C52;

/// What the overlay menu shows as chosen (fixed for a session: a change reconnects).
struct MenuState {
    lanes: u8,
    max_height: u32,
    fps: Option<u32>,
    show_cursor: bool,
    sound: bool,
    mic: bool,
    camera: bool,
    virtual_screens: VirtualScreens,
    encoder: EncoderPref,
    codec: CodecPref,
    decoder: DecoderPref,
    pacing: Pacing,
    /// Viewing a PC from the list (choices are saved for it); `false` for a typed address.
    known_host: bool,
    /// The most frames per second that PC sends (higher rates aren't offered).
    top_fps: u32,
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
    /// Each lane's window and newest picture. Held only to swap or clone a picture: never while
    /// drawing, or one window stuck in Present would stall decoding and the other lanes.
    frames: Mutex<Pictures>,
    events: Mutex<Vec<UiEvent>>,
    stats: Mutex<SessionStats>,
    disconnect: AtomicBool,
    /// Drawing time, summed between log lines: (total µs, frames, last "frame → window" sizes).
    paint: Mutex<(u64, u32, String)>,
    menu: MenuState,
    host_name: Mutex<String>,
    /// Choices made in the overlay menu, for the controller.
    choices: Mutex<Vec<OverlayChoice>>,
    /// Lane windows moved, resized, maximized or restored, for the settings.
    placed: Mutex<Vec<(u8, Place)>>,
    show_stats: AtomicBool,
    /// Plays the other PC's sound; opened when the first sound arrives.
    audio: Mutex<Option<crate::sound::out::AudioOut>>,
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
        slot.1 = Some(Arc::new(frame));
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
    fn on_audio(&self, samples: &[i16]) {
        self.0.audio.lock().expect("lock").get_or_insert_with(crate::sound::out::AudioOut::start).push(samples);
    }
    fn on_stats(&self, s: &SessionStats) {
        *self.0.stats.lock().expect("lock") = *s;
        self.0.invalidate_all(); // stats line and panel header (once a second)
    }
}

/// Each lane's window handle and newest picture, by desktop.
type Pictures = HashMap<u8, (isize, Option<Arc<BgraFrame>>)>;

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
    /// The pointer touched the top edge: the stats bar shows until it moves away.
    top_hover: bool,
    drag: Option<Drag>,
    /// Asked Windows for WM_MOUSELEAVE.
    tracking: bool,
    /// The overlay panel is open; the item under the mouse.
    panel: Option<Option<usize>>,
    /// The press that closed or used the panel: its release isn't sent to the other PC.
    swallow_up: bool,
    /// Direct3D presentation; `None`: GDI (no device, or it failed).
    surface: Option<render::Surface>,
    fullscreen: bool,
    /// The monitor the lane is on (for switching full screen).
    monitor: Rect,
    /// Where the window is as a normal window (restored when leaving full screen).
    place: Place,
    present: render::Present,
}

thread_local! {
    static VIEWERS: RefCell<HashMap<isize, LaneWindow>> = RefCell::new(HashMap::new());
    /// Each lane window's place while Lanes runs: a reconnect (e.g. after changing the encoder)
    /// opens the new window exactly where the old one was.
    static PLACES: RefCell<HashMap<u8, Place>> = RefCell::new(HashMap::new());
}

/// Where a lane window is: its normal rectangle (Windows' "restored" position), whether it's
/// maximized, whether it's full screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    normal: Rect,
    maximized: bool,
    fullscreen: bool,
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

    fn can_decode(&self, codec: lanes_engine::Codec) -> bool {
        codec == lanes_engine::Codec::H264 || gpu().filter(|g| g.hardware).is_some_and(|g| decode::available(&g, codec))
    }
}

/// The Direct3D device for lane windows and hardware decoding, made once (`None`: GDI only).
fn gpu() -> Option<Arc<render::Gpu>> {
    static GPU: std::sync::OnceLock<Option<Arc<render::Gpu>>> = std::sync::OnceLock::new();
    GPU.get_or_init(|| match render::Gpu::new() {
        Ok(g) => Some(g),
        Err(e) => {
            logging::warn(format!("Direct3D unavailable, drawing with GDI: {e:#}"));
            None
        }
    })
    .clone()
}

/// What this PC can do for viewing (for Check this PC).
pub fn video_report() -> Vec<String> {
    let Some(g) = gpu() else { return vec!["drawing: GDI (Direct3D unavailable)".into()] };
    let mut out = vec![format!(
        "drawing: Direct3D 11 on {}, tearing {}",
        if g.hardware { "the graphics card" } else { "WARP (software)" },
        if g.tearing() { "allowed (lowest latency pacing)" } else { "not supported" }
    )];
    for codec in [lanes_engine::Codec::H264, lanes_engine::Codec::Hevc] {
        let hw = g.hardware && decode::available(&g, codec);
        out.push(format!(
            "decoder {}: {}",
            codec.name(),
            if hw { "graphics card (Media Foundation)" } else { "software only" }
        ));
    }
    out
}

/// The decoders for a session: the graphics card's (Media Foundation) unless the settings say
/// software or there's no graphics card; openh264 if it can't start.
fn decoder_factory(settings: &Settings) -> Option<DecoderFactory> {
    if settings.client.decoder == DecoderPref::Software {
        return None;
    }
    let gpu = gpu().filter(|g| g.hardware)?;
    Some(Arc::new(move |codec, width, height| match decode::MfDecoder::new(&gpu, codec, width, height) {
        Ok(d) => Ok(Box::new(d) as Box<dyn VideoDecoder>),
        Err(e) => {
            logging::warn(format!("hardware decoder unavailable, using openh264: {e:#}"));
            software_decoder(codec)
        }
    }))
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
    fn start(rt: &tokio::runtime::Handle, settings: &Settings, mut cfg: ClientConfig, wake: Wake) -> Self {
        register_class();
        cfg.decoders = decoder_factory(settings);
        let host = cfg.expected_host.map(|fp| lanes_engine::trust::hex(&fp));
        let prefs = host.as_deref().map(|h| settings.host_prefs(h)).unwrap_or_default();
        let menu = MenuState {
            lanes: settings.lanes_for(host.as_deref()),
            max_height: prefs.max_height,
            fps: prefs.fps,
            show_cursor: settings.client.show_host_cursor,
            sound: settings.client.sound,
            mic: settings.client.mic,
            camera: settings.client.camera,
            virtual_screens: prefs.virtual_screens,
            encoder: prefs.encoder,
            codec: prefs.codec,
            decoder: settings.client.decoder,
            pacing: settings.client.pacing,
            known_host: host.is_some(),
            top_fps: crate::controller::viewed_top_fps(),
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
            placed: Mutex::default(),
            show_stats: AtomicBool::new(false),
            audio: Mutex::default(),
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
        for (lane, p) in std::mem::take(&mut *self.shared.placed.lock().expect("lock")) {
            let r = p.normal;
            out.push(SessionUpdate::WindowPlaced {
                lane,
                rect: [r.left, r.top, r.width(), r.height()],
                maximized: p.maximized,
            });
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
            // Where this lane's window was (this run, else the settings), if that's on the lane's
            // monitor; else maximized there. The monitor decides: choosing another one for the
            // lane (Lanes page, PCs page) moves it.
            let saved = self.settings.lane_windows.get(&d.desktop).map(|r| Place {
                normal: Rect::new(r[0], r[1], r[2], r[3]),
                maximized: self.settings.lane_maximized.contains(&d.desktop),
                fullscreen: self.settings.client.fullscreen,
            });
            let place = PLACES
                .with(|p| p.borrow().get(&d.desktop).copied())
                .or(saved)
                .filter(|p| {
                    let r = p.normal;
                    let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
                    let m = mon.rect;
                    r.width() >= 200
                        && r.height() >= 150
                        && m.left <= cx
                        && cx < m.right
                        && m.top <= cy
                        && cy < m.bottom
                })
                .unwrap_or_else(|| Place {
                    normal: placement(mon.rect, false, None).1,
                    maximized: true,
                    fullscreen: self.settings.client.fullscreen,
                });
            match create_window(&title, mon.rect, place.fullscreen, Some(place.normal)) {
                Ok(hwnd) => {
                    self.shared.frames.lock().expect("lock").entry(d.desktop).or_insert((0, None)).0 = hwnd.0 as isize;
                    super::keyhook::register(hwnd, self.input.clone());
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
                                top_hover: false,
                                drag: None,
                                tracking: false,
                                panel: None,
                                swallow_up: false,
                                surface: gpu().and_then(|g| {
                                    let a = client_rect(hwnd);
                                    render::Surface::new(g, hwnd, a.width() as u32, a.height() as u32)
                                        .map_err(|e| {
                                            logging::warn(format!("lane {}: drawing with GDI: {e:#}", d.desktop))
                                        })
                                        .ok()
                                }),
                                fullscreen: place.fullscreen,
                                monitor: mon.rect,
                                place,
                                present: match self.settings.client.pacing {
                                    Pacing::LowestLatency => render::Present::Immediate,
                                    Pacing::Smooth => render::Present::VSync,
                                },
                            },
                        )
                    });
                    // SAFETY: freshly created window on this thread.
                    unsafe {
                        if place.fullscreen {
                            let _ = ShowWindow(hwnd, SW_SHOW);
                        } else {
                            apply_place(hwnd, place);
                        }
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
        self.shared.audio.lock().expect("lock").take(); // stops the sound with the windows
        for hwnd in self.windows.drain(..) {
            super::keyhook::unregister(hwnd);
            if let Some(v) = VIEWERS.with(|v| v.borrow_mut().remove(&(hwnd.0 as isize))) {
                let place = current_place(&v, hwnd);
                PLACES.with(|p| p.borrow_mut().insert(v.desktop, place));
            }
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
                // The app icon (resource 1, see lanes.rc) for the taskbar and Alt+Tab.
                hIcon: LoadIconW(Some(instance.into()), PCWSTR(std::ptr::without_provenance(1))).unwrap_or_default(),
                hIconSm: LoadIconW(Some(instance.into()), PCWSTR(std::ptr::without_provenance(1))).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&class);
        }
    });
}

/// Window style and rectangle: borderless over the whole monitor, or a normal window where it
/// was last (else covering three quarters of the monitor, centered).
fn placement(monitor: Rect, fullscreen: bool, windowed: Option<Rect>) -> (WINDOW_STYLE, Rect) {
    if fullscreen {
        (WS_POPUP | WS_VISIBLE, monitor)
    } else if let Some(r) = windowed {
        (WS_OVERLAPPEDWINDOW | WS_VISIBLE, r)
    } else {
        let (w, h) = (monitor.width() * 3 / 4, monitor.height() * 3 / 4);
        (
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            Rect::new(monitor.left + (monitor.width() - w) / 2, monitor.top + (monitor.height() - h) / 2, w, h),
        )
    }
}

/// Switches a lane window between full screen and a normal window (Ctrl+Alt+Shift+F, overlay).
fn set_fullscreen(v: &mut LaneWindow, hwnd: HWND, on: bool) {
    if on && !v.fullscreen {
        v.place = current_place(v, hwnd);
    }
    v.fullscreen = on;
    v.place.fullscreen = on;
    let (style, r) = placement(v.monitor, on, Some(v.place.normal));
    // SAFETY: this thread's window; plain style and position changes.
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_STYLE, style.0 as isize);
        if on {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOP),
                r.left,
                r.top,
                r.width(),
                r.height(),
                SWP_FRAMECHANGED | SWP_SHOWWINDOW,
            );
        } else {
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER);
            apply_place(hwnd, v.place);
        }
    }
    PLACES.with(|p| p.borrow_mut().insert(v.desktop, v.place));
    v.button = Rect::new(BUTTON_MARGIN, BUTTON_MARGIN, BUTTON, BUTTON); // keep it inside
    invalidate(hwnd, client_rect(hwnd));
}

/// The window's place now (its normal rectangle stays the last one while full screen).
fn current_place(v: &LaneWindow, hwnd: HWND) -> Place {
    if v.fullscreen {
        return Place { fullscreen: true, ..v.place };
    }
    let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    // SAFETY: valid struct with its length set.
    if unsafe { GetWindowPlacement(hwnd, &mut wp) }.is_err() {
        return v.place;
    }
    let r = wp.rcNormalPosition;
    Place {
        normal: Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
        maximized: wp.showCmd == SW_SHOWMAXIMIZED.0 as u32,
        fullscreen: false,
    }
}

/// Shows a normal (not full-screen) window at `place`, maximized or not.
///
/// # Safety
/// `hwnd` must be this thread's window.
unsafe fn apply_place(hwnd: HWND, place: Place) {
    let r = place.normal;
    let wp = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        showCmd: if place.maximized { SW_SHOWMAXIMIZED.0 as u32 } else { SW_SHOWNORMAL.0 as u32 },
        rcNormalPosition: RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
        ..Default::default()
    };
    // SAFETY: valid struct; the caller's window.
    let _ = unsafe { SetWindowPlacement(hwnd, &wp) };
}

/// Notes the window's place (this run and, if it changed, the settings).
fn remember_place(v: &mut LaneWindow, hwnd: HWND) {
    let now = current_place(v, hwnd);
    PLACES.with(|p| p.borrow_mut().insert(v.desktop, now));
    if now != v.place {
        v.place = now;
        v.shared.placed.lock().expect("lock").push((v.desktop, now));
        (v.shared.wake)();
    }
}

fn create_window(title: &str, monitor: Rect, fullscreen: bool, windowed: Option<Rect>) -> Result<HWND> {
    let (style, r) = placement(monitor, fullscreen, windowed);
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
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

/// A key from raw input: (scan code, extended, pressed, virtual key). `None` for other devices
/// and Windows' made-up keys (the extra Shift around the arrow keys, Pause's prefix).
fn raw_key(lparam: LPARAM) -> Option<(u16, bool, bool, usize)> {
    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: the buffer is a RAWINPUT of the size given; the handle comes with WM_INPUT.
    let n = unsafe {
        GetRawInputData(
            HRAWINPUT(lparam.0 as *mut _),
            RID_INPUT,
            Some(&mut raw as *mut RAWINPUT as *mut _),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if n == u32::MAX || n == 0 || raw.header.dwType != RIM_TYPEKEYBOARD.0 {
        return None;
    }
    // SAFETY: a keyboard's input fills the keyboard part.
    let k = unsafe { raw.data.keyboard };
    let flags = k.Flags as u32;
    let extended = flags & RI_KEY_E0 != 0;
    if flags & RI_KEY_E1 != 0 || k.MakeCode == 0 || k.MakeCode == 0xFF || k.VKey == 0xFF {
        return None;
    }
    if extended && (k.MakeCode == 0x2A || k.MakeCode == 0x36) {
        return None; // the Shift Windows adds around arrow keys with Num Lock
    }
    Some((k.MakeCode, extended, flags & RI_KEY_BREAK == 0, k.VKey as usize))
}

/// A key press or release in the lane: Lanes' own shortcuts, or off to the other PC.
fn key(v: &mut LaneWindow, hwnd: HWND, scancode: u16, extended: bool, down: bool, vk: usize) {
    if v.panel.is_some() && vk == 0x1B {
        return; // Esc closes the lane's panel (WM_KEYDOWN does it), it isn't for the Mac
    }
    let chord = key_down(VK_CONTROL.0) && key_down(VK_MENU.0) && key_down(VK_SHIFT.0);
    if down && chord && vk == 'F' as usize {
        let on = !v.fullscreen;
        set_fullscreen(v, hwnd, on);
        return;
    }
    if down && chord && vk == 'Q' as usize {
        v.shared.disconnect.store(true, Ordering::Relaxed);
        (v.shared.wake)();
        return;
    }
    if matches!(vk, 0x5B | 0x5C | 0x43 | 0x56) && (down || vk != 0x56) {
        super::keyhook::trace(format!(
            "the lane got {} {}{}",
            match vk {
                0x43 => "C",
                0x56 => "V",
                _ => "Win",
            },
            if down { "down" } else { "up" },
            if down && key_down(VK_CONTROL.0) { " with Ctrl" } else { "" }
        ));
    }
    if !super::keyhook::sent_by_hook(vk, down) {
        super::keyhook::to_lane(&v.input, scancode, extended, vk, down);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // Which lane has the keyboard focus (the Windows key's shortcuts go there); kept here, before
    // anything that might be busy, so no focus change is missed.
    if msg == WM_SETFOCUS {
        super::keyhook::focused(hwnd);
    } else if msg == WM_KILLFOCUS {
        super::keyhook::unfocused(hwnd);
    } else if msg == super::keyhook::TAKE_BACK {
        // Windows' own frame took the keyboard as the Windows key went down: take it back.
        // SAFETY: this window belongs to this thread.
        unsafe {
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
        return LRESULT(0);
    } else if msg == WM_ACTIVATE {
        super::keyhook::trace(format!(
            "lane {:#x} {}",
            hwnd.0 as isize,
            if wparam.0 & 0xFFFF == 0 { "deactivated" } else { "activated" }
        ));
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
        if down {
            // The Mac's modifiers as held here (a Windows shortcut may have swapped them).
            for (scancode, extended, down) in crate::keys::click() {
                send(InputEvent::Key { scancode, extended, down });
            }
        }
        send(InputEvent::MouseButton { button: b, down });
        Some(LRESULT(0))
    };
    match msg {
        WM_PAINT => {
            paint(v, hwnd);
            Some(LRESULT(0))
        }
        WM_ERASEBKGND => Some(LRESULT(1)),
        WM_TIMER if wparam.0 == REDRAW_TIMER => {
            // A picture was dropped because Windows wasn't ready: draw the newest one now.
            // SAFETY: this thread's window and timer.
            unsafe {
                let _ = KillTimer(Some(hwnd), REDRAW_TIMER);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            Some(LRESULT(0))
        }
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
            if let Some(hover) = v.panel {
                let (rect, items) = panel_layout(&v.shared, v.button, client_rect(hwnd), v.fullscreen);
                let now = items.iter().position(|it| contains(it.rect, x, y) && it.action().is_some());
                if now != hover {
                    v.panel = Some(now);
                    invalidate(hwnd, rect);
                }
                if contains(rect, x, y) {
                    return Some(LRESULT(0));
                }
            }
            // The stats bar: shown while the pointer is at the top edge (and a little below).
            let top = if v.top_hover { y < STATS_BAR_LEAVE } else { y <= 1 };
            if top != v.top_hover {
                v.top_hover = top;
                invalidate(hwnd, Rect::new(0, 0, client_rect(hwnd).width(), STATS_BAR_LEAVE));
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
            if v.top_hover {
                v.top_hover = false;
                invalidate(hwnd, Rect::new(0, 0, client_rect(hwnd).width(), STATS_BAR_LEAVE));
            }
            Some(LRESULT(0))
        }
        // Panel open: clicks inside it act, clicks elsewhere only close it.
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN if v.panel.is_some() && !contains(v.button, x, y) => {
            let (rect, items) = panel_layout(&v.shared, v.button, client_rect(hwnd), v.fullscreen);
            if !contains(rect, x, y) {
                v.panel = None;
                invalidate(hwnd, client_rect(hwnd));
            } else if msg == WM_LBUTTONDOWN
                && let Some(action) = panel_hit(&items, x, y)
            {
                panel_click(v, hwnd, action);
            }
            v.swallow_up = true;
            Some(LRESULT(0))
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP if std::mem::take(&mut v.swallow_up) => Some(LRESULT(0)),
        WM_KEYDOWN if v.panel.is_some() && wparam.0 == 0x1B => {
            v.panel = None; // Esc closes the panel
            invalidate(hwnd, client_rect(hwnd));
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
            // SAFETY: capture belongs to this thread's window.
            let _ = unsafe { ReleaseCapture() };
            if !moved {
                v.panel = if v.panel.is_some() { None } else { Some(None) };
            }
            invalidate(hwnd, client_rect(hwnd));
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
        WM_INPUT => {
            if let Some((scancode, extended, down, vk)) = raw_key(lparam) {
                key(v, hwnd, scancode, extended, down, vk);
            }
            None // the default handling cleans up after raw input
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            if !super::keyhook::raw_keys(hwnd) {
                let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
                let scancode = ((lparam.0 >> 16) & 0xFF) as u16;
                let extended = (lparam.0 >> 24) & 1 == 1;
                key(v, hwnd, scancode, extended, down, wparam.0);
            }
            Some(LRESULT(0)) // never let Windows act on keys locally (Alt menu, Alt+F4)
        }
        WM_SYSCHAR => Some(LRESULT(0)),
        WM_KILLFOCUS => {
            send(InputEvent::ReleaseAll);
            crate::keys::reset();
            None
        }
        WM_EXITSIZEMOVE if !v.fullscreen => {
            remember_place(v, hwnd); // moved or resized by hand
            None
        }
        WM_SIZE
            if !v.fullscreen
                && (wparam.0 as u32 == SIZE_MAXIMIZED || wparam.0 as u32 == SIZE_RESTORED)
                && (wparam.0 as u32 == SIZE_MAXIMIZED) != v.place.maximized =>
        {
            remember_place(v, hwnd); // maximized or restored (no move loop for those)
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
    if v.surface.is_some() {
        match paint_d3d(v, hwnd) {
            Ok(()) => return,
            Err(e) => {
                logging::warn(format!("lane {}: Direct3D drawing failed, using GDI: {e:#}", v.desktop));
                v.surface = None;
            }
        }
    }
    let started = Instant::now();
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: BeginPaint/EndPaint are paired; the frame buffer stays locked while drawing.
    unsafe {
        let hdc = BeginPaint(hwnd, &mut ps);
        let area = client_rect(hwnd);
        // The overlay is drawn last; keep the picture out of its area so it doesn't flicker.
        let stats = (v.shared.show_stats.load(Ordering::Relaxed) || v.top_hover)
            .then(|| stats_box(&v.shared, v.desktop, v.frame_size, area));
        let panel = v.panel.map(|hover| (panel_layout(&v.shared, v.button, area, v.fullscreen), hover));
        let b = v.button;
        ExcludeClipRect(hdc, b.left, b.top, b.right, b.bottom);
        if let Some((r, _)) = &stats {
            ExcludeClipRect(hdc, r.left, r.top, r.right, r.bottom);
        }
        if let Some(((r, _), _)) = &panel {
            ExcludeClipRect(hdc, r.left, r.top, r.right, r.bottom);
        }
        let frame = v.shared.frames.lock().expect("lock").get(&v.desktop).and_then(|s| s.1.clone());
        let black = HBRUSH(GetStockObject(BLACK_BRUSH).0);
        match frame.as_deref() {
            Some(f) if f.data.len() >= (f.width * f.height * 4) as usize => {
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
            _ => {
                FillRect(hdc, &RECT { left: area.left, top: area.top, right: area.right, bottom: area.bottom }, black);
            }
        }
        let sizes = frame.as_deref().map(|f| format!("{}x{} → {}x{}", f.width, f.height, area.width(), area.height()));
        SelectClipRgn(hdc, None);
        draw_button(hdc, v.button, v.hover || v.drag.is_some());
        if let Some((r, text)) = stats {
            draw_stats(hdc, r, &text);
        }
        if let Some(((r, items), hover)) = &panel {
            draw_panel(hdc, *r, items, *hover);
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

/// Draws the lane with Direct3D: the picture (scaled by the GPU), then the overlay with GDI on
/// the back buffer, then presents.
fn paint_d3d(v: &mut LaneWindow, hwnd: HWND) -> Result<()> {
    let started = Instant::now();
    let area = client_rect(hwnd);
    let stats = (v.shared.show_stats.load(Ordering::Relaxed) || v.top_hover)
        .then(|| stats_box(&v.shared, v.desktop, v.frame_size, area));
    let panel = v.panel.map(|hover| (panel_layout(&v.shared, v.button, area, v.fullscreen), hover));
    let (button, lit) = (v.button, v.hover || v.drag.is_some());
    let frame = v.shared.frames.lock().expect("lock").get(&v.desktop).and_then(|s| s.1.clone());
    let frame = frame.as_deref();
    // A GPU picture may be padded (e.g. 1088 lines for 1080): the lane's size is the picture.
    if let Some(f) = frame.filter(|f| f.native.is_none()) {
        v.frame_size = (f.width, f.height);
    }
    let source = v.frame_size;
    let dst = geometry::fit(source.0, source.1, area);
    let present = v.present;
    let surface = v.surface.as_mut().expect("checked by the caller");
    let drawn = surface.draw(area, frame, source, dst, present, |hdc| {
        // SAFETY: a valid DC on the back buffer for the duration of the closure.
        unsafe {
            draw_button(hdc, button, lit);
            if let Some((r, text)) = &stats {
                draw_stats(hdc, *r, text);
            }
            if let Some(((r, items), hover)) = &panel {
                draw_panel(hdc, *r, items, *hover);
            }
        }
    })?;
    let sizes = frame.map(|_| format!("{}x{} → {}x{}, Direct3D", source.0, source.1, area.width(), area.height()));
    // SAFETY: this thread's window; the frame was presented (or dropped: drawn again soon).
    unsafe {
        let _ = ValidateRect(Some(hwnd), None);
        if drawn == super::render::Drawn::Skipped {
            SetTimer(Some(hwnd), REDRAW_TIMER, 8, None);
        }
    }
    if let Some(sizes) = sizes {
        let mut p = v.shared.paint.lock().expect("lock");
        p.0 += started.elapsed().as_micros() as u64;
        p.1 += 1;
        p.2 = sizes;
    }
    Ok(())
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

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

/// The overlay button: dark and quiet, lit (orange border) under the mouse; the Lanes mark in it.
///
/// # Safety
/// `hdc` must be a valid device context.
unsafe fn draw_button(hdc: HDC, r: Rect, lit: bool) {
    let (fill, border, glyph) = if lit { (SURFACE_3, ACCENT, TEXT) } else { (SURFACE, BORDER_STRONG, MUTED) };
    // SAFETY: the DC is valid for the duration of the call.
    let Some(c) = (unsafe { draw::Canvas::new(hdc) }) else { return };
    c.rounded(r, 0, fill, Some(border));
    if lit {
        c.rounded(Rect::new(r.left + 1, r.top + 1, r.width() - 2, r.height() - 2), 0, fill, Some(border));
    }
    // Three bars, like the logo (the last one orange).
    let bottom = (r.bottom - 11) as f32;
    for (i, top) in [13, 10, 15].into_iter().enumerate() {
        let x = (r.left + 12 + i as i32 * 6) as f32;
        let color = if i == 2 { ACCENT } else { glyph };
        c.line((x, bottom), (x, (r.top + top) as f32), 3.0, color);
    }
}

/// Where the stats line goes (next to the button, inside the window) and what it says.
/// The stats bar goes away once the pointer is this far below the top edge.
const STATS_BAR_LEAVE: i32 = 56;

/// The stats bar: centred at the top of the lane.
fn stats_box(shared: &Shared, desktop: u8, frame: (u32, u32), area: Rect) -> (Rect, String) {
    let s = *shared.stats.lock().expect("lock");
    let mut text =
        format!("Lane {desktop} · {}×{} · {:.0} fps · round trip {:.1} ms", frame.0, frame.1, s.fps, s.rtt_ms);
    if s.encode_ms > 0.0 {
        text += &format!(" · encode {:.1} ms", s.encode_ms);
    }
    text += &format!(" · decode {:.1} ms · {:.1} Mbit/s", s.decode_ms, s.kbps / 1000.0);
    if s.frames_lost > 0 {
        text += &format!(" · {} lost", s.frames_lost);
    }
    // Room for the text in Consolas 13 px (about 7.2 px a character) and its padding; the bar
    // is drawn as wide as the text measures, centred here.
    let width = (text.chars().count() as i32 * 8 + 40).min(area.width());
    (Rect::new(area.left + (area.width() - width) / 2, area.top + 8, width, 30), text)
}

/// A see-through dark pill with the numbers.
///
/// # Safety
/// `hdc` must be a valid device context.
unsafe fn draw_stats(hdc: HDC, r: Rect, text: &str) {
    // SAFETY: the canvas lives within this call; GDI objects are selected, used and deleted here.
    unsafe {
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
            w!("Consolas"),
        );
        let old_font = SelectObject(hdc, HGDIOBJ(font.0));
        let wide: Vec<u16> = text.encode_utf16().collect();
        // The bar is as wide as the text measures (plus padding), centred where it was placed.
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(hdc, &wide, &mut size);
        let width = size.cx + 32;
        let bar = Rect::new(r.left + (r.width() - width) / 2, r.top, width, r.height());
        if let Some(c) = draw::Canvas::new(hdc) {
            c.rounded_alpha(bar, 0, rgb(0x0E, 0x0F, 0x10), 0xD8, Some(BORDER));
        }
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, TEXT);
        let _ = TextOutW(hdc, bar.left + 16, bar.top + (bar.height() - size.cy.max(16)) / 2, &wide);
        SelectObject(hdc, old_font);
        let _ = DeleteObject(HGDIOBJ(font.0));
    }
}

/// What a click in the overlay panel does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelAction {
    Choice(OverlayChoice),
    Stats,
    Fullscreen,
    Disconnect,
}

enum ItemKind {
    Text {
        text: String,
        color: COLORREF,
        size: i32,
        bold: bool,
    },
    /// Background of a row of pills.
    Group,
    Pill {
        text: String,
        selected: bool,
        action: PanelAction,
    },
    Toggle {
        on: bool,
        action: PanelAction,
    },
    /// A full-width clickable row (Disconnect).
    Row {
        text: String,
        hint: String,
        action: PanelAction,
    },
    Line,
}

struct PanelItem {
    rect: Rect,
    kind: ItemKind,
}

impl PanelItem {
    fn action(&self) -> Option<PanelAction> {
        match &self.kind {
            ItemKind::Pill { action, selected: false, .. } => Some(*action),
            ItemKind::Toggle { action, .. } | ItemKind::Row { action, .. } => Some(*action),
            _ => None,
        }
    }
}

const PANEL_W: i32 = 364;
const PAD: i32 = 14;
const ROW: i32 = 34;

/// The overlay panel under (or above) the button: its rectangle and its items.
fn panel_layout(shared: &Shared, button: Rect, area: Rect, fullscreen: bool) -> (Rect, Vec<PanelItem>) {
    let m = &shared.menu;
    let s = *shared.stats.lock().expect("lock");
    let host = shared.host_name.lock().expect("lock").clone();
    let mut items = Vec::new();
    let (x0, inner) = (PAD, PANEL_W - 2 * PAD);
    let mut y = PAD;
    let text = |t: &str, color: COLORREF, size: i32, bold: bool| ItemKind::Text { text: t.into(), color, size, bold };
    items.push(PanelItem { rect: Rect::new(x0, y, inner, 18), kind: text(&host, TEXT, 15, true) });
    y += 20;
    let mut line = format!("{:.0} fps · {:.1} ms", s.fps, s.rtt_ms);
    if s.encode_ms > 0.0 {
        line += &format!(" · encode {:.1} · decode {:.1} ms", s.encode_ms, s.decode_ms);
    }
    items.push(PanelItem { rect: Rect::new(x0, y, inner, 16), kind: text(&line, MUTED, 13, false) });
    y += 26;

    let mut pills = |y: &mut i32, label: &str, choices: Vec<(String, bool, PanelAction)>| {
        items.push(PanelItem { rect: Rect::new(x0, *y, 110, ROW), kind: text(label, TEXT, 13, false) });
        let widths: Vec<i32> = choices.iter().map(|(t, ..)| (t.chars().count() as i32 * 8 + 14).max(34)).collect();
        let total: i32 = widths.iter().sum::<i32>() + 4;
        let mut x = x0 + inner - total;
        items.push(PanelItem { rect: Rect::new(x, *y + 4, total, ROW - 8), kind: ItemKind::Group });
        x += 2;
        for ((t, selected, action), w) in choices.into_iter().zip(widths) {
            items.push(PanelItem {
                rect: Rect::new(x, *y + 6, w, ROW - 12),
                kind: ItemKind::Pill { text: t, selected, action },
            });
            x += w;
        }
        *y += ROW;
    };
    let choice = |c: OverlayChoice| PanelAction::Choice(c);
    // Saved per PC: only for PCs from the list (not for a typed address).
    if m.known_host {
        pills(
            &mut y,
            "Lanes",
            (1..=3u8).map(|n| (n.to_string(), n == m.lanes, choice(OverlayChoice::Lanes(n)))).collect(),
        );
        pills(
            &mut y,
            "Resolution",
            RESOLUTIONS
                .iter()
                .map(|&h| {
                    let t = if h == 0 { "Full".to_string() } else { format!("{h}p") };
                    (t, h == m.max_height, choice(OverlayChoice::MaxHeight(h)))
                })
                .collect(),
        );
        pills(
            &mut y,
            "Frame rate",
            std::iter::once(None)
                .chain(FRAME_RATES.iter().filter(|&&f| f <= m.top_fps).map(|&f| Some(f)))
                .map(|f| {
                    let t = f.map_or("Auto".to_string(), |f| f.to_string());
                    (t, f == m.fps, choice(OverlayChoice::Fps(f)))
                })
                .collect(),
        );
        pills(
            &mut y,
            "New screens",
            std::iter::once((VirtualScreens::MatchMonitor, "Match".to_string()))
                .chain(VIRTUAL_SIZES.iter().map(|&(w, h)| {
                    (VirtualScreens::Size(w, h), if h >= 2160 { "4K".to_string() } else { format!("{h}p") })
                }))
                .chain(std::iter::once((VirtualScreens::Off, "Off".to_string())))
                .map(|(v, t)| (t, v == m.virtual_screens, choice(OverlayChoice::VirtualScreens(v))))
                .collect(),
        );
        pills(
            &mut y,
            "Codec",
            [(CodecPref::H264, "H.264"), (CodecPref::Hevc, "HEVC")]
                .into_iter()
                .map(|(c, t)| (t.to_string(), c == m.codec, choice(OverlayChoice::Codec(c))))
                .collect(),
        );
        pills(
            &mut y,
            "Encoder",
            [(EncoderPref::Auto, "Auto"), (EncoderPref::Hardware, "Hardware"), (EncoderPref::Software, "Software")]
                .into_iter()
                .map(|(e, t)| (t.to_string(), e == m.encoder, choice(OverlayChoice::Encoder(e))))
                .collect(),
        );
    }
    pills(
        &mut y,
        "Decoder",
        [(DecoderPref::Auto, "Auto"), (DecoderPref::Hardware, "Hardware"), (DecoderPref::Software, "Software")]
            .into_iter()
            .map(|(d, t)| (t.to_string(), d == m.decoder, choice(OverlayChoice::Decoder(d))))
            .collect(),
    );
    pills(
        &mut y,
        "Pacing",
        [(Pacing::LowestLatency, "Lowest latency"), (Pacing::Smooth, "Smooth")]
            .into_iter()
            .map(|(p, t)| (t.to_string(), p == m.pacing, choice(OverlayChoice::Pacing(p))))
            .collect(),
    );
    let showing = shared.show_stats.load(Ordering::Relaxed);
    for (label, on, action) in [
        ("Sound", m.sound, choice(OverlayChoice::Sound(!m.sound))),
        ("Send my microphone", m.mic, choice(OverlayChoice::Mic(!m.mic))),
        ("Send my camera", m.camera, choice(OverlayChoice::Camera(!m.camera))),
        ("Show the other PC's pointer", m.show_cursor, choice(OverlayChoice::ShowHostCursor(!m.show_cursor))),
        ("Show stats (or point at the top edge)", showing, PanelAction::Stats),
        ("Full screen  (Ctrl+Alt+Shift+F)", fullscreen, PanelAction::Fullscreen),
    ] {
        items.push(PanelItem { rect: Rect::new(x0, y, inner - 50, ROW), kind: text(label, TEXT, 13, false) });
        items.push(PanelItem {
            rect: Rect::new(x0 + inner - 40, y + 7, 40, ROW - 14),
            kind: ItemKind::Toggle { on, action },
        });
        y += ROW;
    }
    y += 4;
    items.push(PanelItem { rect: Rect::new(x0, y, inner, 1), kind: ItemKind::Line });
    y += 6;
    items.push(PanelItem {
        rect: Rect::new(x0 - 6, y, inner + 12, ROW),
        kind: ItemKind::Row {
            text: "Disconnect".into(),
            hint: "Ctrl+Alt+Shift+Q".into(),
            action: PanelAction::Disconnect,
        },
    });
    y += ROW + PAD - 4;

    // Under the button if it fits, else above it; inside the window.
    let left = button.left.min(area.right - PANEL_W).max(0);
    let top = if button.bottom + 6 + y <= area.bottom { button.bottom + 6 } else { (button.top - 6 - y).max(0) };
    for it in &mut items {
        it.rect = Rect::new(it.rect.left + left, it.rect.top + top, it.rect.width(), it.rect.height());
    }
    (Rect::new(left, top, PANEL_W, y), items)
}

// The app's "Signal" colors (ui/theme.rs).
const TEXT: COLORREF = rgb(0xE8, 0xE6, 0xE1);
const MUTED: COLORREF = rgb(0x8B, 0x8F, 0x94);
const ACCENT: COLORREF = rgb(0xFF, 0x7A, 0x1A);
const DARK: COLORREF = rgb(0x0E, 0x0F, 0x10);
const SURFACE: COLORREF = rgb(0x13, 0x15, 0x17);
const SURFACE_2: COLORREF = rgb(0x1B, 0x1E, 0x21);
const SURFACE_3: COLORREF = rgb(0x25, 0x29, 0x2D);
const BORDER: COLORREF = rgb(0x2A, 0x2D, 0x31);
const BORDER_STRONG: COLORREF = rgb(0x6B, 0x6F, 0x74);
const DANGER: COLORREF = rgb(0xFF, 0x6B, 0x6B);

/// # Safety
/// `hdc` must be a valid device context.
unsafe fn round_rect(hdc: HDC, r: Rect, radius: i32, fill: COLORREF, border: Option<COLORREF>) {
    // SAFETY: the DC is valid for the duration of the call.
    if let Some(c) = unsafe { draw::Canvas::new(hdc) } {
        // Square corners (the "Signal" look); `radius` is kept for callers.
        let _ = radius;
        c.rounded(r, 0, fill, border);
    }
}

/// A filled square box (switches and their knobs), no outline.
///
/// # Safety
/// `hdc` must be a valid device context.
unsafe fn pill(hdc: HDC, r: Rect, fill: COLORREF) {
    // SAFETY: the DC is valid for the duration of the call.
    if let Some(c) = unsafe { draw::Canvas::new(hdc) } {
        c.rounded(r, 0, fill, None);
    }
}

/// Text vertically centered in `r` (left-aligned, or right-aligned with `right`).
///
/// # Safety
/// `hdc` must be a valid device context.
unsafe fn text_in(hdc: HDC, r: Rect, text: &str, color: COLORREF, size: i32, bold: bool, align: TextAlign) {
    // SAFETY: the font is selected, used and deleted here.
    unsafe {
        let weight = if bold { FW_SEMIBOLD.0 as i32 } else { 400 };
        let font = CreateFontW(
            -size,
            0,
            0,
            0,
            weight,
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
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, color);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut extent = SIZE::default();
        let _ = GetTextExtentPoint32W(hdc, &wide, &mut extent);
        let x = match align {
            TextAlign::Left => r.left,
            TextAlign::Center => r.left + (r.width() - extent.cx) / 2,
            TextAlign::Right => r.right - extent.cx,
        };
        let _ = TextOutW(hdc, x, r.top + (r.height() - extent.cy) / 2, &wide);
        SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
    }
}

#[derive(Clone, Copy)]
enum TextAlign {
    Left,
    Center,
    Right,
}

/// # Safety
/// `hdc` must be a valid device context.
unsafe fn draw_panel(hdc: HDC, rect: Rect, items: &[PanelItem], hover: Option<usize>) {
    // SAFETY: drawing on a valid DC.
    unsafe {
        round_rect(hdc, rect, 14, SURFACE, Some(BORDER));
        for (i, it) in items.iter().enumerate() {
            let hovered = hover == Some(i) && it.action().is_some();
            let r = it.rect;
            match &it.kind {
                ItemKind::Text { text, color, size, bold } => {
                    text_in(hdc, r, text, *color, *size, *bold, TextAlign::Left)
                }
                ItemKind::Group => round_rect(hdc, r, 10, SURFACE_2, Some(BORDER)),
                ItemKind::Pill { text, selected, .. } => {
                    if *selected {
                        round_rect(hdc, r, 8, ACCENT, None);
                    } else if hovered {
                        round_rect(hdc, r, 8, SURFACE_3, None);
                    }
                    let color = if *selected { DARK } else { MUTED };
                    text_in(hdc, r, text, color, 12, true, TextAlign::Center);
                }
                ItemKind::Toggle { on, .. } => {
                    let fill = if *on {
                        ACCENT
                    } else if hovered {
                        BORDER
                    } else {
                        SURFACE_3
                    };
                    pill(hdc, r, fill);
                    let d = r.height() - 6;
                    let x = if *on { r.right - 3 - d } else { r.left + 3 };
                    pill(hdc, Rect::new(x, r.top + 3, d, d), if *on { DARK } else { TEXT });
                }
                ItemKind::Row { text, hint, .. } => {
                    if hovered {
                        round_rect(hdc, r, 8, SURFACE_2, None);
                    }
                    let inner = Rect::new(r.left + 6, r.top, r.width() - 12, r.height());
                    text_in(hdc, inner, text, DANGER, 13, true, TextAlign::Left);
                    text_in(hdc, inner, hint, MUTED, 12, false, TextAlign::Right);
                }
                ItemKind::Line => {
                    let brush = CreateSolidBrush(BORDER);
                    FillRect(hdc, &RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom }, brush);
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                }
            }
        }
    }
}

/// What a click at (x, y) does: the clickable item there (a row's background is not one).
fn panel_hit(items: &[PanelItem], x: i32, y: i32) -> Option<PanelAction> {
    items.iter().filter(|it| contains(it.rect, x, y)).find_map(PanelItem::action)
}

/// Carries out a click in the panel.
fn panel_click(v: &mut LaneWindow, hwnd: HWND, action: PanelAction) {
    match action {
        PanelAction::Choice(c) => {
            v.panel = None; // the session reconnects with the new choice
            v.shared.choices.lock().expect("lock").push(c);
            (v.shared.wake)();
        }
        PanelAction::Stats => {
            let on = !v.shared.show_stats.load(Ordering::Relaxed);
            v.shared.show_stats.store(on, Ordering::Relaxed);
            v.shared.invalidate_all();
        }
        PanelAction::Fullscreen => {
            let on = !v.fullscreen;
            set_fullscreen(v, hwnd, on);
        }
        PanelAction::Disconnect => {
            v.panel = None;
            v.shared.disconnect.store(true, Ordering::Relaxed);
            (v.shared.wake)();
        }
    }
    invalidate(hwnd, client_rect(hwnd));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(known_host: bool) -> Shared {
        Shared {
            wake: Arc::new(|| {}),
            frames: Mutex::default(),
            events: Mutex::default(),
            stats: Mutex::default(),
            disconnect: AtomicBool::new(false),
            paint: Mutex::default(),
            menu: MenuState {
                lanes: 2,
                max_height: 0,
                fps: None,
                show_cursor: false,
                sound: true,
                mic: false,
                camera: false,
                virtual_screens: VirtualScreens::MatchMonitor,
                encoder: EncoderPref::Auto,
                codec: CodecPref::H264,
                decoder: DecoderPref::Auto,
                pacing: Pacing::LowestLatency,
                known_host,
                top_fps: 60,
            },
            host_name: Mutex::new("Mac".into()),
            choices: Mutex::default(),
            placed: Mutex::default(),
            show_stats: AtomicBool::new(false),
            audio: Mutex::default(),
        }
    }

    /// Every button and switch in the panel answers a click at its centre with its own action
    /// (the rounded background behind a row of buttons used to swallow those clicks).
    #[test]
    fn every_panel_control_is_clickable() {
        let s = shared(true);
        let (_, items) = panel_layout(&s, Rect::new(16, 16, BUTTON, BUTTON), Rect::new(0, 0, 1920, 1080), false);
        let clickable: Vec<_> = items.iter().filter_map(|it| it.action().map(|a| (it.rect, a))).collect();
        // Unselected buttons (lanes 2, resolution 3, frame rate 2, new screens 4, codec 1,
        // encoder 2, decoder 2, pacing 1), 6 switches, Disconnect.
        assert_eq!(clickable.len(), 24);
        for (r, action) in clickable {
            let (x, y) = (r.left + r.width() / 2, r.top + r.height() / 2);
            assert!(panel_hit(&items, x, y) == Some(action), "control at {x},{y}");
        }
        let res_1080 = PanelAction::Choice(OverlayChoice::MaxHeight(1080));
        assert!(items.iter().any(|it| it.action() == Some(res_1080)), "1080p is offered");
    }

    #[test]
    fn a_typed_address_has_no_per_pc_rows() {
        let s = shared(false);
        let (_, items) = panel_layout(&s, Rect::new(16, 16, BUTTON, BUTTON), Rect::new(0, 0, 1920, 1080), false);
        assert!(!items.iter().any(|it| matches!(it.action(), Some(PanelAction::Choice(OverlayChoice::Lanes(_))))));
    }
}
