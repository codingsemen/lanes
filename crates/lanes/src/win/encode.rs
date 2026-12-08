//! Hardware video encoding with Media Foundation: the graphics card's own encoder (NVIDIA NVENC,
//! AMD AMF, Intel Quick Sync) behind Windows' standard interface.
//!
//! Pictures stay on the graphics card. Capture copies the desktop into a texture
//! ([`DesktopTexture`]), the card's video processor turns it into NV12, and the encoder reads
//! that. Hardware encoders work asynchronously: a thread of their own feeds them as they ask for
//! input and hands each finished frame out through `finished` the moment it's ready. A thread
//! next to it waits for the encoder's events and passes them on.
//!
//! The colours are converted like on the Mac: BT.601, limited range, what the viewing side
//! converts back with.

use super::capture::DesktopTexture;
use anyhow::{Context, Result, anyhow, bail, ensure};
use lanes_engine::Codec;
use lanes_engine::codec::{EncodedUnit, Finished, VideoEncoder};
use lanes_engine::media::{BgraFrame, EncoderSpec};
use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, Once};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HMODULE, VARIANT_TRUE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_VIDEO_ENCODER, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
    CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate,
    IMFDXGIDeviceManager, IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFShutdown, IMFTransform,
    METransformHaveOutput, METransformNeedInput, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_EVENT_FLAG_NONE, MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFSTARTUP_NOSOCKET, MFSampleExtension_CleanPoint,
    MFStartup, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
    MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_Base, eAVEncH265VProfile_Main_420_8,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};
use windows::core::{GUID, Interface};

/// Frames handed to the encoder and not finished yet. More would only add delay.
const IN_FLIGHT: usize = 2;
/// NV12 pictures for the encoder, used in turn (more than can be in flight).
const NV12_POOL: usize = 4;

fn subtype(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc => MFVideoFormat_HEVC,
    }
}

fn startup() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain initialization calls, once per process.
        unsafe {
            let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
        }
    });
    // SAFETY: joins this thread to the multithreaded apartment (fine if it already is).
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

/// The graphics card's encoders for the codec (NV12 in), best first.
fn encoders(codec: Codec) -> Result<Vec<IMFActivate>> {
    startup();
    // SAFETY: the returned array is freed with CoTaskMemFree.
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype(codec) };
        let (mut list, mut count) = (std::ptr::null_mut::<Option<IMFActivate>>(), 0u32);
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        let items = std::slice::from_raw_parts_mut(list, count as usize);
        let found = items.iter_mut().filter_map(Option::take).collect();
        CoTaskMemFree(Some(list.cast()));
        Ok(found)
    }
}

fn friendly_name(activate: &IMFActivate) -> String {
    // SAFETY: a string attribute read into a buffer of the reported length.
    unsafe {
        let Ok(len) = activate.GetStringLength(&MFT_FRIENDLY_NAME_Attribute) else { return "?".into() };
        let mut buf = vec![0u16; len as usize + 1];
        if activate.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, None).is_err() {
            return "?".into();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

fn ui4(v: u32) -> VARIANT {
    let mut x = VARIANT::default();
    // SAFETY: writing the type tag and the matching union member of a zeroed VARIANT.
    unsafe {
        (*x.Anonymous.Anonymous).vt = VT_UI4;
        (*x.Anonymous.Anonymous).Anonymous.ulVal = v;
    }
    x
}

fn yes() -> VARIANT {
    let mut x = VARIANT::default();
    // SAFETY: as in `ui4`.
    unsafe {
        (*x.Anonymous.Anonymous).vt = VT_BOOL;
        (*x.Anonymous.Anonymous).Anonymous.boolVal = VARIANT_TRUE;
    }
    x
}

/// A Direct3D device on the default graphics card that can do video (for pictures that come
/// as pixels, and for trying an encoder out).
fn own_device() -> Result<ID3D11Device> {
    let mut device = None;
    // SAFETY: out pointer is a valid local.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
        .context("creating a Direct3D device for encoding")?;
    }
    let device: ID3D11Device = device.context("no Direct3D device")?;
    protect(&device);
    Ok(device)
}

/// The encoder and the video processor use the device from their own threads.
pub fn protect(device: &ID3D11Device) {
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        // SAFETY: plain setter.
        unsafe {
            let _ = mt.SetMultithreadProtected(true);
        }
    }
}

