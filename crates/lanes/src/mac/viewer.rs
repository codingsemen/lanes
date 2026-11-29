//! Lane windows on a Mac: another PC's screens, each in its own window, with this Mac's mouse and
//! keyboard going there.
//!
//! - Pictures: VideoToolbox decodes into IOSurface-backed pixel buffers, which become a layer's
//!   contents straight from the decoder thread (no copy, no wait for the main thread).
//! - Mouse: the lane's view turns its events into the other PC's coordinates.
//! - Keyboard: an event tap (Accessibility permission, which Lanes has for being viewed) takes
//!   every key while a lane window is in front, ⌘Tab and ⌘Space included, like the Windows
//!   viewer's hook. Without the tap the view's own key events are used (system shortcuts then
//!   stay on the Mac). Keys go by position: ⌘ → Ctrl, ⌃ → Windows key, ⌥ → Alt.
//!
//! ⌘⌥⇧F toggles full screen, ⌘⌥⇧Q disconnects (Ctrl+Alt+Shift+F/Q on a PC).

use super::capture::MacPixelBuffer;
use crate::controller::{ClientSession, SessionUpdate, Viewer, Wake};
use crate::keymap;
use lanes_core::geometry::{self, Monitor, Rect};
use lanes_core::logging;
use lanes_core::settings::Settings;
use lanes_engine::client::{self, ClientConfig, Ended};
use lanes_engine::media::{BgraFrame, FrameSink, SessionStats};
use lanes_engine::{Codec, InputEvent, MouseButton, Welcome};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBackingStoreType, NSEvent, NSEventModifierFlags, NSResponder, NSView, NSWindow, NSWindowDelegate,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGDisplayBounds, CGEvent, CGEventField, CGEventMask, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType, CGMainDisplayID,
};
use objc2_core_video::CVPixelBufferGetIOSurface;
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::{CALayer, CATransaction, kCAGravityResizeAspect};
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::{mpsc, watch};

pub struct MacViewer;

impl Viewer for MacViewer {
    fn start(
        &self,
        rt: &tokio::runtime::Handle,
        settings: &Settings,
        mut cfg: ClientConfig,
        wake: Wake,
    ) -> Box<dyn ClientSession> {
        cfg.decoders = Some(Arc::new(|codec, _w, _h| {
            Ok(Box::new(super::decode::VtDecoder::new(codec)) as Box<dyn lanes_engine::codec::VideoDecoder>)
        }));
        let shared = Arc::new(Shared { wake: Some(wake), ..Default::default() });
        let (input, input_rx) = mpsc::unbounded_channel();
        let (stop, stop_rx) = watch::channel(false);
        let sink = Arc::new(Sink(shared.clone()));
        let done = shared.clone();
        rt.spawn(async move {
            let r = client::run(cfg, sink, input_rx, stop_rx).await;
            done.push(UiEvent::Ended(r.map_err(|e| format!("{e:#}"))));
        });
        Box::new(MacSession {
            shared,
            stop,
            input,
            windows: Vec::new(),
            fullscreen: settings.client.fullscreen,
            settings: settings.clone(),
        })
    }

    /// VideoToolbox decodes both.
    fn can_decode(&self, _codec: Codec) -> bool {
        true
    }
}

enum UiEvent {
    Welcome(Welcome),
    Pairing(u32),
    Notice(String),
    Ended(Result<Ended, String>),
    /// ⌘⌥⇧F in a lane.
    ToggleFullScreen,
}

/// A layer (CALayer may be changed from any thread inside an explicit transaction).
struct Layer(Retained<CALayer>);
// SAFETY: Core Animation layers may be used from any thread with explicit transactions.
unsafe impl Send for Layer {}
unsafe impl Sync for Layer {}

#[derive(Default)]
struct Shared {
    wake: Option<Wake>,
    events: Mutex<Vec<UiEvent>>,
    stats: Mutex<SessionStats>,
    disconnect: AtomicBool,
    /// Lane windows are closing because the session ends (not the user closing one).
    closing: AtomicBool,
    layers: Mutex<HashMap<u8, Layer>>,
    /// The picture each lane shows (kept until the next, so its buffer isn't reused meanwhile).
    shown: Mutex<HashMap<u8, Arc<dyn std::any::Any + Send + Sync>>>,
    audio: Mutex<Option<crate::sound::out::AudioOut>>,
}

