//! Hardware video decoding with Windows Media Foundation on the shared Direct3D device.
//!
//! Microsoft's H.264 and HEVC decoders (synchronous MFTs) decode with the graphics card (DXVA)
//! once given the Direct3D device. Low-latency mode makes them return each picture for its own
//! access unit instead of holding frames back. The decoded NV12 texture goes to the lane window
//! as is ([`GpuFrame`]); no copy through the CPU.

use super::render::{Gpu, GpuFrame};
use anyhow::{Context, Result, anyhow, bail, ensure};
use lanes_engine::Codec;
use lanes_engine::codec::VideoDecoder;
use lanes_engine::media::{BgraFrame, NativeImage};
use std::sync::{Arc, Once, OnceLock};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaType, IMFSample, IMFTransform, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SA_D3D11_AWARE, MF_VERSION, MFCreateDXGIDeviceManager,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFSTARTUP_NOSOCKET, MFStartup,
    MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER,
    MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::core::{GUID, Interface};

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
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
        }
    });
}

/// Media Foundation's synchronous decoders for the codec, best first.
fn decoders(codec: Codec) -> Result<Vec<IMFActivate>> {
    startup();
    // SAFETY: COM on this thread; the returned array is freed with CoTaskMemFree.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype(codec) };
        let (mut list, mut count) = (std::ptr::null_mut::<Option<IMFActivate>>(), 0u32);
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            None,
            &mut list,
            &mut count,
        )?;
        let found = if list.is_null() {
            Vec::new()
        } else {
            let items = std::slice::from_raw_parts_mut(list, count as usize);
            let found = items.iter_mut().filter_map(Option::take).collect();
            CoTaskMemFree(Some(list.cast()));
            found
        };
        Ok(found)
    }
}

/// Whether this PC's graphics card decodes the codec through Media Foundation (HEVC needs
/// Microsoft's "HEVC Video Extensions"). Tried once by starting a decoder, since a listed
/// decoder may still refuse to run.
pub fn available(gpu: &Arc<Gpu>, codec: Codec) -> bool {
    static H264: OnceLock<bool> = OnceLock::new();
    static HEVC: OnceLock<bool> = OnceLock::new();
    let cell = if codec == Codec::Hevc { &HEVC } else { &H264 };
    *cell.get_or_init(|| match MfDecoder::new(gpu, codec, 1920, 1080) {
        Ok(_) => true,
        Err(e) => {
            lanes_core::logging::info(format!("{} hardware decoding unavailable: {e:#}", codec.name()));
            false
        }
    })
}

pub struct MfDecoder {
    mft: IMFTransform,
    _manager: IMFDXGIDeviceManager,
    provides_samples: bool,
    time: i64,
    codec: Codec,
}

// SAFETY: the decoder is used by one decoding thread at a time; Media Foundation objects are
// free-threaded and the Direct3D device is multithread-protected.
unsafe impl Send for MfDecoder {}

impl MfDecoder {
    pub fn new(gpu: &Arc<Gpu>, codec: Codec, width: u32, height: u32) -> Result<Self> {
        ensure!(gpu.hardware, "no graphics card to decode on");
        let activate =
            decoders(codec)?.into_iter().next().ok_or_else(|| anyhow!("Windows has no {} decoder", codec.name()))?;
        // SAFETY: COM calls on objects created here; the device manager outlives the decoder.
        unsafe {
            let mft: IMFTransform = activate.ActivateObject().context("starting the decoder")?;
            let attrs = mft.GetAttributes()?;
            ensure!(attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0, "the decoder can't use Direct3D 11");
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            let (mut token, mut manager) = (0u32, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or_else(|| anyhow!("no device manager"))?;
            manager.ResetDevice(&gpu.device, token)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .context("the decoder refused the graphics card")?;

            let input: IMFMediaType = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &subtype(codec))?;
            // The HEVC decoder wants the picture size before it offers output formats.
            input.SetUINT64(&MF_MT_FRAME_SIZE, (width as u64) << 32 | height as u64)?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mft.SetInputType(0, &input, 0).context("input type")?;
            let mut this = Self { mft, _manager: manager, provides_samples: false, time: 0, codec };
            this.choose_output()?;
            this.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            this.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(this)
        }
    }