/// A picture for the encoder thread: a desktop texture, or pixels (checks and fallbacks).
enum Picture {
    Texture(Arc<DesktopTexture>),
    Pixels(BgraFrame),
}

enum Msg {
    Frame { picture: Picture, key: bool, handed: Instant },
    NeedInput,
    HaveOutput,
    Failed(String),
}

pub struct MfEncoder {
    size: (u32, u32),
    codec: Codec,
    to_worker: mpsc::Sender<Msg>,
    finished: Option<mpsc::Receiver<Finished>>,
    /// Whether frames come out through `finished` (else `encode` waits for each).
    background: bool,
    in_flight: Arc<(Mutex<usize>, Condvar)>,
}

impl MfEncoder {
    /// The graphics card's encoder for `spec`, tried out once so a card that can't do it falls
    /// back to software before the first frame.
    pub fn new(spec: &EncoderSpec) -> Result<Self> {
        let codec = spec.codec;
        let size = (spec.width & !1, spec.height & !1);
        ensure!(size.0 >= 64 && size.1 >= 64, "picture too small: {}x{}", size.0, size.1);
        // Try it out on a device of our own (the real one comes with the first picture).
        let (session, name) = open(&own_device()?, spec, size)?;
        session.end();
        lanes_core::logging::info(format!("encoder: {name} ({}, {}x{})", codec.name(), size.0, size.1));

        let (to_worker, from_encoder) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let in_flight = Arc::new((Mutex::new(0usize), Condvar::new()));
        let (spec, events_to, flight) = (*spec, to_worker.clone(), in_flight.clone());
        std::thread::Builder::new().name("lanes-encode".into()).spawn(move || {
            startup();
            if let Err(e) = work(spec, size, from_encoder, events_to, &done, &flight) {
                let _ = done.send(Finished { unit: Err(format!("{e:#}")), took: Duration::ZERO });
            }
        })?;
        Ok(Self { size, codec, to_worker, finished: Some(finished), background: false, in_flight })
    }
}

/// How fast the graphics card encodes `w`×`h`: milliseconds per frame when waiting for each,
/// and frames per second when they finish in the background. From textures, like while
/// streaming (the pictures are made once up front).
pub fn speed(w: u32, h: u32) -> Result<(f32, f32)> {
    use lanes_engine::media::{Capturer, NativeImage, SyntheticCapturer};
    let device = own_device()?;
    let mut cap = SyntheticCapturer::new(w, h);
    let mut frames = Vec::new();
    for _ in 0..8 {
        let f = cap.capture(Duration::ZERO)?.context("no test picture")?;
        let t = texture(&device, DXGI_FORMAT_B8G8R8A8_UNORM, (w, h), DESKTOP_BIND, Some(&f.data))?;
        frames.push(BgraFrame {
            width: w,
            height: h,
            data: Vec::new(),
            native: Some(NativeImage(Arc::new(DesktopTexture { texture: t }))),
        });
    }
    let spec = EncoderSpec {
        width: w,
        height: h,
        fps: 120,
        bitrate_kbps: 40_000,
        codec: Codec::H264,
        choice: lanes_engine::EncoderChoice::Hardware,
    };
    // Waiting for each frame.
    let mut enc = MfEncoder::new(&spec)?;
    enc.encode(&frames[0], true)?; // the first frame also sets it up
    let n = 60;
    let started = Instant::now();
    for i in 0..n {
        enc.encode(&frames[i % frames.len()], false)?;
    }
    let waiting_ms = started.elapsed().as_secs_f32() * 1000.0 / n as f32;
    // In the background.
    let mut enc = MfEncoder::new(&spec)?;
    let finished = enc.finished().context("no background output")?;
    enc.encode(&frames[0], true)?;
    finished.recv_timeout(Duration::from_secs(2)).map_err(|_| anyhow!("no first frame"))?;
    let n = 120;
    let started = Instant::now();
    let collector =
        std::thread::spawn(move || (0..n).filter(|_| finished.recv_timeout(Duration::from_secs(2)).is_ok()).count());
    for i in 0..n {
        enc.encode(&frames[i % frames.len()], false)?;
    }
    let got = collector.join().map_err(|_| anyhow!("collector failed"))?;
    Ok((waiting_ms, got as f32 / started.elapsed().as_secs_f32()))
}

