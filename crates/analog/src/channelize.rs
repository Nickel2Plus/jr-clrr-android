//! Pick the narrow channels of one mode out of the raw u8 I/Q stream, each at
//! 16 kHz complex. Ported unchanged from the Raspberry Pi receiver's
//! channelize.rs (shared filter bank, then per-channel decimators).
use std::f64::consts::TAU;

pub const OUT: usize = 16_000;

/// Low-pass FIR (Blackman-windowed sinc), unity gain at DC. The length is a multiple of `multiple`.
fn low_pass(rate: f64, pass: f64, stop: f64, multiple: usize) -> Vec<f32> {
    let taps = ((4.2 * rate / (stop - pass)) as usize).div_ceil(multiple) * multiple;
    let cutoff = (pass + stop) / 2.0 / rate;
    let middle = (taps - 1) as f64 / 2.0;
    let h: Vec<f64> = (0..taps)
        .map(|i| {
            let x = i as f64 - middle;
            let sinc = if x == 0.0 {
                2.0 * cutoff
            } else {
                (TAU * cutoff * x).sin() / (TAU / 2.0 * x)
            };
            let w = TAU * i as f64 / (taps - 1) as f64;
            sinc * (0.42 - 0.5 * w.cos() + 0.08 * (2.0 * w).cos())
        })
        .collect();
    let sum: f64 = h.iter().sum();
    h.iter().map(|v| (v / sum) as f32).collect()
}

/// a * b + c. 64-bit ARM does it in one step; elsewhere a fused version could be slow.
#[inline(always)]
fn mul_add(a: f32, b: f32, c: f32) -> f32 {
    if cfg!(target_arch = "aarch64") {
        a.mul_add(b, c)
    } else {
        a * b + c
    }
}

/// Slices as groups of 16, so that the compiler can use wide registers without checks.
#[inline(always)]
fn groups(x: &[f32]) -> impl DoubleEndedIterator<Item = &[f32; 16]> + ExactSizeIterator {
    x.chunks_exact(16).map(|c| c.try_into().unwrap())
}
#[inline(always)]
fn groups_mut(x: &mut [f32]) -> impl Iterator<Item = &mut [f32; 16]> {
    x.chunks_exact_mut(16).map(|c| c.try_into().unwrap())
}

/// The 16 partial sums of a product. Kept apart from the final sum: seen together, the
/// compiler rearranges the loop around that sum and falls back to half-width registers.
#[inline(never)]
fn partial_sums(a: &[f32], b: &[f32]) -> [f32; 16] {
    let mut lanes = [0f32; 16];
    for (x, y) in groups(a).zip(groups(b)) {
        lanes = std::array::from_fn(|i| mul_add(x[i], y[i], lanes[i]));
    }
    lanes
}

/// Both lengths are multiples of 16.
#[inline(always)]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let lanes = partial_sums(a, b);
    let eight: [f32; 8] = std::array::from_fn(|i| lanes[i] + lanes[i + 8]);
    let four: [f32; 4] = std::array::from_fn(|i| eight[i] + eight[i + 4]);
    (four[0] + four[1]) + (four[2] + four[3])
}

fn gcd(a: usize, b: usize) -> usize {
    if a == 0 {
        b
    } else {
        gcd(b % a, a)
    }
}

/// I and Q kept apart, so that every loop below runs on plain slices.
#[derive(Default)]
pub struct Iq {
    pub i: Vec<f32>,
    pub q: Vec<f32>,
}
impl Iq {
    fn zeros(n: usize) -> Self {
        Self {
            i: vec![0.0; n],
            q: vec![0.0; n],
        }
    }
    fn clear(&mut self) {
        self.i.clear();
        self.q.clear();
    }
    /// Drop everything but the last `keep` samples.
    fn keep(&mut self, keep: usize) {
        let n = self.i.len() - keep;
        self.i.drain(..n);
        self.q.drain(..n);
    }
}

