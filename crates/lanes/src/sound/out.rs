//! Plays sound that arrives over the network (the host's sound on the viewer; the viewer's
//! microphone into a virtual microphone on the host) through cpal, with a small jitter buffer: playback starts
//! once about 30 ms are queued, and a queue that grows past 100 ms (clock drift, a hiccup) is
//! trimmed back, so the sound never trails the picture by more than that. The device's own rate
//! and channel count are used; 48 kHz stereo is resampled to them if they differ.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use lanes_core::logging;
use lanes_engine::audio::RATE;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Samples (interleaved stereo at 48 kHz) per millisecond.
const PER_MS: usize = RATE as usize * 2 / 1000;
const START_AT: usize = 30 * PER_MS;
const TRIM_ABOVE: usize = 100 * PER_MS;
const TRIM_TO: usize = 40 * PER_MS;

#[derive(Default)]
struct Queue {
    samples: VecDeque<i16>,
    playing: bool,
}

pub struct AudioOut {
    queue: Arc<Mutex<Queue>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl AudioOut {
    /// Opens the default output device on its own thread (cpal streams stay on the thread that
    /// made them).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn start() -> Self {
        Self::start_on(None)
    }

    /// Opens the output device whose name contains `device` (else the default one).
    pub fn start_on(device: Option<String>) -> Self {
        let queue = Arc::new(Mutex::new(Queue::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (q, s) = (queue.clone(), stop.clone());
        let thread = std::thread::Builder::new()
            .name("audio-out".into())
            .spawn(move || {
                let stream = match open(q, device.as_deref()) {
                    Ok(stream) => stream,
                    Err(e) => return logging::warn(format!("sound: can't play: {e}")),
                };
                while !s.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                drop(stream);
            })
            .ok();
        Self { queue, stop, thread }
    }

    pub fn push(&self, samples: &[i16]) {
        let mut q = self.queue.lock().expect("lock");
        q.samples.extend(samples);
        if q.samples.len() > TRIM_ABOVE {
            let extra = q.samples.len() - TRIM_TO;
            q.samples.drain(..extra & !1);
        }
    }
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The output device whose name contains `name` (case ignored).
pub fn output_device(name: &str) -> Option<cpal::Device> {
    let wanted = name.to_lowercase();
    cpal::default_host().output_devices().ok()?.find(|d| d.to_string().to_lowercase().contains(&wanted))
}

fn open(queue: Arc<Mutex<Queue>>, name: Option<&str>) -> Result<cpal::Stream, String> {
    let device = match name {
        Some(n) => output_device(n).ok_or_else(|| format!("no sound device named {n}"))?,
        None => cpal::default_host().default_output_device().ok_or("no sound output device")?,
    };
    let supported = device.default_output_config().map_err(|e| e.to_string())?;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let channels = config.channels.max(1) as usize;
    let step = RATE as f64 / config.sample_rate.max(1) as f64;
    logging::info(format!(
        "sound: playing on {device} at {} Hz, {channels} channel(s), {format:?}",
        config.sample_rate
    ));
    let mut resampler = Resampler { pos: 0.0, step };
    let mut warned = false;
    let on_error = move |e: cpal::Error| {
        if !std::mem::replace(&mut warned, true) {
            logging::warn(format!("sound: {e}"));
        }
    };
    let stream = match format {
        cpal::SampleFormat::F32 => device.build_output_stream(
            config,
            move |out: &mut [f32], _| {
                let mut q = queue.lock().expect("lock");
                for frame in out.chunks_mut(channels) {
                    let (l, r) = resampler.next(&mut q);
                    write(frame, l, r);
                }
            },
            on_error,
            None,
        ),
        cpal::SampleFormat::I16 => device.build_output_stream(
            config,
            move |out: &mut [i16], _| {
                let mut q = queue.lock().expect("lock");
                for frame in out.chunks_mut(channels) {
                    let (l, r) = resampler.next(&mut q);
                    let to = |v: f32| (v.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                    write(frame, to(l), to(r));
                }
            },
            on_error,
            None,
        ),
        other => return Err(format!("the output device wants {other:?} samples")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

/// Left and right into a device frame (mono: the left channel; more channels: the rest silent).
fn write<T: Copy + Default>(frame: &mut [T], l: T, r: T) {
    match frame {
        [m] => *m = l,
        [a, b, rest @ ..] => {
            (*a, *b) = (l, r);
            rest.iter_mut().for_each(|x| *x = T::default());
        }
        [] => {}
    }
}

/// Linear interpolation from 48 kHz to the device's rate.
struct Resampler {
    /// Position in the queue, in 48 kHz frames.
    pos: f64,
    /// 48 kHz frames per device frame.
    step: f64,
}

impl Resampler {
    /// The next device frame (left, right) in -1..=1; silence while the queue fills up.
    fn next(&mut self, q: &mut Queue) -> (f32, f32) {
        if !q.playing {
            if q.samples.len() < START_AT {
                return (0.0, 0.0);
            }
            q.playing = true;
            self.pos = 0.0;
        }
        let i = self.pos as usize;
        if q.samples.len() < (i + 2) * 2 {
            q.playing = false; // ran dry: wait for the buffer to fill again
            return (0.0, 0.0);
        }
        let t = (self.pos - i as f64) as f32;
        let s = |k: usize| q.samples[k] as f32 / i16::MAX as f32;
        let l = s(i * 2) * (1.0 - t) + s(i * 2 + 2) * t;
        let r = s(i * 2 + 1) * (1.0 - t) + s(i * 2 + 3) * t;
        self.pos += self.step;
        let whole = self.pos as usize;
        q.samples.drain(..whole * 2);
        self.pos -= whole as f64;
        (l, r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(frames: usize) -> Queue {
        Queue { samples: (0..frames as i16 * 2).collect(), playing: false }
    }

    #[test]
    fn waits_for_30_ms_then_plays_and_pauses_when_dry() {
        let mut r = Resampler { pos: 0.0, step: 1.0 };
        let mut q = queue(START_AT / 2 - 1);
        assert_eq!(r.next(&mut q), (0.0, 0.0), "not enough queued yet");
        assert!(!q.playing);
        let mut q = queue(START_AT / 2 + 10);
        let (l, r1) = r.next(&mut q);
        assert!(q.playing);
        assert_eq!((l, r1), (0.0, 1.0 / i16::MAX as f32), "first frame as is");
        while q.playing {
            r.next(&mut q);
        }
        assert!(q.samples.len() < 4, "played until dry");
    }

    #[test]
    fn a_44_1_khz_device_takes_48_khz_frames_faster() {
        let mut r = Resampler { pos: 0.0, step: 48_000.0 / 44_100.0 };
        let mut q = queue(START_AT);
        let before = q.samples.len();
        for _ in 0..441 {
            r.next(&mut q);
        }
        let used = (before - q.samples.len()) / 2;
        assert!((479..=481).contains(&used), "441 device frames used {used} source frames");
    }

    #[test]
    fn a_long_queue_is_trimmed() {
        let out = AudioOut {
            queue: Arc::new(Mutex::new(Queue::default())),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        };
        out.push(&vec![0; TRIM_ABOVE + 100]);
        assert_eq!(out.queue.lock().unwrap().samples.len(), TRIM_TO);
    }
}
