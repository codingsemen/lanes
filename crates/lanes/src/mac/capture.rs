//! Screen capture with ScreenCaptureKit (macOS 12.3+). Displays are numbered left to right.
//!
//! ScreenCaptureKit pushes frames from its own queue; the newest one waits in `Shared` until the
//! encoder pulls it (`capture`). Frames only arrive when the screen changes, which is exactly what
//! the host loop wants (`None` = nothing changed).

use super::input::MacInjector;
use super::permissions;
use anyhow::{Result, anyhow, bail};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use lanes_engine::codec::{H264Encoder, VideoEncoder};
use lanes_engine::media::{BgraFrame, CaptureOptions, Capturer, EncoderSpec, HostPlatform, InputInjector, NativeImage};
use lanes_engine::{Codec, EncoderChoice};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_foundation::{CFRetained, CGRect};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGGetActiveDisplayList,
    kCGDisplayStreamYCbCrMatrix_ITU_R_601_4,
};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    kCVReturnSuccess,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamOutput,
    SCStreamOutputType,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Retina screens are captured at full detail up to this size (software H.264 has to keep up).
const MAX_SIZE: (u32, u32) = (2560, 1600);

pub struct MacPlatform;

impl HostPlatform for MacPlatform {
    /// A display the Mac doesn't have becomes a virtual screen when the viewer asked for one;
    /// numbers from `VIRTUAL_SCREEN` on are always virtual screens. Virtual screens are arranged
    /// like the viewer's monitors, next to lane 1's screen.
    fn open_display(&self, index: u32, options: CaptureOptions) -> Result<Box<dyn Capturer>> {
        use super::screens;
        wake_screens();
        let own = || -> Vec<CGDirectDisplayID> {
            let virtual_ids = screens::ids();
            let mut ids = [0 as CGDirectDisplayID; 16];
            let mut n = 0u32;
            // SAFETY: a buffer of 16 ids and a valid count pointer.
            unsafe { objc2_core_graphics::CGGetOnlineDisplayList(16, ids.as_mut_ptr(), &mut n) };
            ids[..n as usize].iter().copied().filter(|d| !virtual_ids.contains(d)).collect()
        };
        let id = if let Some(slot) = index.checked_sub(lanes_engine::VIRTUAL_SCREEN) {
            let size = options.virtual_size.unwrap_or((1920, 1080));
            let id = screens::ensure(slot as usize, size, screens::hz_for(options.fps))?;
            if options.mirror_own
                && let Err(e) = screens::mirror_own_onto(id, &own())
            {
                lanes_core::logging::warn(format!("{e:#}"));
            }
            Some(id)
        } else {
            screens::unmirror(&own());
            if let Some(size) = options.virtual_size {
                let physical = displays().len() - screens::ids().len();
                if let Some(slot) = (index as usize).checked_sub(physical) {
                    screens::ensure(slot, size, screens::hz_for(options.fps))?;
                }
            }
            displays().get(index as usize).map(|(id, _)| *id)
        };
        if let (Some(id), Some(place)) = (id, options.place) {
            arrange(id, place);
        }
        Ok(Box::new(SckCapturer::open(u32::try_from(display_index(index)).unwrap_or(u32::MAX), options)?))
    }

    fn input(&self) -> Box<dyn InputInjector> {
        Box::new(MacInjector::new(displays().into_iter().map(|(_, r)| r).collect()))
    }

    fn audio(&self) -> Result<Box<dyn lanes_engine::media::AudioSource>> {
        Ok(Box::new(super::audio::SckAudio::open()?))
    }

    /// BlackHole.
    fn mic(&self) -> Result<Box<dyn lanes_engine::media::AudioSink>> {
        Ok(Box::new(super::blackhole::BlackHoleMic::open()?))
    }

    fn clipboard(&self) -> Option<lanes_engine::clipboard::ClipboardSource> {
        Some(crate::clipboard::source())
    }

    /// Into OBS Virtual Camera; why it can't is passed on to the viewer.
    fn camera(&self, _from: &str) -> Result<Box<dyn lanes_engine::media::VideoSink>> {
        let camera = super::obs_camera::ObsCamera::open().map_err(|e| {
            anyhow::anyhow!("OBS Virtual Camera {e:#}. On the Mac: Lanes → Settings → Camera from your PC")
        })?;
        Ok(Box::new(camera))
    }

