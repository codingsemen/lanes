//! Hardware H.264 with VideoToolbox (the Mac's media engine): a few milliseconds per frame where
//! openh264 needs tens at 2560×1440, and the CPU stays free.
//!
//! Low-latency rate control, no frame reordering, constrained baseline (openh264 on the other PC
//! decodes it). While streaming, frames finish in the background: `encode` hands a frame over
//! and returns, and each finished frame goes out through `finished` the moment it's done, so the
//! next frame doesn't wait for the last one. Without `finished` (the checks), `encode` waits for
//! each frame's output itself.

use super::capture::MacPixelBuffer;
use anyhow::{Result, anyhow, bail, ensure};
use lanes_engine::Codec;
use lanes_engine::codec::Finished;
use lanes_engine::codec::{EncodedUnit, VideoEncoder};
use lanes_engine::media::BgraFrame;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMFormatDescription, CMSampleBuffer, CMTime, CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex, kCMSampleAttachmentKey_NotSync, kCMVideoCodecType_H264,
    kCMVideoCodecType_HEVC,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferPool, CVPixelBufferUnlockBaseAddress, kCVPixelBufferHeightKey,
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
    kCVPixelFormatType_32BGRA, kCVReturnSuccess,
};
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSessionSetProperty, kVTCompressionPropertyKey_AllowFrameReordering,
    kVTCompressionPropertyKey_AverageBitRate, kVTCompressionPropertyKey_ExpectedFrameRate,
    kVTCompressionPropertyKey_MaxFrameDelayCount, kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, kVTCompressionPropertyKey_ProfileLevel,
    kVTCompressionPropertyKey_RealTime, kVTEncodeFrameOptionKey_ForceKeyFrame,
    kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel, kVTProfileLevel_HEVC_Main_AutoLevel,
    kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder,
    kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
};
use std::ffi::c_void;
use std::ptr::{NonNull, null_mut};
use std::sync::mpsc;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// Frames in the media engine at once while streaming (one more where the encoder may hold a
/// frame back). More would only add delay.
const IN_FLIGHT: usize = 2;

/// How VideoToolbox is set up. Measuring at startup (`crate::frame_rate`) picks the one with the
/// least delay that reaches the highest frame rate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Tuning {
    /// The encoder may hold one frame back (more frames at once, up to a frame more delay).
    pub hold_one: bool,
    /// Without low-latency rate control.
    pub plain_rate_control: bool,
    /// Without real-time mode (the encoder doesn't pace itself).
    pub not_real_time: bool,
}

/// The setups to try, least delay first.
pub const TUNINGS: [Tuning; 4] = [
    Tuning { hold_one: false, plain_rate_control: false, not_real_time: false },
    Tuning { hold_one: true, plain_rate_control: false, not_real_time: false },
    Tuning { hold_one: true, plain_rate_control: true, not_real_time: false },
    Tuning { hold_one: true, plain_rate_control: true, not_real_time: true },
];

impl Tuning {
    pub fn bits(self) -> u8 {
        self.hold_one as u8 | (self.plain_rate_control as u8) << 1 | (self.not_real_time as u8) << 2
    }

    pub fn from_bits(b: u8) -> Self {
        Self { hold_one: b & 1 != 0, plain_rate_control: b & 2 != 0, not_real_time: b & 4 != 0 }
    }

    pub fn describe(self) -> String {
        let mut parts = vec![if self.hold_one { "holds a frame" } else { "frame by frame" }];
        if self.plain_rate_control {
            parts.push("plain rate control");
        }
        if self.not_real_time {
            parts.push("not real-time");
        }
        parts.join(", ")
    }
}

static TUNING: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// The setup new encoders use from now on.
pub fn set_tuning(t: Tuning) {
    TUNING.store(t.bits(), std::sync::atomic::Ordering::Relaxed);
}

pub fn tuning() -> Tuning {
    Tuning::from_bits(TUNING.load(std::sync::atomic::Ordering::Relaxed))
}

/// What the output callback leaves for `encode`.
#[derive(Default)]
struct Slot {
    hevc: bool,
    /// Waiting for its own output: where it's left.
    result: Mutex<Option<Result<Option<EncodedUnit>, String>>>,
    /// Frames the encoder may hold back (see `Tuning::hold_one`).
    hold: usize,
    /// Finishing in the background: where each frame goes.
    finished: Mutex<Option<mpsc::Sender<Finished>>>,
    /// Frames handed over and not yet finished.
    in_flight: Mutex<usize>,
    done: Condvar,
}

