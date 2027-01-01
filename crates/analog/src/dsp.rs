//! Small numeric helpers matching NumPy's definitions.
pub fn hanning(n: usize) -> Vec<f64> {
    window(n, |x| 0.5 - 0.5 * x.cos())
}
pub fn hamming(n: usize) -> Vec<f64> {
    window(n, |x| 0.54 - 0.46 * x.cos())
}
fn window(n: usize, f: impl Fn(f64) -> f64) -> Vec<f64> {
    if n == 1 {
        return vec![1.0];
    }
    (0..n)
        .map(|k| f(std::f64::consts::TAU * k as f64 / (n - 1) as f64))
        .collect()
}
