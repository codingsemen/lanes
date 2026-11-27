//! NDI®: sends video to other NDI apps on this machine or network, here the viewer's camera to
//! NDI Virtual Input, which turns it into a webcam on the Mac. NDI® is a registered trademark
//! of Vizrt NDI AB (https://ndi.video).
//!
//! Lanes doesn't ship NDI: it loads the NDI runtime the user installed (NDI Tools or the NDI
//! runtime installer) when the camera is used. Only the handful of functions used here are
//! looked up, with the layouts from the NDI SDK headers (v6, `Processing.NDI.*.h`).

use anyhow::{Result, anyhow, bail};
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Where users get the NDI runtime (the SDK headers' NDILIB_REDIST_URL).
#[cfg(target_os = "macos")]
pub const RUNTIME_URL: &str = "http://ndi.link/NDIRedistV6Apple";
#[cfg(not(target_os = "macos"))]
pub const RUNTIME_URL: &str = "http://ndi.link/NDIRedistV6";
/// NDI Tools (NDI Virtual Input is part of it).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const TOOLS_URL: &str = "https://ndi.video/tools/";

#[repr(C)]
struct SendCreate {
    p_ndi_name: *const c_char,
    p_groups: *const c_char,
    clock_video: bool,
    clock_audio: bool,
}

#[repr(C)]
struct VideoFrameV2 {
    xres: i32,
    yres: i32,
    four_cc: u32,
    frame_rate_n: i32,
    frame_rate_d: i32,
    picture_aspect_ratio: f32,
    frame_format_type: i32,
    timecode: i64,
    p_data: *mut u8,
    line_stride_in_bytes: i32,
    p_metadata: *const c_char,
    timestamp: i64,
}

#[repr(C)]
struct FindCreate {
    show_local_sources: bool,
    p_groups: *const c_char,
    p_extra_ips: *const c_char,
}

#[repr(C)]
struct Source {
    p_ndi_name: *const c_char,
    p_url_address: *const c_char,
}

const fn fourcc(s: &[u8; 4]) -> u32 {
    s[0] as u32 | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}
const FOURCC_BGRA: u32 = fourcc(b"BGRA");
const PROGRESSIVE: i32 = 1;
const TIMECODE_SYNTHESIZE: i64 = i64::MAX;

type Instance = *mut c_void;

struct Api {
    _lib: libloading::Library,
    path: PathBuf,
    send_create: unsafe extern "C" fn(*const SendCreate) -> Instance,
    send_destroy: unsafe extern "C" fn(Instance),
    send_video_v2: unsafe extern "C" fn(Instance, *const VideoFrameV2),
    send_connections: unsafe extern "C" fn(Instance, u32) -> i32,
    find_create_v2: unsafe extern "C" fn(*const FindCreate) -> Instance,
    find_destroy: unsafe extern "C" fn(Instance),
    find_wait: unsafe extern "C" fn(Instance, u32) -> bool,
    find_sources: unsafe extern "C" fn(Instance, *mut u32) -> *const Source,
}

/// The NDI runtime, loaded once; the error says where to get it.
fn api() -> Result<&'static Api> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| load().map_err(|e| format!("{e:#}"))).as_ref().map_err(|e| anyhow!("{e}"))
}