impl VideoEncoder for MfEncoder {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn name(&self) -> &'static str {
        "graphics card (Media Foundation)"
    }

    fn needs_cpu_pixels(&self) -> bool {
        false
    }

    fn codec(&self) -> Codec {
        self.codec
    }

    fn finished(&mut self) -> Option<mpsc::Receiver<Finished>> {
        self.background = true;
        self.finished.take()
    }

    fn encode(&mut self, frame: &BgraFrame, force_keyframe: bool) -> Result<Option<EncodedUnit>> {
        let picture = match frame.native.as_ref().and_then(|n| n.0.clone().downcast::<DesktopTexture>().ok()) {
            Some(texture) => Picture::Texture(texture),
            None => {
                ensure!(!frame.data.is_empty(), "a picture with neither a texture nor pixels");
                Picture::Pixels(BgraFrame { native: None, ..frame.clone() })
            }
        };
        {
            // Wait while the encoder already has its fill (capture keeps the newest meanwhile).
            let (lock, done) = &*self.in_flight;
            let until = Instant::now() + Duration::from_secs(2);
            let mut n = lock.lock().unwrap_or_else(|e| e.into_inner());
            while *n >= IN_FLIGHT {
                let left = until.saturating_duration_since(Instant::now());
                ensure!(!left.is_zero(), "the graphics card's encoder stopped finishing frames");
                n = done.wait_timeout(n, left).unwrap_or_else(|e| e.into_inner()).0;
            }
            *n += 1;
        }
        self.to_worker
            .send(Msg::Frame { picture, key: force_keyframe, handed: Instant::now() })
            .map_err(|_| anyhow!("the encoder thread ended"))?;
        if self.background {
            return Ok(None);
        }
        // Waiting for this frame's output (the checks).
        let finished = self.finished.as_ref().context("no encoder output")?;
        let f = finished.recv_timeout(Duration::from_secs(2)).map_err(|_| anyhow!("no output from the encoder"))?;
        f.unit.map_err(|e| anyhow!(e))
    }
}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        let _ = self.to_worker.send(Msg::Failed(String::new())); // ends the thread
    }
}

/// The encoder thread: sets up on the first picture's device, then feeds the encoder as it asks
/// and sends each frame out as it's done.
fn work(
    spec: EncoderSpec,
    size: (u32, u32),
    from_encoder: mpsc::Receiver<Msg>,
    events_to: mpsc::Sender<Msg>,
    done: &mpsc::Sender<Finished>,
    in_flight: &(Mutex<usize>, Condvar),
) -> Result<()> {
    let mut session: Option<Session> = None;
    let mut waiting: Option<(Picture, bool, Instant)> = None;
    let mut asks = 0u32;
    let mut handed = std::collections::VecDeque::new();
    let finish_one = || {
        let (lock, cv) = in_flight;
        let mut n = lock.lock().unwrap_or_else(|e| e.into_inner());
        *n = n.saturating_sub(1);
        cv.notify_one();
    };
    while let Ok(msg) = from_encoder.recv() {
        match msg {
            Msg::Frame { picture, key, handed: at } => {
                if session.is_none() {
                    let device = match &picture {
                        Picture::Texture(t) => t.device()?,
                        Picture::Pixels(_) => own_device()?,
                    };
                    let (s, name) = open(&device, &spec, size)?;
                    lanes_core::logging::info(format!("encoder: streaming with {name}"));
                    s.listen(events_to.clone())?;
                    session = Some(s);
                }
                if waiting.replace((picture, key, at)).is_some() {
                    finish_one(); // a newer picture replaced one that never went in
                }
            }
            Msg::NeedInput => asks += 1,
            Msg::HaveOutput => {
                let s = session.as_mut().context("output before input")?;
                if let Some(unit) = s.output()? {
                    let took = handed.pop_front().map_or(Duration::ZERO, |t: Instant| t.elapsed());
                    finish_one();
                    if done.send(Finished { unit: Ok(Some(unit)), took }).is_err() {
                        break;
                    }
                }
            }
            Msg::Failed(e) if e.is_empty() => break,
            Msg::Failed(e) => bail!(e),
        }
        if asks > 0
            && let (Some(s), Some((picture, key, at))) = (session.as_mut(), waiting.take())
        {
            asks -= 1;
            s.input(&picture, key)?;
            handed.push_back(at);
        }
    }
    if let Some(s) = session {
        s.end();
    }
    Ok(())
}

