//! Measuring what this PC can send. A few seconds after Lanes starts, and whenever "Check this
//! PC" runs, the encoder encodes a burst of 2560x1440 pictures. On a Mac each encoder setup is
//! tried and the one with the least delay that reaches the highest rate is kept. The result is
//! the most frames per second offered to viewers (`HostSettings::top_fps`), and how fast the
//! encoder is, so lanes that share it only get a rate there's room for.

use anyhow::Result;
#[cfg(any(windows, target_os = "macos"))]
use lanes_core::settings::top_for;

/// What measuring found.
#[derive(Clone, Debug)]
pub struct Calibration {
    /// The most frames per second one lane gets.
    pub top_fps: u32,
    /// How many frames per second the encoder managed.
    pub encoder_fps: u32,
    /// The encoder setup picked (platform-specific).
    pub tuning: u8,
    /// What was measured, for the log and the check.
    pub lines: Vec<String>,
}

/// Measures the Mac's encoder in each setup.
#[cfg(target_os = "macos")]
pub fn calibrate() -> Result<Calibration> {
    use crate::mac::encode::{TUNINGS, measure, set_tuning};
    let (w, h) = (2560, 1440);
    let mut lines = Vec::new();
    let mut results = Vec::new();
    for t in TUNINGS {
        match measure(w, h, t) {
            Ok((fps, delay_ms)) => {
                lines.push(format!(
                    "frame rate: VideoToolbox {w}x{h}, {}: {fps:.0} fps, {delay_ms:.1} ms a frame",
                    t.describe()
                ));
                results.push((t, fps));
            }
            Err(e) => lines.push(format!("frame rate: VideoToolbox, {}: {e:#}", t.describe())),
        }
    }
    anyhow::ensure!(!results.is_empty(), "the encoder couldn't be measured");
    // Virtual screens run at up to 120 Hz.
    let best = results.iter().map(|&(_, fps)| top_for(fps, 120)).max().unwrap_or_default();
    // The least delay (the setups go least delay first) that reaches it.
    let (t, fps) = results.iter().copied().find(|&(_, fps)| top_for(fps, 120) == best).unwrap_or(results[0]);
    set_tuning(t);
    lines.push(format!("frame rate: this Mac sends up to {best} fps, encoder set up as {}", t.describe()));
    Ok(Calibration { top_fps: best, encoder_fps: fps as u32, tuning: t.bits(), lines })
}

/// Measures the graphics card's encoder at the largest display's size; the displays' refresh
/// rates are the ceiling (capture gets no more).
#[cfg(windows)]
pub fn calibrate() -> Result<Calibration> {
    let rates = crate::win::capture::refresh_rates();
    let mut lines: Vec<String> =
        rates.iter().enumerate().map(|(i, hz)| format!("frame rate: display {i} refreshes at {hz:.0} Hz")).collect();
    let (w, h) = crate::win::capture::display_rects()
        .iter()
        .map(|r| (r.width() as u32 & !1, r.height() as u32 & !1))
        .max_by_key(|(w, h)| w * h)
        .unwrap_or((1920, 1080));
    let limit = rates.iter().copied().filter(|&r| r > 0.0).fold(f32::MAX, f32::min);
    let limit = if limit == f32::MAX { lanes_core::settings::BASE_FPS } else { limit.round() as u32 };
    match crate::win::encode::speed(w, h) {
        Ok((waiting_ms, fps)) => {
            let top = top_for(fps, limit);
            lines.push(format!(
                "frame rate: the graphics card encodes {w}x{h} in {waiting_ms:.1} ms a frame, {fps:.0} fps in the background"
            ));
            lines.push(format!("frame rate: this PC sends up to {top} fps"));
            Ok(Calibration { top_fps: top, encoder_fps: fps as u32, tuning: 0, lines })
        }
        Err(e) => {
            lines.push(format!("frame rate: the graphics card can't encode here ({e:#}), openh264 sends up to 60"));
            Ok(Calibration { top_fps: lanes_core::settings::BASE_FPS, encoder_fps: 0, tuning: 0, lines })
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn calibrate() -> Result<Calibration> {
    anyhow::bail!("measuring the encoder works on Windows and macOS")
}

/// Puts a remembered encoder setup in place before anything is measured.
pub fn use_tuning(bits: u8) {
    #[cfg(target_os = "macos")]
    crate::mac::encode::set_tuning(crate::mac::encode::Tuning::from_bits(bits));
    #[cfg(not(target_os = "macos"))]
    let _ = bits;
}
