//! Demodulation and call tracking, ported from the Raspberry Pi receiver's
//! analog_engine.py (Channel, tone, Call, Approach, Receiver). The structure
//! and every threshold follow the Python original one to one, so that the two
//! can be compared on the same recordings (see examples/replay.rs).
use crate::{channelize::Channelizer, dsp, Mode};
use rustfft::{num_complex::Complex, FftPlanner};
use serde::Serialize;
use std::collections::VecDeque;

type C64 = Complex<f64>;

/// Audio rate.
pub const OUT: usize = 8000;
/// Samples handled per 0.1 s step.
pub const STEP: usize = OUT / 10;
/// Raw samples per step used to measure the noise floor.
const GLIMPSE: usize = 8192;
/// Interval of TC alarm transmissions (beeps and announcements alike).
pub const TC_PERIOD: f64 = 5.985;
/// No TC transmission for this long: "no signal".
pub const TC_LOST: f64 = 8.0;
/// Channel samples per step (16 kHz).
const WIDE: usize = 1600;

/// Remove the CTCSS tone (below 300 Hz) and, if needed, undo pre-emphasis.
fn audio_filter(treble: bool) -> Vec<f64> {
    const N: usize = 1024;
    let shape: Vec<f64> = (0..=N / 2)
        .map(|k| {
            let f = k as f64 * OUT as f64 / N as f64;
            let mut s =
                ((f - 260.0) / 60.0).clamp(0.0, 1.0) * ((3500.0 - f) / 200.0).clamp(0.0, 1.0);
            if treble {
                s *= (1000.0 / f.max(1.0)).min(2.5);
            }
            s
        })
        .collect();
    // irfft of a real spectrum, rolled by 128, first 257 taps, Hamming window.
    let irfft = |n: usize| {
        let mut sum = shape[0] + shape[N / 2] * if n.is_multiple_of(2) { 1.0 } else { -1.0 };
        for (k, s) in shape.iter().enumerate().take(N / 2).skip(1) {
            sum += 2.0 * s * (std::f64::consts::TAU * (k * n) as f64 / N as f64).cos();
        }
        sum / N as f64
    };
    let window = dsp::hamming(257);
    (0..257)
        .map(|m| irfft((m + N - 128) % N) * window[m])
        .collect()
}

fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else {
        let p = std::f64::consts::PI * x;
        p.sin() / p
    }
}

/// np.convolve(a, v, "valid") for a symmetric or any kernel.
fn convolve_valid(a: &[f64], v: &[f64]) -> Vec<f64> {
    let m = v.len();
    (0..=a.len() - m)
        .map(|n| (0..m).map(|k| a[n + k] * v[m - 1 - k]).sum())
        .collect()
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    if n % 2 == 1 {
        values[n / 2]
    } else {
        (values[n / 2 - 1] + values[n / 2]) / 2.0
    }
}

/// NumPy's default (linear) percentile.
fn percentile(values: &mut [f64], q: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    let position = q / 100.0 * (values.len() - 1) as f64;
    let low = position.floor() as usize;
    let high = position.ceil() as usize;
    values[low] + (values[high] - values[low]) * (position - low as f64)
}

/// |rfft(x, n)|² (x zero-padded or truncated to n).
fn power_spectrum(planner: &mut FftPlanner<f64>, x: &[f64], n: usize) -> Vec<f64> {
    let mut buffer: Vec<C64> = (0..n)
        .map(|i| C64::new(x.get(i).copied().unwrap_or(0.0), 0.0))
        .collect();
    planner.plan_fft_forward(n).process(&mut buffer);
    buffer[..=n / 2].iter().map(|c| c.norm_sqr()).collect()
}

/// Is the gated audio a single tone, and at which pitch?
fn tone(planner: &mut FftPlanner<f64>, y: &[f64]) -> (bool, f64) {
    let n = y.len();
    let mean = y.iter().sum::<f64>() / n as f64;
    let window = dsp::hanning(n);
    let x: Vec<f64> = y.iter().zip(&window).map(|(v, w)| (v - mean) * w).collect();
    let mut w = power_spectrum(planner, &x, n);
    let hz = |k: usize| k as f64 * OUT as f64 / n as f64;
    for (k, v) in w.iter_mut().enumerate() {
        if hz(k) < 300.0 {
            *v = 0.0;
        }
    }
    let best = w
        .iter()
        .enumerate()
        .fold(0, |best, (k, v)| if *v > w[best] { k } else { best });
    let pitch = hz(best);
    let total: f64 = w.iter().sum();
    let near: f64 = w
        .iter()
        .enumerate()
        .filter(|(k, _)| (hz(*k) - pitch).abs() < 50.0 + 2.0 * OUT as f64 / n as f64)
        .map(|(_, v)| v)
        .sum();
    (near > 0.8 * total && 0.8 * total > 0.0, pitch)
}