    /// VideoToolbox (the Mac's media engine) unless software is asked for; if it can't do the
    /// codec, H.264; if it can't start at all, openh264.
    fn encoder(&self, spec: EncoderSpec) -> Result<Box<dyn VideoEncoder>> {
        let EncoderSpec { width, height, fps, bitrate_kbps, codec, choice } = spec;
        let software = || -> Result<Box<dyn VideoEncoder>> {
            if codec != Codec::H264 {
                lanes_core::logging::info(format!("{} needs the hardware encoder; using H.264", codec.name()));
            }
            Ok(Box::new(H264Encoder::new(width, height, fps, bitrate_kbps)?))
        };
        if choice == EncoderChoice::Software {
            return software();
        }
        let hardware = super::encode::VtEncoder::new(width, height, fps, bitrate_kbps, codec).or_else(|e| {
            if codec == Codec::H264 {
                return Err(e);
            }
            lanes_core::logging::warn(format!("{e:#}; using H.264"));
            super::encode::VtEncoder::new(width, height, fps, bitrate_kbps, Codec::H264)
        });
        match hardware {
            Ok(e) => Ok(Box::new(e)),
            Err(e) => {
                lanes_core::logging::warn(format!("hardware encoder unavailable, using openh264: {e:#}"));
                software()
            }
        }
    }
}

/// Lane 1's screen and the virtual screens placed next to it this session.
static ANCHOR: std::sync::Mutex<Option<(CGDirectDisplayID, Vec<CGRect>)>> = std::sync::Mutex::new(None);

/// Lane 1 (`place` 0,0) is the anchor; a virtual screen of another lane goes next to it.
fn arrange(id: CGDirectDisplayID, place: (i32, i32)) {
    let mut anchor = ANCHOR.lock().expect("lock");
    if place == (0, 0) {
        *anchor = Some((id, Vec::new()));
        return;
    }
    let Some((anchor_id, taken)) = anchor.as_mut() else { return };
    if *anchor_id == id || !super::screens::ids().contains(&id) {
        return; // only virtual screens are moved
    }
    let anchor_rect = CGDisplayBounds(*anchor_id);
    match super::screens::arrange(id, anchor_rect, place, taken) {
        Ok(_) => taken.push(CGDisplayBounds(id)),
        Err(e) => lanes_core::logging::warn(format!("{e:#}")),
    }
}

/// Where a lane's source display is in `displays()` (virtual screen numbers included).
pub fn display_index(source: u32) -> usize {
    match source.checked_sub(lanes_engine::VIRTUAL_SCREEN) {
        Some(slot) => super::screens::id(slot as usize)
            .and_then(|id| displays().iter().position(|(d, _)| *d == id))
            .unwrap_or(usize::MAX),
        None => source as usize,
    }
}

/// Active displays: id and bounds in points (global coordinates, y down). The real ones left to
/// right, then Lanes' virtual screens in their order (wherever they're arranged).
pub fn displays() -> Vec<(CGDirectDisplayID, CGRect)> {
    let mut ids = [0 as CGDirectDisplayID; 16];
    let mut n = 0u32;
    // SAFETY: a buffer of 16 ids and a valid count pointer.
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    if err.0 != 0 {
        return Vec::new();
    }
    let virtual_ids = super::screens::ids();
    let active = &ids[..n as usize];
    let mut v: Vec<_> =
        active.iter().filter(|id| !virtual_ids.contains(id)).map(|&id| (id, CGDisplayBounds(id))).collect();
    v.sort_by(|a, b| (a.1.origin.x, a.1.origin.y).partial_cmp(&(b.1.origin.x, b.1.origin.y)).expect("finite"));
    v.extend(virtual_ids.into_iter().filter(|id| active.contains(id)).map(|id| (id, CGDisplayBounds(id))));
    v
}

