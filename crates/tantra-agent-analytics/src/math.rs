//! Mathematical primitives and statistical distribution functions.

/// Canonical special functions live in `tantra_core::analytics::special` (gap 0015).
pub use tantra_core::analytics::special::{erf, norm_cdf, norm_inv};

/// Computes the sample mean of a slice.
pub fn mean(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    xs.iter().sum::<f64>() / xs.len() as f64
}

/// Computes the sample variance (N-1 denominator).
pub fn variance(xs: &[f64]) -> f64 {
    if xs.len() < 2 {
        return 0.0;
    }
    let m = mean(xs);
    let ss = xs.iter().map(|&x| (x - m).powi(2)).sum::<f64>();
    ss / (xs.len() - 1) as f64
}

/// Computes the sample skewness ($\gamma_3$).
pub fn skewness(xs: &[f64]) -> f64 {
    let n = xs.len() as f64;
    if n < 3.0 {
        return 0.0;
    }
    let m = mean(xs);
    let s2 = variance(xs);
    if s2 <= 1e-14 {
        return 0.0;
    }
    let s = s2.sqrt();
    let m3 = xs.iter().map(|&x| (x - m).powi(3)).sum::<f64>() / n;
    m3 / s.powi(3)
}

/// Computes the sample kurtosis ($\gamma_4$, unadjusted, normal = 3.0).
pub fn kurtosis(xs: &[f64]) -> f64 {
    let n = xs.len() as f64;
    if n < 4.0 {
        return 3.0;
    }
    let m = mean(xs);
    let s2 = variance(xs);
    if s2 <= 1e-14 {
        return 3.0;
    }
    let m4 = xs.iter().map(|&x| (x - m).powi(4)).sum::<f64>() / n;
    m4 / s2.powi(2)
}

/// Deterministic 64-bit SplitMix pseudo-random number generator.
#[derive(Clone, Debug)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// Creates a generator initialized with `seed`.
    pub fn new(seed: u64) -> Self {
        let state = if seed == 0 { 0xda942042e4dd58b5 } else { seed };
        Self { state }
    }

    /// Returns the next pseudorandom u64.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }

    /// Returns a float in `[0.0, 1.0)`.
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// Returns a uniformly distributed index in `0..upper`.
    pub fn next_usize(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            0
        } else {
            (self.next_u64() % (upper as u64)) as usize
        }
    }
}
