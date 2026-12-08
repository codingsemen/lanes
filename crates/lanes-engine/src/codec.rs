//! H.264 encode/decode. Milestone 1 uses openh264 (software, runs everywhere); GPU encoders
//! (NVENC/AMF/QSV via Media Foundation) will implement the same two types' interface.

use crate::media::BgraFrame;
use anyhow::{Context, Result};
use lanes_proto::msg::Codec;
use openh264::OpenH264API;
use openh264::decoder::{Decoder, DecoderConfig};
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, RateControlMode, UsageType,
};
use openh264::formats::{BgraSliceU8, YUVBuffer, YUVSource};

/// Turns frames into H.264 (Annex B, constrained baseline so every decoder here can read it).
pub trait VideoEncoder: Send {
    /// The encoded size (frames may be larger; they are cropped).
    fn size(&self) -> (u32, u32);
    /// Encodes one frame; `None` if the encoder produced no output (e.g. it skipped the frame).
    fn encode(&mut self, frame: &BgraFrame, force_keyframe: bool) -> Result<Option<EncodedUnit>>;
    /// Shown in the log ("openh264", "VideoToolbox").
    fn name(&self) -> &'static str;
    /// Reads the frames' `data` (false: it uses the platform image in `native`).
    fn needs_cpu_pixels(&self) -> bool {
        true
    }
    fn codec(&self) -> Codec {
        Codec::H264
    }
    /// Nothing new to encode for now: an encoder that holds frames back lets them out.
    fn idle(&mut self) {}
    /// Encoders that work on several frames at once hand each finished frame out here, the moment
    /// it's done, and `encode` returns None. Asked once, before the first frame. None (the
    /// default): `encode` returns each frame's output itself.
    fn finished(&mut self) -> Option<std::sync::mpsc::Receiver<Finished>> {
        None
    }
}

/// Counts finished frames for a speed measurement: up to `n`, until none comes for `quiet`.
/// Returns how many came, their summed encode time, and when the last arrived. A frame the
/// encoder skipped for a newer one (as it does when busy) never comes, and doesn't hold it up.
pub fn collect(
    finished: &std::sync::mpsc::Receiver<Finished>,
    n: usize,
    quiet: std::time::Duration,
) -> (usize, std::time::Duration, Option<std::time::Instant>) {
    let (mut got, mut took, mut last) = (0, std::time::Duration::ZERO, None);
    while got < n {
        let Ok(f) = finished.recv_timeout(quiet) else { break };
        if matches!(f.unit, Ok(Some(_))) {
            got += 1;
            took += f.took;
            last = Some(std::time::Instant::now());
        }
    }
    (got, took, last)
}

/// Frames per second from `collect`'s result, counted from `started`.
pub fn rate(got: usize, started: std::time::Instant, last: Option<std::time::Instant>) -> f32 {
    last.map_or(0.0, |l| got as f32 / l.duration_since(started).as_secs_f32().max(1e-3))
}

/// A frame an encoder finished in the background.
pub struct Finished {
    /// The output (None if the encoder dropped the frame), or what went wrong.
    pub unit: std::result::Result<Option<EncodedUnit>, String>,
    /// From handing the frame over to the output.
    pub took: std::time::Duration,
}

/// Turns received access units back into pictures.
pub trait VideoDecoder: Send {
    /// `None` if the decoder needs more data. The frame may carry only a platform image
    /// (`BgraFrame::native`, e.g. a GPU texture) when the viewer can show that.
    fn decode(&mut self, unit: &[u8]) -> Result<Option<BgraFrame>>;
    /// Shown in the log ("openh264", "Media Foundation (hardware)").
    fn name(&self) -> String;
}

/// Makes a decoder for a desktop's stream of the given size (the viewer's choice of hardware or
/// software).
pub type DecoderFactory = std::sync::Arc<dyn Fn(Codec, u32, u32) -> Result<Box<dyn VideoDecoder>> + Send + Sync>;

/// The software decoder: openh264, H.264 only.
pub fn software_decoder(codec: Codec) -> Result<Box<dyn VideoDecoder>> {
    anyhow::ensure!(codec == Codec::H264, "{} needs a hardware decoder here", codec.name());
    Ok(Box::new(H264Decoder::new()?))
}

pub struct H264Encoder {
    encoder: Encoder,
    yuv: YUVBuffer,
    width: u32,
    height: u32,
    scratch: Vec<u8>,
}

/// One encoded access unit (Annex B).
pub struct EncodedUnit {
    pub data: Vec<u8>,
    pub keyframe: bool,
}

