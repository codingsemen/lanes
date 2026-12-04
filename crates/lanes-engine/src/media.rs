//! Seams between the engine and the platform (screen capture, input injection, display).

use crate::InputEvent;
use crate::codec::{EncodedUnit, H264Encoder, VideoEncoder};
use anyhow::Result;
use lanes_proto::msg::Welcome;
use lanes_proto::msg::{Codec, EncoderChoice};
use std::sync::Arc;
use std::time::Duration;

/// Tightly packed 32-bit BGRA pixels (stride = width * 4).
#[derive(Clone, PartialEq, Eq)]
pub struct BgraFrame {
    pub width: u32,
    pub height: u32,
    /// Empty when the capturer was told no CPU copy is needed (`Capturer::set_cpu_pixels`).
    pub data: Vec<u8>,
    /// The platform's own image (the Mac's GPU pixel buffer), for encoders that read it directly.
    pub native: Option<NativeImage>,
}

impl BgraFrame {
    pub fn new(width: u32, height: u32, data: Vec<u8>) -> Self {
        Self { width, height, data, native: None }
    }
}

/// A platform image handle (downcast by the platform's own encoder).
#[derive(Clone)]
pub struct NativeImage(pub Arc<dyn std::any::Any + Send + Sync>);

impl PartialEq for NativeImage {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for NativeImage {}

impl std::fmt::Debug for BgraFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BgraFrame({}x{})", self.width, self.height)
    }
}

/// One host display.
pub trait Capturer: Send {
    fn size(&self) -> (u32, u32);
    /// Waits up to `timeout` for a new image. `None` = the screen did not change.
    fn capture(&mut self, timeout: Duration) -> Result<Option<BgraFrame>>;
    /// Images the system delivered since the last call (some may have been replaced by newer
    /// ones before `capture` took them); `None` if the platform can't tell.
    fn delivered(&mut self) -> Option<u32> {
        None
    }
    /// Whether frames need their pixels in `data` (false: the encoder reads `native`).
    fn set_cpu_pixels(&mut self, _needed: bool) {}
}

/// What a lane's encoder should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderSpec {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub codec: Codec,
    pub choice: EncoderChoice,
}

/// How a display should be captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureOptions {
    /// Largest height (aspect kept); 0 = the display's own size. Platforms that can't scale
    /// cheaply may ignore it.
    pub max_height: u32,
    pub fps: u32,
    /// Draw the mouse pointer into the image.
    pub show_cursor: bool,
    /// If the display doesn't exist, make a virtual screen of this size (pixels) where the
    /// platform can; None: a missing display is an error.
    pub virtual_size: Option<(u32, u32)>,
    /// Where to put a virtual screen relative to lane 1's screen (see `DesktopRequest::place`).
    pub place: Option<(i32, i32)>,
    /// Mirror the platform's own screens onto this (virtual) screen.
    pub mirror_own: bool,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self { max_height: 0, fps: 60, show_cursor: true, virtual_size: None, place: None, mirror_own: false }
    }
}

pub trait InputInjector: Send {
    /// `display` is the host display of the event's desktop (for absolute mouse moves).
    fn inject(&mut self, event: &InputEvent, display: Option<u32>);
}

/// The host's sound: 48 kHz stereo, interleaved 16-bit samples (`lanes_proto::audio`).
pub trait AudioSource: Send {
    /// Waits up to `timeout` for more samples; `None` if none came.
    fn read(&mut self, timeout: Duration) -> Result<Option<Vec<i16>>>;
}

/// Sound arriving from the viewer (its microphone): 48 kHz stereo, interleaved 16-bit samples.
pub trait AudioSink: Send {
    fn play(&mut self, samples: &[i16]);
    /// Where it goes, as the viewer's user should look for it ("BlackHole 2ch").
    fn name(&self) -> String {
        "the virtual microphone".into()
    }
}

/// Pictures arriving from the viewer (its camera).
pub trait VideoSink: Send {
    fn show(&mut self, frame: &BgraFrame);
    /// Where it goes, as the viewer's user should look for it ("OBS Virtual Camera").
    fn name(&self) -> String {
        "the virtual camera".into()
    }
    /// Whether an app uses the camera now (asked about once a second when the viewer sends its
    /// camera only then); None: can't tell (the camera is always wanted).
    fn wanted(&mut self) -> Option<bool> {
        None
    }
}

