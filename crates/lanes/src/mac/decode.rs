//! Hardware decoding with VideoToolbox, for a Mac viewing another PC: H.264 and HEVC in Annex B
//! (start codes, parameter sets in front of keyframes) become BGRA pixel buffers backed by an
//! IOSurface, which a lane window shows without a copy.
//!
//! Each unit is decoded synchronously (the callback fills a slot before `decode` returns), like
//! the encoder. New parameter sets (another size after the host switched) make a new session.

use super::capture::MacPixelBuffer;
use anyhow::{Result, bail, ensure};
use lanes_engine::Codec;
use lanes_engine::codec::VideoDecoder;
use lanes_engine::media::{BgraFrame, NativeImage};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMTime, CMVideoFormatDescriptionCreateFromH264ParameterSets,
    CMVideoFormatDescriptionCreateFromHEVCParameterSets,
};
use objc2_core_video::{
    CVImageBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_32BGRA,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord, VTDecompressionSession,
    VTSessionSetProperty, kVTDecompressionPropertyKey_RealTime,
};
use std::ffi::c_void;
use std::ptr::{NonNull, null, null_mut};
use std::sync::{Arc, Mutex};

/// What the output callback leaves for `decode`.
#[derive(Default)]
struct Slot {
    result: Mutex<Option<Result<CFRetained<CVImageBuffer>, i32>>>,
}

pub struct VtDecoder {
    codec: Codec,
    /// The parameter sets the session was made for (SPS/PPS, or VPS/SPS/PPS).
    params: Vec<Vec<u8>>,
    format: Option<CFRetained<CMFormatDescription>>,
    session: Option<CFRetained<VTDecompressionSession>>,
    /// Boxed: the callback gets its address, which must not move.
    slot: Box<Slot>,
}

// SAFETY: used from one decoder thread at a time; VideoToolbox sessions may be used from any thread.
unsafe impl Send for VtDecoder {}

impl VtDecoder {
    pub fn new(codec: Codec) -> Self {
        Self { codec, params: Vec::new(), format: None, session: None, slot: Box::default() }
    }

    /// A new format description and session for these parameter sets.
    fn open(&mut self, params: Vec<Vec<u8>>) -> Result<()> {
        self.close();
        let pointers: Vec<NonNull<u8>> = params.iter().map(|p| NonNull::from(&p[..]).cast()).collect();
        let sizes: Vec<usize> = params.iter().map(|p| p.len()).collect();
        let mut format: *const CMFormatDescription = null();
        // SAFETY: arrays of `params.len()` pointers and sizes into live byte vectors.
        let status = unsafe {
            if self.codec == Codec::Hevc {
                CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    None,
                    params.len(),
                    NonNull::from(&pointers[..]).cast(),
                    NonNull::from(&sizes[..]).cast(),
                    4,
                    None,
                    NonNull::from(&mut format),
                )
            } else {
                CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    None,
                    params.len(),
                    NonNull::from(&pointers[..]).cast(),
                    NonNull::from(&sizes[..]).cast(),
                    4,
                    NonNull::from(&mut format),
                )
            }
        };
        ensure!(status == 0 && !format.is_null(), "the stream's parameter sets don't parse (error {status})");
        // SAFETY: created with +1 retain count.
        let format = unsafe { CFRetained::from_raw(NonNull::new(format.cast_mut()).expect("checked")) };
        // BGRA in an IOSurface: what a layer shows directly.
        // SAFETY: the statics are valid CFStrings.
        let attributes = unsafe {
            CFDictionary::<CFString, CFType>::from_slices(
                &[kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferIOSurfacePropertiesKey],
                &[
                    CFNumber::new_i32(kCVPixelFormatType_32BGRA as i32).as_ref(),
                    CFDictionary::<CFString, CFType>::from_slices(&[], &[]).as_ref(),
                ],
            )
        };
        let record = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(on_decoded),
            decompressionOutputRefCon: (&*self.slot as *const Slot).cast_mut().cast(),
        };
        let mut raw: *mut VTDecompressionSession = null_mut();
        // SAFETY: valid format and attributes; the slot outlives the session (closed first).
        let status = unsafe {
            VTDecompressionSession::create(
                None,
                &format,
                None,
                Some(attributes.as_opaque()),
                &record,
                NonNull::from(&mut raw),
            )
        };
        ensure!(
            status == 0 && !raw.is_null(),
            "VideoToolbox can't decode this {} stream (error {status})",
            self.codec.name()
        );
        // SAFETY: created with +1 retain count.
        let session = unsafe { CFRetained::from_raw(NonNull::new(raw).expect("checked")) };
        // SAFETY: valid session, key and value.
        unsafe {
            VTSessionSetProperty(
                session.as_ref(),
                kVTDecompressionPropertyKey_RealTime,
                Some(CFBoolean::new(true).as_ref()),
            );
        }
        self.params = params;
        self.format = Some(format);
        self.session = Some(session);
        Ok(())
    }

    fn close(&mut self) {
        if let Some(s) = self.session.take() {
            // SAFETY: valid session; no decode is running (same thread).
            unsafe { s.invalidate() };
        }
        self.format = None;
    }
}

