//! The camera (the first video capture device), read with Media Foundation's source reader.
//! The reader converts whatever the camera delivers (MJPEG, YUY2, NV12) to BGRA; a size up to
//! 1280×720 at 25+ fps is picked when the camera offers one.

use anyhow::{Context, Result, anyhow, bail};
use lanes_engine::media::{BgraFrame, Capturer};
use std::time::Duration;
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFActivate, IMFAttributes, IMFMediaSource, IMFMediaType, IMFSample, IMFSourceReader,
    MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_VERSION, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources, MFMediaType_Video, MFSTARTUP_NOSOCKET, MFStartup,
    MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::core::{Interface, PWSTR};

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

pub struct Camera {
    reader: IMFSourceReader,
    source: IMFMediaSource,
    size: (u32, u32),
}

// SAFETY: the reader and source are free-threaded COM objects (Media Foundation, MTA); the
// camera is used by one thread at a time.
unsafe impl Send for Camera {}

impl Camera {
    /// Opens the camera named `wanted` (None or not found: the first one) at its largest
    /// picture up to `max_height` (16:9 wide at most).
    pub fn open(wanted: Option<&str>, max_height: u32) -> Result<Self> {
        // SAFETY: COM/MF initialization for this thread; every call gets valid arguments and
        // the device list is freed with CoTaskMemFree.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
            let devices = video_devices()?;
            let named = |d: &IMFActivate| friendly_name(d).unwrap_or_else(|| "camera".into());
            let device = wanted
                .filter(|w| !w.is_empty())
                .and_then(|w| devices.iter().find(|d| named(d) == w))
                .or_else(|| {
                    if let Some(w) = wanted.filter(|w| !w.is_empty()) {
                        lanes_core::logging::warn(format!("camera: {w} isn't there; using the first one"));
                    }
                    devices.first()
                })
                .ok_or_else(|| anyhow!("this PC has no camera"))?;
            let name = named(device);
            let source: IMFMediaSource = device
                .ActivateObject()
                .map_err(|e| anyhow!("can't open {name} (Windows privacy settings → Camera → desktop apps?): {e}"))?;
            let mut rattrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut rattrs, 1)?;
            let rattrs = rattrs.context("no attributes")?;
            rattrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            let reader = MFCreateSourceReaderFromMediaSource(&source, &rattrs)?;
            // The camera's own format closest to MAX, then BGRA of that size.
            let max_height = max_height.clamp(360, 2160);
            let native = best_native_type(&reader, (max_height * 16 / 9, max_height))?;
            reader.SetCurrentMediaType(STREAM, None, &native).context("camera format")?;
            let packed = native.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let size = ((packed >> 32) as u32, packed as u32);
            let out: IMFMediaType = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, packed)?;
            if let Ok(rate) = native.GetUINT64(&MF_MT_FRAME_RATE) {
                out.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            }
            reader.SetCurrentMediaType(STREAM, None, &out).context("converting the camera's picture")?;
            reader.SetStreamSelection(STREAM, true)?;
            lanes_core::logging::info(format!("camera: {name}, {}x{}", size.0, size.1));
            Ok(Self { reader, source, size })
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // SAFETY: stops the device (the camera light goes off).
        let _ = unsafe { self.source.Shutdown() };
    }
}

impl Capturer for Camera {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Waits for the next picture (the camera's own pace).
    fn capture(&mut self, _timeout: Duration) -> Result<Option<BgraFrame>> {
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        // SAFETY: synchronous read; the buffer is locked while copied and unlocked after.
        unsafe {
            let (mut flags, mut sample) = (0u32, None::<IMFSample>);
            self.reader.ReadSample(STREAM, 0, None, Some(&mut flags as *mut u32), None, Some(&mut sample as *mut _))?;
            if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32 != 0 {
                bail!("the camera stopped");
            }
            let Some(sample) = sample else { return Ok(None) };
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut data = vec![0u8; w * h * 4];
            if let Ok(b2) = buffer.cast::<IMF2DBuffer>() {
                let (mut line0, mut pitch) = (std::ptr::null_mut(), 0i32);
                b2.Lock2D(&mut line0, &mut pitch)?;
                for y in 0..h {
                    let src = std::slice::from_raw_parts(line0.offset(y as isize * pitch as isize), w * 4);
                    data[y * w * 4..(y + 1) * w * 4].copy_from_slice(src);
                }
                b2.Unlock2D()?;
            } else {
                let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                buffer.Lock(&mut p, None, Some(&mut len))?;
                let n = data.len().min(len as usize);
                data[..n].copy_from_slice(std::slice::from_raw_parts(p, n));
                buffer.Unlock()?;
            }
            // RGB32 leaves the fourth byte undefined: opaque.
            data.as_chunks_mut::<4>().0.iter_mut().for_each(|px| px[3] = 255);
            Ok(Some(BgraFrame::new(w as u32, h as u32, data)))
        }
    }
}

/// The cameras' names.
pub fn devices() -> Vec<String> {
    // SAFETY: COM/MF setup for this thread; plain enumeration.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
        video_devices().map(|d| d.iter().filter_map(|a| friendly_name(a)).collect()).unwrap_or_default()
    }
}

/// The video capture devices.
///
/// # Safety
/// COM and Media Foundation must be started on this thread.
unsafe fn video_devices() -> Result<Vec<IMFActivate>> {
    // SAFETY: as the caller ensures; the list is freed with CoTaskMemFree.
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.context("no attributes")?;
        attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let (mut list, mut count) = (std::ptr::null_mut::<Option<IMFActivate>>(), 0u32);
        MFEnumDeviceSources(&attrs, &mut list, &mut count)?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        let items = std::slice::from_raw_parts_mut(list, count as usize);
        let found = items.iter_mut().filter_map(Option::take).collect();
        CoTaskMemFree(Some(list.cast()));
        Ok(found)
    }
}

/// The camera's format with the largest picture up to `max` at 25 fps or more (else the first).
///
/// # Safety
/// `reader` must be valid on this thread.
unsafe fn best_native_type(reader: &IMFSourceReader, max: (u32, u32)) -> Result<IMFMediaType> {
    let mut best: Option<(u64, IMFMediaType)> = None;
    let mut first = None;
    for i in 0.. {
        // SAFETY: as the caller ensures; an index past the end ends the list.
        let Ok(t) = (unsafe { reader.GetNativeMediaType(STREAM, i) }) else { break };
        // SAFETY: attribute reads on a valid media type.
        let (size, rate) =
            unsafe { (t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0), t.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0)) };
        let (w, h) = ((size >> 32) as u32, size as u32);
        let fps = (rate >> 32) as f64 / (rate as u32).max(1) as f64;
        if first.is_none() {
            first = Some(t.clone());
        }
        if w == 0 || w > max.0 || h > max.1 || fps < 24.5 {
            continue;
        }
        let area = w as u64 * h as u64;
        if best.as_ref().is_none_or(|(a, _)| area > *a) {
            best = Some((area, t));
        }
    }
    best.map(|(_, t)| t).or(first).ok_or_else(|| anyhow!("the camera offers no picture format"))
}

/// # Safety
/// `device` must be valid on this thread.
unsafe fn friendly_name(device: &IMFActivate) -> Option<String> {
    let (mut p, mut len) = (PWSTR::null(), 0u32);
    // SAFETY: as the caller ensures; the string is freed with CoTaskMemFree.
    unsafe {
        device.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &mut p, &mut len).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0.cast()));
        s
    }
}
