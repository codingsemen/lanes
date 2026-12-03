//! Direct3D 11 presentation for lane windows.
//!
//! A flip-model swap chain per window: no copy into the desktop compositor's surface (GDI's
//! StretchDIBits goes through that), and in a borderless window covering its monitor Windows
//! can scan it out directly ("independent flip"). Lowest-latency pacing presents with tearing
//! allowed and without waiting for the refresh; Smooth waits for it.
//!
//! The GPU's video processor does scaling and colour conversion: from a decoder's NV12 texture
//! (hardware decoding, no copy through the CPU) or from a BGRA picture uploaded from the CPU
//! (openh264). The overlay is drawn with GDI onto the back buffer (the swap chain is
//! GDI-compatible), so it's the same drawing code as the fallback path.

use anyhow::{Context, Result, anyhow, bail};
use lanes_core::geometry::Rect;
use lanes_core::logging;
use lanes_engine::media::BgraFrame;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0, D3D11_VIDEO_COLOR_RGBA,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11RenderTargetView, ID3D11Texture2D,
    ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_RATIONAL,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_ERROR_WAS_STILL_DRAWING, DXGI_FEATURE_PRESENT_ALLOW_TEARING,
    DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT, DXGI_PRESENT_ALLOW_TEARING, DXGI_PRESENT_DO_NOT_WAIT, DXGI_SCALING_NONE,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING,
    DXGI_SWAP_CHAIN_FLAG_GDI_COMPATIBLE, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice1,
    IDXGIFactory2, IDXGIFactory5, IDXGISurface1, IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::HDC;
use windows::core::Interface;

/// The Direct3D device shared by the lane windows and the hardware decoders.
pub struct Gpu {
    pub device: ID3D11Device,
    context: ID3D11DeviceContext,
    video: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    factory: IDXGIFactory2,
    tearing: bool,
    /// The device is a real graphics card (WARP, the software rasterizer, can't decode video).
    pub hardware: bool,
    /// Serializes use of the immediate context between windows (one UI thread today, but the
    /// device is shared with decoder threads through Media Foundation's lock).
    lock: Mutex<()>,
}

// SAFETY: the device is created multithread-protected; the immediate and video contexts are
// only used under `lock`.
unsafe impl Send for Gpu {}
unsafe impl Sync for Gpu {}

impl Gpu {
    /// A hardware device, else WARP (the software rasterizer: still flip-model presentation).
    pub fn new() -> Result<Arc<Self>> {
        match Self::with(true) {
            Ok(g) => Ok(g),
            Err(e) => {
                logging::info(format!("no hardware Direct3D device ({e:#}); trying WARP"));
                Self::with(false)
            }
        }
    }