/// The graphics card a Direct3D device runs on.
fn adapter_of(device: &ID3D11Device) -> Option<(u32, i32)> {
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    // SAFETY: plain getters.
    unsafe {
        let desc = device.cast::<IDXGIDevice>().ok()?.GetAdapter().ok()?.GetDesc().ok()?;
        Some((desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart))
    }
}

/// The graphics card an encoder belongs to (a PC can have two: one in the processor, one card).
fn adapter_of_encoder(activate: &IMFActivate) -> Option<(u32, i32)> {
    let mut luid = [0u8; 8];
    // SAFETY: an 8-byte buffer for the 8-byte LUID.
    unsafe { activate.GetBlob(&MFT_ENUM_ADAPTER_LUID, &mut luid, None).ok()? };
    let low = u32::from_le_bytes(luid[..4].try_into().ok()?);
    let high = i32::from_le_bytes(luid[4..].try_into().ok()?);
    Some((low, high))
}

/// An encoder session on `device`: the encoders of that graphics card first, then any other that
/// takes it. Each one that refuses is shut down before the next is tried.
fn open(device: &ID3D11Device, spec: &EncoderSpec, size: (u32, u32)) -> Result<(Session, String)> {
    let mut list = encoders(spec.codec)?;
    ensure!(!list.is_empty(), "this PC's graphics card has no {} encoder", spec.codec.name());
    let ours = adapter_of(device);
    list.sort_by_key(|a| adapter_of_encoder(a) != ours || ours.is_none());
    let mut refused = Vec::new();
    for activate in list {
        let name = friendly_name(&activate);
        match Session::new(&activate, device, spec, size) {
            Ok(s) => return Ok((s, name)),
            Err(e) => {
                // SAFETY: releases what activating may have made.
                unsafe {
                    let _ = activate.ShutdownObject();
                }
                refused.push(format!("{name} refused: {e:#}"));
            }
        }
    }
    bail!(refused.join(", "))
}

/// One encoder on one device, with the video processor that feeds it.
struct Session {
    activate: IMFActivate,
    mft: IMFTransform,
    codec_api: Option<ICodecAPI>,
    _manager: IMFDXGIDeviceManager,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    /// NV12 pictures and their output views, used in turn.
    nv12: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
    /// Input views of the desktop textures (capture reuses a few).
    views: HashMap<usize, ID3D11VideoProcessorInputView>,
    /// The input size the video processor was made for.
    input_size: (u32, u32),
    size: (u32, u32),
    fps: u32,
    time: i64,
    provides_samples: bool,
    codec: Codec,
}

impl Session {
    fn new(activate: &IMFActivate, device: &ID3D11Device, spec: &EncoderSpec, size: (u32, u32)) -> Result<Self> {
        protect(device);
        let fps = spec.fps.max(1);
        // SAFETY: COM calls on objects created here; the device manager lives as long as the encoder.
        unsafe {
            let mft: IMFTransform = activate.ActivateObject().context("starting the encoder")?;
            let attrs = mft.GetAttributes()?;
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).context("unlocking the encoder")?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            let (mut token, mut manager) = (0u32, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager: IMFDXGIDeviceManager = manager.context("no device manager")?;
            manager.ResetDevice(device, token)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .context("the encoder refused the graphics card")?;

            let frame_size = (size.0 as u64) << 32 | size.1 as u64;
            let frame_rate = (fps as u64) << 32 | 1;
            let output: IMFMediaType = MFCreateMediaType()?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            output.SetGUID(&MF_MT_SUBTYPE, &subtype(spec.codec))?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, spec.bitrate_kbps.saturating_mul(1000))?;
            output.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
            output.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
            output.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
            output.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            let profile = match spec.codec {
                Codec::H264 => eAVEncH264VProfile_Base.0 as u32,
                Codec::Hevc => eAVEncH265VProfile_Main_420_8.0 as u32,
            };
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, profile)?;
            mft.SetOutputType(0, &output, 0).context("output type")?;