impl Drop for VtDecoder {
    fn drop(&mut self) {
        self.close();
    }
}

impl VideoDecoder for VtDecoder {
    fn name(&self) -> String {
        "VideoToolbox (hardware)".into()
    }

    fn decode(&mut self, unit: &[u8]) -> Result<Option<BgraFrame>> {
        let hevc = self.codec == Codec::Hevc;
        let nals = nal_units(unit);
        let params: Vec<Vec<u8>> = nals.iter().filter(|n| is_parameter_set(n, hevc)).map(|n| n.to_vec()).collect();
        if !params.is_empty() && params != self.params {
            self.open(params)?;
        }
        let (Some(format), Some(session)) = (&self.format, &self.session) else {
            return Ok(None); // waiting for a keyframe with its parameter sets
        };
        // Everything else, length-prefixed (what VideoToolbox reads).
        let mut avcc = Vec::with_capacity(unit.len() + 16);
        for n in nals.iter().filter(|n| !is_parameter_set(n, hevc) && !is_delimiter(n, hevc)) {
            avcc.extend_from_slice(&(n.len() as u32).to_be_bytes());
            avcc.extend_from_slice(n);
        }
        if avcc.is_empty() {
            return Ok(None);
        }
        // SAFETY (block): CoreMedia copies `avcc` into its own block; all pointers are valid.
        let sample = unsafe {
            let mut block: *mut CMBlockBuffer = null_mut();
            let status = CMBlockBuffer::create_with_memory_block(
                None,
                null_mut(),
                avcc.len(),
                None,
                null(),
                0,
                avcc.len(),
                0,
                NonNull::from(&mut block),
            );
            ensure!(status == 0 && !block.is_null(), "can't make a block buffer (error {status})");
            let block = CFRetained::from_raw(NonNull::new(block).expect("checked"));
            let status = CMBlockBuffer::replace_data_bytes(
                NonNull::new(avcc.as_mut_ptr().cast()).expect("non-empty"),
                &block,
                0,
                avcc.len(),
            );
            ensure!(status == 0, "can't fill the block buffer (error {status})");
            let mut sample: *mut CMSampleBuffer = null_mut();
            let size = avcc.len();
            let status = CMSampleBuffer::create_ready(
                None,
                Some(&block),
                Some(format),
                1,
                0,
                null(),
                1,
                &size,
                NonNull::from(&mut sample),
            );
            ensure!(status == 0 && !sample.is_null(), "can't make a sample buffer (error {status})");
            CFRetained::from_raw(NonNull::new(sample).expect("checked"))
        };
        *self.slot.result.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let mut info = VTDecodeInfoFlags::empty();
        // SAFETY: valid session and sample; synchronous (no async flag), then waited for anyway.
        let status = unsafe {
            let s = session.decode_frame(&sample, VTDecodeFrameFlags::empty(), null_mut(), &mut info);
            session.wait_for_asynchronous_frames();
            s
        };
        if status != 0 {
            // A damaged frame: the next keyframe (asked for on loss) repairs the picture.
            bail!("VideoToolbox decode error {status}");
        }
        match self.slot.result.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some(Ok(image)) => {
                let (w, h) = (CVPixelBufferGetWidth(&image), CVPixelBufferGetHeight(&image));
                Ok(Some(BgraFrame {
                    width: w as u32,
                    height: h as u32,
                    data: Vec::new(),
                    native: Some(NativeImage(Arc::new(MacPixelBuffer(image)))),
                }))
            }
            Some(Err(status)) => bail!("VideoToolbox decode error {status}"),
            None => Ok(None),
        }
    }
}