impl Shared {
    fn wake(&self) {
        if let Some(w) = &self.wake {
            w();
        }
    }

    fn push(&self, e: UiEvent) {
        self.events.lock().expect("lock").push(e);
        self.wake();
    }
}

struct Sink(Arc<Shared>);

impl FrameSink for Sink {
    fn on_welcome(&self, w: &Welcome) {
        self.0.push(UiEvent::Welcome(w.clone()));
    }

    fn on_frame(&self, desktop: u8, frame: BgraFrame) {
        let Some(native) = frame.native else { return };
        let Some(pb) = native.0.downcast_ref::<MacPixelBuffer>() else { return };
        let Some(surface) = CVPixelBufferGetIOSurface(Some(&pb.0)) else { return };
        if let Some(layer) = self.0.layers.lock().expect("lock").get(&desktop) {
            show(&layer.0, &surface);
        }
        self.0.shown.lock().expect("lock").insert(desktop, native.0.clone());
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
    }
}

/// Puts a decoded picture into a lane's layer (from any thread).
fn show(layer: &CALayer, surface: &objc2_io_surface::IOSurfaceRef) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    // SAFETY: an IOSurfaceRef is toll-free bridged to IOSurface, which a layer shows.
    unsafe { layer.setContents(Some(&*(surface as *const objc2_io_surface::IOSurfaceRef as *const AnyObject))) };
    CATransaction::commit();
}

/// The IOSurface of a picture `Sink::on_frame` kept.
fn surface_of(image: &Arc<dyn std::any::Any + Send + Sync>) -> Option<CFRetained<objc2_io_surface::IOSurfaceRef>> {
    CVPixelBufferGetIOSurface(Some(&image.downcast_ref::<MacPixelBuffer>()?.0))
}

struct LaneWindow {
    window: Retained<NSWindow>,
    _view: Retained<LaneView>,
    _delegate: Retained<LaneDelegate>,
}

pub struct MacSession {
    shared: Arc<Shared>,
    stop: watch::Sender<bool>,
    input: mpsc::UnboundedSender<InputEvent>,
    windows: Vec<LaneWindow>,
    fullscreen: bool,
    settings: Settings,
}

impl ClientSession for MacSession {
    fn stats(&self) -> SessionStats {
        *self.shared.stats.lock().expect("lock")
    }