/// What the host needs from the operating system.
pub trait HostPlatform: Send + Sync + 'static {
    fn open_display(&self, index: u32, options: CaptureOptions) -> Result<Box<dyn Capturer>>;
    fn input(&self) -> Box<dyn InputInjector>;
    /// The system's sound output, for streaming it.
    fn audio(&self) -> Result<Box<dyn AudioSource>> {
        anyhow::bail!("this system can't capture its sound yet")
    }
    /// Where the viewer's microphone goes (a virtual microphone other apps can pick). The error
    /// is shown to the viewer.
    fn mic(&self) -> Result<Box<dyn AudioSink>> {
        anyhow::bail!("this PC can't use your microphone yet")
    }
    /// Where the viewer's camera goes (a camera other apps can pick); `from` names the viewer.
    /// The error is shown to the viewer.
    fn camera(&self, from: &str) -> Result<Box<dyn VideoSink>> {
        let _ = from;
        anyhow::bail!("this PC can't use your camera yet")
    }
    /// The clipboard, for sharing its text with the viewer; None: not shared.
    fn clipboard(&self) -> Option<crate::clipboard::ClipboardSource> {
        None
    }
    /// The video encoder for a lane. Platforms with a hardware encoder use it unless software is
    /// asked for; without one (or for a codec it can't do) it's openh264, H.264. The encoder
    /// tells which codec it produces.
    fn encoder(&self, spec: EncoderSpec) -> Result<Box<dyn VideoEncoder>> {
        Ok(Box::new(H264Encoder::new(spec.width, spec.height, spec.fps, spec.bitrate_kbps)?))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SessionStats {
    pub fps: f32,
    pub kbps: f32,
    pub rtt_ms: f32,
    pub frames_lost: u64,
    pub chunks_recovered: u64,
    pub decode_ms: f32,
    /// The host's average encode time (slowest lane).
    pub encode_ms: f32,
}

/// Where the client puts what it receives. Called from network/decoder threads.
pub trait FrameSink: Send + Sync + 'static {
    fn on_welcome(&self, welcome: &Welcome);
    fn on_frame(&self, desktop: u8, frame: BgraFrame);
    fn on_notice(&self, _message: &str) {}
    /// The host asks its user to allow this PC; show `code` so they can compare.
    fn on_pairing(&self, _code: u32) {}
    fn on_stats(&self, _stats: &SessionStats) {}
    /// Sound from the host: 48 kHz stereo, interleaved (`lanes_proto::audio`).
    fn on_audio(&self, _samples: &[i16]) {}
}

/// Animated test pattern: works on any OS (CLI `host --synthetic`, tests).
pub struct SyntheticCapturer {
    width: u32,
    height: u32,
    tick: u32,
}

impl SyntheticCapturer {
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height, tick: 0 }
    }
}

impl Capturer for SyntheticCapturer {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn capture(&mut self, _timeout: Duration) -> Result<Option<BgraFrame>> {
        let (w, h) = (self.width as usize, self.height as usize);
        let bar = (self.tick as usize * 8) % w.max(1);
        let mut data = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let on_bar = x >= bar && x < bar + w / 20 + 1;
                let (b, g, r) = if on_bar { (255, 255, 255) } else { (160, (y * 255 / h) as u8, (x * 255 / w) as u8) };
                data[i..i + 4].copy_from_slice(&[b, g, r, 255]);
            }
        }
        self.tick = self.tick.wrapping_add(1);
        Ok(Some(BgraFrame::new(self.width, self.height, data)))
    }
}

/// Host platform without a real screen: synthetic displays; input goes to an optional callback.
pub struct SyntheticPlatform {
    pub displays: Vec<(u32, u32)>,
    pub on_input: Option<Arc<dyn Fn(InputEvent) + Send + Sync>>,
    /// Counts the viewer's microphone samples; None: no microphone here.
    pub mic_heard: Option<Arc<std::sync::atomic::AtomicUsize>>,
    /// Counts the viewer's camera pictures; None: no camera here.
    pub camera_seen: Option<Arc<std::sync::atomic::AtomicUsize>>,
    /// Whether an "app" uses the camera; None: can't tell.
    pub camera_used: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// The clipboard shared with viewers; None: not shared.
    pub clipboard: Option<crate::clipboard::MemoryClipboard>,
    /// Encode like a hardware encoder: in the background, several frames at once.
    pub background_encoder: bool,
}

impl HostPlatform for SyntheticPlatform {
    fn open_display(&self, index: u32, _options: CaptureOptions) -> Result<Box<dyn Capturer>> {
        let (w, h) = *self
            .displays
            .get(index as usize)
            .ok_or_else(|| anyhow::anyhow!("display {index} does not exist ({} available)", self.displays.len()))?;
        Ok(Box::new(SyntheticCapturer::new(w, h)))
    }

    fn input(&self) -> Box<dyn InputInjector> {
        Box::new(CallbackInjector(self.on_input.clone()))
    }

    fn audio(&self) -> Result<Box<dyn AudioSource>> {
        Ok(tone())
    }