/// VideoToolbox's output callback: keeps the decoded image (or the error) in the slot.
unsafe extern "C-unwind" fn on_decoded(
    refcon: *mut c_void,
    _frame_refcon: *mut c_void,
    status: i32,
    _flags: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    _pts: CMTime,
    _duration: CMTime,
) {
    // SAFETY: refcon is the decoder's boxed slot (see `VtDecoder::open`).
    let slot = unsafe { &*(refcon as *const Slot) };
    let result = match NonNull::new(image) {
        // SAFETY: a valid image for the callback; retained to keep it.
        Some(image) if status == 0 => Ok(unsafe { CFRetained::retain(image) }),
        _ => Err(if status == 0 { -1 } else { status }),
    };
    *slot.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
}

/// The NAL units of an Annex B unit (without their start codes).
pub fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map_or(data.len(), |&next| next - 3);
        // A 4-byte start code leaves a zero in front of the next one; trailing zeros aren't data.
        while end > s && data[end - 1] == 0 {
            end -= 1;
        }
        if end > s {
            out.push(&data[s..end]);
        }
    }
    out
}

fn nal_type(nal: &[u8], hevc: bool) -> u8 {
    if hevc { (nal[0] >> 1) & 0x3F } else { nal[0] & 0x1F }
}

/// SPS/PPS (H.264), VPS/SPS/PPS (HEVC).
fn is_parameter_set(nal: &[u8], hevc: bool) -> bool {
    let t = nal_type(nal, hevc);
    if hevc { (32..=34).contains(&t) } else { t == 7 || t == 8 }
}

/// Access unit delimiters carry nothing to decode.
fn is_delimiter(nal: &[u8], hevc: bool) -> bool {
    nal_type(nal, hevc) == if hevc { 35 } else { 9 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_annex_b_with_both_start_codes() {
        let data = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4, 5];
        assert_eq!(nal_units(&data), vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 4, 5][..]]);
        assert!(is_parameter_set(&[0x67], false) && is_parameter_set(&[0x68], false));
        assert!(!is_parameter_set(&[0x65], false));
        assert!(is_parameter_set(&[0x40, 1], true) && is_parameter_set(&[0x42, 1], true));
    }

    /// A keyframe from the Mac's own encoder decodes back to a picture of the same size.
    #[test]
    fn decodes_what_videotoolbox_encodes() {
        use lanes_engine::codec::VideoEncoder;
        use lanes_engine::media::{Capturer, SyntheticCapturer};
        for codec in [Codec::H264, Codec::Hevc] {
            let mut cap = SyntheticCapturer::new(640, 360);
            let mut enc = super::super::encode::VtEncoder::new(640, 360, 30, 4000, codec).unwrap();
            let mut dec = VtDecoder::new(codec);
            let mut shown = 0;
            for i in 0..6 {
                let frame = cap.capture(std::time::Duration::from_millis(50)).unwrap().unwrap();
                if let Some(unit) = enc.encode(&frame, i == 0).unwrap()
                    && let Some(out) = dec.decode(&unit.data).unwrap()
                {
                    assert_eq!((out.width, out.height), (640, 360));
                    assert!(out.native.is_some());
                    shown += 1;
                }
            }
            assert!(shown >= 4, "{codec:?}: decoded {shown} of 6");
        }
    }
}