    /// NV12 out (again after a format change).
    fn choose_output(&mut self) -> Result<()> {
        // SAFETY: COM calls on the decoder.
        unsafe {
            for i in 0.. {
                let t = self.mft.GetOutputAvailableType(0, i).context("no NV12 output")?;
                if t.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                    self.mft.SetOutputType(0, &t, 0)?;
                    break;
                }
            }
            let info = self.mft.GetOutputStreamInfo(0)?;
            let flags = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            self.provides_samples = info.dwFlags & flags != 0;
        }
        ensure!(self.provides_samples, "the decoder doesn't hand out GPU pictures");
        Ok(())
    }

    /// One decoded picture, if the decoder has one ready.
    fn output(&mut self) -> Result<Option<BgraFrame>> {
        loop {
            let mut buffer = MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, ..Default::default() };
            let mut status = 0u32;
            // SAFETY: one output buffer; the decoder fills in its own sample.
            let r = unsafe { self.mft.ProcessOutput(0, std::slice::from_mut(&mut buffer), &mut status) };
            // SAFETY: taking ownership of what the decoder put in.
            let sample = unsafe { std::mem::ManuallyDrop::take(&mut buffer.pSample) };
            // SAFETY: as above (events are unused).
            drop(unsafe { std::mem::ManuallyDrop::take(&mut buffer.pEvents) });
            match r {
                Ok(()) => {
                    let Some(sample) = sample else { continue };
                    return Ok(Some(self.frame(sample)?));
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.choose_output()?,
                Err(e) => bail!("decoding: {e}"),
            }
        }
    }

    fn frame(&self, sample: IMFSample) -> Result<BgraFrame> {
        // SAFETY: COM calls on the decoder's sample; the texture is kept alive with the sample.
        unsafe {
            let buffer = sample.GetBufferByIndex(0)?;
            let dxgi: IMFDXGIBuffer = buffer.cast().context("not a GPU picture")?;
            let mut raw = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            let texture = ID3D11Texture2D::from_raw(raw);
            let index = dxgi.GetSubresourceIndex()?;
            let size = self.mft.GetOutputCurrentType(0)?.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
            let (width, height) = ((size >> 32) as u32, size as u32);
            let gpu = GpuFrame { texture, index, keep: Box::new(SampleKeeper(sample)) };
            Ok(BgraFrame { width, height, data: Vec::new(), native: Some(NativeImage(Arc::new(gpu))) })
        }
    }
}

/// Keeps a decoder sample (and so its texture) until the frame is dropped.
struct SampleKeeper(#[allow(dead_code)] IMFSample);

impl VideoDecoder for MfDecoder {
    fn name(&self) -> String {
        format!("Media Foundation ({}, graphics card)", self.codec.name())
    }

    fn decode(&mut self, unit: &[u8]) -> Result<Option<BgraFrame>> {
        // SAFETY: COM calls; the buffer is locked only while copying the access unit in.
        let sample = unsafe {
            let buffer = MFCreateMemoryBuffer(unit.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(unit.as_ptr(), ptr, unit.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(unit.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(self.time)?;
            self.time += 166_667; // 100 ns units; only the order matters
            sample
        };
        let mut newest = None;
        // SAFETY: COM call on the decoder.
        match unsafe { self.mft.ProcessInput(0, &sample, 0) } {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_NOTACCEPTING => {
                // Full: take what's ready, then hand the unit in again.
                newest = self.output()?;
                // SAFETY: as above.
                unsafe { self.mft.ProcessInput(0, &sample, 0) }.context("decoder input")?;
            }
            Err(e) => bail!("decoder input: {e}"),
        }
        while let Some(f) = self.output()? {
            newest = Some(f);
        }
        Ok(newest)
    }
}