            let mut input = None;
            for i in 0.. {
                let Ok(t) = mft.GetInputAvailableType(0, i) else { break };
                if t.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                    input = Some(t);
                    break;
                }
            }
            let input = input.context("the encoder takes no NV12")?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
            input.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
            mft.SetInputType(0, &input, 0).context("input type")?;

            // Low delay: no B-frames, keyframes only when asked for (and every 10 s).
            let codec_api = mft.cast::<ICodecAPI>().ok();
            if let Some(api) = &codec_api {
                let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &yes());
                let _ =
                    api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &ui4(eAVEncCommonRateControlMode_CBR.0 as u32));
                let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &ui4(spec.bitrate_kbps.saturating_mul(1000)));
                let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &ui4(0));
                let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &ui4(fps.saturating_mul(10)));
            }
            let info = mft.GetOutputStreamInfo(0)?;
            let flags = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            let provides_samples = info.dwFlags & flags != 0;

            let context: ID3D11DeviceContext = device.GetImmediateContext()?;
            let video: ID3D11VideoDevice = device.cast().context("the graphics card can't process video")?;
            let video_context: ID3D11VideoContext = context.cast()?;
            let (enumerator, processor) = processor(&video, size, size, fps)?;
            let mut this = Self {
                activate: activate.clone(),
                mft,
                codec_api,
                _manager: manager,
                device: device.clone(),
                context,
                video,
                video_context,
                enumerator,
                processor,
                nv12: Vec::new(),
                next: 0,
                views: HashMap::new(),
                input_size: size,
                size,
                fps,
                time: 0,
                provides_samples,
                codec: spec.codec,
            };
            this.colours();
            for _ in 0..NV12_POOL {
                let t = this
                    .texture(DXGI_FORMAT_NV12, size, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32)
                    .or_else(|_| this.texture(DXGI_FORMAT_NV12, size, D3D11_BIND_RENDER_TARGET.0 as u32))?;
                let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
                };
                let mut view = None;
                this.video.CreateVideoProcessorOutputView(&t, &this.enumerator, &desc, Some(&mut view))?;
                this.nv12.push((t, view.context("no output view")?));
            }
            this.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            this.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(this)
        }
    }

    /// Full-range RGB in, BT.601 limited-range YUV out.
    fn colours(&self) {
        // Bit fields: Usage 1, RGB_Range 1 (0 = full), YCbCr_Matrix 1 (0 = BT.601), YCbCr_xvYCC 1,
        // Nominal_Range 2 (1 = 16-235).
        let input = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
        let output = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 << 4 };
        // SAFETY: plain setters on our processor.
        unsafe {
            self.video_context.VideoProcessorSetStreamColorSpace(&self.processor, 0, &input);
            self.video_context.VideoProcessorSetOutputColorSpace(&self.processor, &output);
        }
    }

    fn texture(
        &self,
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        size: (u32, u32),
        bind: u32,
    ) -> Result<ID3D11Texture2D> {
        texture(&self.device, format, size, bind, None)
    }

    /// Hands a picture over: into NV12 on the graphics card, then to the encoder.
    fn input(&mut self, picture: &Picture, key: bool) -> Result<()> {
        let uploaded;
        let source: &ID3D11Texture2D = match picture {
            Picture::Texture(t) => &t.texture,
            Picture::Pixels(f) => {
                uploaded = texture(
                    &self.device,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    (f.width, f.height),
                    D3D11_BIND_RENDER_TARGET.0 as u32,
                    Some(&f.data),
                )?;
                &uploaded
            }
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: plain getter.
        unsafe { source.GetDesc(&mut desc) };
        let input_size = (desc.Width, desc.Height);
        if input_size != self.input_size {
            // The desktop changed size: a processor for the new one (the output stays).
            let (e, p) = processor(&self.video, input_size, self.size, self.fps)?;
            (self.enumerator, self.processor, self.input_size) = (e, p, input_size);
            self.views.clear();
            self.colours();
        }
        let key_of = source.as_raw() as usize;
        if matches!(picture, Picture::Pixels(_)) {
            self.views.remove(&key_of);
        }
        let view = match self.views.get(&key_of) {
            Some(v) => v.clone(),
            None => {
                let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
                    },
                };
                let mut view = None;
                // SAFETY: the texture and enumerator belong to this device.
                unsafe { self.video.CreateVideoProcessorInputView(source, &self.enumerator, &desc, Some(&mut view))? };
                let view = view.context("no input view")?;
                if matches!(picture, Picture::Texture(_)) && self.views.len() < 16 {
                    self.views.insert(key_of, view.clone());
                }
                view
            }
        };
        let (nv12, out_view) = self.nv12[self.next % self.nv12.len()].clone();
        self.next += 1;
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(view)),
            ..Default::default()
        };
        let mut streams = [stream];
        // SAFETY: views and processor belong to this device; the stream's view is released below.
        let blt = unsafe { self.video_context.VideoProcessorBlt(&self.processor, &out_view, 0, &streams) };
        // SAFETY: releasing the reference the stream held.
        unsafe { std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface) };
        blt.context("converting the picture for the encoder")?;

        // SAFETY: COM calls; the sample holds the NV12 texture while the encoder reads it.
        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &nv12, 0, false)?;
            let sample: IMFSample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            let duration = 10_000_000 / self.fps as i64;
            sample.SetSampleTime(self.time)?;
            sample.SetSampleDuration(duration)?;
            self.time += duration;
            if key && let Some(api) = &self.codec_api {
                let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &ui4(1));
            }
            self.mft.ProcessInput(0, &sample, 0).context("encoder input")?;
        }
        let _ = &self.context; // keeps the immediate context alive with the session
        Ok(())
    }

    /// One finished frame, Annex B.
    fn output(&mut self) -> Result<Option<EncodedUnit>> {
        loop {
            let mut buffer = MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, ..Default::default() };
            if !self.provides_samples {
                // SAFETY: COM calls; the sample goes into the output buffer.
                unsafe {
                    let size = self.mft.GetOutputStreamInfo(0)?.cbSize.max(1 << 20);
                    let mem = MFCreateMemoryBuffer(size)?;
                    let sample = MFCreateSample()?;
                    sample.AddBuffer(&mem)?;
                    buffer.pSample = std::mem::ManuallyDrop::new(Some(sample));
                }
            }
            let mut status = 0u32;
            // SAFETY: one output buffer.
            let r = unsafe { self.mft.ProcessOutput(0, std::slice::from_mut(&mut buffer), &mut status) };
            // SAFETY: taking ownership of the sample and events.
            let sample = unsafe { std::mem::ManuallyDrop::take(&mut buffer.pSample) };
            // SAFETY: as above.
            drop(unsafe { std::mem::ManuallyDrop::take(&mut buffer.pEvents) });
            match r {
                Ok(()) => return sample.map(|s| self.unit(&s)).transpose(),
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // SAFETY: COM calls on the encoder.
                    unsafe {
                        let t = self.mft.GetOutputAvailableType(0, 0)?;
                        self.mft.SetOutputType(0, &t, 0)?;
                    }
                }
                Err(e) => bail!("encoding: {e}"),
            }
        }
    }

    fn unit(&self, sample: &IMFSample) -> Result<EncodedUnit> {
        // SAFETY: COM calls; the buffer is locked only while copied out.
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut ptr, None, Some(&mut len))?;
            let mut data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            buffer.Unlock()?;
            let keyframe = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            // Some encoders keep the parameter sets out of the stream: put them in front.
            if keyframe && !has_parameter_sets(&data, self.codec) {
                let t = self.mft.GetOutputCurrentType(0)?;
                let (mut blob, mut size) = (std::ptr::null_mut(), 0u32);
                if t.GetAllocatedBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, &mut size).is_ok() && !blob.is_null() {
                    let mut with = std::slice::from_raw_parts(blob, size as usize).to_vec();
                    CoTaskMemFree(Some(blob.cast()));
                    with.append(&mut data);
                    data = with;
                }
            }
            Ok(EncodedUnit { data, keyframe })
        }
    }

    /// Passes the encoder's "need input" and "have output" events to the thread.
    fn listen(&self, to: mpsc::Sender<Msg>) -> Result<()> {
        let events: IMFMediaEventGenerator = self.mft.cast().context("the encoder sends no events")?;
        let events = SendEvents(events);
        std::thread::Builder::new().name("lanes-encode-events".into()).spawn(move || {
            startup();
            let events = events;
            loop {
                // SAFETY: blocking until the next event (or the encoder shuts down).
                let msg = match unsafe { events.0.GetEvent(MF_EVENT_FLAG_NONE) } {
                    Ok(event) => match unsafe { event.GetType() } {
                        Ok(t) if t == METransformNeedInput.0 as u32 => Msg::NeedInput,
                        Ok(t) if t == METransformHaveOutput.0 as u32 => Msg::HaveOutput,
                        _ => continue,
                    },
                    Err(e) => {
                        let _ = to.send(Msg::Failed(format!("encoder events: {e}")));
                        return;
                    }
                };
                if to.send(msg).is_err() {
                    return;
                }
            }
        })?;
        Ok(())
    }

    fn end(self) {
        // SAFETY: COM calls on the encoder; shutting it down ends the event thread.
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(s) = self.mft.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
            let _ = self.activate.ShutdownObject();
        }
    }
}

