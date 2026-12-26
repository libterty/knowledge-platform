//! Wilson score interval for a proportion. No crate: the formula is short, and it behaves at 0 and
//! at n (a plain normal approximation does not).

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Interval {
    pub lower: f64,
    pub upper: f64,
}

/// z values for the confidence levels a thresholds file may name.
pub fn z_for(confidence: f64) -> Option<f64> {
    const TABLE: [(f64, f64); 3] = [(0.90, 1.6449), (0.95, 1.9600), (0.99, 2.5758)];
    TABLE
        .iter()
        .find(|(level, _)| (confidence - level).abs() < 1e-9)
        .map(|&(_, z)| z)
}

/// `None` when there are no trials or more successes than trials.
pub fn wilson(k: u64, n: u64, z: f64) -> Option<Interval> {
    if n == 0 || k > n {
        return None;
    }
    let (k, n) = (k as f64, n as f64);
    let p = k / n;
    let z2 = z * z;
    let denominator = 1.0 + z2 / n;
    let center = (p + z2 / (2.0 * n)) / denominator;
    let half = z * (p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt() / denominator;
    // Rounding can leave 1e-17 outside [0, 1], and the bound is exact at k = 0 and k = n.
    Some(Interval {
        lower: if k == 0.0 {
            0.0
        } else {
            (center - half).max(0.0)
        },
        upper: if k == n {
            1.0
        } else {
            (center + half).min(1.0)
        },
    })
}