pub struct VtEncoder {
    session: CFRetained<VTCompressionSession>,
    /// Boxed: the callback gets its address, which must not move.
    slot: Box<Slot>,
    width: u32,
    height: u32,
    fps: i32,
    frame: i64,
    codec: Codec,
    /// Frames finish in the background (`finished` was asked for).
    background: bool,
}

// SAFETY: the session is only used from the thread that owns the encoder; VideoToolbox sessions
// may be used from any thread.
unsafe impl Send for VtEncoder {}

impl VtEncoder {
    pub fn new(width: u32, height: u32, fps: u32, bitrate_kbps: u32, codec: Codec) -> Result<Self> {
        Self::with_tuning(width, height, fps, bitrate_kbps, codec, tuning())
    }

    pub fn with_tuning(width: u32, height: u32, fps: u32, bitrate_kbps: u32, codec: Codec, t: Tuning) -> Result<Self> {
        let (width, height) = (width & !1, height & !1);
        ensure!(width >= 16 && height >= 16, "frame too small: {width}x{height}");
        let slot = Box::new(Slot { hevc: codec == Codec::Hevc, hold: t.hold_one as usize, ..Default::default() });
        let yes = CFBoolean::new(true);
        // SAFETY: the statics are valid CFStrings for the process' lifetime.
        let (low_latency, plain, source) = unsafe {
            (
                CFDictionary::<CFString, CFType>::from_slices(
                    &[
                        kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
                        kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder,
                    ],
                    &[yes.as_ref(), yes.as_ref()],
                ),
                CFDictionary::<CFString, CFType>::from_slices(
                    &[kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder],
                    &[yes.as_ref()],
                ),
                CFDictionary::<CFString, CFType>::from_slices(
                    &[
                        kCVPixelBufferPixelFormatTypeKey,
                        kCVPixelBufferWidthKey,
                        kCVPixelBufferHeightKey,
                        kCVPixelBufferIOSurfacePropertiesKey,
                    ],
                    &[
                        CFNumber::new_i32(kCVPixelFormatType_32BGRA as i32).as_ref(),
                        CFNumber::new_i32(width as i32).as_ref(),
                        CFNumber::new_i32(height as i32).as_ref(),
                        CFDictionary::<CFString, CFType>::from_slices(&[], &[]).as_ref(),
                    ],
                ),
            )
        };
        let codec_type = if codec == Codec::Hevc { kCMVideoCodecType_HEVC } else { kCMVideoCodecType_H264 };
        let create = |spec: &CFDictionary<CFString, CFType>| {
            let mut raw: *mut VTCompressionSession = null_mut();
            // SAFETY: valid dictionaries; the callback's refcon (the slot) outlives the session
            // (invalidated in Drop before the slot is freed).
            let status = unsafe {
                VTCompressionSession::create(
                    None,
                    width as i32,
                    height as i32,
                    codec_type,
                    Some(spec.as_opaque()),
                    Some(source.as_opaque()),
                    None,
                    Some(on_output),
                    (&*slot as *const Slot).cast_mut().cast(),
                    NonNull::from(&mut raw),
                )
            };
            (status, raw)
        };
        // Low-latency rate control where the system offers it for this codec.
        let (mut status, mut raw) = if t.plain_rate_control { (-1, null_mut()) } else { create(&low_latency) };
        if status != 0 || raw.is_null() {
            (status, raw) = create(&plain);
        }
        ensure!(status == 0 && !raw.is_null(), "VideoToolbox can't create a {} encoder (error {status})", codec.name());
        // SAFETY: created with +1 retain count.
        let session = unsafe { CFRetained::from_raw(NonNull::new(raw).expect("checked")) };

        let set = |key: &CFString, value: &CFType| -> Result<()> {
            // SAFETY: valid session, key and value.
            let status = unsafe { VTSessionSetProperty(session.as_ref(), key, Some(value)) };
            ensure!(status == 0, "VideoToolbox property {key} (error {status})");
            Ok(())
        };
        let no = CFBoolean::new(false);
        // SAFETY: the statics are valid CFStrings.
        unsafe {
            set(kVTCompressionPropertyKey_RealTime, if t.not_real_time { no.as_ref() } else { yes.as_ref() })?;
            let profile = if codec == Codec::Hevc {
                kVTProfileLevel_HEVC_Main_AutoLevel
            } else {
                kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel
            };
            set(kVTCompressionPropertyKey_ProfileLevel, profile.as_ref())?;
            set(kVTCompressionPropertyKey_AllowFrameReordering, no.as_ref())?;
            set(
                kVTCompressionPropertyKey_AverageBitRate,
                CFNumber::new_i32(bitrate_kbps.saturating_mul(1000) as i32).as_ref(),
            )?;
            set(kVTCompressionPropertyKey_ExpectedFrameRate, CFNumber::new_i32(fps as i32).as_ref())?;
            // Periodic refresh as a safety net; losses trigger explicit keyframe requests.
            set(
                kVTCompressionPropertyKey_MaxKeyFrameInterval,
                CFNumber::new_i32(fps.saturating_mul(10) as i32).as_ref(),
            )?;
            // Optional tuning: older systems may not know these.
            let _ = set(kVTCompressionPropertyKey_MaxFrameDelayCount, CFNumber::new_i32(t.hold_one as i32).as_ref());
            let _ = set(kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, yes.as_ref());
            session.prepare_to_encode_frames();
        }
        Ok(Self { session, slot, width, height, fps: fps.max(1) as i32, frame: 0, codec, background: false })
    }

