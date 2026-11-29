//! The microphone (the system's default input), captured for the PC being viewed: 48 kHz stereo
//! 16-bit like the host's sound (`lanes_proto::audio`). A mono microphone goes to both channels;
//! other rates are resampled.

use anyhow::{Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use lanes_core::logging;
use lanes_engine::audio::RATE;
use lanes_engine::media::AudioSource;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::Duration;

pub struct MicIn {
    rx: Receiver<Vec<i16>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MicIn {
    /// Starts capturing `device` (its name; None or not found: the default microphone) on its
    /// own thread (cpal streams stay on the thread that made them).
    pub fn open(device: Option<String>) -> Result<Self> {
        Self::start(device, false)
    }

    /// What this PC plays (its default speakers), for a viewer: WASAPI loopback on Windows.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn loopback() -> Result<Self> {
        Self::start(None, true)
    }

    fn start(device: Option<String>, loopback: bool) -> Result<Self> {
        let what = if loopback { "this PC's sound" } else { "the microphone" };
        let (tx, rx) = sync_channel(100);
        let (ready_tx, ready_rx) = sync_channel::<Result<String, String>>(1);
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let thread = std::thread::Builder::new().name("mic".into()).spawn(move || {
            let stream = match open(tx, device.as_deref(), loopback) {
                Ok((stream, name)) => {
                    let _ = ready_tx.send(Ok(name));
                    stream
                }
                Err(e) => return drop(ready_tx.send(Err(e))),
            };
            while !s.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(50));
            }
            drop(stream);
        })?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(name)) if loopback => logging::info(format!("sound: sending what {name} plays")),
            Ok(Ok(name)) => logging::info(format!("microphone: sending {name}")),
            Ok(Err(e)) => return Err(anyhow!("can't use {what}: {e}")),
            Err(_) => return Err(anyhow!("{what} didn't start")),
        }
        Ok(Self { rx, stop, thread: Some(thread) })
    }
}