/// What one channel produced in one step.
pub struct Heard {
    /// 0.1 s of audio to play, or `None` while the channel is idle.
    pub sound: Option<Vec<f64>>,
    /// Share of the step with an open squelch.
    pub share: f64,
    pub pure: bool,
    pub pitch: f64,
}

/// FM demodulation of one channel; computes only while there is a signal.
pub struct Channel {
    low: Vec<f64>,
    high: Vec<f64>,
    shape: Vec<f64>,
    /// This channel's own CTCSS tone (Hz), once known.
    own: Option<usize>,
    /// Was it last found to be a leak of another channel?
    fake: Option<bool>,
    linger: u32,
    last: C64,
    tail: Vec<f64>,
    open: i32,
    center: Option<f64>,
    history: Vec<f64>,
    loud: f64,
    pure: bool,
    edge: Option<f64>,
    waiting: (Vec<f64>, f64),
    idle: bool,
    lows: VecDeque<Vec<f64>>,
    heard: VecDeque<Vec<f64>>,
}

impl Channel {
    fn new(mode: &Mode) -> Self {
        let window = dsp::hamming(65);
        let mut low: Vec<f64> = (0..65)
            .map(|i| sinc((i as f64 - 32.0) * 2.0 * 3600.0 / 16000.0) * window[i])
            .collect();
        let total: f64 = low.iter().sum();
        low.iter_mut().for_each(|v| *v /= total);
        let mut high: Vec<f64> = (0..65)
            .map(|i| -sinc((i as f64 - 32.0) * 2.0 * 4800.0 / 16000.0) * window[i] * 0.6)
            .collect();
        high[32] += 1.0;
        let mut c = Self {
            low,
            high,
            shape: audio_filter(mode.treble),
            own: None,
            fake: None,
            linger: 0,
            last: C64::new(1.0, 0.0),
            tail: Vec::new(),
            open: 0,
            center: None,
            history: Vec::new(),
            loud: 0.0,
            pure: false,
            edge: None,
            waiting: (Vec::new(), 0.0),
            idle: true,
            lows: VecDeque::new(),
            heard: VecDeque::new(),
        };
        c.clear();
        c
    }

    fn clear(&mut self) {
        self.last = C64::new(1.0, 0.0);
        self.tail = vec![0.0; 64];
        self.open = 0;
        self.center = None;
        self.history = vec![0.0; 256];
        self.loud = 800.0;
        self.pure = false;
        self.edge = None;
        self.waiting = (vec![0.0; STEP], 11.0);
        self.idle = true;
        self.lows.clear();
        self.heard.clear();
    }

    /// CTCSS strength over the last 0.4 s, 1 Hz per bin from 65 to 254 Hz.
    fn low_tones(&self, planner: &mut FftPlanner<f64>) -> Vec<f64> {
        let y: Vec<f64> = self.lows.iter().flatten().copied().collect();
        let mean = y.iter().sum::<f64>() / y.len() as f64;
        let window = dsp::hanning(y.len());
        let x: Vec<f64> = y.iter().zip(&window).map(|(v, w)| (v - mean) * w).collect();
        power_spectrum(planner, &x, 1000)[65..255].to_vec()
    }

