//! Trying the microphone and the camera in Settings: a level meter and a small live picture,
//! each running on its own thread for a little while (so the camera light doesn't stay on).

use eframe::egui;
use lanes_engine::media::{AudioSource, Capturer};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a test runs unless stopped.
const RUN_FOR: Duration = Duration::from_secs(20);

#[derive(Default)]
pub struct MicTest {
    running: Option<Arc<AtomicBool>>,
    /// Recent peak, 0..=1000.
    level: Arc<AtomicU32>,
    error: Arc<Mutex<Option<String>>>,
}

impl MicTest {
    pub fn running(&self) -> bool {
        self.running.as_ref().is_some_and(|r| r.load(Ordering::Relaxed))
    }

    /// 0..=1 (a peak that falls back slowly).
    pub fn level(&self) -> f32 {
        self.level.load(Ordering::Relaxed) as f32 / 1000.0
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().expect("lock").clone()
    }

    pub fn toggle(&mut self, device: String, ctx: &egui::Context) {
        if let Some(r) = self.running.take() {
            r.store(false, Ordering::Relaxed);
            return;
        }
        let run = Arc::new(AtomicBool::new(true));
        self.running = Some(run.clone());
        let (level, error, ctx) = (self.level.clone(), self.error.clone(), ctx.clone());
        *error.lock().expect("lock") = None;
        std::thread::spawn(move || {
            let mut mic = match crate::sound::mic::MicIn::open(Some(device)) {
                Ok(m) => m,
                Err(e) => {
                    *error.lock().expect("lock") = Some(format!("{e:#}"));
                    run.store(false, Ordering::Relaxed);
                    return ctx.request_repaint();
                }
            };
            let start = Instant::now();
            let mut shown = 0f32;
            while run.load(Ordering::Relaxed) && start.elapsed() < RUN_FOR {
                if let Ok(Some(samples)) = mic.read(Duration::from_millis(50)) {
                    let peak = samples.iter().fold(0i32, |m, &s| m.max((s as i32).abs())) as f32 / 32767.0;
                    shown = peak.max(shown * 0.85);
                    level.store((shown.min(1.0) * 1000.0) as u32, Ordering::Relaxed);
                    ctx.request_repaint();
                }
            }
            level.store(0, Ordering::Relaxed);
            run.store(false, Ordering::Relaxed);
            ctx.request_repaint();
        });
    }
}

/// A small picture: width, height, RGBA.
type Picture = (usize, usize, Vec<u8>);

#[derive(Default)]
pub struct CameraTest {
    running: Option<Arc<AtomicBool>>,
    /// The newest picture (width, height, RGBA).
    frame: Arc<Mutex<Option<Picture>>>,
    error: Arc<Mutex<Option<String>>>,
    texture: Option<egui::TextureHandle>,
}

impl CameraTest {
    pub fn running(&self) -> bool {
        self.running.as_ref().is_some_and(|r| r.load(Ordering::Relaxed))
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().expect("lock").clone()
    }

    pub fn toggle(&mut self, device: String, max_height: u32, ctx: &egui::Context) {
        if let Some(r) = self.running.take() {
            r.store(false, Ordering::Relaxed);
            return;
        }
        let run = Arc::new(AtomicBool::new(true));
        self.running = Some(run.clone());
        let (frame, error, ctx) = (self.frame.clone(), self.error.clone(), ctx.clone());
        *error.lock().expect("lock") = None;
        std::thread::spawn(move || {
            let mut camera = match crate::win::camera::Camera::open(Some(&device), max_height) {
                Ok(c) => c,
                Err(e) => {
                    *error.lock().expect("lock") = Some(format!("{e:#}"));
                    run.store(false, Ordering::Relaxed);
                    return ctx.request_repaint();
                }
            };
            let start = Instant::now();
            while run.load(Ordering::Relaxed) && start.elapsed() < RUN_FOR {
                match camera.capture(Duration::from_millis(200)) {
                    Ok(Some(f)) => {
                        *frame.lock().expect("lock") = Some(small_rgba(f.width as usize, f.height as usize, &f.data));
                        ctx.request_repaint();
                    }
                    Ok(None) => {}
                    Err(e) => {
                        *error.lock().expect("lock") = Some(format!("{e:#}"));
                        break;
                    }
                }
            }
            drop(camera); // the camera light goes off
            run.store(false, Ordering::Relaxed);
            ctx.request_repaint();
        });
    }

    /// The picture to show (while running), as a texture.
    pub fn texture(&mut self, ctx: &egui::Context) -> Option<&egui::TextureHandle> {
        if !self.running() {
            self.texture = None;
            return None;
        }
        if let Some((w, h, rgba)) = self.frame.lock().expect("lock").take() {
            let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
            match &mut self.texture {
                Some(t) => t.set(image, egui::TextureOptions::LINEAR),
                None => self.texture = Some(ctx.load_texture("camera-preview", image, egui::TextureOptions::LINEAR)),
            }
        }
        self.texture.as_ref()
    }
}

/// BGRA at most 320 wide → RGBA (every n-th pixel; it's a preview).
fn small_rgba(w: usize, h: usize, bgra: &[u8]) -> Picture {
    let step = w.div_ceil(320).max(1);
    let (sw, sh) = (w / step, h / step);
    let mut out = Vec::with_capacity(sw * sh * 4);
    for y in 0..sh {
        for x in 0..sw {
            let i = ((y * step) * w + x * step) * 4;
            if let Some(p) = bgra.get(i..i + 4) {
                out.extend_from_slice(&[p[2], p[1], p[0], 255]);
            } else {
                out.extend_from_slice(&[0, 0, 0, 255]);
            }
        }
    }
    (sw, sh, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_are_small_and_rgba() {
        let bgra: Vec<u8> = (0..1280 * 720).flat_map(|_| [10u8, 20, 30, 0]).collect();
        let (w, h, rgba) = small_rgba(1280, 720, &bgra);
        assert_eq!((w, h), (320, 180));
        assert_eq!(&rgba[..4], &[30, 20, 10, 255]);
        assert_eq!(rgba.len(), w * h * 4);
    }
}
