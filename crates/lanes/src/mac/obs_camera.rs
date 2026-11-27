//! The viewing PC's camera straight into "OBS Virtual Camera": OBS's camera extension (signed by
//! OBS, installed once by starting OBS's virtual camera) has a sink stream that accepts pictures
//! from any app, the way OBS itself feeds it. OBS doesn't have to run. Apps on the Mac pick
//! "OBS Virtual Camera".
//!
//! Not an official OBS interface: if OBS changes its extension, this needs adjusting. The
//! extension's picture is 1920×1080 BGRA; the camera picture is scaled into it (letterboxed if
//! its shape differs).

use anyhow::{Result, anyhow, bail};
use lanes_engine::media::{BgraFrame, VideoSink};
use std::ffi::{c_char, c_void};

/// The device id OBS gives its camera (`VIRTUALCAM_DEVICE_UUID` in OBS's build presets).
const OBS_DEVICE_UID: &str = "7626645E-4425-469E-9D8B-97E0FA59AC75";
const SIZE: (usize, usize) = (1920, 1080);

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}
const SYSTEM_OBJECT: u32 = 1;
const HARDWARE_DEVICES: u32 = fourcc(b"dev#");
const SCOPE_GLOBAL: u32 = fourcc(b"glob");
const ELEMENT_MAIN: u32 = 0;
const DEVICE_UID: u32 = fourcc(b"uid ");
const DEVICE_STREAMS: u32 = fourcc(b"stm#");
const PIXEL_BGRA: u32 = fourcc(b"BGRA");
/// The device runs in some process (any app, or Lanes' own feed).
const RUNNING_SOMEWHERE: u32 = fourcc(b"gone");
/// The device runs in this process.
const RUNNING_HERE: u32 = fourcc(b"goin");
const UTF8: u32 = 0x0800_0100;

#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CmTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

#[repr(C)]
struct Timing {
    duration: CmTime,
    presentation: CmTime,
    decode: CmTime,
}

#[repr(C)]
struct VImageBuffer {
    data: *mut c_void,
    height: usize,
    width: usize,
    row_bytes: usize,
}

type Ref = *mut c_void;

