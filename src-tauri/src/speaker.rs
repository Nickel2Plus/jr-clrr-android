//! Playback queue for the native (Android) audio output.
//!
//! Receives 8 kHz PCM from the receiver and hands it to the audio device at the
//! device rate. Follows the WebView player (ui/audio.mjs): start after a lead
//! that covers half-second TCP bursts, keep one continuous resampler, track
//! clock drift with at most 0.5 % pitch change, and rebuffer only when the
//! input really ran out. It lives in Rust so that playback continues while the
//! WebView is paused (screen off, app in the background).
// Played only by the Android output; desktop builds use it in tests.
#![cfg_attr(not(target_os = "android"), allow(dead_code))]
use receiver_core::pipeline::Audio;
use std::collections::VecDeque;

pub const SOURCE_RATE: f64 = 8000.0;
const FRAME_SAMPLES: usize = 320;
/// Synthesis lookahead (160 ms) plus a late half-second burst.
const LEAD_SAMPLES: usize = 3520;
/// Bound exceptional catch-up bursts; the excess is dropped, not delayed.
const MAX_SAMPLES: usize = 12_000;
/// Longer gaps inside one stream are a new start, not silence to replay.
const MAX_GAP_FRAMES: i64 = 25;

pub struct SpeakerBuffer {
    stream: Option<(String, u64)>,
    index: i64,
    queue: VecDeque<f32>,
    playing: bool,
    position: f64,
    previous: f32,
    rate: f64,
    gain: f32,
    underruns: u64,
}

impl Default for SpeakerBuffer {
    fn default() -> Self {
        Self {
            stream: None,
            index: -1,
            queue: VecDeque::new(),
            playing: false,
            position: 0.0,
            previous: 0.0,
            rate: 1.0,
            gain: 1.0,
            underruns: 0,
        }
    }
}

impl SpeakerBuffer {
    /// Linear gain; 0 mutes without losing the timeline.
    pub fn set_gain(&mut self, gain: f32) {
        self.gain = gain.clamp(0.0, 1.0);
    }

    /// Drop queued audio, e.g. on stop or when listening is turned off.
    pub fn reset(&mut self) {
        let gain = self.gain;
        let underruns = self.underruns;
        *self = Self {
            gain,
            underruns,
            ..Self::default()
        };
    }

    /// Whether queued audio is being played (not buffering or idle).
    pub fn playing(&self) -> bool {
        self.playing
    }

    /// Times playback ran dry after it had started.
    pub fn underruns(&self) -> u64 {
        self.underruns
    }

    /// Queue the frames of `channel`. A new channel or decoder epoch replaces
    /// whatever is queued; an older epoch never rewinds the timeline.
    pub fn push_frames(&mut self, frames: &[Audio], channel: &str) {
        for frame in frames.iter().filter(|f| f.channel == channel) {
            match &self.stream {
                Some((c, e)) if c == channel && frame.epoch < *e => continue,
                Some((c, e)) if c == channel && frame.epoch == *e => {}
                _ => {
                    self.reset();
                    self.stream = Some((channel.to_owned(), frame.epoch));
                }
            }
            let index = i64::from(frame.index);
            if index <= self.index {
                continue;
            }
            let gap = if self.index < 0 {
                0
            } else {
                index - self.index - 1
            };
            self.index = index;
            if gap > 0 && gap <= MAX_GAP_FRAMES && !self.queue.is_empty() {
                let silence = gap as usize * FRAME_SAMPLES;
                if self.queue.len() + silence <= MAX_SAMPLES {
                    self.queue.extend(std::iter::repeat_n(0.0, silence));
                }
            }
            if self.queue.len() + frame.pcm.len() > MAX_SAMPLES {
                continue;
            }
            self.queue
                .extend(frame.pcm.iter().map(|&s| f32::from(s) / 32768.0));
        }
    }

    /// Queue samples that need no stream bookkeeping (8 kHz, -1..1).
    pub fn push_samples(&mut self, samples: &[f32]) {
        if self.queue.len() + samples.len() <= MAX_SAMPLES {
            self.queue.extend(samples);
        }
    }