    fn pump(&mut self) -> Vec<SessionUpdate> {
        let mut out = Vec::new();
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
                UiEvent::ToggleFullScreen => {
                    if let Some(w) = self.windows.iter().find(|w| w.window.isKeyWindow()) {
                        w.window.toggleFullScreen(None);
                    }
                }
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

    fn stop(&mut self) {
        let _ = self.stop.send(true);
        self.close_windows();
    }
}

impl MacSession {
    fn open_windows(&mut self, w: &Welcome) {
        let Some(mtm) = MainThreadMarker::new() else {
            logging::warn("lane windows: not on the main thread");
            return;
        };
        start_key_tap();
        let monitors = monitors();
        let primary_height = CGDisplayBounds(CGMainDisplayID()).size.height;
        for d in &w.desktops {
            let idx = (d.desktop as usize).saturating_sub(1);
            let wanted = self.settings.desktops.get(idx).and_then(|p| p.monitor);
            let Some(mon) = geometry::target_monitor(&monitors, idx, wanted) else { continue };
            let name = self
                .settings
                .desktops
                .get(idx)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| format!("Desktop {}", d.desktop));
            let title = format!("{name} · {} · {}", w.host_name, lanes_core::brand::NAME);
            // The picture's shape, as big as fits 90 % of the monitor, centred on it.
            let (mw, mh) = (mon.rect.width() as f64, mon.rect.height() as f64);
            let aspect = d.width.max(1) as f64 / d.height.max(1) as f64;
            let (mut ww, mut wh) = (mw * 0.9, mw * 0.9 / aspect);
            if wh > mh * 0.85 {
                (ww, wh) = (mh * 0.85 * aspect, mh * 0.85);
            }
            let x = mon.rect.left as f64 + (mw - ww) / 2.0;
            let top = mon.rect.top as f64 + (mh - wh) / 2.0;
            // AppKit counts from the bottom of the main screen.
            let frame = NSRect::new(NSPoint::new(x, primary_height - top - wh), NSSize::new(ww, wh));
            let style = NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable;
            // SAFETY: a plain window; released by us, not on close.
            let window = unsafe {
                let win = NSWindow::initWithContentRect_styleMask_backing_defer(
                    mtm.alloc(),
                    frame,
                    style,
                    NSBackingStoreType::Buffered,
                    false,
                );
                win.setReleasedWhenClosed(false);
                win
            };
            window.setTitle(&NSString::from_str(&title));
            window.setContentAspectRatio(NSSize::new(d.width.max(1) as f64, d.height.max(1) as f64));
            let view = LaneView::new(mtm, d.desktop, (d.width, d.height), self.input.clone(), self.shared.clone());
            view.setWantsLayer(true);
            if let Some(layer) = view.layer() {
                // SAFETY: a valid static string.
                layer.setContentsGravity(unsafe { kCAGravityResizeAspect });
                // The picture that came before the window (a still screen sends no new one).
                if let Some(surface) = self.shared.shown.lock().expect("lock").get(&d.desktop).and_then(surface_of) {
                    show(&layer, &surface);
                }
                self.shared.layers.lock().expect("lock").insert(d.desktop, Layer(layer));
            }
            window.setContentView(Some(&view));
            window.setAcceptsMouseMovedEvents(true);
            let delegate = LaneDelegate::new(mtm, d.desktop, self.input.clone(), self.shared.clone());
            window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            window.makeKeyAndOrderFront(None);
            window.makeFirstResponder(Some(&view));
            if self.fullscreen {
                window.toggleFullScreen(None);
            }
            self.windows.push(LaneWindow { window, _view: view, _delegate: delegate });
        }
        logging::info(format!(
            "lane windows: {} open; keys {}",
            self.windows.len(),
            if TAP_ON.load(Ordering::Relaxed) {
                "taken while a lane is in front (⌘Tab and ⌘Space too)"
            } else {
                "from the lane windows (⌘Tab and ⌘Space stay on this Mac: no Accessibility permission)"
            }
        ));
    }

    fn close_windows(&mut self) {
        self.shared.closing.store(true, Ordering::Relaxed);
        self.shared.layers.lock().expect("lock").clear();
        self.shared.shown.lock().expect("lock").clear();
        for w in self.windows.drain(..) {
            w.window.setDelegate(None);
            w.window.close();
        }
        if KEY_LANE.lock().expect("lock").as_ref().is_some_and(|k| Arc::ptr_eq(&k.shared, &self.shared)) {
            *KEY_LANE.lock().expect("lock") = None;
        }
    }
}

/// This Mac's screens in points, left to right (Lanes' virtual screens left out).
pub fn monitors() -> Vec<Monitor> {
    let virtual_ids = super::screens::ids();
    let main = CGMainDisplayID();
    let mut v: Vec<Monitor> = super::capture::displays()
        .into_iter()
        .filter(|(id, _)| !virtual_ids.contains(id))
        .map(|(id, r)| Monitor {
            rect: Rect::new(r.origin.x as i32, r.origin.y as i32, r.size.width as i32, r.size.height as i32),
            primary: id == main,
        })
        .collect();
    geometry::sort_left_to_right(&mut v);
    v
}

// ---- The lane's view: picture and mouse ----

struct ViewIvars {
    desktop: u8,
    /// The picture's size (for mapping the mouse).
    size: (u32, u32),
    input: mpsc::UnboundedSender<InputEvent>,
    shared: Arc<Shared>,
    /// Scrolling not sent yet (fractions of a wheel step), vertical and horizontal.
    scroll: Cell<(f64, f64)>,
}