    /// Is this a leak of a stronger channel? Same main CTCSS tone means a
    /// leak; far channels also need similar audio, since another station may
    /// use the same tone. `None` while it cannot be told yet.
    fn leaked_from(
        &self,
        other: &Channel,
        near: bool,
        planner: &mut FftPlanner<f64>,
    ) -> Option<bool> {
        let own = other.own?;
        if self.lows.len() < 3 {
            return None;
        }
        let mine = self.low_tones(planner);
        let total: f64 = mine.iter().sum();
        let from = own.saturating_sub(71);
        let to = (own - 58).min(mine.len());
        let same = mine[from.min(to)..to].iter().sum::<f64>() / total;
        if same < 0.4 {
            return if same < 0.2 { Some(false) } else { None };
        }
        if near {
            return Some(true);
        }
        let size = self.heard.len().min(other.heard.len());
        if size == 0 {
            return None;
        }
        let a: Vec<f64> = self
            .heard
            .iter()
            .skip(self.heard.len() - size)
            .flatten()
            .copied()
            .collect();
        let b: Vec<f64> = other
            .heard
            .iter()
            .skip(other.heard.len() - size)
            .flatten()
            .copied()
            .collect();
        let dot = |x: &[f64], y: &[f64]| x.iter().zip(y).map(|(p, q)| p * q).sum::<f64>();
        Some(dot(&a, &b).abs() > 0.35 * (dot(&a, &a) * dot(&b, &b)).sqrt())
    }

    fn run(&mut self, z: &[C64], present: bool, planner: &mut FftPlanner<f64>) -> Heard {
        if !present && self.idle {
            return Heard {
                sound: None,
                share: 0.0,
                pure: false,
                pitch: 0.0,
            };
        }
        self.idle = false;
        let mut hz = std::mem::take(&mut self.tail);
        let mut previous = self.last;
        for &sample in z {
            hz.push((sample * previous.conj()).arg() * 16000.0 / std::f64::consts::TAU);
            previous = sample;
        }
        self.last = previous;
        self.tail = hz[hz.len() - 64..].to_vec();
        let audio: Vec<f64> = convolve_valid(&hz, &self.low)
            .into_iter()
            .step_by(2)
            .collect();
        let noise = convolve_valid(&hz, &self.high);
        let mut gate = [false; 10];
        for (i, row) in noise.chunks_exact(160).enumerate() {
            let rms = (row.iter().map(|v| v * v).sum::<f64>() / 160.0).sqrt();
            let quiet = rms < 1100.0;
            self.open = if quiet && present {
                (self.open + 1).min(5)
            } else {
                (self.open - 1).max(0)
            };
            gate[i] = self.open >= 3;
        }
        let share = gate.iter().filter(|g| **g).count() as f64 / 10.0;
        let open = |k: usize| gate[k / (STEP / 10)];
        let (mut pure, mut pitch) = (false, 0.0);
        if share > 0.0 {
            let mut gated: Vec<f64> = (0..STEP).filter(|&k| open(k)).map(|k| audio[k]).collect();
            let middle = median(&mut gated);
            self.center = Some(match self.center {
                None => middle,
                Some(c) => c + 0.1 * (middle - c),
            });
        }
        let center = self.center.unwrap_or(0.0);
        let voice: Vec<f64> = (0..STEP)
            .map(|k| if open(k) { audio[k] - center } else { 0.0 })
            .collect();
        if share >= 0.5 {
            self.lows.push_back(
                voice
                    .chunks_exact(8)
                    .map(|c| c.iter().sum::<f64>() / 8.0)
                    .collect(),
            );
            if self.lows.len() > 4 {
                self.lows.pop_front();
            }
        } else {
            self.lows.clear();
        }
        let mut joined = std::mem::take(&mut self.history);
        joined.extend_from_slice(&voice);
        let shaped = convolve_valid(&joined, &self.shape);
        self.history = joined[joined.len() - 256..].to_vec();
        if share >= 0.5 {
            self.heard.push_back(shaped.clone());
            if self.heard.len() > 4 {
                self.heard.pop_front();
            }
        } else {
            self.heard.clear();
        }
        if share >= 0.2 {
            let gated: Vec<f64> = (0..STEP).filter(|&k| open(k)).map(|k| voice[k]).collect();
            (pure, pitch) = tone(planner, &gated);
            self.pure = pure;
        }
        // Even out the loudness; single tones are grating, so a bit quieter.
        // Look 0.1 s ahead before choosing the gain, and round off peaks.
        let mut magnitude: Vec<f64> = shaped.iter().map(|v| v.abs()).collect();
        self.loud = percentile(&mut magnitude, 95.0)
            .max(self.loud * 0.98)
            .max(250.0);
        let ahead = 14000.0 / self.loud * if self.pure { 0.4 } else { 1.0 };
        let (sound, gain) = std::mem::replace(&mut self.waiting, (shaped, ahead));
        let edge = gain.min(ahead);
        let start = self.edge.unwrap_or(gain);
        let sound: Vec<f64> = sound
            .iter()
            .enumerate()
            .map(|(k, v)| {
                let g = start + (edge - start) * k as f64 / (STEP - 1) as f64;
                (v * g / 24000.0).tanh() * 24000.0
            })
            .collect();
        self.edge = Some(edge);
        let loudest = self
            .waiting
            .0
            .iter()
            .chain(&sound)
            .fold(0f64, |m, v| m.max(v.abs()));
        if share == 0.0 && !present && loudest < 1.0 {
            self.clear();
        }
        Heard {
            sound: Some(sound),
            share,
            pure,
            pitch,
        }
    }
}