impl H264Encoder {
    /// `width`/`height` are rounded down to even numbers (4:2:0 requirement).
    pub fn new(width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Result<Self> {
        let (width, height) = (width & !1, height & !1);
        anyhow::ensure!(width >= 16 && height >= 16, "frame too small: {width}x{height}");
        let config = EncoderConfig::new()
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(bitrate_kbps.saturating_mul(1000)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            // Bitrate control in openh264 only works with frame skipping enabled.
            .skip_frames(true)
            // Not supported for screen content; set explicitly to avoid warnings.
            .adaptive_quantization(false)
            .background_detection(false)
            // Periodic refresh as a safety net; losses trigger explicit keyframe requests.
            .intra_frame_period(IntraFramePeriod::from_num_frames(fps.saturating_mul(10)));
        let encoder = Encoder::with_api_config(OpenH264API::from_source(), config).context("openh264 encoder")?;
        Ok(Self { encoder, yuv: YUVBuffer::new(width as usize, height as usize), width, height, scratch: Vec::new() })
    }
}

impl VideoEncoder for H264Encoder {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn name(&self) -> &'static str {
        "openh264"
    }

    fn encode(&mut self, frame: &BgraFrame, force_keyframe: bool) -> Result<Option<EncodedUnit>> {
        anyhow::ensure!(
            frame.width >= self.width && frame.height >= self.height,
            "frame {}x{} smaller than encoder {}x{}",
            frame.width,
            frame.height,
            self.width,
            self.height
        );
        let pixels: &[u8] = if (frame.width, frame.height) == (self.width, self.height) {
            &frame.data
        } else {
            // Crop odd edges (or a resized display) to the encoder size.
            let row = self.width as usize * 4;
            self.scratch.clear();
            for y in 0..self.height as usize {
                let start = y * frame.width as usize * 4;
                self.scratch.extend_from_slice(&frame.data[start..start + row]);
            }
            &self.scratch
        };
        self.yuv.read_bgra8(BgraSliceU8::new(pixels, (self.width as usize, self.height as usize)));
        if force_keyframe {
            self.encoder.force_intra_frame();
        }
        let bitstream = self.encoder.encode(&self.yuv).context("openh264 encode")?;
        let keyframe = matches!(bitstream.frame_type(), FrameType::IDR | FrameType::I);
        let data = bitstream.to_vec();
        Ok((!data.is_empty()).then_some(EncodedUnit { data, keyframe }))
    }
}

pub struct H264Decoder {
    decoder: Decoder,
}

impl H264Decoder {
    pub fn new() -> Result<Self> {
        let decoder =
            Decoder::with_api_config(OpenH264API::from_source(), DecoderConfig::new()).context("openh264 decoder")?;
        Ok(Self { decoder })
    }

    /// Decodes one access unit into BGRA. `None` if the decoder needs more data.
    pub fn decode(&mut self, unit: &[u8]) -> Result<Option<BgraFrame>> {
        VideoDecoder::decode(self, unit)
    }
}

impl VideoDecoder for H264Decoder {
    fn name(&self) -> String {
        "openh264".into()
    }

    fn decode(&mut self, unit: &[u8]) -> Result<Option<BgraFrame>> {
        let Some(yuv) = self.decoder.decode(unit).context("openh264 decode")? else { return Ok(None) };
        let (w, h) = yuv.dimensions();
        let mut data = vec![0u8; w * h * 4];
        yuv.write_rgba8(&mut data);
        for px in data.as_chunks_mut::<4>().0 {
            px.swap(0, 2); // RGBA -> BGRA
        }
        Ok(Some(BgraFrame::new(w as u32, h as u32, data)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{Capturer, SyntheticCapturer};
    use std::time::Duration;

    #[test]
    fn encode_decode_round_trip_keeps_size_and_colors() {
        let mut cap = SyntheticCapturer::new(320, 180);
        let mut enc = H264Encoder::new(320, 180, 30, 4000).unwrap();
        let mut dec = H264Decoder::new().unwrap();
        let mut decoded = None;
        for i in 0..5 {
            let f = cap.capture(Duration::ZERO).unwrap().unwrap();
            let unit = enc.encode(&f, false).unwrap().unwrap();
            if i == 0 {
                assert!(unit.keyframe, "first frame must be a keyframe");
            }
            decoded = dec.decode(&unit.data).unwrap().or(decoded);
        }
        let out = decoded.expect("decoded at least one frame");
        assert_eq!((out.width, out.height), (320, 180));
        // The synthetic pattern's top-left area is dark blue-ish; check it roughly survived.
        let src = SyntheticCapturer::new(320, 180).capture(Duration::ZERO).unwrap().unwrap();
        let px = |f: &BgraFrame, x: usize, y: usize| -> [u8; 3] {
            let i = (y * f.width as usize + x) * 4;
            [f.data[i], f.data[i + 1], f.data[i + 2]]
        };
        let (a, b) = (px(&src, 200, 120), px(&out, 200, 120));
        assert!(a.iter().zip(b).all(|(x, y)| (*x as i32 - y as i32).abs() < 40), "{a:?} vs {b:?}");
    }

    #[test]
    fn forced_keyframe_and_odd_sizes() {
        let mut cap = SyntheticCapturer::new(321, 181);
        let mut enc = H264Encoder::new(321, 181, 30, 4000).unwrap();
        assert_eq!(enc.size(), (320, 180));
        let f = cap.capture(Duration::ZERO).unwrap().unwrap();
        enc.encode(&f, false).unwrap();
        let f = cap.capture(Duration::ZERO).unwrap().unwrap();
        assert!(!enc.encode(&f, false).unwrap().unwrap().keyframe);
        let f = cap.capture(Duration::ZERO).unwrap().unwrap();
        assert!(enc.encode(&f, true).unwrap().unwrap().keyframe);
    }
}

#[cfg(test)]
mod collect_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn skipped_frames_dont_slow_the_count() {
        let (tx, rx) = std::sync::mpsc::channel();
        let started = Instant::now();
        for _ in 0..90 {
            let unit = EncodedUnit { data: vec![0; 10], keyframe: false };
            tx.send(Finished { unit: Ok(Some(unit)), took: Duration::from_millis(3) }).unwrap();
        }
        // 120 handed over, 30 skipped: the count ends 50 ms after the last instead of 30 x 2 s.
        let (got, took, last) = collect(&rx, 120, Duration::from_millis(50));
        assert_eq!(got, 90);
        assert_eq!(took, Duration::from_millis(270));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(rate(got, started, last) > 90.0);
    }
}