define_class!(
    // SAFETY: NSView subclass without Drop; methods match AppKit's signatures.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "LanesLaneView"]
    #[ivars = ViewIvars]
    struct LaneView;

    impl LaneView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.send_move(event);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.send_move(event);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            self.send_move(event);
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            self.send_move(event);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.send_button(event, MouseButton::Left, true);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.send_button(event, MouseButton::Left, false);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.send_button(event, MouseButton::Right, true);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.send_button(event, MouseButton::Right, false);
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            self.send_button(event, other_button(event), true);
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            self.send_button(event, other_button(event), false);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            self.send_scroll(event);
        }

        // Keys come from the event tap; these are the fallback without it.
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if !TAP_ON.load(Ordering::Relaxed) {
                self.send_key(event.keyCode(), true, event.modifierFlags());
            }
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            if !TAP_ON.load(Ordering::Relaxed) {
                self.send_key(event.keyCode(), false, event.modifierFlags());
            }
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            if !TAP_ON.load(Ordering::Relaxed) {
                let code = event.keyCode();
                let raw = event.modifierFlags().0 as u64;
                if let Some(down) = modifier_down(code, raw) {
                    self.send_key(code, down, event.modifierFlags());
                }
            }
        }

        /// ⌘ shortcuts (⌘Q, ⌘W, …) are for the other PC, not Lanes' menu. Without the tap the
        /// Mac doesn't send their key-up, so the key is pressed and let go at once.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            if !TAP_ON.load(Ordering::Relaxed) {
                self.send_key(event.keyCode(), true, event.modifierFlags());
                self.send_key(event.keyCode(), false, event.modifierFlags());
            }
            true
        }
    }
);

impl LaneView {
    fn new(
        mtm: MainThreadMarker,
        desktop: u8,
        size: (u32, u32),
        input: mpsc::UnboundedSender<InputEvent>,
        shared: Arc<Shared>,
    ) -> Retained<Self> {
        let this =
            mtm.alloc::<Self>().set_ivars(ViewIvars { desktop, size, input, shared, scroll: Cell::new((0.0, 0.0)) });
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(100.0, 100.0));
        // SAFETY: NSView's designated initializer.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// The pointer as the other PC's coordinates (0..=65535), inside the picture (letterboxed).
    fn position(&self, event: &NSEvent) -> (u16, u16) {
        let p = self.convertPoint_fromView(event.locationInWindow(), None);
        let b = self.bounds();
        let (w, h) = (self.ivars().size.0.max(1) as f64, self.ivars().size.1.max(1) as f64);
        let scale = (b.size.width / w).min(b.size.height / h).max(1e-6);
        let (pw, ph) = (w * scale, h * scale);
        let (ox, oy) = ((b.size.width - pw) / 2.0, (b.size.height - ph) / 2.0);
        let nx = ((p.x - ox) / pw).clamp(0.0, 1.0);
        let ny = ((p.y - oy) / ph).clamp(0.0, 1.0);
        ((nx * 65535.0) as u16, (ny * 65535.0) as u16)
    }

    fn send(&self, e: InputEvent) {
        let _ = self.ivars().input.send(e);
    }

    fn send_move(&self, event: &NSEvent) {
        let (x, y) = self.position(event);
        self.send(InputEvent::MouseMove { desktop: self.ivars().desktop, x, y });
    }

    fn send_button(&self, event: &NSEvent, button: MouseButton, down: bool) {
        self.send_move(event);
        self.send(InputEvent::MouseButton { button, down });
    }

    /// Trackpads report pixels, wheels report lines; Windows counts 120 per wheel step (3 lines).
    fn send_scroll(&self, event: &NSEvent) {
        let per_unit = if event.hasPreciseScrollingDeltas() { 4.0 } else { 40.0 };
        let (mut v, mut h) = self.ivars().scroll.get();
        v += event.scrollingDeltaY() * per_unit;
        h -= event.scrollingDeltaX() * per_unit;
        let (sv, sh) = (v.trunc(), h.trunc());
        if sv != 0.0 {
            self.send(InputEvent::Wheel { delta: sv.clamp(-32000.0, 32000.0) as i16, horizontal: false });
        }
        if sh != 0.0 {
            self.send(InputEvent::Wheel { delta: sh.clamp(-32000.0, 32000.0) as i16, horizontal: true });
        }
        self.ivars().scroll.set((v - sv, h - sh));
    }

