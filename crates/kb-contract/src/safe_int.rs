//! Integers that stay exact in a JSON validator that reads numbers as doubles.
//!
//! The schemas cap every 64-bit field at 2^53 - 1 (`maximum`). These helpers make Rust refuse the
//! same values, so both sides give one answer. Use them with `#[serde(deserialize_with = ...)]`.

use serde::de::{Deserialize, Deserializer, Error};
use std::num::NonZeroU64;

/// 2^53 - 1: the largest integer a double holds exactly.
pub const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

pub(crate) fn safe_u64<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let n = u64::deserialize(deserializer)?;
    if n > MAX_SAFE_INTEGER {
        return Err(D::Error::custom(format!(
            "{n} is above {MAX_SAFE_INTEGER}, the largest integer the contract allows"
        )));
    }
    Ok(n)
}

pub(crate) fn safe_nonzero_u64<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<NonZeroU64, D::Error> {
    let n = NonZeroU64::deserialize(deserializer)?;
    if n.get() > MAX_SAFE_INTEGER {
        return Err(D::Error::custom(format!(
            "{n} is above {MAX_SAFE_INTEGER}, the largest integer the contract allows"
        )));
    }
    Ok(n)
}

/// For an optional field that may be left out but not be `null`: reads a present value as
/// [`safe_nonzero_u64`] does.
pub(crate) fn present_safe_nonzero_u64<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<NonZeroU64>, D::Error> {
    safe_nonzero_u64(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Plain(#[serde(deserialize_with = "safe_u64")] u64);

    #[derive(Deserialize)]
    struct NonZero(#[serde(deserialize_with = "safe_nonzero_u64")] NonZeroU64);

    #[test]
    fn the_value_is_read_unchanged() {
        assert_eq!(serde_json::from_str::<Plain>("42").unwrap().0, 42);
        assert_eq!(serde_json::from_str::<NonZero>("7").unwrap().0.get(), 7);
    }

    #[test]
    fn the_limit_is_accepted_and_one_more_is_not() {
        assert!(serde_json::from_str::<Plain>("9007199254740991").is_ok());
        assert!(serde_json::from_str::<Plain>("9007199254740992").is_err());
        assert!(serde_json::from_str::<Plain>("0").is_ok());
        assert!(serde_json::from_str::<Plain>("-1").is_err());
        assert!(serde_json::from_str::<NonZero>("9007199254740991").is_ok());
        assert!(serde_json::from_str::<NonZero>("9007199254740992").is_err());
        assert!(serde_json::from_str::<NonZero>("0").is_err());
    }
}