    fn mic(&self) -> Result<Box<dyn AudioSink>> {
        let heard = self.mic_heard.clone().ok_or_else(|| anyhow::anyhow!("no microphone here"))?;
        Ok(Box::new(CountingSink(heard)))
    }

    fn camera(&self, _from: &str) -> Result<Box<dyn VideoSink>> {
        let seen = self.camera_seen.clone().ok_or_else(|| anyhow::anyhow!("no camera here"))?;
        Ok(Box::new(TestCamera { seen, used: self.camera_used.clone() }))
    }

    fn clipboard(&self) -> Option<crate::clipboard::ClipboardSource> {
        let clip = self.clipboard.clone()?;
        Some(Arc::new(move || Ok(Box::new(clip.clone()) as Box<dyn crate::clipboard::Clipboard>)))
    }

    fn encoder(&self, spec: EncoderSpec) -> Result<Box<dyn VideoEncoder>> {
        let encoder = H264Encoder::new(spec.width, spec.height, spec.fps, spec.bitrate_kbps)?;
        Ok(if self.background_encoder { Box::new(BackgroundEncoder::new(encoder)) } else { Box::new(encoder) })
    }
}

/// openh264 on its own thread, handing frames out through `finished` a few milliseconds later,
/// like VideoToolbox does (for the tests of that path).
pub struct BackgroundEncoder {
    size: (u32, u32),
    to_worker: Option<std::sync::mpsc::Sender<(BgraFrame, bool, std::time::Instant)>>,
    finished: Option<std::sync::mpsc::Receiver<crate::codec::Finished>>,
}

impl BackgroundEncoder {
    pub fn new(mut encoder: H264Encoder) -> Self {
        let size = encoder.size();
        let (to_worker, frames) = std::sync::mpsc::channel::<(BgraFrame, bool, std::time::Instant)>();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for (frame, key, handed) in frames {
                std::thread::sleep(std::time::Duration::from_millis(3));
                let unit = encoder.encode(&frame, key).map_err(|e| format!("{e:#}"));
                if done.send(crate::codec::Finished { unit, took: handed.elapsed() }).is_err() {
                    return;
                }
            }
        });
        Self { size, to_worker: Some(to_worker), finished: Some(finished) }
    }
}

impl VideoEncoder for BackgroundEncoder {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn encode(&mut self, frame: &BgraFrame, force_keyframe: bool) -> Result<Option<EncodedUnit>> {
        let worker = self.to_worker.as_ref().ok_or_else(|| anyhow::anyhow!("encoder stopped"))?;
        worker
            .send((frame.clone(), force_keyframe, std::time::Instant::now()))
            .map_err(|_| anyhow::anyhow!("encoder stopped"))?;
        Ok(None)
    }

    fn name(&self) -> &'static str {
        "openh264 (background)"
    }

    fn finished(&mut self) -> Option<std::sync::mpsc::Receiver<crate::codec::Finished>> {
        self.finished.take()
    }
}

struct TestCamera {
    seen: Arc<std::sync::atomic::AtomicUsize>,
    used: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl VideoSink for TestCamera {
    fn show(&mut self, _frame: &BgraFrame) {
        self.seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    fn wanted(&mut self) -> Option<bool> {
        self.used.as_ref().map(|u| u.load(std::sync::atomic::Ordering::Relaxed))
    }
}

struct CountingSink(Arc<std::sync::atomic::AtomicUsize>);

impl AudioSink for CountingSink {
    fn play(&mut self, samples: &[i16]) {
        self.0.fetch_add(samples.len(), std::sync::atomic::Ordering::Relaxed);
    }
}

/// A 440 Hz tone, delivered in 10 ms pieces at real-time pace (a stand-in sound or microphone).
pub fn tone() -> Box<dyn AudioSource> {
    Box::new(SyntheticTone { phase: 0 })
}

struct SyntheticTone {
    phase: u32,
}

impl AudioSource for SyntheticTone {
    fn read(&mut self, _timeout: Duration) -> Result<Option<Vec<i16>>> {
        std::thread::sleep(Duration::from_millis(10));
        let mut out = Vec::with_capacity(960);
        for _ in 0..480 {
            let t = self.phase as f32 / 48_000.0;
            let v = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            out.extend([v, v]);
            self.phase = self.phase.wrapping_add(1);
        }
        Ok(Some(out))
    }
}

struct CallbackInjector(Option<Arc<dyn Fn(InputEvent) + Send + Sync>>);

impl InputInjector for CallbackInjector {
    fn inject(&mut self, event: &InputEvent, _display: Option<u32>) {
        if let Some(f) = &self.0 {
            f(*event);
        }
    }
}
