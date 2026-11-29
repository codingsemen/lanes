//! Screen capture with DXGI Desktop Duplication (Windows 8+). Displays are numbered left to right.

use crate::win::input::WinInjector;
use anyhow::{Context, Result, anyhow};
use lanes_core::geometry::Rect;
use lanes_engine::media::{BgraFrame, CaptureOptions, Capturer, HostPlatform, InputInjector};
use std::time::Duration;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

pub struct WinPlatform;

impl HostPlatform for WinPlatform {
    /// Desktop Duplication never draws the pointer and doesn't scale: `options` don't apply.
    fn open_display(&self, index: u32, _options: CaptureOptions) -> Result<Box<dyn Capturer>> {
        Ok(Box::new(DxgiCapturer::open(index)?))
    }

    fn input(&self) -> Box<dyn InputInjector> {
        Box::new(WinInjector::new(display_rects()))
    }

    fn clipboard(&self) -> Option<lanes_engine::clipboard::ClipboardSource> {
        Some(crate::clipboard::source())
    }

    /// What this PC plays, for the viewer (WASAPI loopback of the default speakers).
    fn audio(&self) -> Result<Box<dyn lanes_engine::media::AudioSource>> {
        Ok(Box::new(crate::sound::mic::MicIn::loopback()?))
    }
}

struct Output {
    adapter: IDXGIAdapter1,
    output: IDXGIOutput1,
    rect: Rect,
}

fn outputs() -> Result<Vec<Output>> {
    // SAFETY: COM calls on interfaces we own; loops end on DXGI_ERROR_NOT_FOUND.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut out = Vec::new();
        for a in 0.. {
            let adapter = match factory.EnumAdapters1(a) {
                Ok(x) => x,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e.into()),
            };
            for o in 0.. {
                let output = match adapter.EnumOutputs(o) {
                    Ok(x) => x,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(e.into()),
                };
                let desc = output.GetDesc()?;
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let r = desc.DesktopCoordinates;
                out.push(Output {
                    adapter: adapter.clone(),
                    output: output.cast()?,
                    rect: Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
                });
            }
        }
        out.sort_by_key(|o| (o.rect.left, o.rect.top));
        Ok(out)
    }
}

/// Display rectangles in virtual-screen pixels, numbered like `open_display`.
pub fn display_rects() -> Vec<Rect> {
    outputs().map(|v| v.into_iter().map(|o| o.rect).collect()).unwrap_or_default()
}

pub struct DxgiCapturer {
    index: u32,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    duplication: Option<IDXGIOutputDuplication>,
    staging: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    /// False until the first image after (re)starting duplication was delivered.
    delivered: bool,
}

// SAFETY: the capturer is moved once into its streaming thread and only used there.
unsafe impl Send for DxgiCapturer {}

impl DxgiCapturer {
    pub fn open(index: u32) -> Result<Self> {
        let all = outputs()?;
        let count = all.len();
        let o = all
            .into_iter()
            .nth(index as usize)
            .ok_or_else(|| anyhow!("display {index} does not exist ({count} available)"))?;
        let (mut device, mut context) = (None, None);
        // SAFETY: out pointers are valid locals.
        unsafe {
            D3D11CreateDevice(
                &o.adapter.cast::<IDXGIAdapter>()?,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("creating D3D11 device")?;
        }
        let mut cap = Self {
            index,
            device: device.context("no D3D11 device")?,
            context: context.context("no D3D11 context")?,
            output: o.output,
            duplication: None,
            staging: None,
            width: o.rect.width() as u32,
            height: o.rect.height() as u32,
            delivered: false,
        };
        cap.duplicate().with_context(|| format!("display {index}: starting desktop duplication"))?;
        Ok(cap)
    }

    fn duplicate(&mut self) -> Result<()> {
        self.duplication = None;
        self.delivered = false;
        // SAFETY: COM calls on owned interfaces.
        let dup = unsafe { self.output.DuplicateOutput(&self.device)? };
        // SAFETY: as above.
        let desc = unsafe { dup.GetDesc() };
        self.width = desc.ModeDesc.Width;
        self.height = desc.ModeDesc.Height;
        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: self.width,
            Height: self.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        // SAFETY: desc and out pointer are valid locals.
        unsafe { self.device.CreateTexture2D(&tex_desc, None, Some(&mut staging))? };
        self.staging = staging;
        self.duplication = Some(dup);
        Ok(())
    }
}

impl Capturer for DxgiCapturer {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn capture(&mut self, timeout: Duration) -> Result<Option<BgraFrame>> {
        let Some(dup) = self.duplication.clone() else {
            // Lost earlier (UAC prompt, lock screen, mode change): try again.
            std::thread::sleep(timeout);
            let _ = self.duplicate();
            return Ok(None);
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: out pointers are valid locals.
        match unsafe { dup.AcquireNextFrame(timeout.as_millis() as u32, &mut info, &mut resource) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                self.duplication = None;
                return Ok(None);
            }
            Err(e) => return Err(e).with_context(|| format!("display {}: capture", self.index)),
        }
        let result = (|| -> Result<Option<BgraFrame>> {
            if info.LastPresentTime == 0 && self.delivered {
                return Ok(None); // only the mouse pointer changed
            }
            let texture: ID3D11Texture2D = resource.context("no desktop image")?.cast()?;
            let staging = self.staging.as_ref().context("no staging texture")?;
            // SAFETY: both textures belong to self.device; Map/Unmap are paired.
            unsafe {
                self.context.CopyResource(staging, &texture);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                let row = self.width as usize * 4;
                let mut data = vec![0u8; row * self.height as usize];
                for y in 0..self.height as usize {
                    let src =
                        std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), row);
                    data[y * row..(y + 1) * row].copy_from_slice(src);
                }
                self.context.Unmap(staging, 0);
                self.delivered = true;
                Ok(Some(BgraFrame::new(self.width, self.height, data)))
            }
        })();
        // SAFETY: pairs with the successful AcquireNextFrame above.
        let _ = unsafe { dup.ReleaseFrame() };
        result
    }
}