/// Start and end of a call on an ordinary channel.
#[derive(Clone, Debug)]
pub struct Call {
    hang: f64,
    pub active: bool,
    pub began: f64,
    quiet: f64,
    heard: f64,
}

impl Call {
    fn new(hang: f64) -> Self {
        Self {
            hang,
            active: false,
            began: 0.0,
            quiet: 9.0,
            heard: 0.0,
        }
    }

    fn run(&mut self, now: f64, share: f64) {
        if share >= 0.3 {
            self.heard = (self.heard + 0.1).min(0.3);
            self.quiet = 0.0;
            // A moment of noise does not start a call.
            if !self.active && self.heard >= 0.2 {
                self.active = true;
                self.began = now;
            }
        } else {
            self.heard = 0.0;
            self.quiet += 0.1;
            if self.quiet > self.hang {
                self.active = false;
            }
        }
    }
}

/// TC alarm: tells test beeps from approach announcements per transmission.
#[derive(Clone, Debug)]
pub struct Approach {
    kinds: Vec<bool>,
    quiet: u32,
    /// Time of the last transmission heard (beep or announcement).
    pub last: Option<f64>,
    last_voice: f64,
    /// An approach announcement is going on.
    pub active: bool,
    pub began: f64,
}

impl Approach {
    fn new() -> Self {
        Self {
            kinds: Vec::new(),
            quiet: 9,
            last: None,
            last_voice: -99.0,
            active: false,
            began: 0.0,
        }
    }

    fn run(&mut self, now: f64, share: f64, pure: bool, pitch: f64) {
        if share == 0.0 {
            self.quiet += 1;
            if self.quiet == 2 {
                let beeps = self.kinds.iter().filter(|k| **k).count();
                if beeps >= 2 && self.kinds.len() - beeps <= 3 {
                    self.active = false; // back to test beeps
                }
                self.kinds.clear();
            }
        } else {
            self.quiet = 0;
            if share >= 0.5 {
                self.kinds.push(pure && 1930.0 < pitch && pitch < 2060.0);
            }
            let beeps = self.kinds.iter().filter(|k| **k).count();
            let voice = self.kinds.len() - beeps;
            if voice >= 8 && voice as f64 > 0.7 * self.kinds.len() as f64 {
                if !self.active {
                    self.active = true;
                    self.began = now;
                }
                self.last_voice = now;
                self.last = Some(now);
            } else if beeps >= 2 {
                self.last = Some(now);
            }
        }
        if self.active && now - self.last_voice > 2.0 * TC_PERIOD + 1.0 {
            self.active = false;
        }
    }
}

#[derive(Clone, Debug)]
pub enum Tracker {
    Call(Call),
    Approach(Approach),
}

impl Tracker {
    pub fn active(&self) -> bool {
        match self {
            Self::Call(c) => c.active,
            Self::Approach(a) => a.active,
        }
    }
    fn began(&self) -> f64 {
        match self {
            Self::Call(c) => c.began,
            Self::Approach(a) => a.began,
        }
    }
}

/// What the UI needs after each step.
#[derive(Clone, Debug, Default, Serialize)]
pub struct State {
    pub mode: &'static str,
    /// Channel being played (index into the mode's waves).
    pub selected: Option<usize>,
    /// Active channels, earliest call first.
    pub active: Vec<usize>,
    /// Fixed channel (index), if any.
    pub hold: Option<usize>,
    /// Signal strength per channel over the noise floor, in dB.
    pub levels: Vec<f64>,
    /// TC alarm: seconds since the last transmission.
    pub ago: Option<i64>,
    /// TC alarm: nothing heard for a while.
    pub lost: bool,
}

/// One step's result.
pub struct Output {
    /// 0.1 s to play (8 kHz, same scale as 16-bit PCM).
    pub play: Vec<f64>,
    /// Audio of every channel, for per-call recording.
    pub sounds: Vec<Option<Vec<f64>>>,
    /// Per channel: squelch share, single tone, its pitch (before leak muting).
    pub analysis: Vec<(f64, bool, f64)>,
}