/// Wakes the Mac's screens when they're asleep (no screen is active then, nothing to capture),
/// as a key press would, and waits up to 5 s for them.
fn wake_screens() {
    if !displays().is_empty() {
        return;
    }
    let name = objc2_core_foundation::CFString::from_static_str("Lanes: someone views this Mac");
    let mut id = 0u32;
    // SAFETY: a valid name and out pointer; the activity assertion ends by itself.
    unsafe { IOPMAssertionDeclareUserActivity(cf_ptr(&name), 0, &mut id) };
    let started = std::time::Instant::now();
    while displays().is_empty() && started.elapsed() < std::time::Duration::from_secs(5) {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    lanes_core::logging::info(format!(
        "screens were asleep: {} after {} ms",
        if displays().is_empty() { "still off" } else { "awake" },
        started.elapsed().as_millis()
    ));
}

/// Holds off display sleep while it lives (one per captured screen).
struct KeepAwake(u32);

impl KeepAwake {
    fn new() -> Self {
        let kind = objc2_core_foundation::CFString::from_static_str("PreventUserIdleDisplaySleep");
        let name = objc2_core_foundation::CFString::from_static_str("Lanes: someone views this Mac");
        let mut id = 0u32;
        // SAFETY: valid strings and out pointer; released on drop.
        unsafe { IOPMAssertionCreateWithName(cf_ptr(&kind), 255, cf_ptr(&name), &mut id) };
        Self(id)
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: an assertion created by `new`.
            unsafe { IOPMAssertionRelease(self.0) };
        }
    }
}

fn cf_ptr(s: &objc2_core_foundation::CFRetained<objc2_core_foundation::CFString>) -> *const std::ffi::c_void {
    objc2_core_foundation::CFRetained::as_ptr(s).as_ptr().cast_const().cast()
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionDeclareUserActivity(name: *const std::ffi::c_void, kind: u32, id: *mut u32) -> i32;
    fn IOPMAssertionCreateWithName(
        kind: *const std::ffi::c_void,
        level: u32,
        name: *const std::ffi::c_void,
        id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}

/// Pixel size of a display, shrunk to fit `MAX_SIZE` (even numbers, aspect kept).
fn capture_size(id: CGDirectDisplayID, bounds: CGRect, max_height: u32) -> (u32, u32) {
    let mode = CGDisplayCopyDisplayMode(id);
    let (mut w, mut h) = (CGDisplayMode::pixel_width(mode.as_deref()), CGDisplayMode::pixel_height(mode.as_deref()));
    if w == 0 || h == 0 {
        (w, h) = (bounds.size.width as usize, bounds.size.height as usize);
    }
    let limit_h = if max_height > 0 { MAX_SIZE.1.min(max_height) } else { MAX_SIZE.1 };
    let scale = (MAX_SIZE.0 as f64 / w as f64).min(limit_h as f64 / h as f64).min(1.0);
    let even = |v: f64| ((v.round() as u32) & !1).max(2);
    (even(w as f64 * scale), even(h as f64 * scale))
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    ready: Condvar,
    /// The encoder reads the GPU buffer itself: skip the CPU copy.
    skip_cpu: AtomicBool,
}

/// ScreenCaptureKit's pixel buffer (IOSurface-backed BGRA), handed to VideoToolbox as is.
pub struct MacPixelBuffer(pub CFRetained<CVPixelBuffer>);
// SAFETY: CoreVideo buffers are reference counted and may be used from any thread; the
// encoder only reads it.
unsafe impl Send for MacPixelBuffer {}
unsafe impl Sync for MacPixelBuffer {}

#[derive(Default)]
struct State {
    frame: Option<BgraFrame>,
    stopped: Option<String>,
    /// Images ScreenCaptureKit delivered since `delivered` was last asked.
    delivered: u32,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and `FrameOutput` doesn't implement Drop.
    #[unsafe(super(NSObject))]
    #[name = "LanesFrameOutput"]
    #[ivars = Arc<Shared>]
    struct FrameOutput;

    unsafe impl NSObjectProtocol for FrameOutput {}

    unsafe impl SCStreamOutput for FrameOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind != SCStreamOutputType::Screen {
                return;
            }
            let shared = self.ivars();
            if let Some(frame) = copy_frame(sample, !shared.skip_cpu.load(Ordering::Relaxed)) {
                let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                st.frame = Some(frame);
                st.delivered += 1;
                drop(st);
                shared.ready.notify_one();
            }
        }
    }

    unsafe impl SCStreamDelegate for FrameOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            let shared = self.ivars();
            shared.state.lock().unwrap_or_else(|e| e.into_inner()).stopped = Some(describe(error));
            shared.ready.notify_one();
        }
    }
);