struct SendEvents(IMFMediaEventGenerator);
// SAFETY: Media Foundation's event generators are free-threaded.
unsafe impl Send for SendEvents {}

fn processor(
    video: &ID3D11VideoDevice,
    input: (u32, u32),
    output: (u32, u32),
    fps: u32,
) -> Result<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor)> {
    let rate = DXGI_RATIONAL { Numerator: fps, Denominator: 1 };
    let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputFrameRate: rate,
        InputWidth: input.0,
        InputHeight: input.1,
        OutputFrameRate: rate,
        OutputWidth: output.0,
        OutputHeight: output.1,
        Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
    };
    // SAFETY: plain creation calls.
    unsafe {
        let enumerator = video.CreateVideoProcessorEnumerator(&desc).context("no video processor")?;
        let processor = video.CreateVideoProcessor(&enumerator, 0)?;
        Ok((enumerator, processor))
    }
}

fn texture(
    device: &ID3D11Device,
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    size: (u32, u32),
    bind: u32,
    pixels: Option<&[u8]>,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.0,
        Height: size.1,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let data = pixels.map(|p| D3D11_SUBRESOURCE_DATA {
        pSysMem: p.as_ptr().cast(),
        SysMemPitch: size.0 * 4,
        SysMemSlicePitch: 0,
    });
    let mut t = None;
    // SAFETY: the description and the pixels (if any) are valid for the call.
    unsafe { device.CreateTexture2D(&desc, data.as_ref().map(|d| d as *const _), Some(&mut t))? };
    t.context("no texture")
}

/// Whether an Annex B unit starts with its parameter sets (SPS for H.264, VPS for HEVC).
fn has_parameter_sets(data: &[u8], codec: Codec) -> bool {
    data.windows(5).any(|w| {
        w[..4] == [0, 0, 0, 1]
            && match codec {
                Codec::H264 => w[4] & 0x1F == 7,
                Codec::Hevc => (w[4] >> 1) & 0x3F == 32,
            }
    }) || data.windows(4).any(|w| {
        w[..3] == [0, 0, 1]
            && match codec {
                Codec::H264 => w[3] & 0x1F == 7,
                Codec::Hevc => (w[3] >> 1) & 0x3F == 32,
            }
    })
}

/// Bindings for desktop textures handed to the encoder.
pub const DESKTOP_BIND: u32 = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_parameter_sets() {
        assert!(has_parameter_sets(&[0, 0, 0, 1, 0x67, 1, 2], Codec::H264));
        assert!(!has_parameter_sets(&[0, 0, 0, 1, 0x65, 1, 2], Codec::H264));
        assert!(has_parameter_sets(&[0, 0, 1, 0x40, 1], Codec::Hevc));
    }
}