    /// A pixel buffer from the session's pool with `frame` copied in (cropped to the encoder size).
    fn pixel_buffer(&self, frame: &BgraFrame) -> Result<CFRetained<CVPixelBuffer>> {
        ensure!(!frame.data.is_empty(), "frame has neither a usable GPU buffer nor pixels");
        // SAFETY: valid session.
        let pool =
            unsafe { self.session.pixel_buffer_pool() }.ok_or_else(|| anyhow!("VideoToolbox has no buffer pool"))?;
        let mut raw: *mut CVPixelBuffer = null_mut();
        // SAFETY: valid pool and out pointer.
        let status = unsafe { CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut raw)) };
        ensure!(status == kCVReturnSuccess && !raw.is_null(), "no pixel buffer from VideoToolbox (error {status})");
        // SAFETY: created with +1 retain count.
        let pb = unsafe { CFRetained::from_raw(NonNull::new(raw).expect("checked")) };
        // SAFETY: locked while writing; rows stay within both buffers.
        unsafe {
            if CVPixelBufferLockBaseAddress(&pb, CVPixelBufferLockFlags(0)) != kCVReturnSuccess {
                bail!("can't lock a VideoToolbox pixel buffer");
            }
            let (dst, stride) = (CVPixelBufferGetBaseAddress(&pb) as *mut u8, CVPixelBufferGetBytesPerRow(&pb));
            let row = (self.width as usize * 4).min(stride).min(frame.width as usize * 4);
            for y in 0..(self.height.min(frame.height) as usize) {
                let src = &frame.data[y * frame.width as usize * 4..][..row];
                std::ptr::copy_nonoverlapping(src.as_ptr(), dst.add(y * stride), row);
            }
            CVPixelBufferUnlockBaseAddress(&pb, CVPixelBufferLockFlags(0));
        }
        Ok(pb)
    }
}

/// How fast VideoToolbox set up as `t` encodes `w`×`h` here, frames finishing in the
/// background: frames per second, and milliseconds from handing a frame over to its output.
/// From the GPU, like while streaming (the pictures are made once up front).
pub fn measure(w: u32, h: u32, t: Tuning) -> Result<(f32, f32)> {
    use lanes_engine::media::{Capturer, NativeImage, SyntheticCapturer};
    let mut cap = SyntheticCapturer::new(w, h);
    let maker = VtEncoder::with_tuning(w, h, 120, 40_000, Codec::H264, t)?;
    let mut frames = Vec::new();
    for _ in 0..8 {
        let f = cap.capture(Duration::ZERO)?.ok_or_else(|| anyhow!("no test picture"))?;
        let pb = maker.pixel_buffer(&f)?;
        frames.push(BgraFrame {
            width: w,
            height: h,
            data: Vec::new(),
            native: Some(NativeImage(std::sync::Arc::new(MacPixelBuffer(pb)))),
        });
    }
    let mut enc = VtEncoder::with_tuning(w, h, 120, 40_000, Codec::H264, t)?;
    let finished = enc.finished().expect("VideoToolbox works in the background");
    enc.encode(&frames[0], true)?; // the first frame also sets it up
    enc.idle();
    finished.recv_timeout(Duration::from_secs(2)).map_err(|_| anyhow!("no first frame"))?;
    let n = 120;
    let started = Instant::now();
    let collector = std::thread::spawn(move || {
        let took: Vec<Duration> =
            (0..n).filter_map(|_| finished.recv_timeout(Duration::from_secs(2)).ok().map(|f| f.took)).collect();
        (took.len(), took.iter().sum::<Duration>())
    });
    for i in 0..n {
        enc.encode(&frames[i % frames.len()], false)?;
    }
    enc.idle(); // the frame held back, if any
    let (got, took) = collector.join().map_err(|_| anyhow!("collector failed"))?;
    let fps = got as f32 / started.elapsed().as_secs_f32();
    let latency_ms = took.as_secs_f32() * 1000.0 / got.max(1) as f32;
    Ok((fps, latency_ms))
}