impl FrameOutput {
    fn new(shared: Arc<Shared>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(shared);
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// A frame from a BGRA sample buffer: the GPU buffer itself, plus a tightly packed CPU copy
/// if `cpu` (openh264, the checks). `None` for idle frames (no image).
fn copy_frame(sample: &CMSampleBuffer, cpu: bool) -> Option<BgraFrame> {
    // SAFETY: the sample buffer is valid during the callback; the pixel buffer is locked (read
    // only) while its memory is read, and rows are read within `bytes_per_row * height`.
    unsafe {
        let image = sample.image_buffer()?;
        let pb = &*image;
        let format = CVPixelBufferGetPixelFormatType(pb);
        let native = Some(NativeImage(Arc::new(MacPixelBuffer(image.clone()))));
        let (w, h) = (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb));
        if !cpu && (format == kCVPixelFormatType_32BGRA || format == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange) {
            return (w > 0).then_some(BgraFrame { width: w as u32, height: h as u32, data: Vec::new(), native });
        }
        if format != kCVPixelFormatType_32BGRA {
            return None; // a YUV frame from before switching back to BGRA
        }
        if CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly) != kCVReturnSuccess {
            return None;
        }
        let (w, h, stride) = (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb), CVPixelBufferGetBytesPerRow(pb));
        let base = CVPixelBufferGetBaseAddress(pb) as *const u8;
        let mut data = Vec::with_capacity(w * h * 4);
        if !base.is_null() && stride >= w * 4 {
            for y in 0..h {
                data.extend_from_slice(std::slice::from_raw_parts(base.add(y * stride), w * 4));
            }
        }
        CVPixelBufferUnlockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly);
        (data.len() == w * h * 4 && w > 0).then_some(BgraFrame { width: w as u32, height: h as u32, data, native })
    }
}

pub(super) fn describe(e: &NSError) -> String {
    format!("{} (code {})", e.localizedDescription(), e.code())
}

/// Objective-C objects handed between threads. ScreenCaptureKit's objects may be used from any
/// thread (Apple's sample code does exactly this).
pub(super) struct Sendable<T>(pub(super) T);
// SAFETY: see above; only ScreenCaptureKit objects are wrapped.
unsafe impl<T> Send for Sendable<T> {}

/// Runs an API that reports through a completion block and waits for it.
pub(super) fn wait<T: 'static>(
    what: &str,
    start: impl FnOnce(std::sync::mpsc::SyncSender<Result<T, String>>),
) -> Result<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    start(tx);
    match rx.recv_timeout(Duration::from_secs(8)) {
        Ok(r) => r.map_err(|e| anyhow!("{what}: {e}")),
        Err(_) => bail!("{what}: macOS didn't answer"),
    }
}

pub(super) fn shareable_content() -> Result<Retained<SCShareableContent>> {
    let content = wait("listing screens", |tx| {
        let block = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: both pointers are valid or null for the duration of the callback.
            let r = unsafe {
                match (Retained::retain(content), error.as_ref()) {
                    (Some(c), _) => Ok(Sendable(c)),
                    (None, Some(e)) => Err(describe(e)),
                    (None, None) => Err("no answer".into()),
                }
            };
            let _ = tx.try_send(r);
        });
        // SAFETY: the block lives until called (RcBlock is copied by the callee).
        unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&block) };
    })?;
    Ok(content.0)
}

pub struct SckCapturer {
    /// Keeps the Mac's screens from going to sleep while they're viewed.
    _awake: KeepAwake,
    stream: Retained<SCStream>,
    /// Changed when the encoder reads the GPU buffer itself (YUV instead of BGRA).
    config: Retained<SCStreamConfiguration>,
    _output: Retained<FrameOutput>,
    _queue: DispatchRetained<DispatchQueue>,
    shared: Arc<Shared>,
    size: (u32, u32),
}

// SAFETY: SCStream and our output object may be used from any thread; `shared` is Sync.
unsafe impl Send for SckCapturer {}