/// A plain decimating FIR for one channel that is already at 0 Hz.
struct Decimator {
    taps: Vec<f32>,
    factor: usize,
    input: Iq,
}
impl Decimator {
    fn new(taps: Vec<f32>, factor: usize) -> Self {
        let input = Iq::zeros(taps.len() - factor);
        Self {
            taps,
            factor,
            input,
        }
    }
    fn run(&mut self, new: &Iq, out: &mut Iq) {
        self.input.i.extend_from_slice(&new.i);
        self.input.q.extend_from_slice(&new.q);
        let n = self.taps.len();
        for at in (0..new.i.len()).step_by(self.factor) {
            out.i.push(dot(&self.input.i[at..at + n], &self.taps));
            out.q.push(dot(&self.input.q[at..at + n], &self.taps));
        }
        self.input.keep(n - self.factor);
    }
}

/// (channel number, is it the negative one, rotation back to 0 Hz per output)
type Member = (usize, bool, Vec<(f32, f32)>);

/// Channels at +f and -f: they share the products, only the final signs differ.
struct Pair {
    cos: Vec<f32>,
    sin: Vec<f32>,
    members: Vec<Member>,
}

/// First stage for all channels together: filter, shift to 0 Hz and decimate.
///
/// The window (input times taps) is computed once. Every oscillator repeats after `fold`
/// samples (up to a common sign, put into the taps), so the window is folded to that length,
/// and once more around its middle, before the few products that differ per channel.
/// Where nothing repeats, the taps go straight into the oscillator tables instead.
struct Bank {
    taps: Vec<f32>,
    fold: usize,
    factor: usize,
    pairs: Vec<Pair>,
    input: Iq,
    turn: usize,
}
impl Bank {
    fn new(rate: usize, factor: usize, offsets: &[i64], taps: impl Fn(usize) -> Vec<f32>) -> Self {
        let minimum = taps(32).len();
        // e^(-j w fold) must be the same +1 or -1 for every channel
        let sign = |fold: usize| {
            let half_turns = |o: &i64| o * 2 * fold as i64;
            let first = half_turns(&offsets[0]);
            (offsets.iter().all(|o| {
                half_turns(o) % rate as i64 == 0 && (half_turns(o) - first) % (2 * rate as i64) == 0
            }))
            .then(|| {
                if first / rate as i64 % 2 == 0 {
                    1.0
                } else {
                    -1.0
                }
            })
        };
        let folded = (32..minimum).step_by(32).find_map(|f| Some((f, sign(f)?)));
        let (fold, sign) = folded.unwrap_or((minimum, 1.0));
        let mut taps = taps(fold);
        for (n, part) in taps.chunks_mut(fold).enumerate() {
            if n % 2 == 1 {
                part.iter_mut().for_each(|t| *t *= sign);
            }
        }
        // the filter is symmetric, so half of it is enough here
        let weight = |n: usize| {
            if folded.is_some() {
                1.0
            } else {
                f64::from(taps[n])
            }
        };
        let mut sizes: Vec<u64> = offsets.iter().map(|o| o.unsigned_abs()).collect();
        sizes.sort_unstable();
        sizes.dedup();
        let pairs = sizes
            .into_iter()
            .map(|size| {
                let angle = |n: usize| {
                    TAU * size as f64 / rate as f64 * (n as f64 - (fold - 1) as f64 / 2.0)
                };
                let members = offsets
                    .iter()
                    .enumerate()
                    .filter(|(_, o)| o.unsigned_abs() == size);
                Pair {
                    cos: (0..fold / 2)
                        .map(|n| (weight(n) * angle(n).cos()) as f32)
                        .collect(),
                    sin: (0..fold / 2)
                        .map(|n| (weight(n) * angle(n).sin()) as f32)
                        .collect(),
                    members: members
                        .map(|(channel, &offset)| {
                            let step = offset * factor as i64;
                            let period = rate / gcd(step.unsigned_abs() as usize % rate, rate);
                            let turn = (0..period as i64)
                                .map(|n| -TAU * (n * step % rate as i64) as f64 / rate as f64)
                                .map(|a| (a.cos() as f32, a.sin() as f32))
                                .collect();
                            (channel, offset < 0, turn)
                        })
                        .collect(),
                }
            })
            .collect();
        let input = Iq::zeros(taps.len() - factor);
        Self {
            taps,
            fold,
            factor,
            pairs,
            input,
            turn: 0,
        }
    }
    fn run(&mut self, raw: &[u8], out: &mut [Iq]) {
        for part in raw.chunks_exact(32) {
            let part: &[u8; 32] = part.try_into().unwrap();
            let i: [f32; 16] = std::array::from_fn(|n| f32::from(part[2 * n]) - 127.5);
            let q: [f32; 16] = std::array::from_fn(|n| f32::from(part[2 * n + 1]) - 127.5);
            self.input.i.extend_from_slice(&i);
            self.input.q.extend_from_slice(&q);
        }
        let (n, fold, half) = (self.taps.len(), self.fold, self.fold / 2);
        let mut window = Iq::zeros(fold);
        // sums and differences of samples at the same distance from the middle
        let (mut sum, mut difference) = (Iq::zeros(half), Iq::zeros(half));
        for at in (0..raw.len() / 2).step_by(self.factor) {
            for (input, w, s, d) in [
                (&self.input.i, &mut window.i, &mut sum.i, &mut difference.i),
                (&self.input.q, &mut window.q, &mut sum.q, &mut difference.q),
            ] {
                let mut ends = input[at..at + n].split_at(half);
                if n > fold {
                    w.fill(0.0);
                    let parts = input[at..at + n].chunks_exact(fold);
                    for (x, t) in parts.zip(self.taps.chunks_exact(fold)) {
                        for ((w, x), t) in groups_mut(w).zip(groups(x)).zip(groups(t)) {
                            *w = std::array::from_fn(|k| mul_add(x[k], t[k], w[k]));
                        }
                    }
                    ends = w.split_at(half);
                }
                let ends = groups(ends.0).zip(groups(ends.1).rev());
                for ((s, d), (a, b)) in groups_mut(s).zip(groups_mut(d)).zip(ends) {
                    let b: [f32; 16] = std::array::from_fn(|k| b[15 - k]);
                    *s = std::array::from_fn(|k| a[k] + b[k]);
                    *d = std::array::from_fn(|k| a[k] - b[k]);
                }
            }
            for pair in &self.pairs {
                let (ci, cq) = (dot(&sum.i, &pair.cos), dot(&sum.q, &pair.cos));
                let (si, sq) = (dot(&difference.i, &pair.sin), dot(&difference.q, &pair.sin));
                for (channel, negative, turn) in &pair.members {
                    // (ci + j cq) -/+ j (si + j sq)
                    let (x, y) = if *negative {
                        (ci - sq, cq + si)
                    } else {
                        (ci + sq, cq - si)
                    };
                    let (c, s) = turn[self.turn % turn.len()];
                    out[*channel].i.push(x * c - y * s);
                    out[*channel].q.push(x * s + y * c);
                }
            }
            self.turn = (self.turn + 1) % (OUT * 64);
        }
        self.input.keep(n - self.factor);
    }
}

