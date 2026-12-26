//! Optional fields that may be left out but may not be `null`.
//!
//! The schemas give such a field a plain type (`"type": "string"`, not `["string", "null"]`), so
//! `null` is an error. serde reads `null` as `None` for any `Option`, which would accept it. Use
//! `#[serde(default, deserialize_with = "crate::optional::present")]`: `default` covers a missing
//! key, and `present` runs only when the key is there and then reads a real value.

use serde::de::{Deserialize, Deserializer};

pub(crate) fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}