#[link(name = "CoreMediaIO", kind = "framework")]
unsafe extern "C" {
    fn CMIOObjectGetPropertyDataSize(id: u32, a: *const Address, qs: u32, q: *const c_void, size: *mut u32) -> i32;
    fn CMIOObjectGetPropertyData(
        id: u32,
        a: *const Address,
        qs: u32,
        q: *const c_void,
        size: u32,
        used: *mut u32,
        data: *mut c_void,
    ) -> i32;
    fn CMIOStreamCopyBufferQueue(
        stream: u32,
        altered: Option<unsafe extern "C" fn(u32, *mut c_void, *mut c_void)>,
        refcon: *mut c_void,
        queue: *mut Ref,
    ) -> i32;
    fn CMIODeviceStartStream(device: u32, stream: u32) -> i32;
    fn CMIODeviceStopStream(device: u32, stream: u32) -> i32;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMSimpleQueueEnqueue(queue: Ref, element: *const c_void) -> i32;
    fn CMSimpleQueueGetCount(queue: Ref) -> i32;
    fn CMSimpleQueueGetCapacity(queue: Ref) -> i32;
    fn CMVideoFormatDescriptionCreate(alloc: Ref, codec: u32, w: i32, h: i32, ext: Ref, out: *mut Ref) -> i32;
    fn CMSampleBufferCreateForImageBuffer(
        alloc: Ref,
        image: Ref,
        ready: u8,
        callback: *const c_void,
        refcon: *mut c_void,
        format: Ref,
        timing: *const Timing,
        out: *mut Ref,
    ) -> i32;
    fn CMClockGetHostTimeClock() -> Ref;
    fn CMClockGetTime(clock: Ref) -> CmTime;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferIOSurfacePropertiesKey: *const c_void;
    static kCVPixelBufferPixelFormatTypeKey: *const c_void;
    static kCVPixelBufferWidthKey: *const c_void;
    static kCVPixelBufferHeightKey: *const c_void;
    fn CVPixelBufferPoolCreate(alloc: Ref, pool_attrs: Ref, buffer_attrs: Ref, out: *mut Ref) -> i32;
    fn CVPixelBufferPoolCreatePixelBuffer(alloc: Ref, pool: Ref, out: *mut Ref) -> i32;
    fn CVPixelBufferLockBaseAddress(pb: Ref, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pb: Ref, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(pb: Ref) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(pb: Ref) -> usize;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: [u8; 48];
    static kCFTypeDictionaryValueCallBacks: [u8; 40];
    fn CFDictionaryCreate(
        alloc: Ref,
        keys: *const *const c_void,
        values: *const *const c_void,
        n: isize,
        kcb: *const c_void,
        vcb: *const c_void,
    ) -> Ref;
    fn CFNumberCreate(alloc: Ref, kind: isize, value: *const c_void) -> Ref;
    fn CFStringGetCString(s: Ref, buf: *mut c_char, len: isize, encoding: u32) -> u8;
    fn CFRelease(r: *const c_void);
}

#[link(name = "Accelerate", kind = "framework")]
unsafe extern "C" {
    fn vImageScale_ARGB8888(src: *const VImageBuffer, dst: *const VImageBuffer, temp: *mut c_void, flags: u32)
    -> isize;
}

fn property<T: Copy + Default>(object: u32, selector: u32) -> Vec<T> {
    let address = Address { selector, scope: SCOPE_GLOBAL, element: ELEMENT_MAIN };
    let mut size = 0u32;
    // SAFETY: plain CoreMediaIO property reads into a buffer of the reported size.
    unsafe {
        if CMIOObjectGetPropertyDataSize(object, &address, 0, std::ptr::null(), &mut size) != 0 {
            return Vec::new();
        }
        let mut out = vec![T::default(); size as usize / size_of::<T>()];
        let mut used = 0u32;
        let err = CMIOObjectGetPropertyData(
            object,
            &address,
            0,
            std::ptr::null(),
            (out.len() * size_of::<T>()) as u32,
            &mut used,
            out.as_mut_ptr().cast(),
        );
        if err != 0 {
            return Vec::new();
        }
        out.truncate(used as usize / size_of::<T>());
        out
    }
}

fn device_uid(device: u32) -> Option<String> {
    let address = Address { selector: DEVICE_UID, scope: SCOPE_GLOBAL, element: ELEMENT_MAIN };
    let (mut uid, mut used): (Ref, u32) = (std::ptr::null_mut(), 0);
    // SAFETY: the property is a CFStringRef we own afterwards (released below).
    unsafe {
        let err = CMIOObjectGetPropertyData(
            device,
            &address,
            0,
            std::ptr::null(),
            size_of::<Ref>() as u32,
            &mut used,
            (&mut uid as *mut Ref).cast(),
        );
        if err != 0 || uid.is_null() {
            return None;
        }
        let mut buf = [0 as c_char; 128];
        let ok = CFStringGetCString(uid, buf.as_mut_ptr(), buf.len() as isize, UTF8) != 0;
        CFRelease(uid);
        ok.then(|| std::ffi::CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned())
    }
}

/// OBS is in /Applications (its camera extension comes with it; checked without touching the
/// camera system, which would ask for the camera permission).
pub fn obs_installed() -> bool {
    obs_app().is_some()
}

/// Where OBS is.
pub fn obs_app() -> Option<std::path::PathBuf> {
    ["/Applications/OBS.app", "/Applications/OBS Studio.app"].iter().map(std::path::PathBuf::from).find(|p| p.exists())
}

/// OBS's camera and its sink stream (the second stream, as OBS uses it), if installed.
pub fn find() -> Option<(u32, u32)> {
    let device = property::<u32>(SYSTEM_OBJECT, HARDWARE_DEVICES)
        .into_iter()
        .find(|&d| device_uid(d).is_some_and(|u| u.eq_ignore_ascii_case(OBS_DEVICE_UID)))?;
    let streams = property::<u32>(device, DEVICE_STREAMS);
    streams.get(1).map(|&s| (device, s))
}

unsafe extern "C" fn queue_altered(_stream: u32, _token: *mut c_void, _refcon: *mut c_void) {}

/// Whether the camera device runs somewhere / here (for finding out when apps use it).
pub fn running(device: u32) -> (bool, bool) {
    let get = |sel| property::<u32>(device, sel).first().copied().unwrap_or(0) != 0;
    (get(RUNNING_SOMEWHERE), get(RUNNING_HERE))
}

/// The same for a stream (the camera's picture stream that apps read is the first one), where
/// the property exists: None otherwise.
fn stream_running(stream: u32) -> Option<(bool, bool)> {
    let get = |sel| property::<u32>(stream, sel).first().map(|&v| v != 0);
    Some((get(RUNNING_SOMEWHERE)?, get(RUNNING_HERE).unwrap_or(false)))
}

/// The newest feed: an older one (a session ending while the next starts) doesn't stop the
/// stream the newer one runs on.
static NEWEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub struct ObsCamera {
    /// This feed's number (see `NEWEST`).
    feed: u64,
    device: u32,
    stream: u32,
    /// The stream apps read (for finding out whether one does).
    source: Option<u32>,
    /// When the device's state was logged last.
    logged: std::time::Instant,
    queue: Ref,
    format: Ref,
    pool: Ref,
}

// SAFETY: CoreMedia/CoreVideo objects are reference counted and thread safe; one thread uses
// this at a time.
unsafe impl Send for ObsCamera {}

impl ObsCamera {
    pub fn open() -> Result<Self> {
        let (device, stream) = find().ok_or_else(|| {
            anyhow!(
                "not found{} (start OBS's virtual camera once so macOS installs it; Lanes needs the camera \
                 permission to see it)",
                if obs_installed() { "" } else { ", OBS isn't in Applications" }
            )
        })?;
        // SAFETY: CoreMediaIO/CoreMedia/CoreVideo calls with valid arguments; every object
        // created here is released in Drop (or right here on failure).
        unsafe {
            let mut queue: Ref = std::ptr::null_mut();
            // A callback is passed as OBS does (an empty one: nothing to do when the queue changes).
            let err = CMIOStreamCopyBufferQueue(stream, Some(queue_altered), std::ptr::null_mut(), &mut queue);
            if err != 0 || queue.is_null() {
                bail!("doesn't take pictures ({err})");
            }
            let mut format: Ref = std::ptr::null_mut();
            CMVideoFormatDescriptionCreate(
                std::ptr::null_mut(),
                PIXEL_BGRA,
                SIZE.0 as i32,
                SIZE.1 as i32,
                std::ptr::null_mut(),
                &mut format,
            );
            let pool = pixel_buffer_pool();
            let (somewhere, here) = running(device);
            lanes_core::logging::info(format!(
                "camera: OBS Virtual Camera before feeding: running somewhere {somewhere}, here {here}"
            ));
            let source = property::<u32>(device, DEVICE_STREAMS).first().copied();
            let feed = NEWEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            let camera = Self { feed, device, stream, source, logged: std::time::Instant::now(), queue, format, pool };
            if format.is_null() || pool.is_null() {
                bail!("can't make pictures for it");
            }
            let err = CMIODeviceStartStream(device, stream);
            // Already running from this process (the previous session's feed): carry on with it.
            if err != 0 && !running(device).1 {
                bail!("didn't start ({err})");
            }
            lanes_core::logging::info("camera: feeding OBS Virtual Camera");
            Ok(camera)
        }
    }
}

/// A pool of IOSurface-backed 1920×1080 BGRA buffers (pictures cross into the extension's process).
///
/// # Safety
/// Plain CoreFoundation/CoreVideo calls; the caller releases the pool.
unsafe fn pixel_buffer_pool() -> Ref {
    // SAFETY: as documented; temporary dictionaries and numbers are released after use.
    unsafe {
        let kcb = kCFTypeDictionaryKeyCallBacks.as_ptr().cast();
        let vcb = kCFTypeDictionaryValueCallBacks.as_ptr().cast();
        let empty = CFDictionaryCreate(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), 0, kcb, vcb);
        let number =
            |v: i32| CFNumberCreate(std::ptr::null_mut(), 3 /* kCFNumberSInt32Type */, (&v as *const i32).cast());
        let (fmt, w, h) = (number(PIXEL_BGRA as i32), number(SIZE.0 as i32), number(SIZE.1 as i32));
        let keys = [
            kCVPixelBufferIOSurfacePropertiesKey,
            kCVPixelBufferPixelFormatTypeKey,
            kCVPixelBufferWidthKey,
            kCVPixelBufferHeightKey,
        ];
        let values: [*const c_void; 4] = [empty, fmt, w, h];
        let attrs = CFDictionaryCreate(std::ptr::null_mut(), keys.as_ptr(), values.as_ptr(), 4, kcb, vcb);
        let mut pool: Ref = std::ptr::null_mut();
        CVPixelBufferPoolCreate(std::ptr::null_mut(), std::ptr::null_mut(), attrs, &mut pool);
        for r in [attrs, empty, fmt, w, h] {
            CFRelease(r);
        }
        pool
    }
}

