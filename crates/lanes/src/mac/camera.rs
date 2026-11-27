//! The viewing PC's camera as an NDI® source on this Mac ("Lanes Camera"). NDI Virtual Input
//! (part of the free NDI Tools) turns an NDI source into a webcam that Teams, Zoom, … can pick;
//! that's a signed camera extension, which Lanes itself couldn't install without an Apple
//! Developer ID. NDI® is a registered trademark of Vizrt NDI AB (https://ndi.video).

use crate::ndi;
use anyhow::{Result, anyhow};
use lanes_engine::media::{BgraFrame, VideoSink};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The NDI source's name (shown as "<Mac name> (Lanes Camera)").
pub const SOURCE: &str = "Lanes Camera";

/// NDI Virtual Input, if installed (NDI Tools puts its apps in /Applications, possibly in a folder).
pub fn virtual_input() -> Option<PathBuf> {
    let apps = std::fs::read_dir("/Applications").ok()?.flatten().map(|e| e.path());
    let mut found = None;
    for p in apps {
        let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if name.contains("Virtual Input") && name.ends_with(".app") {
            found = Some(p);
        } else if name.starts_with("NDI") && p.is_dir() && !name.ends_with(".app") {
            let inner = std::fs::read_dir(&p).ok().into_iter().flatten().flatten().map(|e| e.path());
            found = found.or(inner.into_iter().find(|q| q.to_string_lossy().contains("Virtual Input")));
        }
    }
    found
}

pub struct NdiCamera {
    sender: ndi::Sender,
    /// Why the camera isn't in OBS Virtual Camera instead (told to the viewer).
    pub note: Option<String>,
    from: String,
    frames: u32,
    since: Instant,
}

impl NdiCamera {
    pub fn open(from: &str) -> Result<Self> {
        let sender = ndi::Sender::new(SOURCE).map_err(|e| {
            anyhow!("{e:#}. On the Mac: Lanes → Settings → Camera from your PC (needs NDI Tools, {})", ndi::TOOLS_URL)
        })?;
        Ok(Self { sender, note: None, from: from.to_string(), frames: 0, since: Instant::now() })
    }
}

impl VideoSink for NdiCamera {
    fn name(&self) -> String {
        let mut s = format!(
            "the NDI source \"{SOURCE}\" (NDI Virtual Input: allow its camera extension once, pick the source in its \
             menu bar icon, then \"NDI Video\" in your apps)"
        );
        if let Some(n) = &self.note {
            s += &format!(". {n}");
        }
        s
    }

    fn show(&mut self, frame: &BgraFrame) {
        if frame.data.is_empty() {
            return;
        }
        self.sender.send_bgra(frame.width, frame.height, &frame.data, 30);
        self.frames += 1;
        if self.since.elapsed() >= Duration::from_secs(10) {
            let watching = self.sender.connections(Duration::ZERO);
            lanes_core::logging::info(format!(
                "camera: {}'s camera {}x{} at {:.0} fps to NDI \"{}\", {watching} app(s) watching",
                self.from,
                frame.width,
                frame.height,
                self.frames as f32 / self.since.elapsed().as_secs_f32(),
                self.sender.name()
            ));
            (self.frames, self.since) = (0, Instant::now());
        }
    }
}
