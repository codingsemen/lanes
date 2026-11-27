//! Anti-aliased shapes for the overlay (GDI+). Plain GDI draws curves without smoothing, which
//! makes small rounded shapes (switches, pills) look cut and jagged. Text stays GDI (ClearType).

use lanes_core::geometry::Rect;
use std::sync::Once;
use windows::Win32::Foundation::COLORREF;
use windows::Win32::Graphics::Gdi::HDC;
use windows::Win32::Graphics::GdiPlus::{
    FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath, GdipCreatePen1,
    GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen, GdipDrawLine,
    GdipDrawPath, GdipFillPath, GdipSetPenEndCap, GdipSetPenStartCap, GdipSetPixelOffsetMode, GdipSetSmoothingMode,
    GdiplusStartup, GdiplusStartupInput, GpBrush, GpGraphics, GpPath, LineCapRound, PixelOffsetModeHalf,
    SmoothingModeAntiAlias, UnitPixel,
};

fn startup() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let input = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
        let mut token = 0usize;
        // SAFETY: valid input; GDI+ stays up for the process' lifetime.
        unsafe { GdiplusStartup(&mut token, &input, std::ptr::null_mut()) };
    });
}

fn argb(c: COLORREF) -> u32 {
    argb_alpha(c, 0xFF)
}

fn argb_alpha(c: COLORREF, alpha: u8) -> u32 {
    (alpha as u32) << 24 | (c.0 & 0xFF) << 16 | (c.0 >> 8 & 0xFF) << 8 | (c.0 >> 16 & 0xFF)
}

/// GDI+ drawing on a device context, anti-aliased.
pub struct Canvas(*mut GpGraphics);

impl Canvas {
    /// # Safety
    /// `hdc` must stay valid while the canvas lives.
    pub unsafe fn new(hdc: HDC) -> Option<Self> {
        startup();
        let mut g = std::ptr::null_mut();
        // SAFETY: valid DC; the graphics object is deleted in Drop.
        unsafe {
            GdipCreateFromHDC(hdc, &mut g);
            if g.is_null() {
                return None;
            }
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
        }
        Some(Self(g))
    }

    /// A rectangle with rounded corners (`radius` up to half the shorter side: a pill), filled and
    /// optionally outlined.
    pub fn rounded(&self, r: Rect, radius: i32, fill: COLORREF, border: Option<COLORREF>) {
        self.rounded_alpha(r, radius, fill, 0xFF, border);
    }

    /// Like `rounded`, the fill see-through by `alpha` (0 clear … 255 solid).
    pub fn rounded_alpha(&self, r: Rect, radius: i32, fill: COLORREF, alpha: u8, border: Option<COLORREF>) {
        let (x, y, w, h) = (r.left as f32, r.top as f32, r.width() as f32, r.height() as f32);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let d = (radius as f32 * 2.0).min(w).min(h).max(0.1);
        // SAFETY: GDI+ objects are created and deleted here.
        unsafe {
            let mut path: *mut GpPath = std::ptr::null_mut();
            GdipCreatePath(FillModeAlternate, &mut path);
            if path.is_null() {
                return;
            }
            GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
            GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
            GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
            GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
            GdipClosePathFigure(path);
            let mut brush = std::ptr::null_mut();
            GdipCreateSolidFill(argb_alpha(fill, alpha), &mut brush);
            GdipFillPath(self.0, brush as *mut GpBrush, path);
            GdipDeleteBrush(brush as *mut GpBrush);
            if let Some(b) = border {
                let mut pen = std::ptr::null_mut();
                GdipCreatePen1(argb(b), 1.0, UnitPixel, &mut pen);
                GdipDrawPath(self.0, pen, path);
                GdipDeletePen(pen);
            }
            GdipDeletePath(path);
        }
    }

    /// A line with round ends.
    pub fn line(&self, from: (f32, f32), to: (f32, f32), width: f32, color: COLORREF) {
        // SAFETY: the pen is created and deleted here.
        unsafe {
            let mut pen = std::ptr::null_mut();
            GdipCreatePen1(argb(color), width, UnitPixel, &mut pen);
            GdipSetPenStartCap(pen, LineCapRound);
            GdipSetPenEndCap(pen, LineCapRound);
            GdipDrawLine(self.0, pen, from.0, from.1, to.0, to.1);
            GdipDeletePen(pen);
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: created in `new`.
        unsafe { GdipDeleteGraphics(self.0) };
    }
}