impl SckCapturer {
    pub fn open(index: u32, options: CaptureOptions) -> Result<Self> {
        let all = displays();
        let &(id, bounds) = all.get(index as usize).ok_or_else(|| match all.len() {
            0 => anyhow!("the Mac's screens are off (asleep or the lid is closed) and didn't wake up"),
            n => anyhow!("display {index} does not exist ({n} available)"),
        })?;
        if !permissions::status().screen_recording {
            permissions::request_screen_recording();
            bail!(permissions::SCREEN_RECORDING_MISSING);
        }
        let content = shareable_content()?;
        // SAFETY: plain property reads on a valid object.
        let display = unsafe { content.displays() }
            .iter()
            .find(|d| unsafe { d.displayID() } == id)
            .ok_or_else(|| anyhow!("ScreenCaptureKit doesn't list display {index}"))?;
        let size = capture_size(id, bounds, options.max_height);

        let shared = Arc::new(Shared::default());
        let output = FrameOutput::new(shared.clone());
        let queue = DispatchQueue::new("lanes.capture", None);
        // SAFETY: valid objects; setters take plain values; the output and queue outlive the
        // stream (they're owned by the capturer, which stops the stream on drop).
        let config = unsafe { SCStreamConfiguration::new() };
        let stream = unsafe {
            let filter =
                SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), &display, &NSArray::new());
            config.setWidth(size.0 as usize);
            config.setHeight(size.1 as usize);
            config.setPixelFormat(kCVPixelFormatType_32BGRA);
            config.setShowsCursor(options.show_cursor);
            config.setMinimumFrameInterval(CMTime::new(1, options.fps.clamp(1, 240) as i32));
            // Room for the frames the encoder still holds (two in flight, the last one sent).
            config.setQueueDepth(8);
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                Some(ProtocolObject::from_ref(&*output)),
            );
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
                .map_err(|e| anyhow!("ScreenCaptureKit: {}", describe(&e)))?;
            stream
        };
        let s = Sendable(stream.clone());
        wait("starting screen capture", move |tx| {
            let block = RcBlock::new(move |error: *mut NSError| {
                // SAFETY: valid or null for the duration of the callback.
                let r = match unsafe { error.as_ref() } {
                    None => Ok(()),
                    Some(e) if e.code() == -3801 => Err(permissions::SCREEN_RECORDING_MISSING.to_string()),
                    Some(e) => Err(describe(e)),
                };
                let _ = tx.try_send(r);
            });
            // SAFETY: the block lives until called.
            unsafe { s.0.startCaptureWithCompletionHandler(Some(&block)) };
        })?;
        lanes_core::logging::info(format!("capturing display {index} ({id}) at {}x{}", size.0, size.1));
        Ok(Self { _awake: KeepAwake::new(), stream, config, _output: output, _queue: queue, shared, size })
    }
}

impl Capturer for SckCapturer {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn capture(&mut self, timeout: Duration) -> Result<Option<BgraFrame>> {
        let deadline = Instant::now() + timeout;
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(e) = &st.stopped {
                bail!("screen capture stopped: {e}");
            }
            if let Some(f) = st.frame.take() {
                return Ok(Some(f));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            st = self.shared.ready.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// VideoToolbox reads the GPU buffer: ScreenCaptureKit then delivers YUV 4:2:0 (converted on
    /// the GPU by the window server), so the encoder skips its own colour conversion. BT.601
    /// limited range, what the viewing side converts back with.
    fn set_cpu_pixels(&mut self, needed: bool) {
        self.shared.skip_cpu.store(!needed, Ordering::Relaxed);
        // SAFETY: plain setters on our configuration; the stream applies it asynchronously.
        unsafe {
            if needed {
                self.config.setPixelFormat(kCVPixelFormatType_32BGRA);
            } else {
                self.config.setPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
                self.config.setColorMatrix(kCGDisplayStreamYCbCrMatrix_ITU_R_601_4);
            }
            self.stream.updateConfiguration_completionHandler(&self.config, None);
        }
    }

    fn delivered(&mut self) -> Option<u32> {
        Some(std::mem::take(&mut self.shared.state.lock().unwrap_or_else(|e| e.into_inner()).delivered))
    }
}

impl Drop for SckCapturer {
    fn drop(&mut self) {
        // SAFETY: stopping a started stream; no completion handler needed.
        unsafe { self.stream.stopCaptureWithCompletionHandler(None) };
    }
}