impl AudioSource for MicIn {
    fn read(&mut self, timeout: Duration) -> Result<Option<Vec<i16>>> {
        match self.rx.recv_timeout(timeout) {
            Ok(v) => Ok(Some(v)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(anyhow!("the microphone stopped")),
        }
    }
}

impl Drop for MicIn {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The microphones, by name (the default first).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn devices() -> Vec<String> {
    let host = cpal::default_host();
    let default = host.default_input_device().map(|d| d.to_string());
    let mut names: Vec<String> = host.input_devices().map(|d| d.map(|d| d.to_string()).collect()).unwrap_or_default();
    names.sort();
    names.dedup();
    if let Some(d) = default {
        names.retain(|n| *n != d);
        names.insert(0, d);
    }
    names
}

fn open(tx: SyncSender<Vec<i16>>, wanted: Option<&str>, loopback: bool) -> Result<(cpal::Stream, String), String> {
    let host = cpal::default_host();
    if loopback {
        // An input stream on an output device is WASAPI's loopback: what the device plays.
        let device = host.default_output_device().ok_or("no speakers")?;
        let supported = device.default_output_config().map_err(|e| e.to_string())?;
        return build(tx, device, supported, "sound");
    }
    let chosen = wanted.filter(|w| !w.is_empty()).and_then(|w| host.input_devices().ok()?.find(|d| d.to_string() == w));
    if let (Some(w), None) = (wanted.filter(|w| !w.is_empty()), &chosen) {
        logging::warn(format!("microphone: {w} isn't there; using the default one"));
    }
    let device = chosen.or_else(|| host.default_input_device()).ok_or("no microphone")?;
    let supported = device.default_input_config().map_err(|e| e.to_string())?;
    build(tx, device, supported, "microphone")
}

/// A capture stream delivering 48 kHz stereo pieces to `tx`.
fn build(
    tx: SyncSender<Vec<i16>>,
    device: cpal::Device,
    supported: cpal::SupportedStreamConfig,
    what: &'static str,
) -> Result<(cpal::Stream, String), String> {
    let name = device.to_string();
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let channels = config.channels.max(1) as usize;
    let rate = config.sample_rate.max(1);
    let mut warned = false;
    let on_error = move |e: cpal::Error| {
        if !std::mem::replace(&mut warned, true) {
            logging::warn(format!("{what}: {e}"));
        }
    };
    let mut to48 = To48k::new(rate);
    // Drops pieces while the sender is behind instead of blocking the audio thread.
    let mut deliver = move |frames: &mut dyn Iterator<Item = (f32, f32)>| {
        let mut out = Vec::new();
        to48.feed(frames, &mut out);
        if !out.is_empty() {
            let _ = tx.try_send(out);
        }
    };
    let stream = match format {
        cpal::SampleFormat::F32 => device.build_input_stream(
            config,
            move |data: &[f32], _| deliver(&mut data.chunks(channels).map(stereo)),
            on_error,
            None,
        ),
        cpal::SampleFormat::I16 => device.build_input_stream(
            config,
            move |data: &[i16], _| {
                let f = |v: i16| v as f32 / i16::MAX as f32;
                deliver(&mut data.chunks(channels).map(|c| stereo(&c.iter().map(|&v| f(v)).collect::<Vec<_>>())))
            },
            on_error,
            None,
        ),
        other => return Err(format!("the {what} delivers {other:?} samples")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok((stream, format!("{name} ({rate} Hz, {channels} channel(s))")))
}

/// A device frame as left and right (mono: the same on both).
fn stereo(frame: &[f32]) -> (f32, f32) {
    match frame {
        [m] => (*m, *m),
        [l, r, ..] => (*l, *r),
        [] => (0.0, 0.0),
    }
}

/// Linear resampling from the device's rate to 48 kHz, across buffer boundaries.
struct To48k {
    /// Device frames per 48 kHz frame.
    step: f64,
    /// Position of the next output frame in `buf`.
    pos: f64,
    /// Frames not used up yet (at least the last one, for interpolating into the next buffer).
    buf: Vec<(f32, f32)>,
}

impl To48k {
    fn new(device_rate: u32) -> Self {
        Self { step: device_rate as f64 / RATE as f64, pos: 0.0, buf: Vec::new() }
    }

    fn feed(&mut self, frames: &mut dyn Iterator<Item = (f32, f32)>, out: &mut Vec<i16>) {
        self.buf.extend(frames);
        let to = |v: f32| (v.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        while self.pos + 1.0 < self.buf.len() as f64 {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            let (a, b) = (self.buf[i], self.buf[i + 1]);
            out.push(to(a.0 * (1.0 - t) + b.0 * t));
            out.push(to(a.1 * (1.0 - t) + b.1 * t));
            self.pos += self.step;
        }
        let used = (self.pos as usize).min(self.buf.len().saturating_sub(1));
        self.buf.drain(..used);
        self.pos -= used as f64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(rate: u32, frames: usize, pieces: usize) -> Vec<i16> {
        let mut r = To48k::new(rate);
        let mut out = Vec::new();
        for _ in 0..pieces {
            r.feed(&mut (0..frames).map(|_| (0.5, -0.5)), &mut out);
        }
        out
    }

    #[test]
    fn one_second_at_any_rate_becomes_one_second_at_48_khz() {
        for rate in [16_000, 44_100, 48_000, 96_000] {
            let out = run(rate, rate as usize / 100, 100);
            let frames = out.len() / 2;
            assert!((47_990..=48_000).contains(&frames), "{rate} Hz gave {frames} frames");
            assert_eq!(out[0], (0.5 * i16::MAX as f32) as i16);
            assert_eq!(out[1], (-0.5 * i16::MAX as f32) as i16);
        }
    }

    #[test]
    fn a_mono_microphone_is_heard_on_both_sides() {
        assert_eq!(stereo(&[0.25]), (0.25, 0.25));
        assert_eq!(stereo(&[0.1, 0.2, 0.3]), (0.1, 0.2));
    }
}
