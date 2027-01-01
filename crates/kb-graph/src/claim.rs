//! Builds one `RelationClaim` and gives claims their sort order.

use crate::facts::Lines;
use kb_contract::{CodeRevision, Location, NodeRef, NonEmpty, RelationClaim, Resolution};

pub const CONFIDENCE_RESOLVED: f64 = 1.0;
pub const CONFIDENCE_UNKNOWN: f64 = 0.0;

pub struct Target {
    pub kind: &'static str,
    pub id: String,
    pub resolution: Resolution,
}

impl Target {
    pub fn symbol(path: &str, qname: &str) -> Self {
        Self::resolved("symbol", format!("{path}::{qname}"))
    }

    pub fn module(path: &str) -> Self {
        Self::resolved("module", path.to_owned())
    }

    pub fn resolved(kind: &'static str, id: String) -> Self {
        Self {
            kind,
            id,
            resolution: Resolution::Resolved,
        }
    }

    pub fn unknown(kind: &'static str, id: String) -> Self {
        Self {
            kind,
            id,
            resolution: Resolution::Unknown,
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
            _ => CONFIDENCE_UNKNOWN,
        },
    })
}

type SortKey<'a> = (&'a str, &'a str, &'a str, &'a str, &'a str, u32, u32);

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
    )
}
