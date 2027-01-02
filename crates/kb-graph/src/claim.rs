//! Builds one `RelationClaim` and gives claims their sort order.

use crate::cache::Language;
use crate::facts::Lines;
use kb_contract::{
    CodeRevision, Location, NodeRef, NonEmpty, RelationClaim, RelationMethod, Resolution,
};

/// The rules that decide a claim, as the last part of its `method`.
pub mod rule {
    pub const DEFINE: &str = "define";
    pub const IMPORT: &str = "import";
    pub const SAME_MODULE: &str = "same_module";
    pub const USE_ALIAS: &str = "use_alias";
    pub const CRATE_PATH: &str = "crate_path";
    pub const MODULE_PATH: &str = "module_path";
    pub const SELF_TYPE: &str = "self_type";
    pub const UNKNOWN_NAME: &str = "unknown_name";
    pub const EXTERNAL_PATH: &str = "external_path";
    pub const EVENT_LITERAL: &str = "event_literal";
    pub const EVENT_DYNAMIC: &str = "event_dynamic";
    /// A Rust string literal that names a contract file.
    pub const CONTRACT_LITERAL: &str = "contract_literal";
    /// A `$ref` in a JSON Schema file that names another one.
    pub const CONTRACT_REF: &str = "contract_ref";
}

/// `tree-sitter/<language>@<grammar version>:<rule>`, for example
/// `tree-sitter/rust@0.24.2:use_alias` or `tree-sitter/typescript@0.23.2:same_module`, by the
/// language of the file at `path`; the rule found in JSON has its own method,
/// `json/schema:contract_ref`.
pub fn method_of(path: &str, rule: &str) -> Option<RelationMethod> {
    if rule == rule::CONTRACT_REF {
        return RelationMethod::parse(&format!("json/schema:{rule}")).ok();
    }
    let prefix = Language::of(path)?.method_prefix()?;
    RelationMethod::parse(&format!("{prefix}:{rule}")).ok()
}

pub const CONFIDENCE_RESOLVED: f64 = 1.0;
pub const CONFIDENCE_UNKNOWN: f64 = 0.0;
/// An edge found by text: the name of an event bus call, or a string that names a contract.
pub const CONFIDENCE_INFERRED: f64 = 0.5;

pub struct Target {
    pub kind: &'static str,
    pub id: String,
    pub resolution: Resolution,
    /// The rule that produced this target: one of [`rule`].
    pub rule: &'static str,
}

impl Target {
    pub fn symbol(path: &str, qname: &str, rule: &'static str) -> Self {
        Self::resolved("symbol", format!("{path}::{qname}"), rule)
    }

    pub fn module(path: &str, rule: &'static str) -> Self {
        Self::resolved("module", path.to_owned(), rule)
    }

    pub fn resolved(kind: &'static str, id: String, rule: &'static str) -> Self {
        Self {
            kind,
            id,
            resolution: Resolution::Resolved,
            rule,
        }
    }

    /// The node of an event a call names with a string literal.
    pub fn event(name: &str) -> Self {
        Self {
            kind: "event",
            id: format!("event:{name}"),
            resolution: Resolution::Inferred,
            rule: rule::EVENT_LITERAL,
        }
    }

    /// The node of a contract file, found by text (a literal or a `$ref`). It is the `file` node
    /// of its path, the same one as the file's own item, so that a reader who follows the edge
    /// reaches the stored schema. What makes the edge a contract's is its `method`.
    pub fn contract(path: &str, rule: &'static str) -> Self {
        Self {
            kind: "file",
            id: path.to_owned(),
            resolution: Resolution::Inferred,
            rule,
        }
    }

    pub fn unknown(kind: &'static str, id: String, rule: &'static str) -> Self {
        Self {
            kind,
            id,
            resolution: Resolution::Unknown,
            rule,
        }
    }
}

pub fn node_ref(kind: &str, id: &str) -> Option<NodeRef> {
    Some(NodeRef {
        kind: NonEmpty::parse(kind).ok()?,
        id: NonEmpty::parse(id).ok()?,
    })
}

pub fn make_claim(
    path: &str,
    revision: &CodeRevision,
    kind: &str,
    from: Option<NodeRef>,
    to: &Target,
    lines: Lines,
) -> Option<RelationClaim> {
    Some(RelationClaim {
        from: from?,
        to: node_ref(to.kind, &to.id)?,
        relation_type: NonEmpty::parse(kind).ok()?,
        location: Some(Location {
            path: NonEmpty::parse(path).ok()?,
            line_start: lines.start,
            line_end: lines.end,
            revision: revision.clone(),
        }),
        resolution: to.resolution,
        confidence: match to.resolution {
            Resolution::Resolved => CONFIDENCE_RESOLVED,
            Resolution::Inferred => CONFIDENCE_INFERRED,
            Resolution::Unknown => CONFIDENCE_UNKNOWN,
        },
        method: method_of(path, to.rule),
    })
}

/// The method is part of the key: two rules that reach the same edge on one line are both sent,
/// and the service keeps one by a fixed rule.
type SortKey<'a> = (
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    u32,
    u32,
    Option<&'a str>,
);

pub fn sort_key(claim: &RelationClaim) -> SortKey<'_> {
    let (start, end) = claim
        .location
        .as_ref()
        .map_or((0, 0), |l| (l.line_start.get(), l.line_end.get()));
    (
        claim.relation_type.as_str(),
        claim.from.kind.as_str(),
        claim.from.id.as_str(),
        claim.to.kind.as_str(),
        claim.to.id.as_str(),
        start,
        end,
        claim.method.as_ref().map(RelationMethod::as_str),
    )
}
