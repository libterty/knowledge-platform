// Wilson score intervals and the confidence table.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use kb_baseline::score::wilson::{wilson, z_for};

fn r4(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

#[test]
fn no_trials_or_more_successes_than_trials_has_no_interval() {
    assert!(wilson(0, 0, 1.96).is_none());
    assert!(wilson(11, 10, 1.96).is_none());
}

#[test]
fn zero_successes_clamp_the_lower_bound_to_exactly_zero() {
    let i = wilson(0, 10, 1.96).expect("interval");
    assert_eq!(i.lower, 0.0);
    assert_eq!(r4(i.upper), 0.2775);
}

#[test]
fn all_successes_clamp_the_upper_bound_to_exactly_one() {
    let i = wilson(10, 10, 1.96).expect("interval");
    assert_eq!(i.upper, 1.0);
    assert_eq!(r4(i.lower), 0.7225);
}

#[test]
fn half_is_symmetric_around_one_half() {
    let i = wilson(5, 10, 1.96).expect("interval");
    assert_eq!((r4(i.lower), r4(i.upper)), (0.2366, 0.7634));
    assert!((i.lower + i.upper - 1.0).abs() < 1e-12);
}

#[test]
fn bounds_stay_inside_zero_and_one_for_every_k() {
    for n in 1..=40_u64 {
        for k in 0..=n {
            let i = wilson(k, n, 2.5758).expect("interval");
            assert!(
                0.0 <= i.lower && i.lower <= i.upper && i.upper <= 1.0,
                "{k}/{n}"
            );
        }
    }
}

#[test]
fn only_three_confidence_levels_have_a_z_value() {
    assert_eq!(z_for(0.90), Some(1.6449));
    assert_eq!(z_for(0.95), Some(1.9600));
    assert_eq!(z_for(0.99), Some(2.5758));
    for bad in [0.0, 0.5, 0.951, 1.0, f64::NAN, f64::INFINITY, -0.95] {
        assert_eq!(z_for(bad), None, "{bad}");
    }
}
