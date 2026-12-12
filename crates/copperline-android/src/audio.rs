// SPDX-License-Identifier: GPL-3.0-or-later

//! Sound: the machine's 44.1 kHz stereo goes through a small ring into a
//! low-latency AAudio stream. The stream runs at the device's own rate, so
//! the Android mixer never resamples (that would cost the fast path); the
//! callback resamples itself and nudges the ratio to hold the ring at its
//! target fill, which also absorbs the clock difference between the
//! emulation and the audio hardware.

use ndk::audio::{
    AudioCallbackResult, AudioDirection, AudioFormat, AudioPerformanceMode, AudioSharingMode,
    AudioStream, AudioStreamBuilder,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// Input rate of the machine's mixer.
const IN_RATE: f64 = 44_100.0;
/// Frames (at the input rate) the ring is held at.
pub const TARGET_FRAMES: usize = 1200;

#[derive(Clone, Default)]
pub struct Ring(Arc<Mutex<VecDeque<i16>>>);

impl Ring {
    pub fn push(&self, samples: &[i16]) {
        let mut ring = self.0.lock().unwrap();
        ring.extend(samples.iter().copied());
        // Never let a stall grow into seconds of delay.
        let cap = TARGET_FRAMES * 8;
        while ring.len() > cap * 2 {
            ring.pop_front();
        }
    }
    /// Stereo frames waiting.
    pub fn fill(&self) -> usize {
        self.0.lock().unwrap().len() / 2
    }
}

pub struct Output {
    stream: AudioStream,
}

impl Output {
    pub fn start(ring: Ring) -> anyhow::Result<Self> {
        let mut prev = [0f32; 2];
        let mut next = [0f32; 2];
        let mut pos = 1.0f64;
        let builder = AudioStreamBuilder::new()?
            .direction(AudioDirection::Output)
            .performance_mode(AudioPerformanceMode::LowLatency)
            .sharing_mode(AudioSharingMode::Exclusive)
            .format(AudioFormat::PCM_I16)
            .channel_count(2)
            .data_callback(Box::new(move |stream, data, frames| {
                let out_rate = f64::from(stream.sample_rate().max(8000));
                // SAFETY: AAudio hands over `frames` stereo i16 frames.
                let out = unsafe {
                    std::slice::from_raw_parts_mut(data.cast::<i16>(), frames as usize * 2)
                };
                let Ok(mut ring) = ring.0.try_lock() else {
                    out.fill(0);
                    return AudioCallbackResult::Continue;
                };
                let fill = (ring.len() / 2) as f64;
                let target = TARGET_FRAMES as f64;
                let nudge = ((fill - target) / (target * 30.0)).clamp(-0.01, 0.01);
                let step = IN_RATE / out_rate * (1.0 + nudge);
                for frame in out.chunks_exact_mut(2) {
                    while pos >= 1.0 {
                        prev = next;
                        if ring.len() >= 2 {
                            next = [
                                f32::from(ring.pop_front().unwrap_or(0)),
                                f32::from(ring.pop_front().unwrap_or(0)),
                            ];
                        }
                        pos -= 1.0;
                    }
                    let t = pos as f32;
                    for c in 0..2 {
                        frame[c] = (prev[c] + (next[c] - prev[c]) * t) as i16;
                    }
                    pos += step;
                }
                AudioCallbackResult::Continue
            }));
        let stream = builder.open_stream()?;
        // The smallest buffer the stream will take: two bursts.
        let burst = stream.frames_per_burst();
        let _ = stream.set_buffer_size_in_frames(burst * 2);
        stream.request_start()?;
        Ok(Self { stream })
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = self.stream.request_stop();
    }
}