/// All channels of a mode at once; plays the call that started first.
pub struct Receiver {
    pub mode: Mode,
    tc: bool,
    channelizer: Channelizer,
    channels: Vec<Channel>,
    pub trackers: Vec<Tracker>,
    before: Vec<Vec<C64>>,
    window: Vec<f64>,
    scale: f64,
    near: Vec<Vec<bool>>,
    power: Vec<f64>,
    silent: Vec<bool>,
    recent: Vec<f64>,
    beat: u64,
    floor: Option<f64>,
    pub now: f64,
    /// 1-based fixed channel; 0 follows calls automatically.
    pub hold: usize,
    pub selected: Option<usize>,
    planner: FftPlanner<f64>,
}

impl Receiver {
    pub fn new(mode: Mode) -> Self {
        let tc = mode.key == "tc";
        let n = mode.waves.len();
        let window = dsp::hanning(GLIMPSE);
        let scale = 1.0 / (f64::from(mode.rate) * window.iter().map(|w| w * w).sum::<f64>());
        let near = mode
            .waves
            .iter()
            .map(|(_, a)| {
                mode.waves
                    .iter()
                    .map(|(_, b)| {
                        let d = (i64::from(*a) - i64::from(*b)).abs();
                        0 < d && d < 20_000
                    })
                    .collect()
            })
            .collect();
        Self {
            tc,
            channelizer: Channelizer::new(
                mode.rate as usize,
                &mode.offsets(),
                mode.width.0,
                mode.width.1,
            ),
            channels: (0..n).map(|_| Channel::new(&mode)).collect(),
            trackers: (0..n)
                .map(|_| {
                    if tc {
                        Tracker::Approach(Approach::new())
                    } else {
                        Tracker::Call(Call::new(mode.hang))
                    }
                })
                .collect(),
            before: vec![vec![C64::new(0.0, 0.0); WIDE]; n],
            window,
            scale,
            near,
            power: vec![0.0; n],
            silent: vec![false; n],
            recent: vec![0.0; n],
            beat: 0,
            floor: None,
            now: 0.0,
            hold: 0,
            selected: None,
            planner: FftPlanner::new(),
            mode,
        }
    }

    /// Bytes of raw I/Q per step.
    pub fn step_bytes(&self) -> usize {
        self.mode.block_bytes()
    }

    /// Tell leaks of strong channels nearby or far away from real signals.
    fn present(&mut self, glimpse: &[u8], new: &[Vec<C64>]) -> Vec<bool> {
        let fft = self.planner.plan_fft_forward(WIDE);
        let mut power: Vec<f64> = new
            .iter()
            .map(|wave| {
                let mut s = wave.clone();
                fft.process(&mut s);
                let bins = s[..351].iter().chain(&s[WIDE - 350..]);
                bins.map(|c| c.norm_sqr()).sum::<f64>() / 701.0 / (WIDE as f64 * 16000.0)
            })
            .collect();
        // Judge together with the previous 0.1 s.
        let recent = std::mem::replace(&mut self.recent, power.clone());
        for (p, r) in power.iter_mut().zip(&recent) {
            *p = (r + *p) / 2.0;
        }
        // The noise floor changes slowly: measuring every 0.4 s is enough.
        if self.beat.is_multiple_of(4) {
            let mut g: Vec<C64> = glimpse
                .chunks_exact(2)
                .zip(&self.window)
                .map(|(iq, w)| C64::new(f64::from(iq[0]) - 127.5, f64::from(iq[1]) - 127.5) * *w)
                .collect();
            self.planner.plan_fft_forward(GLIMPSE).process(&mut g);
            let mut magnitude: Vec<f64> = g.iter().map(|c| c.norm_sqr()).collect();
            let floor = median(&mut magnitude) * self.scale;
            self.floor = Some(match self.floor {
                None => floor,
                Some(f) => floor.min(f * 1.08),
            });
        }
        self.beat += 1;
        self.power = power.clone();
        let strongest = power.iter().fold(0f64, |m, p| m.max(*p));
        let floor = self.floor.unwrap_or(0.0);
        (0..power.len())
            .map(|i| {
                let beside = (0..power.len())
                    .filter(|&k| self.near[i][k])
                    .map(|k| power[k])
                    .fold(0f64, f64::max);
                power[i] > 4.0 * floor && power[i] > 0.03 * beside && power[i] > 0.002 * strongest
            })
            .collect()
    }