pub struct Channelizer {
    bank: Bank,
    /// Later stages of each channel.
    stages: Vec<Vec<Decimator>>,
    /// Input samples handled at a time: small enough to stay in the CPU cache.
    block: usize,
    pub out: Vec<Iq>,
}
impl Channelizer {
    pub fn new(rate: usize, offsets: &[i64], pass: f64, stop: f64) -> Self {
        // Few, longer steps: the shared products are cheap, starting each one is not.
        let factors: &[usize] = if rate == 1_024_000 { &[32, 2] } else { &[15] };
        let mut designs = Vec::new();
        let mut from = rate;
        for &factor in factors {
            let to = from / factor;
            // Only the last stage has to be sharp; earlier ones protect the wanted band.
            let edge = if to == OUT { stop } else { to as f64 - stop };
            designs.push((from as f64, edge, factor));
            from = to;
        }
        let (first, edge, factor) = designs[0];
        let bank = Bank::new(rate, factor, offsets, |multiple| {
            low_pass(first, pass, edge, multiple)
        });
        let stages = offsets
            .iter()
            .map(|_| {
                let later = designs[1..].iter();
                later
                    .map(|&(r, edge, f)| Decimator::new(low_pass(r, pass, edge, 16), f))
                    .collect()
            })
            .collect();
        let block = if rate == 240_000 { 2400 } else { 2048 };
        Self {
            bank,
            stages,
            block,
            out: offsets.iter().map(|_| Iq::default()).collect(),
        }
    }
    /// Takes any whole number of blocks; the result is in `out`.
    pub fn run(&mut self, raw: &[u8]) {
        self.out.iter_mut().for_each(Iq::clear);
        let mut wide: Vec<Iq> = self.out.iter().map(|_| Iq::default()).collect();
        let mut next = Iq::default();
        for block in raw.chunks_exact(self.block * 2) {
            if self.stages[0].is_empty() {
                self.bank.run(block, &mut self.out);
                continue;
            }
            wide.iter_mut().for_each(Iq::clear);
            self.bank.run(block, &mut wide);
            for ((stages, x), out) in self.stages.iter_mut().zip(&mut wide).zip(&mut self.out) {
                let last = stages.len() - 1;
                for (n, stage) in stages.iter_mut().enumerate() {
                    if n == last {
                        stage.run(x, out);
                    } else {
                        next.clear();
                        stage.run(x, &mut next);
                        std::mem::swap(x, &mut next);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A tone near each channel comes through at its own offset; the other channels stay quiet.
    #[test]
    fn selects_each_channel() {
        let yard: Vec<i64> = (0..12).map(|n| -68_750 + 12_500 * n).collect();
        for (rate, offsets, pass, stop) in [
            (1_024_000, vec![387_500, -262_500, -387_500], 6000.0, 7500.0),
            (240_000, vec![50_000], 6000.0, 7500.0),
            (240_000, yard, 5000.0, 6250.0),
        ] {
            for (wanted, offset) in offsets.iter().enumerate() {
                let raw: Vec<u8> = (0..rate / 5)
                    .flat_map(|n| {
                        let p = TAU * (offset + 1000) as f64 * n as f64 / rate as f64;
                        [127.5 + 100.0 * p.cos(), 127.5 + 100.0 * p.sin()].map(|v| v.round() as u8)
                    })
                    .collect();
                let mut channels = Channelizer::new(rate, &offsets, pass, stop);
                for part in raw.chunks(rate / 10 * 2) {
                    channels.run(part);
                }
                for (n, out) in channels.out.iter().enumerate() {
                    assert_eq!(out.i.len(), 1600);
                    let power: f32 = out.i.iter().chain(&out.q).map(|v| v * v).sum();
                    let level = (power / 1600.0).sqrt();
                    if n != wanted {
                        assert!(level < 0.2, "{rate} {wanted} {n} {level}");
                        continue;
                    }
                    assert!((level - 100.0).abs() < 2.0, "{level}");
                    // the phase must advance evenly, across the block borders too
                    for k in 1..1600 {
                        let (a, b, c, d) = (out.i[k - 1], out.q[k - 1], out.i[k], out.q[k]);
                        let hz = (a * d - b * c).atan2(a * c + b * d) * 16_000.0 / TAU as f32;
                        assert!((hz - 1000.0).abs() < 25.0, "{rate} {wanted} {k} {hz}");
                    }
                }
            }
        }
    }
}
