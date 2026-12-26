//! Permission freshness. A cached permission is only as good as its last check.

use crate::common::Timestamp;
use std::num::NonZeroU64;

/// Whether a permission last checked at `checked_at` is too old at `now`.
///
/// A check exactly `max_age_seconds` old is still fresh; one second more is stale. A check dated in
/// the future cannot be trusted, so it counts as stale. `max_age_seconds` is non-zero by type:
/// zero would mean no check is ever fresh.
#[must_use]
pub fn is_permission_stale(
    checked_at: Timestamp,
    max_age_seconds: NonZeroU64,
    now: Timestamp,
) -> bool {
    match now.unix().checked_sub(checked_at.unix()).map(i128::from) {
        Some(age) if age >= 0 => age > i128::from(max_age_seconds.get()),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::Timestamp;
    use std::num::NonZeroU64;

    fn at(second: i64) -> Timestamp {
        Timestamp::from_unix(1_767_571_200 + second)
    }

    fn age(seconds: u64) -> NonZeroU64 {
        NonZeroU64::new(seconds).unwrap()
    }

    #[test]
    fn exactly_max_age_is_not_stale() {
        assert!(!is_permission_stale(at(0), age(300), at(300)));
    }

    #[test]
    fn one_second_over_is_stale() {
        assert!(is_permission_stale(at(0), age(300), at(301)));
    }

    #[test]
    fn a_fresh_check_is_not_stale() {
        assert!(!is_permission_stale(at(0), age(300), at(0)));
    }

    #[test]
    fn a_check_from_the_future_fails_closed() {
        assert!(is_permission_stale(at(10), age(300), at(0)));
    }

    #[test]
    fn extreme_values_do_not_overflow() {
        let far_past = Timestamp::from_unix(i64::MIN);
        let far_future = Timestamp::from_unix(i64::MAX);
        assert!(is_permission_stale(far_past, age(u64::MAX), far_future));
    }

    #[test]
    fn zero_max_age_cannot_be_expressed() {
        assert!(NonZeroU64::new(0).is_none());
        assert!(serde_json::from_str::<NonZeroU64>("0").is_err());
    }
}