    /// Fill one device buffer at `out_rate`. Writes silence while buffering.
    pub fn fill(&mut self, out: &mut [f32], out_rate: f64) {
        out.fill(0.0);
        if !self.playing {
            if self.queue.len() < LEAD_SAMPLES {
                return;
            }
            self.playing = true;
            self.position = 0.0;
            self.rate = 1.0;
        }
        let buffered = self.queue.len() as f64 / SOURCE_RATE;
        let lead = LEAD_SAMPLES as f64 / SOURCE_RATE;
        let correction = ((buffered - lead) * 0.02).clamp(-0.005, 0.005);
        self.rate += (1.0 + correction - self.rate) * 0.01;
        let step = SOURCE_RATE * self.rate / out_rate;
        for sample in out.iter_mut() {
            let index = self.position as usize;
            if index >= self.queue.len() {
                // Ran dry: wait for a full lead again instead of stuttering.
                self.playing = false;
                self.underruns += 1;
                break;
            }
            let fraction = (self.position - index as f64) as f32;
            let left = if index == 0 {
                self.previous
            } else {
                self.queue[index - 1]
            };
            let right = self.queue[index];
            *sample = (left + (right - left) * fraction) * self.gain;
            self.position += step;
        }
        let consumed = (self.position as usize).min(self.queue.len());
        if consumed > 0 {
            self.previous = self.queue[consumed - 1];
            self.queue.drain(..consumed);
            self.position -= consumed as f64;
        }
        if !self.playing {
            self.position = 0.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(channel: &str, epoch: u64, index: u32, value: i16) -> Audio {
        Audio {
            channel: channel.into(),
            epoch,
            index,
            pcm: vec![value; FRAME_SAMPLES],
        }
    }

    fn drain(buffer: &mut SpeakerBuffer, seconds: f64, rate: f64) -> Vec<f32> {
        let mut out = vec![0.0; (seconds * rate) as usize];
        for chunk in out.chunks_mut(480) {
            buffer.fill(chunk, rate);
        }
        out
    }

    #[test]
    fn waits_for_the_lead_then_plays_continuously() {
        let mut b = SpeakerBuffer::default();
        b.push_frames(
            &(0..10).map(|i| frame("a", 1, i, 16384)).collect::<Vec<_>>(),
            "a",
        );
        assert!(drain(&mut b, 0.05, 48_000.0).iter().all(|&s| s == 0.0));
        b.push_frames(
            &(10..25)
                .map(|i| frame("a", 1, i, 16384))
                .collect::<Vec<_>>(),
            "a",
        );
        let out = drain(&mut b, 0.5, 48_000.0);
        // Interpolation starts from silence for one source sample, then holds.
        assert!(out[12..].iter().all(|&s| (s - 0.5).abs() < 1e-6));
        assert_eq!(b.underruns(), 0);
    }

    #[test]
    fn other_channels_are_ignored_and_a_new_channel_replaces_the_queue() {
        let mut b = SpeakerBuffer::default();
        b.push_frames(&[frame("a", 1, 0, 1000), frame("b", 1, 0, 2000)], "a");
        assert_eq!(b.queue.len(), FRAME_SAMPLES);
        b.push_frames(&[frame("b", 1, 5, 2000)], "b");
        assert_eq!(b.queue.len(), FRAME_SAMPLES);
        assert!(b.queue.iter().all(|&s| s == 2000.0 / 32768.0));
    }

    #[test]
    fn stale_epochs_and_repeated_frames_are_dropped() {
        let mut b = SpeakerBuffer::default();
        b.push_frames(&[frame("a", 2, 3, 1)], "a");
        b.push_frames(
            &[
                frame("a", 1, 9, 1),
                frame("a", 2, 3, 1),
                frame("a", 2, 2, 1),
            ],
            "a",
        );
        assert_eq!(b.queue.len(), FRAME_SAMPLES);
        b.push_frames(&[frame("a", 3, 0, 1)], "a");
        assert_eq!(
            b.queue.len(),
            FRAME_SAMPLES,
            "a new epoch restarts the stream"
        );
    }

    #[test]
    fn short_gaps_keep_time_and_long_gaps_do_not() {
        let mut b = SpeakerBuffer::default();
        b.push_frames(&[frame("a", 1, 0, 1), frame("a", 1, 3, 1)], "a");
        assert_eq!(b.queue.len(), 4 * FRAME_SAMPLES);
        b.push_frames(&[frame("a", 1, 100, 1)], "a");
        assert_eq!(b.queue.len(), 5 * FRAME_SAMPLES);
    }

    #[test]
    fn bursts_are_bounded() {
        let mut b = SpeakerBuffer::default();
        b.push_frames(
            &(0..100).map(|i| frame("a", 1, i, 1)).collect::<Vec<_>>(),
            "a",
        );
        assert!(b.queue.len() <= MAX_SAMPLES);
    }

    #[test]
    fn running_dry_rebuffers_and_counts_an_underrun() {
        let mut b = SpeakerBuffer::default();
        b.push_frames(
            &(0..12).map(|i| frame("a", 1, i, 8000)).collect::<Vec<_>>(),
            "a",
        );
        drain(&mut b, 1.0, 48_000.0);
        assert_eq!(b.underruns(), 1);
        assert!(!b.playing);
        b.push_frames(&[frame("a", 1, 12, 8000)], "a");
        assert!(drain(&mut b, 0.1, 48_000.0).iter().all(|&s| s == 0.0));
    }

    #[test]
    fn gain_scales_and_reset_keeps_it() {
        let mut b = SpeakerBuffer::default();
        b.set_gain(0.5);
        b.reset();
        b.push_frames(
            &(0..12).map(|i| frame("a", 1, i, 16384)).collect::<Vec<_>>(),
            "a",
        );
        let out = drain(&mut b, 0.2, 8_000.0);
        assert!((out[100] - 0.25).abs() < 1e-6);
    }

    #[test]
    fn a_tone_survives_resampling_and_drift_correction() {
        // 1 kHz sine at 8 kHz in, 48 kHz out: the output must stay a clean sine.
        let mut b = SpeakerBuffer::default();
        let mut produced = Vec::new();
        let mut n = 0usize;
        for i in 0..100u32 {
            let pcm = (0..FRAME_SAMPLES)
                .map(|k| {
                    let t = (n + k) as f64 / SOURCE_RATE;
                    ((t * 1000.0 * std::f64::consts::TAU).sin() * 16000.0) as i16
                })
                .collect();
            n += FRAME_SAMPLES;
            b.push_frames(
                &[Audio {
                    channel: "a".into(),
                    epoch: 1,
                    index: i,
                    pcm,
                }],
                "a",
            );
            produced.extend(drain(&mut b, 0.04, 48_000.0));
        }
        let start = produced.iter().position(|&s| s != 0.0).unwrap() + 4800;
        let window = &produced[start..start + 4800];
        let peak = window.iter().fold(0f32, |m, &s| m.max(s.abs()));
        assert!((peak - 16000.0 / 32768.0).abs() < 0.02, "peak {peak}");
        assert_eq!(b.underruns(), 0);
    }
}