    fn send_key(&self, code: u16, down: bool, flags: NSEventModifierFlags) {
        let shared = &self.ivars().shared;
        if lanes_chord(code, down, flags.0 as u64, shared) {
            return;
        }
        key_to_pc(&self.ivars().input, code, down);
    }
}

fn other_button(event: &NSEvent) -> MouseButton {
    match event.buttonNumber() {
        3 => MouseButton::X1,
        4 => MouseButton::X2,
        _ => MouseButton::Middle,
    }
}

/// A Mac key to the other PC (nothing for keys without a PC twin, like fn).
fn key_to_pc(input: &mpsc::UnboundedSender<InputEvent>, code: u16, down: bool) {
    if code == 0x39 {
        // Caps Lock reports each switch: press and let go.
        if down {
            let _ = input.send(InputEvent::Key { scancode: 0x3A, extended: false, down: true });
            let _ = input.send(InputEvent::Key { scancode: 0x3A, extended: false, down: false });
        }
        return;
    }
    if let Some((scancode, extended)) = keymap::mac_to_pc(code) {
        let _ = input.send(InputEvent::Key { scancode, extended, down });
    }
}

/// Device-dependent modifier bits (the left and right keys apart).
fn modifier_down(code: u16, raw_flags: u64) -> Option<bool> {
    let mask: u64 = match code {
        0x3B => 0x01,              // left ⌃
        0x38 => 0x02,              // left ⇧
        0x3C => 0x04,              // right ⇧
        0x37 => 0x08,              // left ⌘
        0x36 => 0x10,              // right ⌘
        0x3A => 0x20,              // left ⌥
        0x3D => 0x40,              // right ⌥
        0x3E => 0x2000,            // right ⌃
        0x39 => return Some(true), // Caps Lock: a switch either way
        _ => return None,
    };
    Some(raw_flags & mask != 0)
}

/// Lanes' own shortcuts in a lane: ⌘⌥⇧F full screen, ⌘⌥⇧Q disconnect. True if it was one.
fn lanes_chord(code: u16, down: bool, flags: u64, shared: &Shared) -> bool {
    const CMD: u64 = 1 << 20;
    const ALT: u64 = 1 << 19;
    const SHIFT: u64 = 1 << 17;
    if flags & (CMD | ALT | SHIFT) != CMD | ALT | SHIFT || !matches!(code, 0x03 | 0x0C) {
        return false;
    }
    if down {
        if code == 0x03 {
            shared.push(UiEvent::ToggleFullScreen);
        } else {
            shared.disconnect.store(true, Ordering::Relaxed);
            shared.wake();
        }
    }
    true
}

// ---- The lane window's delegate: which lane has the keyboard; closing ----

struct DelegateIvars {
    desktop: u8,
    input: mpsc::UnboundedSender<InputEvent>,
    shared: Arc<Shared>,
}

define_class!(
    // SAFETY: NSObject subclass without Drop; NSWindowDelegate methods with AppKit's signatures.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "LanesLaneWindowDelegate"]
    #[ivars = DelegateIvars]
    struct LaneDelegate;

    unsafe impl NSObjectProtocol for LaneDelegate {}

    unsafe impl NSWindowDelegate for LaneDelegate {
        #[unsafe(method(windowDidBecomeKey:))]
        fn did_become_key(&self, _n: &NSNotification) {
            let i = self.ivars();
            *KEY_LANE.lock().expect("lock") =
                Some(KeyLane { desktop: i.desktop, input: i.input.clone(), shared: i.shared.clone() });
        }

        #[unsafe(method(windowDidResignKey:))]
        fn did_resign_key(&self, _n: &NSNotification) {
            let i = self.ivars();
            let mut k = KEY_LANE.lock().expect("lock");
            if k.as_ref().is_some_and(|k| k.desktop == i.desktop && Arc::ptr_eq(&k.shared, &i.shared)) {
                *k = None;
            }
            // Nothing stays pressed on the other PC.
            let _ = i.input.send(InputEvent::ReleaseAll);
        }

        #[unsafe(method(windowWillClose:))]
        fn will_close(&self, _n: &NSNotification) {
            let shared = &self.ivars().shared;
            if !shared.closing.load(Ordering::Relaxed) {
                shared.disconnect.store(true, Ordering::Relaxed);
                shared.wake();
            }
        }
    }
);