impl VideoEncoder for VtEncoder {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn name(&self) -> &'static str {
        "VideoToolbox"
    }

    fn needs_cpu_pixels(&self) -> bool {
        false
    }

    fn codec(&self) -> Codec {
        self.codec
    }

    fn idle(&mut self) {
        // A frame held back would otherwise wait for the next change on screen.
        if self.slot.hold > 0 && *self.slot.in_flight.lock().unwrap_or_else(|e| e.into_inner()) > 0 {
            let all = CMTime { value: 0, timescale: 0, flags: objc2_core_media::CMTimeFlags(0), epoch: 0 };
            // SAFETY: valid session; an invalid time stamp means "all frames".
            unsafe {
                self.session.complete_frames(all);
            }
        }
    }

    fn finished(&mut self) -> Option<mpsc::Receiver<Finished>> {
        let (tx, rx) = mpsc::channel();
        *self.slot.finished.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        self.background = true;
        Some(rx)
    }

    fn encode(&mut self, frame: &BgraFrame, force_keyframe: bool) -> Result<Option<EncodedUnit>> {
        // The capture's own GPU buffer when it has the encoder's size (no copies); else a copy.
        let captured = frame
            .native
            .as_ref()
            .and_then(|n| n.0.downcast_ref::<MacPixelBuffer>())
            .filter(|_| (frame.width, frame.height) == (self.width, self.height))
            .map(|b| b.0.clone());
        let pb = match captured {
            Some(pb) => pb,
            None => self.pixel_buffer(frame)?,
        };
        // SAFETY: plain value constructors.
        let (pts, duration) = unsafe { (CMTime::new(self.frame, self.fps), CMTime::new(1, self.fps)) };
        self.frame += 1;
        let options = force_keyframe.then(|| {
            // SAFETY: valid static key.
            CFDictionary::<CFString, CFType>::from_slices(
                &[unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame }],
                &[CFBoolean::new(true).as_ref()],
            )
        });
        if self.background {
            // Wait while the media engine already has its fill (the capture keeps the newest
            // picture meanwhile).
            let until = Instant::now() + Duration::from_secs(2);
            let mut n = self.slot.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            while *n >= IN_FLIGHT + self.slot.hold {
                let left = until.saturating_duration_since(Instant::now());
                ensure!(!left.is_zero(), "VideoToolbox stopped finishing frames");
                n = self.slot.done.wait_timeout(n, left).unwrap_or_else(|e| e.into_inner()).0;
            }
            *n += 1;
        }
        // When it was handed over, for the encode time (the callback takes it back).
        let handed: *mut c_void =
            if self.background { Box::into_raw(Box::new(Instant::now())).cast() } else { null_mut() };
        // SAFETY: valid session and buffer. In the background the callback takes `handed` back;
        // otherwise the output arrives in the slot by complete_frames.
        unsafe {
            let status = self.session.encode_frame(
                &pb,
                pts,
                duration,
                options.as_deref().map(|d| d.as_opaque()),
                handed,
                null_mut(),
            );
            if status != 0 {
                if self.background {
                    // The callback won't come for this frame.
                    drop(Box::from_raw(handed.cast::<Instant>()));
                    *self.slot.in_flight.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
                }
                bail!("VideoToolbox encode (error {status})");
            }
            if self.background {
                return Ok(None);
            }
            let status = self.session.complete_frames(pts);
            ensure!(status == 0, "VideoToolbox complete (error {status})");
        }
        match self.slot.result.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some(r) => r.map_err(|e| anyhow!(e)),
            None => Ok(None),
        }
    }
}