    /// Process 0.1 s of raw I/Q (`step_bytes()` bytes).
    pub fn run(&mut self, raw: &[u8]) -> Output {
        self.channelizer.run(raw);
        let new: Vec<Vec<C64>> = self
            .channelizer
            .out
            .iter()
            .map(|c| {
                c.i.iter()
                    .zip(&c.q)
                    .map(|(i, q)| C64::new(f64::from(*i), f64::from(*q)))
                    .collect()
            })
            .collect();
        let here = self.present(&raw[..GLIMPSE * 2], &new);
        self.now += 0.1;
        let mut heard = Vec::with_capacity(new.len());
        for (i, wave) in new.iter().enumerate() {
            // The second half of the previous step and the first of this one.
            let joined: Vec<C64> = self.before[i][WIDE / 2..]
                .iter()
                .chain(&wave[..WIDE / 2])
                .copied()
                .collect();
            heard.push(self.channels[i].run(&joined, here[i], &mut self.planner));
        }
        self.before = new;
        let leaks = if self.mode.leaks {
            self.leaks(&heard.iter().map(|h| h.share).collect::<Vec<_>>())
        } else {
            vec![false; heard.len()]
        };
        let analysis = heard.iter().map(|h| (h.share, h.pure, h.pitch)).collect();
        let mut sounds = Vec::with_capacity(heard.len());
        for (i, h) in heard.into_iter().enumerate() {
            let mut share = h.share;
            let mut sound = h.sound;
            // Audio lags 0.1 s: keep a leak silent until the step after.
            if leaks[i] {
                share = 0.0;
            }
            if sound.is_some() && (leaks[i] || self.silent[i]) {
                sound = Some(vec![0.0; STEP]);
            }
            self.silent[i] = leaks[i];
            match &mut self.trackers[i] {
                Tracker::Approach(a) => a.run(self.now, share, h.pure, h.pitch),
                Tracker::Call(c) => c.run(self.now, share),
            }
            sounds.push(sound);
        }
        let active = self.active();
        if self.hold > 0 {
            self.selected = active.contains(&(self.hold - 1)).then(|| self.hold - 1);
        } else if !self.selected.is_some_and(|s| active.contains(&s)) {
            self.selected = active.first().copied();
        }
        // The TC alarm plays its test beeps too, not only announcements.
        let play = if self.tc { Some(0) } else { self.selected };
        let play = play
            .and_then(|p| sounds[p].clone())
            .unwrap_or_else(|| vec![0.0; STEP]);
        Output {
            play,
            sounds,
            analysis,
        }
    }