/// Where the NDI runtime is, if installed: the runtime's own variable, the usual install places,
/// then NDI's apps (they bring the library along).
pub fn runtime_path() -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "Processing.NDI.Lib.x64.dll"
    } else if cfg!(target_os = "macos") {
        "libndi.dylib"
    } else {
        "libndi.so.6"
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    for var in ["NDI_RUNTIME_DIR_V6", "NDI_RUNTIME_DIR_V5"] {
        if let Some(dir) = std::env::var_os(var) {
            candidates.push(PathBuf::from(dir).join(name));
        }
    }
    if cfg!(windows) {
        let pf = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_else(|| "C:\\Program Files".into());
        for v in ["NDI 6 Runtime", "NDI 5 Runtime"] {
            candidates.push(pf.join("NDI").join(v).join("v6").join(name));
            candidates.push(pf.join("NDI").join(v).join("v5").join(name));
        }
    } else if cfg!(target_os = "macos") {
        candidates.push("/usr/local/lib/libndi.dylib".into());
        candidates.push("/Library/NDI SDK for Apple/lib/macOS/libndi.dylib".into());
        candidates.push("/Library/NDI Advanced SDK for Apple/lib/macOS/libndi_advanced.dylib".into());
        candidates.extend(app_libraries());
    } else {
        candidates.push("/usr/local/lib/libndi.so.6".into());
        candidates.push("/usr/lib/libndi.so.6".into());
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// `libndi*.dylib` inside NDI's apps in /Applications (NDI Tools installs them there).
#[cfg(target_os = "macos")]
fn app_libraries() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut dirs = vec![(PathBuf::from("/Applications"), 0)];
    while let Some((dir, depth)) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if depth == 0 && !name.starts_with("NDI") {
                continue;
            }
            if name.starts_with("libndi") && name.ends_with(".dylib") && path.is_file() {
                out.push(path);
            } else if depth < 4 && path.is_dir() {
                dirs.push((path, depth + 1));
            }
        }
    }
    out.sort();
    out
}

#[cfg(not(target_os = "macos"))]
fn app_libraries() -> Vec<PathBuf> {
    Vec::new()
}

fn load() -> Result<Api> {
    let path = runtime_path().ok_or_else(|| anyhow!("the NDI runtime isn't installed (get it from {RUNTIME_URL})"))?;
    // SAFETY: the NDI runtime is a plain C library; its initializers have no preconditions.
    let lib = unsafe { libloading::Library::new(&path) }.map_err(|e| anyhow!("can't load {}: {e}", path.display()))?;
    // SAFETY: the symbols have these C signatures (NDI SDK v5/v6 headers); the library stays
    // loaded as long as `Api` (static).
    unsafe {
        let init: libloading::Symbol<unsafe extern "C" fn() -> bool> = lib.get(b"NDIlib_initialize\0")?;
        if !init() {
            bail!("NDI doesn't run on this processor");
        }
        macro_rules! sym {
            ($name:literal) => {
                *lib.get(concat!($name, "\0").as_bytes()).map_err(|e| anyhow!("{}: {e}", $name))?
            };
        }
        Ok(Api {
            path: path.clone(),
            send_create: sym!("NDIlib_send_create"),
            send_destroy: sym!("NDIlib_send_destroy"),
            send_video_v2: sym!("NDIlib_send_send_video_v2"),
            send_connections: sym!("NDIlib_send_get_no_connections"),
            find_create_v2: sym!("NDIlib_find_create_v2"),
            find_destroy: sym!("NDIlib_find_destroy"),
            find_wait: sym!("NDIlib_find_wait_for_sources"),
            find_sources: sym!("NDIlib_find_get_current_sources"),
            _lib: lib,
        })
    }
}

/// An NDI source on the network, sending BGRA frames as they come.
pub struct Sender {
    api: &'static Api,
    instance: Instance,
    name: String,
}

// SAFETY: an NDI sender may be used from any thread (one at a time, which `&mut self` ensures).
unsafe impl Send for Sender {}

impl Sender {
    /// Appears to other NDI apps as "<this computer> (<name>)".
    pub fn new(name: &str) -> Result<Self> {
        let api = api()?;
        let c_name = CString::new(name)?;
        let create = SendCreate {
            p_ndi_name: c_name.as_ptr(),
            p_groups: std::ptr::null(),
            clock_video: false,
            clock_audio: false,
        };
        // SAFETY: valid settings; the name is copied by NDI.
        let instance = unsafe { (api.send_create)(&create) };
        if instance.is_null() {
            bail!("NDI couldn't create the source {name}");
        }
        lanes_core::logging::info(format!("NDI: sending \"{name}\" (runtime {})", api.path.display()));
        Ok(Self { api, instance, name: name.to_string() })
    }

