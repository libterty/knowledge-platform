//! `manifest.json`, written into the output directory next to the batches.
//!
//! It tells `kb-graph-post` which commit the directory is and, when this run could verify it,
//! which commit that one follows. The poster has no repository, so it cannot order commits; it
//! moves a sync cursor only from the commit this names as `previous` (or from no position), and
//! so a directory of an older build cannot move the cursor back (#138).
//!
//! `previous` is present only when the build verified that `--previous` is an ancestor of the
//! commit (see `update`). Every other case omits it, so a build that could not check anything never
//! vouches for an order.

use serde_json::{Map, Value, json};

/// The file name inside the output directory.
pub const FILE_NAME: &str = "manifest.json";

const SCHEMA: &str = "kb-graph-manifest/v1";

/// The JSON of the manifest for `commit`.
pub fn json(commit: &str, previous: Option<&str>) -> Value {
    let mut object = Map::new();
    object.insert("schema".to_owned(), json!(SCHEMA));
    object.insert("commit".to_owned(), json!(commit));
    if let Some(previous) = previous {
        object.insert("previous".to_owned(), json!(previous));
    }
    Value::Object(object)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_is_absent_not_null_when_there_is_none() {
        let without = json("a", None);
        assert_eq!(without["schema"], "kb-graph-manifest/v1");
        assert_eq!(without["commit"], "a");
        assert!(without.get("previous").is_none());
        assert_eq!(json("a", Some("b"))["previous"], "b");
    }
}