    fn leaks(&mut self, shares: &[f64]) -> Vec<bool> {
        for (channel, share) in self.channels.iter_mut().zip(shares) {
            if *share > 0.0 && channel.lows.len() == 4 {
                let tones = channel.low_tones(&mut self.planner);
                let best = tones
                    .iter()
                    .enumerate()
                    .fold(0, |b, (k, v)| if *v > tones[b] { k } else { b });
                let around: f64 = tones[best.saturating_sub(6)..(best + 7).min(tones.len())]
                    .iter()
                    .sum();
                if around > 0.7 * tones.iter().sum::<f64>() {
                    channel.own = Some(best + 65);
                }
            }
        }
        let n = self.channels.len();
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let mut found = Vec::new();
            for k in 0..n {
                if i != k
                    && shares[i] > 0.0
                    && shares[k] > 0.0
                    && self.power[k] > 3.0 * self.power[i]
                {
                    found.push(self.channels[i].leaked_from(
                        &self.channels[k],
                        self.near[i][k],
                        &mut self.planner,
                    ));
                }
            }
            let channel = &mut self.channels[i];
            if found.contains(&Some(true)) {
                channel.fake = Some(true);
            } else if !found.is_empty() && !found.contains(&None) {
                channel.fake = Some(false);
            }
            channel.linger = if found.is_empty() {
                channel.linger.saturating_sub(1)
            } else {
                3
            };
            if found.is_empty() {
                // Strong channels start and end slightly apart: after a leak,
                // wait 0.3 s before trusting the channel again.
                out.push(
                    channel.fake == Some(true)
                        && shares[i] > 0.0
                        && (channel.lows.len() < 3 || channel.linger > 0),
                );
                continue;
            }
            // Undecided: keep the last verdict; the first time, wait unless in a call.
            out.push(match channel.fake {
                None => !self.trackers[i].active(),
                Some(fake) => fake,
            });
        }
        out
    }

    /// Active channels, earliest call first.
    pub fn active(&self) -> Vec<usize> {
        let mut active: Vec<usize> = (0..self.trackers.len())
            .filter(|&i| self.trackers[i].active())
            .collect();
        active.sort_by(|a, b| {
            self.trackers[*a]
                .began()
                .total_cmp(&self.trackers[*b].began())
        });
        active
    }

    pub fn state(&self) -> State {
        let floor = self.floor.unwrap_or(0.0);
        let mut state = State {
            mode: self.mode.key,
            selected: self.selected,
            active: self.active(),
            hold: self.hold.checked_sub(1),
            levels: self
                .power
                .iter()
                .map(|p| {
                    if floor > 0.0 && *p > 0.0 {
                        10.0 * (p / floor).log10()
                    } else {
                        0.0
                    }
                })
                .collect(),
            ..State::default()
        };
        if let Some(Tracker::Approach(a)) = self.trackers.first() {
            state.ago = a.last.map(|last| (self.now - last) as i64);
            state.lost = self.now - a.last.unwrap_or(0.0) > TC_LOST;
        }
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Raw u8 I/Q of the TC channel (+50 kHz), FM with `audio(t)` in Hz of
    /// deviation while `on(t)`, plus a little noise.
    fn tc_signal(seconds: f64, on: impl Fn(f64) -> bool, audio: impl Fn(f64) -> f64) -> Vec<u8> {
        let rate = 240_000.0;
        let mut phase = 0.0f64;
        let mut noise = 0x1234_5678u32;
        let mut random = move || {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            f64::from(noise) / f64::from(u32::MAX) - 0.5
        };
        (0..(seconds * rate) as usize)
            .flat_map(|n| {
                let t = n as f64 / rate;
                let (level, deviation) = if on(t) { (40.0, audio(t)) } else { (0.0, 0.0) };
                phase += std::f64::consts::TAU * (50_000.0 + deviation) / rate;
                [
                    127.5 + level * phase.cos() + 6.0 * random(),
                    127.5 + level * phase.sin() + 6.0 * random(),
                ]
                .map(|v| v.round().clamp(0.0, 255.0) as u8)
            })
            .collect()
    }

    fn run(raw: &[u8]) -> (Receiver, Vec<State>) {
        let mut receiver = Receiver::new(Mode::get("tc").unwrap());
        let states = raw
            .chunks_exact(receiver.step_bytes())
            .map(|block| {
                receiver.run(block);
                receiver.state()
            })
            .collect();
        (receiver, states)
    }

    #[test]
    fn test_beeps_are_transmissions_but_not_an_announcement() {
        let beep = |t: f64| t % TC_PERIOD > 1.0 && t % TC_PERIOD < 1.5;
        let tone = |t: f64| 2500.0 * (std::f64::consts::TAU * 1990.0 * t).sin();
        let (receiver, states) = run(&tc_signal(14.0, beep, tone));
        assert!(!receiver.trackers[0].active());
        assert!(states.last().unwrap().ago.is_some_and(|a| a < 7));
        assert!(!states.last().unwrap().lost);
    }

    #[test]
    fn a_long_varied_transmission_is_an_approach_announcement() {
        let talk = |t: f64| t % TC_PERIOD > 1.0 && t % TC_PERIOD < 4.0;
        // Several pitches gliding: speech-like, never a single tone.
        let voice = |t: f64| {
            let glide = 1.0 + 0.3 * (std::f64::consts::TAU * 2.0 * t).sin();
            let s = |f: f64| (std::f64::consts::TAU * f * glide * t).sin();
            800.0 * s(450.0) + 700.0 * s(900.0) + 600.0 * s(1700.0)
        };
        let (receiver, _) = run(&tc_signal(8.0, talk, voice));
        assert!(receiver.trackers[0].active());
    }

    #[test]
    fn silence_is_lost_after_a_while() {
        let (_, states) = run(&tc_signal(9.0, |_| false, |_| 0.0));
        assert!(states.last().unwrap().lost);
        assert!(states.last().unwrap().ago.is_none());
    }
}