    fn with(hardware: bool) -> Result<Arc<Self>> {
        let mut device = None;
        let mut context = None;
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        let kind = if hardware { D3D_DRIVER_TYPE_HARDWARE } else { D3D_DRIVER_TYPE_WARP };
        // SAFETY: out pointers are valid; COM objects are reference counted.
        unsafe {
            D3D11CreateDevice(
                None,
                kind,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("D3D11CreateDevice")?;
            let device: ID3D11Device = device.ok_or_else(|| anyhow!("no device"))?;
            let context: ID3D11DeviceContext = context.ok_or_else(|| anyhow!("no context"))?;
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            if let Ok(dxgi) = device.cast::<IDXGIDevice1>() {
                let _ = dxgi.SetMaximumFrameLatency(1);
            }
            let video: ID3D11VideoDevice = device.cast().context("no video device")?;
            let video_context: ID3D11VideoContext = context.cast().context("no video context")?;
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let mut allow = windows::core::BOOL(0);
            let tearing = factory
                .cast::<IDXGIFactory5>()
                .and_then(|f| {
                    f.CheckFeatureSupport(
                        DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                        (&mut allow as *mut windows::core::BOOL).cast(),
                        size_of::<windows::core::BOOL>() as u32,
                    )
                })
                .is_ok()
                && allow.as_bool();
            logging::info(format!(
                "Direct3D: {} device, tearing {}",
                if hardware { "hardware" } else { "WARP" },
                if tearing { "supported" } else { "not supported" }
            ));
            Ok(Arc::new(Self {
                device,
                context,
                video,
                video_context,
                factory,
                tearing,
                hardware,
                lock: Mutex::new(()),
            }))
        }
    }
}

impl Gpu {
    /// Presenting with tearing is possible (lowest-latency pacing).
    pub fn tearing(&self) -> bool {
        self.tearing
    }
}

/// A GPU picture from the hardware decoder: an NV12 texture (array slice `index`), kept alive
/// (with its decoder sample) until drawn.
pub struct GpuFrame {
    pub texture: ID3D11Texture2D,
    pub index: u32,
    /// Holds the decoder's sample so the texture isn't reused while shown (only dropped).
    #[allow(dead_code)]
    pub keep: Box<dyn std::any::Any>,
}

// SAFETY: textures belong to the multithread-protected shared device; only read when drawn.
unsafe impl Send for GpuFrame {}
unsafe impl Sync for GpuFrame {}

/// Video processor for one input size/format and one output size.
struct Processor {
    key: (u32, u32, DXGI_FORMAT, u32, u32),
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
}

/// A lane window's swap chain.
pub struct Surface {
    gpu: Arc<Gpu>,
    swap: IDXGISwapChain1,
    flags: DXGI_SWAP_CHAIN_FLAG,
    size: (u32, u32),
    processor: Option<Processor>,
    /// For CPU pictures (openh264): uploaded here, then processed like a decoder texture.
    upload: Option<(ID3D11Texture2D, (u32, u32))>,
}

/// What became of a picture handed to `Surface::draw`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drawn {
    Shown,
    /// Windows wasn't ready for it: dropped, draw again (the newest picture) shortly.
    Skipped,
}

/// How to present.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Present {
    /// At once, tearing allowed.
    Immediate,
    /// At the next refresh.
    VSync,
}

