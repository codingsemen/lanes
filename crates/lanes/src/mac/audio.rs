//! The Mac's sound for the viewing PC, from ScreenCaptureKit (macOS 13+; covered by the same
//! Screen Recording permission as the picture). An audio-only stream: its picture output is the
//! smallest possible and ignored. Lanes' own sounds are left out.

use super::capture::{Sendable, describe, shareable_content, wait};
use anyhow::{Result, anyhow, bail};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use lanes_engine::audio::RATE;
use lanes_engine::media::AudioSource;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_audio_types::{kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved};
use objc2_core_media::{CMAudioFormatDescriptionGetStreamBasicDescription, CMSampleBuffer, CMTime};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{SCContentFilter, SCStream, SCStreamConfiguration, SCStreamOutput, SCStreamOutputType};
use std::ptr::NonNull;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::Duration;

define_class!(
    // SAFETY: NSObject has no subclassing requirements and `AudioOutput` doesn't implement Drop.
    #[unsafe(super(NSObject))]
    #[name = "LanesAudioOutput"]
    #[ivars = SyncSender<Vec<i16>>]
    struct AudioOutput;

    unsafe impl NSObjectProtocol for AudioOutput {}

    unsafe impl SCStreamOutput for AudioOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind != SCStreamOutputType::Audio {
                return;
            }
            // SAFETY: the sample buffer is valid during the callback.
            if let Some(samples) = unsafe { samples(sample) } {
                let _ = self.ivars().try_send(samples); // full: the reader is gone or far behind
            }
        }
    }
);

impl AudioOutput {
    fn new(tx: SyncSender<Vec<i16>>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(tx);
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

pub struct SckAudio {
    stream: Retained<SCStream>,
    _output: Retained<AudioOutput>,
    _queue: DispatchRetained<DispatchQueue>,
    rx: Receiver<Vec<i16>>,
}

// SAFETY: ScreenCaptureKit objects may be used from any thread; the receiver is Send.
unsafe impl Send for SckAudio {}

impl SckAudio {
    pub fn open() -> Result<Self> {
        let content = shareable_content()?;
        // SAFETY: plain property reads on a valid object.
        let display =
            unsafe { content.displays() }.firstObject().ok_or_else(|| anyhow!("no screen to capture sound with"))?;
        let (tx, rx) = sync_channel(200); // a second of 5–20 ms pieces
        let output = AudioOutput::new(tx);
        let queue = DispatchQueue::new("lanes.audio", None);
        // SAFETY: valid objects; the output and queue outlive the stream (owned by `SckAudio`,
        // which stops the stream on drop).
        let stream = unsafe {
            let filter =
                SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), &display, &NSArray::new());
            let config = SCStreamConfiguration::new();
            config.setCapturesAudio(true);
            config.setSampleRate(RATE as isize);
            config.setChannelCount(2);
            config.setExcludesCurrentProcessAudio(true);
            // The picture isn't used: as small and rare as possible.
            config.setWidth(2);
            config.setHeight(2);
            config.setMinimumFrameInterval(CMTime::new(1, 1));
            let stream = SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &filter, &config, None);
            for kind in [SCStreamOutputType::Audio, SCStreamOutputType::Screen] {
                stream
                    .addStreamOutput_type_sampleHandlerQueue_error(
                        ProtocolObject::from_ref(&*output),
                        kind,
                        Some(&queue),
                    )
                    .map_err(|e| anyhow!("ScreenCaptureKit: {}", describe(&e)))?;
            }
            stream
        };
        let s = Sendable(stream.clone());
        wait("starting sound capture", move |tx| {
            let block = RcBlock::new(move |error: *mut NSError| {
                // SAFETY: valid or null for the duration of the callback.
                let r = match unsafe { error.as_ref() } {
                    None => Ok(()),
                    Some(e) => Err(describe(e)),
                };
                let _ = tx.try_send(r);
            });
            // SAFETY: the block lives until called.
            unsafe { s.0.startCaptureWithCompletionHandler(Some(&block)) };
        })?;
        Ok(Self { stream, _output: output, _queue: queue, rx })
    }
}

impl AudioSource for SckAudio {
    fn read(&mut self, timeout: Duration) -> Result<Option<Vec<i16>>> {
        match self.rx.recv_timeout(timeout) {
            Ok(s) => Ok(Some(s)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => bail!("sound capture stopped"),
        }
    }
}

impl Drop for SckAudio {
    fn drop(&mut self) {
        // SAFETY: stopping a started stream; no completion handler needed.
        unsafe { self.stream.stopCaptureWithCompletionHandler(None) };
    }
}

/// The sample buffer as interleaved 16-bit stereo. ScreenCaptureKit delivers 32-bit float,
/// usually one buffer per channel.
///
/// # Safety
/// `sample` must be a valid audio sample buffer.
unsafe fn samples(sample: &CMSampleBuffer) -> Option<Vec<i16>> {
    // SAFETY: CoreMedia pointers are read within the sizes CoreMedia reports.
    unsafe {
        let desc = sample.format_description()?;
        let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(&desc).as_ref()?;
        let (frames, channels) = (sample.num_samples().max(0) as usize, asbd.mChannelsPerFrame.max(1) as usize);
        if asbd.mFormatFlags & kAudioFormatFlagIsFloat == 0 || asbd.mBitsPerChannel != 32 || frames == 0 {
            return None;
        }
        let block = sample.data_buffer()?;
        let len = block.data_length();
        if len < frames * channels * 4 {
            return None;
        }
        let mut bytes = vec![0u8; len];
        if block.copy_data_bytes(0, len, NonNull::new(bytes.as_mut_ptr().cast())?) != 0 {
            return None;
        }
        let planar = asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0;
        let at = |ch: usize, i: usize| {
            let k = if planar { ch * frames + i } else { i * channels + ch } * 4;
            f32::from_le_bytes([bytes[k], bytes[k + 1], bytes[k + 2], bytes[k + 3]])
        };
        let to_i16 = |v: f32| (v.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let left = at(0, i);
            let right = if channels > 1 { at(1, i) } else { left };
            out.extend([to_i16(left), to_i16(right)]);
        }
        Some(out)
    }
}