    /// Sends one frame (tightly packed BGRA rows), sent at once (`clock_video` off).
    pub fn send_bgra(&mut self, width: u32, height: u32, data: &[u8], fps: u32) {
        if data.len() < width as usize * height as usize * 4 {
            return;
        }
        let frame = VideoFrameV2 {
            xres: width as i32,
            yres: height as i32,
            four_cc: FOURCC_BGRA,
            frame_rate_n: fps.max(1) as i32,
            frame_rate_d: 1,
            picture_aspect_ratio: 0.0,
            frame_format_type: PROGRESSIVE,
            timecode: TIMECODE_SYNTHESIZE,
            p_data: data.as_ptr() as *mut u8,
            line_stride_in_bytes: width as i32 * 4,
            p_metadata: std::ptr::null(),
            timestamp: 0,
        };
        // SAFETY: the frame describes `data`, which outlives the call (synchronous send: NDI
        // has copied or compressed it when the call returns, as the API is used without
        // the `_async` variant).
        unsafe { (self.api.send_video_v2)(self.instance, &frame) };
    }

    /// Receivers watching this source right now (waits up to `wait`).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn connections(&self, wait: Duration) -> i32 {
        // SAFETY: valid instance.
        unsafe { (self.api.send_connections)(self.instance, wait.as_millis() as u32) }
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        // SAFETY: created by `send_create`, destroyed once.
        unsafe { (self.api.send_destroy)(self.instance) };
    }
}

/// The NDI sources visible from here within `wait` (names like "MAC (Lanes Camera)").
pub fn sources(wait: Duration) -> Result<Vec<String>> {
    let api = api()?;
    let create = FindCreate { show_local_sources: true, p_groups: std::ptr::null(), p_extra_ips: std::ptr::null() };
    // SAFETY: valid settings; the finder is destroyed below, after its source list was copied.
    unsafe {
        let finder = (api.find_create_v2)(&create);
        if finder.is_null() {
            bail!("NDI couldn't search the network");
        }
        let until = Instant::now() + wait;
        let mut names = Vec::new();
        while Instant::now() < until {
            (api.find_wait)(finder, 200);
            let mut n = 0u32;
            let list = (api.find_sources)(finder, &mut n);
            if !list.is_null() {
                names = std::slice::from_raw_parts(list, n as usize)
                    .iter()
                    .filter(|s| !s.p_ndi_name.is_null())
                    .map(|s| CStr::from_ptr(s.p_ndi_name).to_string_lossy().into_owned())
                    .collect();
            }
        }
        (api.find_destroy)(finder);
        Ok(names)
    }
}

/// Whether the NDI runtime can be loaded here (for the setup hints).
pub fn available() -> bool {
    api().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_the_sdk_headers() {
        // 64-bit layouts of NDIlib_video_frame_v2_t / NDIlib_send_create_t / NDIlib_source_t.
        assert_eq!(std::mem::size_of::<VideoFrameV2>(), 72);
        assert_eq!(std::mem::offset_of!(VideoFrameV2, timecode), 32);
        assert_eq!(std::mem::offset_of!(VideoFrameV2, p_data), 40);
        assert_eq!(std::mem::offset_of!(VideoFrameV2, line_stride_in_bytes), 48);
        assert_eq!(std::mem::size_of::<SendCreate>(), 24);
        assert_eq!(std::mem::size_of::<FindCreate>(), 24);
        assert_eq!(std::mem::size_of::<Source>(), 16);
        assert_eq!(FOURCC_BGRA, 0x4152_4742);
    }

    /// With the NDI runtime installed (CI installs it on the Mac), a source made here is found
    /// here and takes frames. Skips itself without the runtime unless LANES_REQUIRE_NDI is set.
    #[test]
    fn a_source_made_here_is_found_here() {
        if !available() {
            assert!(std::env::var_os("LANES_REQUIRE_NDI").is_none(), "NDI runtime missing: {:?}", api().err());
            return eprintln!("skipped: {:?}", api().err());
        }
        let mut sender = Sender::new("Lanes Test Camera").expect("sender");
        let (w, h) = (320u32, 180u32);
        let frame = vec![128u8; (w * h * 4) as usize];
        let found = std::thread::scope(|s| {
            let finder = s.spawn(|| sources(Duration::from_secs(8)));
            for _ in 0..40 {
                sender.send_bgra(w, h, &frame, 30);
                std::thread::sleep(Duration::from_millis(33));
            }
            finder.join().expect("finder thread")
        })
        .expect("finder");
        eprintln!("NDI sources: {found:?}");
        assert!(found.iter().any(|n| n.contains("Lanes Test Camera")), "not found among {found:?}");
    }
}