/// Where a `w`×`h` picture goes inside the 1920×1080 frame (its shape kept): x, y, width, height.
fn letterbox(w: usize, h: usize) -> (usize, usize, usize, usize) {
    if w == 0 || h == 0 {
        return (0, 0, SIZE.0, SIZE.1);
    }
    let (fw, fh) = if w * SIZE.1 >= h * SIZE.0 { (SIZE.0, h * SIZE.0 / w) } else { (w * SIZE.1 / h, SIZE.1) };
    let (fw, fh) = (fw.max(1), fh.max(1));
    ((SIZE.0 - fw) / 2, (SIZE.1 - fh) / 2, fw, fh)
}

impl VideoSink for ObsCamera {
    fn name(&self) -> String {
        "\"OBS Virtual Camera\" on the Mac".into()
    }

    fn show(&mut self, frame: &BgraFrame) {
        let (w, h) = (frame.width as usize, frame.height as usize);
        if frame.data.len() < w * h * 4 {
            return;
        }
        if self.logged.elapsed() > std::time::Duration::from_secs(10) {
            self.logged = std::time::Instant::now();
            let (somewhere, here) = running(self.device);
            // SAFETY: plain queue reads.
            let (count, capacity) =
                unsafe { (CMSimpleQueueGetCount(self.queue), CMSimpleQueueGetCapacity(self.queue)) };
            let source = self.source.map(|s| (s, stream_running(s)));
            lanes_core::logging::info(format!(
                "camera: OBS Virtual Camera running somewhere {somewhere}, here {here}, queue {count}/{capacity}; \
                 apps' stream {source:?}"
            ));
        }
        // SAFETY: the pixel buffer is locked while written; the scale reads `frame.data`
        // (w×h BGRA) and writes inside the buffer; the sample buffer is handed to the queue (its
        // reader releases it) or released here.
        unsafe {
            if CMSimpleQueueGetCount(self.queue) >= CMSimpleQueueGetCapacity(self.queue) {
                return; // nobody is taking pictures right now (or it's behind): drop this one
            }
            let mut pb: Ref = std::ptr::null_mut();
            if CVPixelBufferPoolCreatePixelBuffer(std::ptr::null_mut(), self.pool, &mut pb) != 0 || pb.is_null() {
                return;
            }
            CVPixelBufferLockBaseAddress(pb, 0);
            let base = CVPixelBufferGetBaseAddress(pb);
            let stride = CVPixelBufferGetBytesPerRow(pb);
            let (x, y, fw, fh) = letterbox(w, h);
            if (fw, fh) != SIZE {
                for row in 0..SIZE.1 {
                    let line = std::slice::from_raw_parts_mut(base.add(row * stride), SIZE.0 * 4);
                    line.as_chunks_mut::<4>().0.iter_mut().for_each(|px| *px = [0, 0, 0, 255]);
                }
            }
            let src = VImageBuffer { data: frame.data.as_ptr() as *mut c_void, height: h, width: w, row_bytes: w * 4 };
            let dst =
                VImageBuffer { data: base.add(y * stride + x * 4).cast(), height: fh, width: fw, row_bytes: stride };
            vImageScale_ARGB8888(&src, &dst, std::ptr::null_mut(), 0);
            CVPixelBufferUnlockBaseAddress(pb, 0);
            let now = CMClockGetTime(CMClockGetHostTimeClock());
            let invalid = CmTime { value: 0, timescale: 0, flags: 0, epoch: 0 };
            let timing = Timing { duration: invalid, presentation: now, decode: invalid };
            let mut sample: Ref = std::ptr::null_mut();
            let err = CMSampleBufferCreateForImageBuffer(
                std::ptr::null_mut(),
                pb,
                1,
                std::ptr::null(),
                std::ptr::null_mut(),
                self.format,
                &timing,
                &mut sample,
            );
            CFRelease(pb);
            if err == 0 && !sample.is_null() && CMSimpleQueueEnqueue(self.queue, sample) != 0 {
                CFRelease(sample);
            }
        }
    }
}

impl Drop for ObsCamera {
    fn drop(&mut self) {
        // SAFETY: stops the stream started in `open` and releases what it made.
        unsafe {
            if NEWEST.load(std::sync::atomic::Ordering::Relaxed) == self.feed {
                CMIODeviceStopStream(self.device, self.stream);
            }
            for r in [self.format, self.pool, self.queue] {
                if !r.is_null() {
                    CFRelease(r);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_keep_their_shape_inside_1080p() {
        assert_eq!(letterbox(1280, 720), (0, 0, 1920, 1080));
        assert_eq!(letterbox(640, 480), (240, 0, 1440, 1080));
        assert_eq!(letterbox(1920, 800), (0, 140, 1920, 800));
    }

    #[test]
    fn four_character_codes_are_big_endian() {
        assert_eq!(HARDWARE_DEVICES, 0x6465_7623);
        assert_eq!(size_of::<CmTime>(), 24);
        assert_eq!(size_of::<Timing>(), 72);
    }
}