impl Drop for VtEncoder {
    fn drop(&mut self) {
        // SAFETY: no callbacks run after invalidate returns, so the slot may go.
        unsafe { self.session.invalidate() };
    }
}

/// VideoToolbox's output callback: converts the sample to Annex B, into the slot or out through
/// `finished`.
unsafe extern "C-unwind" fn on_output(
    refcon: *mut c_void,
    frame_refcon: *mut c_void,
    status: i32,
    flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    // SAFETY: refcon is the encoder's boxed slot (see `VtEncoder::new`).
    let slot = unsafe { &*(refcon as *const Slot) };
    let result = if status != 0 {
        Err(format!("VideoToolbox encoder error {status}"))
    } else if sample.is_null() || flags.contains(VTEncodeInfoFlags::FrameDropped) {
        Ok(None)
    } else {
        // SAFETY: a valid sample buffer for the duration of the callback.
        unsafe { annex_b(&*sample, slot.hevc) }.map(Some)
    };
    if frame_refcon.is_null() {
        *slot.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        return;
    }
    // SAFETY: a background frame's refcon is the Box<Instant> `encode` leaked for it.
    let took = unsafe { Box::from_raw(frame_refcon.cast::<Instant>()) }.elapsed();
    if let Some(tx) = slot.finished.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = tx.send(Finished { unit: result, took });
    }
    let mut n = slot.in_flight.lock().unwrap_or_else(|e| e.into_inner());
    *n = n.saturating_sub(1);
    drop(n);
    slot.done.notify_one();
}

const START: [u8; 4] = [0, 0, 0, 1];