impl Surface {
    pub fn new(gpu: Arc<Gpu>, hwnd: HWND, width: u32, height: u32) -> Result<Self> {
        let base = DXGI_SWAP_CHAIN_FLAG_GDI_COMPATIBLE;
        let tearing = if gpu.tearing { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING } else { DXGI_SWAP_CHAIN_FLAG(0) };
        let make = |flags: DXGI_SWAP_CHAIN_FLAG| {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width.max(1),
                Height: height.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_NONE,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: flags.0 as u32,
                ..Default::default()
            };
            // SAFETY: valid device and window.
            unsafe { gpu.factory.CreateSwapChainForHwnd(&gpu.device, hwnd, &desc, None, None) }
        };
        let (swap, flags) = match make(base | tearing) {
            Ok(s) => (s, base | tearing),
            Err(_) if tearing.0 != 0 => (make(base).context("swap chain")?, base),
            Err(e) => bail!("swap chain: {e}"),
        };
        // SAFETY: valid factory and window; Alt+Enter would switch to exclusive fullscreen.
        let _ = unsafe { gpu.factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER) };
        Ok(Self { gpu, swap, flags, size: (width.max(1), height.max(1)), processor: None, upload: None })
    }

    /// Draws `frame` into `dst` (the rest black), lets `overlay` paint with GDI, and presents.
    /// Presenting never waits: when Windows isn't ready for another picture, this one is
    /// dropped (`Drawn::Skipped`) and the next one goes instead, so a stalled screen or driver
    /// doesn't hold up the lane (or, through the shared device, decoding).
    pub fn draw(
        &mut self,
        area: Rect,
        frame: Option<&BgraFrame>,
        source: (u32, u32),
        dst: Rect,
        present: Present,
        overlay: impl FnOnce(HDC),
    ) -> Result<Drawn> {
        let started = std::time::Instant::now();
        let gpu = self.gpu.clone();
        let _guard = gpu.lock.lock().unwrap_or_else(|e| e.into_inner());
        let locked = started.elapsed();
        let size = (area.width().max(1) as u32, area.height().max(1) as u32);
        // SAFETY: Direct3D calls on objects owned by this surface and the shared device, under the
        // device lock; no back-buffer references are held across ResizeBuffers.
        unsafe {
            if size != self.size {
                self.processor = None;
                self.swap.ResizeBuffers(0, size.0, size.1, DXGI_FORMAT_UNKNOWN, self.flags)?;
                self.size = size;
            }
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            gpu.device.CreateRenderTargetView(&back, None, Some(&mut rtv))?;
            if let Some(rtv) = &rtv {
                gpu.context.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 1.0]);
            }
            drop(rtv);

            let input = match frame {
                Some(f) => self.input_texture(f)?,
                None => None,
            };
            if let Some((texture, index, format)) = input {
                self.process(&back, &texture, index, format, source, dst)?;
            }

            let surface: IDXGISurface1 = back.cast()?;
            let hdc = surface.GetDC(false)?;
            overlay(hdc);
            surface.ReleaseDC(None)?;
            drop(surface);
            drop(back);

            let (interval, flags) = match present {
                Present::Immediate if self.flags.0 & DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 != 0 => {
                    (0, DXGI_PRESENT_ALLOW_TEARING)
                }
                Present::Immediate => (0, DXGI_PRESENT(0)),
                Present::VSync => (1, DXGI_PRESENT(0)),
            };
            let drawn = started.elapsed();
            let result = self.swap.Present(interval, flags | DXGI_PRESENT_DO_NOT_WAIT);
            let total = started.elapsed();
            if total > std::time::Duration::from_millis(500) {
                lanes_core::logging::warn(format!(
                    "lane window: drawing took {} ms (waiting for the other lane {} ms, drawing {} ms, presenting {} ms)",
                    total.as_millis(),
                    locked.as_millis(),
                    (drawn - locked).as_millis(),
                    (total - drawn).as_millis()
                ));
            }
            if result == DXGI_ERROR_WAS_STILL_DRAWING {
                return Ok(Drawn::Skipped);
            }
            result.ok()?;
        }
        Ok(Drawn::Shown)
    }

    /// The texture to process: the decoder's (NV12) or the CPU picture uploaded (BGRA).
    ///
    /// # Safety
    /// Direct3D calls; the caller holds the device lock.
    unsafe fn input_texture(&mut self, f: &BgraFrame) -> Result<Option<(ID3D11Texture2D, u32, DXGI_FORMAT)>> {
        if let Some(gpu) = f.native.as_ref().and_then(|n| n.0.downcast_ref::<GpuFrame>()) {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: valid texture.
            unsafe { gpu.texture.GetDesc(&mut desc) };
            return Ok(Some((gpu.texture.clone(), gpu.index, desc.Format)));
        }
        if f.data.len() < (f.width * f.height * 4) as usize || f.width == 0 {
            return Ok(None);
        }
        let size = (f.width, f.height);
        if self.upload.as_ref().is_none_or(|(_, s)| *s != size) {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: f.width,
                Height: f.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                ..Default::default()
            };
            let mut t = None;
            // SAFETY: valid description and out pointer.
            unsafe { self.gpu.device.CreateTexture2D(&desc, None, Some(&mut t))? };
            self.upload = Some((t.ok_or_else(|| anyhow!("no upload texture"))?, size));
        }
        let (texture, _) = self.upload.as_ref().expect("made above");
        // SAFETY: the data covers width × height × 4 bytes, rows of width × 4.
        unsafe {
            self.gpu.context.UpdateSubresource(texture, 0, None, f.data.as_ptr().cast(), f.width * 4, 0);
        }
        Ok(Some((texture.clone(), 0, DXGI_FORMAT_B8G8R8A8_UNORM)))
    }

    /// Scales and converts `texture` into the back buffer at `dst`.
    ///
    /// # Safety
    /// Direct3D calls; the caller holds the device lock.
    unsafe fn process(
        &mut self,
        back: &ID3D11Texture2D,
        texture: &ID3D11Texture2D,
        index: u32,
        format: DXGI_FORMAT,
        source: (u32, u32),
        dst: Rect,
    ) -> Result<()> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: valid texture.
        unsafe { texture.GetDesc(&mut desc) };
        let (sw, sh) = (source.0.min(desc.Width).max(1), source.1.min(desc.Height).max(1));
        let key = (desc.Width, desc.Height, format, self.size.0, self.size.1);
        let gpu = self.gpu.clone();
        if self.processor.as_ref().is_none_or(|p| p.key != key) {
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
                InputWidth: desc.Width,
                InputHeight: desc.Height,
                OutputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
                OutputWidth: self.size.0,
                OutputHeight: self.size.1,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            // SAFETY: valid description; the video device belongs to the shared device.
            unsafe {
                let enumerator = gpu.video.CreateVideoProcessorEnumerator(&content)?;
                let processor = gpu.video.CreateVideoProcessor(&enumerator, 0)?;
                let vc = &gpu.video_context;
                // Limited-range BT.601 for YCbCr input (what openh264's own conversion uses, so
                // both decoders show the same colours); full-range RGB otherwise and out.
                let input_space = if format == DXGI_FORMAT_B8G8R8A8_UNORM { 0 } else { 1 << 4 };
                vc.VideoProcessorSetStreamColorSpace(
                    &processor,
                    0,
                    &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: input_space },
                );
                vc.VideoProcessorSetOutputColorSpace(&processor, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 });
                vc.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
                let black = D3D11_VIDEO_COLOR {
                    Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } },
                };
                vc.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
                self.processor = Some(Processor { key, enumerator, processor });
            }
        }
        let p = self.processor.as_ref().expect("made above");
        // SAFETY: views are created on textures of the shared device and dropped after the blit.
        unsafe {
            let mut input: Option<ID3D11VideoProcessorInputView> = None;
            let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: index },
                },
            };
            gpu.video.CreateVideoProcessorInputView(texture, &p.enumerator, &in_desc, Some(&mut input))?;
            let mut output: Option<ID3D11VideoProcessorOutputView> = None;
            let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            gpu.video.CreateVideoProcessorOutputView(back, &p.enumerator, &out_desc, Some(&mut output))?;
            let output = output.ok_or_else(|| anyhow!("no output view"))?;
            let vc = &gpu.video_context;
            let src = RECT { left: 0, top: 0, right: sw as i32, bottom: sh as i32 };
            let dst = RECT { left: dst.left, top: dst.top, right: dst.right, bottom: dst.bottom };
            let full = RECT { left: 0, top: 0, right: self.size.0 as i32, bottom: self.size.1 as i32 };
            vc.VideoProcessorSetStreamSourceRect(&p.processor, 0, true, Some(&src));
            vc.VideoProcessorSetStreamDestRect(&p.processor, 0, true, Some(&dst));
            vc.VideoProcessorSetOutputTargetRect(&p.processor, true, Some(&full));
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(input),
                ..Default::default()
            };
            let r = vc.VideoProcessorBlt(&p.processor, &output, 0, std::slice::from_ref(&stream));
            std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
            r.context("video processor")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
    };
    use windows::core::w;

    /// Draws CPU pictures through the video processor into a flip-model swap chain, resizes, and
    /// both pacing modes present (on CI's WARP device if there's no graphics card).
    #[test]
    fn draws_and_presents_cpu_pictures() {
        let gpu = match Gpu::new() {
            Ok(g) => g,
            Err(e) => return eprintln!("no Direct3D here: {e:#}"),
        };
        // SAFETY: a plain hidden window, destroyed at the end.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("lanes render test"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                640,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("window");
        let mut surface = Surface::new(gpu, hwnd, 640, 400).expect("swap chain");
        let frame = BgraFrame::new(320, 180, vec![200; 320 * 180 * 4]);
        let mut overlay_ran = 0;
        for (area, present) in [
            (Rect::new(0, 0, 640, 400), Present::Immediate),
            (Rect::new(0, 0, 800, 450), Present::VSync),
            (Rect::new(0, 0, 800, 450), Present::Immediate),
        ] {
            let dst = lanes_core::geometry::fit(320, 180, area);
            surface.draw(area, Some(&frame), (320, 180), dst, present, |_hdc| overlay_ran += 1).expect("draw");
        }
        surface
            .draw(Rect::new(0, 0, 800, 450), None, (320, 180), Rect::new(0, 0, 0, 0), Present::Immediate, |_| {})
            .expect("black");
        assert_eq!(overlay_ran, 3);
        // SAFETY: created above.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}