impl LaneDelegate {
    fn new(
        mtm: MainThreadMarker,
        desktop: u8,
        input: mpsc::UnboundedSender<InputEvent>,
        shared: Arc<Shared>,
    ) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(DelegateIvars { desktop, input, shared });
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

// ---- The keyboard: an event tap while a lane window is in front ----

struct KeyLane {
    desktop: u8,
    input: mpsc::UnboundedSender<InputEvent>,
    shared: Arc<Shared>,
}

/// The lane window in front (keys go there), if any.
static KEY_LANE: Mutex<Option<KeyLane>> = Mutex::new(None);
/// The event tap runs (else the views send keys themselves).
static TAP_ON: AtomicBool = AtomicBool::new(false);
static TAP: Mutex<Option<TapPort>> = Mutex::new(None);

struct TapPort(CFRetained<CFMachPort>);
// SAFETY: a Mach port reference; CGEventTapEnable may be called from any thread.
unsafe impl Send for TapPort {}

/// Starts the event tap on its own thread (once; it needs the Accessibility permission).
fn start_key_tap() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let _ = std::thread::Builder::new().name("lane-keys".into()).spawn(move || {
            let mask: CGEventMask =
                (1 << CGEventType::KeyDown.0) | (1 << CGEventType::KeyUp.0) | (1 << CGEventType::FlagsChanged.0);
            // SAFETY: a valid callback without user data.
            let port = unsafe {
                CGEvent::tap_create(
                    CGEventTapLocation::SessionEventTap,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::Default,
                    mask,
                    Some(on_key_event),
                    null_mut(),
                )
            };
            let Some(port) = port else {
                let _ = tx.send(false);
                return;
            };
            let Some(source) = CFMachPort::new_run_loop_source(None, Some(&port), 0) else {
                let _ = tx.send(false);
                return;
            };
            let Some(run_loop) = CFRunLoop::current() else {
                let _ = tx.send(false);
                return;
            };
            // SAFETY: the static mode name is valid.
            run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
            CGEvent::tap_enable(&port, true);
            *TAP.lock().expect("lock") = Some(TapPort(port));
            let _ = tx.send(true);
            CFRunLoop::run();
        });
        let on = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap_or(false);
        TAP_ON.store(on, Ordering::Relaxed);
    });
}

/// The event tap: while a lane window is in front, keys go to its PC and not to this Mac.
unsafe extern "C-unwind" fn on_key_event(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _info: *mut c_void,
) -> *mut CGEvent {
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        if let Some(p) = TAP.lock().expect("lock").as_ref() {
            CGEvent::tap_enable(&p.0, true);
        }
        return event.as_ptr();
    }
    let lane = KEY_LANE.lock().expect("lock");
    let Some(lane) = lane.as_ref() else { return event.as_ptr() };
    // SAFETY: a valid event for the callback's duration.
    let e = unsafe { event.as_ref() };
    let code = CGEvent::integer_value_field(Some(e), CGEventField::KeyboardEventKeycode) as u16;
    let flags = CGEvent::flags(Some(e)).0;
    let down = match kind {
        CGEventType::KeyDown => true,
        CGEventType::KeyUp => false,
        CGEventType::FlagsChanged => match modifier_down(code, flags) {
            Some(d) => d,
            None => return null_mut(),
        },
        _ => return event.as_ptr(),
    };
    if !lanes_chord(code, down, flags, &lane.shared) {
        key_to_pc(&lane.input, code, down);
    }
    null_mut() // this Mac doesn't see it
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifiers_left_and_right_apart() {
        assert_eq!(modifier_down(0x37, 0x08), Some(true), "left ⌘ down");
        assert_eq!(modifier_down(0x37, 0x10), Some(false), "only right ⌘ down");
        assert_eq!(modifier_down(0x3E, 0x2000), Some(true), "right ⌃");
        assert_eq!(modifier_down(0x00, 0xFFFF), None, "A isn't a modifier");
    }
}