/// Length-prefixed NAL units → Annex B (start codes), with the parameter sets in front of
/// keyframes (SPS/PPS for H.264, VPS/SPS/PPS for HEVC).
unsafe fn annex_b(sample: &CMSampleBuffer, hevc: bool) -> Result<EncodedUnit, String> {
    // SAFETY (whole fn): valid sample buffer; pointers from CoreMedia are read within their sizes.
    unsafe {
        let block = sample.data_buffer().ok_or("no data in the encoded sample")?;
        let len = block.data_length();
        let mut avcc = vec![0u8; len];
        if block.copy_data_bytes(0, len, NonNull::new(avcc.as_mut_ptr().cast()).expect("non-null")) != 0 {
            return Err("can't read the encoded sample".into());
        }
        let keyframe = match sample.sample_attachments_array(false) {
            Some(a) if a.count() > 0 => {
                let dict = a.value_at_index(0) as *const CFDictionary;
                dict.as_ref()
                    .is_none_or(|d| !d.contains_ptr_key((kCMSampleAttachmentKey_NotSync as *const CFString).cast()))
            }
            _ => true,
        };
        let mut out = Vec::with_capacity(len + 64);
        let mut header_len = 4usize;
        if keyframe {
            let desc: CFRetained<CMFormatDescription> = sample.format_description().ok_or("no format description")?;
            let (mut count, mut nal_len) = (0usize, 0i32);
            let mut i = 0;
            loop {
                let (mut ptr, mut size) = (std::ptr::null(), 0usize);
                let get = if hevc {
                    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex
                } else {
                    CMVideoFormatDescriptionGetH264ParameterSetAtIndex
                };
                let s = get(&desc, i, &mut ptr, &mut size, &mut count, &mut nal_len);
                if s != 0 || ptr.is_null() {
                    break;
                }
                out.extend_from_slice(&START);
                out.extend_from_slice(std::slice::from_raw_parts(ptr, size));
                i += 1;
                if i >= count {
                    break;
                }
            }
            if nal_len > 0 {
                header_len = nal_len as usize;
            }
        }
        let mut at = 0;
        while at + header_len <= avcc.len() {
            let n = avcc[at..at + header_len].iter().fold(0usize, |n, &b| n << 8 | b as usize);
            at += header_len;
            let end = (at + n).min(avcc.len());
            out.extend_from_slice(&START);
            out.extend_from_slice(&avcc[at..end]);
            at = end;
        }
        Ok(EncodedUnit { data: out, keyframe })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lanes_engine::codec::H264Decoder;
    use lanes_engine::media::{Capturer, SyntheticCapturer};
    use std::time::Duration;

    /// VideoToolbox's output, converted to Annex B, is what openh264 on the other PC decodes.
    #[test]
    fn videotoolbox_output_decodes_with_openh264() {
        let (w, h) = (640, 360);
        let mut cap = SyntheticCapturer::new(w, h);
        let mut enc = VtEncoder::new(w, h, 60, 8000, Codec::H264).expect("VideoToolbox encoder");
        let mut dec = H264Decoder::new().unwrap();
        let mut decoded = 0;
        for i in 0..10 {
            let f = cap.capture(Duration::ZERO).unwrap().unwrap();
            let Some(unit) = enc.encode(&f, i == 0 || i == 6).unwrap() else { continue };
            if i == 0 || i == 6 {
                assert!(unit.keyframe, "frame {i} was asked to be a keyframe");
                assert_eq!(&unit.data[..4], &START, "Annex B start code");
            }
            if let Some(out) = dec.decode(&unit.data).unwrap() {
                assert_eq!((out.width, out.height), (w, h));
                decoded += 1;
            }
        }
        assert!(decoded >= 8, "openh264 decoded {decoded} of 10 frames");
    }

    /// The capture's GPU buffer goes into VideoToolbox without any pixels in `data`.
    #[test]
    fn encodes_straight_from_a_gpu_buffer() {
        use lanes_engine::media::NativeImage;
        let (w, h) = (640, 360);
        let mut cap = SyntheticCapturer::new(w, h);
        let mut enc = VtEncoder::new(w, h, 60, 8000, Codec::H264).expect("VideoToolbox encoder");
        let mut dec = H264Decoder::new().unwrap();
        let mut decoded = 0;
        for i in 0..6 {
            let f = cap.capture(Duration::ZERO).unwrap().unwrap();
            let pb = enc.pixel_buffer(&f).unwrap();
            let gpu_only = BgraFrame {
                width: w,
                height: h,
                data: Vec::new(),
                native: Some(NativeImage(std::sync::Arc::new(MacPixelBuffer(pb)))),
            };
            let Some(unit) = enc.encode(&gpu_only, i == 0).unwrap() else { continue };
            if dec.decode(&unit.data).unwrap().is_some() {
                decoded += 1;
            }
        }
        assert!(decoded >= 5, "decoded {decoded} of 6");
    }

    /// In the background, every frame comes out through `finished`, in order, and decodes.
    #[test]
    fn background_frames_come_out_in_order() {
        let (w, h) = (640, 360);
        let mut cap = SyntheticCapturer::new(w, h);
        let mut enc = VtEncoder::new(w, h, 60, 8000, Codec::H264).expect("VideoToolbox encoder");
        let finished = enc.finished().expect("VideoToolbox works in the background");
        for i in 0..12 {
            let f = cap.capture(Duration::ZERO).unwrap().unwrap();
            assert!(enc.encode(&f, i == 0).unwrap().is_none(), "the output comes through finished");
        }
        let mut dec = H264Decoder::new().unwrap();
        let mut decoded = 0;
        while let Ok(f) = finished.recv_timeout(Duration::from_secs(2)) {
            if let Some(unit) = f.unit.unwrap()
                && dec.decode(&unit.data).unwrap().is_some()
            {
                decoded += 1;
            }
            if decoded == 12 {
                break;
            }
        }
        assert!(decoded >= 10, "decoded {decoded} of 12");
    }

    /// HEVC keyframes start with the VPS, SPS and PPS (what a decoder on the PC needs first).
    #[test]
    fn hevc_keyframes_carry_their_parameter_sets() {
        let (w, h) = (640, 360);
        let mut cap = SyntheticCapturer::new(w, h);
        let Ok(mut enc) = VtEncoder::new(w, h, 60, 8000, Codec::Hevc) else {
            return eprintln!("no HEVC encoder on this Mac");
        };
        let f = cap.capture(Duration::ZERO).unwrap().unwrap();
        let unit = enc.encode(&f, true).unwrap().expect("a keyframe");
        assert!(unit.keyframe);
        // NAL unit types after each start code: 32 VPS, 33 SPS, 34 PPS come first.
        let types: Vec<u8> = unit.data.windows(5).filter(|w| w[..4] == START).map(|w| (w[4] >> 1) & 0x3F).collect();
        assert_eq!(&types[..3], &[32, 33, 34], "{types:?}");
    }
}
