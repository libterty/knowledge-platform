//! `POST /v1/query`.
//!
//! Permission is checked twice: before retrieval (tenant, repository, purpose and audience here,
//! then the time, retention and permission-age rules inside the SQL of `db::query::find_rows`) and
//! again just before sharing (`db::query::recheck`, then the sensitivity and recipient rules in
//! `share`). An answer only ever loses items between the two checks. A revocation that commits
//! between the first read and the end of the excerpt reads drops every item and gives the gap
//! `policy_changed` (see `read_guarded`).
//!
//! One deadline covers the whole request: waiting for a connection, authentication, authorization
//! and both reads. It starts when the handler starts. See [`Budget`].
//!
//! What a deadline means depends on how far the request got. Once the caller is authenticated and
//! authorized, running out of time (or of connections) gives an empty answer with the gap
//! `deadline_exceeded`. Before that point the service does not yet know who is asking or whether
//! they may, so it never answers 200 and never 401 (a valid token must not look invalid): it is
//! `503` with `Retry-After: 1`. The body counts too: it is read for at most the shorter of
//! `BODY_READ_TIMEOUT` and the service's query cap (a slower client gets `408`), and a body that
//! arrives after the request's own `deadline_ms` is the same `503`, before any database work.
//!
//! The caller is looked up before the body is read, and that lookup is only a gate: the request's
//! own deadline is unknown until the body is here, so it is bounded by [`AUTH_LOOKUP_MAX`] (and by
//! the service's query cap). The query transaction looks the caller up again as its first
//! statement and uses that result, so a client deleted or narrowed while a slow body arrived is
//! not served from the old lookup.

use super::error::internal;
use super::{
    ApiError, AppState, QUERY_BODY_LIMIT, RequestStart, authorization, decode_request, read_body,
};
use crate::TenantScope;
use crate::auth::{Principal, Role, authenticate, bearer_token};
use crate::db::evidence::EvidenceRow;
use crate::db::query::{
    Filter, GAP_PERMISSION_UNVERIFIED, Generation, MAX_EDGE_EVIDENCE, MAX_LIMIT, MAX_RELATED,
    Neighborhood, Rechecked, RelatedRow, Window, apply_recheck, as_of_is_future, database_now,
    excerpt, find_gaps, find_related_rows, find_rows, policy_epoch, recheck, repository_id,
};
use crate::db::snapshots::{SnapshotRow, get, is_ready, latest_ready, latest_ready_for_revision};
use crate::db::sync::find_sync_gaps;
use crate::share::{BodySource, ShareContext, attach_bodies, share_by, shareable};
use axum::Extension;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kb_contract::schema_tag::Tag;
use kb_contract::{
    CodeRevision, NonEmpty, Object, QueryRequest, QueryResponse, Recipient, SnapshotRef, Timestamp,
};
use sqlx::postgres::PgConnection;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const DEFAULT_LIMIT: u32 = 50;
/// The longest the lookup of the caller may take before the body is read, when the service's own
/// query cap is longer. The request's `deadline_ms` is not known at that point.
const AUTH_LOOKUP_MAX: Duration = Duration::from_secs(1);
/// SQLSTATE `query_canceled`, what the database answers when `statement_timeout` ends a statement.
const STATEMENT_TIMEOUT_SQLSTATE: &str = "57014";
/// How much later than the deadline the outer timer fires, so the database's cancellation wins.
const OUTER_GRACE: Duration = Duration::from_millis(100);
const GAP_DEADLINE_EXCEEDED: &str = "deadline_exceeded";
/// No snapshot can answer: it does not exist (in this repository), is still building, or is not the
/// one built for the revision asked for. The same gap for all of them.
const GAP_SNAPSHOT_UNAVAILABLE: &str = "snapshot_unavailable";
/// The snapshot was fenced or purged. It answers nothing: no item, no locator.
const GAP_SNAPSHOT_FENCED: &str = "snapshot_fenced";
/// Why an item is in the answer when it is there for the edges of the graph, not asked for.
const REASON_RELATION: &str = "relation";
/// The graph of the snapshot can not answer for part of the question, so that part has no
/// neighbors: a code object at another revision than the snapshot's, or a time before the
/// snapshot's cutoff (the graph is what was known at the cutoff, and a link recorded later, or one
/// retracted later, would be shown as old).
const GAP_RELATIONS_UNAVAILABLE: &str = "relations_unavailable";
/// More neighbors than the cap of [`MAX_RELATED`]: the answer holds the first ones, by evidence ID.
const GAP_RELATIONS_TRUNCATED: &str = "relations_truncated";
/// A revocation of the repository was committed while the query ran. What was read under the old
/// policy is dropped, so the answer holds nothing a revocation might have withdrawn.
const GAP_POLICY_CHANGED: &str = "policy_changed";

pub(super) async fn handle(
    State(state): State<AppState>,
    Extension(RequestStart(started)): Extension<RequestStart>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    match run(&state, &headers, body, started).await {
        Ok(response) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            response,
        )
            .into_response(),
        Err(error) => error.into_response(),
    }
}

/// Why a request ended without an answer.
enum Stop {
    /// The deadline passed: in the database (`statement_timeout`), while waiting for a connection,
    /// or on the outer timer. The answer is empty and says so.
    Deadline,
    Api(ApiError),
}

impl From<ApiError> for Stop {
    fn from(error: ApiError) -> Self {
        Self::Api(error)
    }
}

impl From<sqlx::Error> for Stop {
    fn from(error: sqlx::Error) -> Self {
        let cancelled = error
            .as_database_error()
            .and_then(|e| e.code())
            .is_some_and(|code| code == STATEMENT_TIMEOUT_SQLSTATE);
        if cancelled || matches!(error, sqlx::Error::PoolTimedOut) {
            Self::Deadline
        } else {
            Self::Api(internal("query_db_error"))
        }
    }
}

/// The time a request has. It starts at `started`, when the handler starts, and every statement
/// is limited to what is left of it, so five statements can not each use the whole deadline.
#[derive(Clone, Copy)]
struct Budget {
    started: Instant,
    deadline: Duration,
}

impl Budget {
    fn remaining(&self) -> Duration {
        self.deadline.saturating_sub(self.started.elapsed())
    }

    /// Limits the next statement of the current transaction to what is left. Call it before every
    /// statement. The value is an integer we computed, bound as a parameter, never request text.
    /// The limit is `SET LOCAL` (`set_config(.., true)`), so it ends with the transaction.
    async fn arm(&self, conn: &mut PgConnection) -> Result<(), sqlx::Error> {
        let ms = u64::try_from(self.remaining().as_millis())
            .unwrap_or(u64::MAX)
            .max(1);
        sqlx::query("SELECT set_config('statement_timeout', $1, true)")
            .bind(ms.to_string())
            .execute(conn)
            .await?;
        Ok(())
    }
}

/// The deadline the request asks for, never above the service's cap. A body that is not JSON, or
/// names none, gets the cap; the decoding step will refuse such a body later, after authentication.
fn deadline_of(body: &[u8], cap_ms: u64) -> Duration {
    let wanted = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("deadline_ms").and_then(serde_json::Value::as_u64))
        .filter(|ms| *ms > 0)
        .unwrap_or(cap_ms);
    Duration::from_millis(wanted.min(cap_ms))
}

async fn run(
    state: &AppState,
    headers: &HeaderMap,
    body: Body,
    // When the request reached the service: before the quarantine lookup, which is part of the
    // deadline.
    started: Instant,
) -> Result<Vec<u8>, ApiError> {
    // The body is read within the shortest time the service ever gives a query, counted from the
    // first byte: a client that is too slow gets a 408 and holds nothing.
    let body_time = state
        .body_read_timeout
        .min(Duration::from_millis(state.query_max_ms));
    // Who is asking, and may that role query at all, before a byte of the body is read: a missing
    // or unknown token (the same 401 for both) and a connector, policy or operator token (403)
    // never make the service buffer or decode a body.
    // The request's own deadline is only known once the body is here, so a constant bounds this.
    let lookup_time = AUTH_LOOKUP_MAX.min(Duration::from_millis(state.query_max_ms));
    reader(state, headers, started, lookup_time).await?;
    // What is left of the body time, so the lookup and the read together never take twice of it.
    let bytes = read_body(
        headers,
        body,
        QUERY_BODY_LIMIT,
        body_time.saturating_sub(started.elapsed()),
    )
    .await?;
    let budget = Budget {
        started,
        deadline: deadline_of(&bytes, state.query_max_ms),
    };
    // The body took longer than the request allows: stop before any more database work. This is the
    // same 503 as any other deadline that passes before authorization.
    if budget.remaining().is_zero() {
        return Err(ApiError::Unavailable);
    }
    // Set once authentication and authorization have succeeded. The outer timer drops the work
    // from outside, so the work reports its progress through this cell.
    let authorized = AtomicBool::new(false);
    let work = answer(state, headers, &bytes, budget, &authorized);
    let outcome = tokio::time::timeout(budget.remaining() + OUTER_GRACE, work).await;
    let response = match outcome {
        Ok(Ok(response)) => response,
        Ok(Err(Stop::Api(error))) => return Err(error),
        Ok(Err(Stop::Deadline)) | Err(_) if authorized.load(Ordering::Relaxed) => {
            reply(Vec::new(), vec![GAP_DEADLINE_EXCEEDED])
        }
        Ok(Err(Stop::Deadline)) | Err(_) => return Err(ApiError::Unavailable),
    };
    serde_json::to_vec(&response).map_err(|_| internal("encode_error"))
}

/// The gate before the body: the bearer token must belong to a reader. A missing, malformed or
/// unknown token is one `Unauthorized`, and any other role is `Forbidden`. It runs in its own short transaction,
/// bounded by `limit` from `started`, and gives the connection back before the body is read. A
/// full pool or a slow database is the same 503 as any other deadline before authorization.
async fn reader(
    state: &AppState,
    headers: &HeaderMap,
    started: Instant,
    limit: Duration,
) -> Result<(), ApiError> {
    // No token in a form that could be looked up: nothing to query the database with.
    if authorization(headers).and_then(bearer_token).is_none() {
        return Err(ApiError::Unauthorized);
    }
    let budget = Budget {
        started,
        deadline: limit,
    };
    let lookup = async {
        let mut tx = tokio::time::timeout(budget.remaining(), state.pool.begin())
            .await
            .map_err(|_| Stop::Deadline)??;
        budget.arm(&mut tx).await?;
        let principal = authenticate(&mut *tx, authorization(headers)).await?;
        Ok::<_, Stop>(principal)
    };
    let found = match tokio::time::timeout(budget.remaining() + OUTER_GRACE, lookup).await {
        Ok(Ok(found)) => found,
        Ok(Err(Stop::Api(error))) => return Err(error),
        Ok(Err(Stop::Deadline)) | Err(_) => return Err(ApiError::Unavailable),
    };
    let principal = found.ok_or(ApiError::Unauthorized)?;
    if matches!(principal.role, Role::Reader { .. }) {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

/// Everything from the first connection to the shared answer, in one transaction, starting with the caller. The outer timer
/// of [`run`] is only the bound if the database's own limit does not fire first. Dropping this
/// future alone would leave a statement running on a connection nobody can use.
async fn answer(
    state: &AppState,
    headers: &HeaderMap,
    bytes: &[u8],
    budget: Budget,
    authorized: &AtomicBool,
) -> Result<QueryResponse, Stop> {
    let mut tx = tokio::time::timeout(budget.remaining(), state.pool.begin())
        .await
        .map_err(|_| Stop::Deadline)??;
    budget.arm(&mut tx).await?;
    // The caller again, as the first statement: the body may have taken a while, and a client
    // deleted or narrowed since the gate is judged as it is now.
    let principal = authenticate(&mut *tx, authorization(headers))
        .await?
        .ok_or(ApiError::Unauthorized)?;
    let principal = &principal;
    let request: QueryRequest = decode_request(bytes)?;
    let repository = authorize(&mut tx, budget, principal, &request).await?;
    authorized.store(true, Ordering::Relaxed);
    // A revision is never answered from the default branch: with no snapshot for it, a gap.
    let pin =
        match resolve_snapshot(&principal.scope, &mut tx, budget, &request, repository).await? {
            Resolved::Gap(gap) => return Ok(reply(Vec::new(), vec![gap])),
            Resolved::Snapshot(pin) => Some(pin),
            Resolved::NoSnapshot => None,
        };
    let read = match read_guarded(
        &principal.scope,
        &mut tx,
        budget,
        &request,
        repository,
        pin.as_ref(),
    )
    .await?
    {
        Guarded::Read(read) => read,
        Guarded::Dropped(gap) => return Ok(reply(Vec::new(), vec![gap])),
    };
    tx.commit().await?;
    let fenced = read.fenced;
    let mut response = share_rows(&principal.scope, &request, read);
    if let Some(pin) = pin.filter(|_| !fenced) {
        response.snapshot = Some(SnapshotRef {
            generation: pin.generation,
        });
        response.revision = pin.revision;
    }
    Ok(response)
}

/// The snapshot a query is answered from.
struct Pin {
    generation: u64,
    /// The generation as the database holds it.
    generation_db: i64,
    /// The revision the generation was built for (also when the caller did not pin it).
    git_sha: String,
    /// The cutoff of the generation: its graph is what was known at that time.
    built_at: Timestamp,
    /// Set when the caller named a snapshot or a revision: the replay cutoff of the snapshot. A
    /// query that names neither reads the relations of the latest generation and is not replayed.
    cutoff: Option<Timestamp>,
    /// Set with `cutoff`: the exact end of the generation in the order of writes. A pinned query
    /// reads no evidence above it, whatever the time says (two writes can share a second).
    cutoff_seq: Option<i64>,
    /// The revision the snapshot was built for, reported when the caller pinned.
    revision: Option<CodeRevision>,
}

enum Resolved {
    /// The query names a snapshot or revision that can not answer.
    Gap(&'static str),
    Snapshot(Pin),
    /// Nothing was named and no generation is ready: a plain answer, without relations.
    NoSnapshot,
}

fn pin_of(row: &SnapshotRow, pinned: bool) -> Result<Pin, Stop> {
    let generation = u64::try_from(row.generation).map_err(|_| internal("snapshot_generation"))?;
    Ok(Pin {
        generation,
        generation_db: row.generation,
        git_sha: row.git_sha.clone(),
        built_at: Timestamp::from_unix(row.cutoff_at.unix_timestamp()),
        cutoff: pinned.then(|| Timestamp::from_unix(row.cutoff_at.unix_timestamp())),
        cutoff_seq: pinned.then_some(row.cutoff_seq),
        revision: pinned
            .then(|| CodeRevision::parse(&row.git_sha).ok())
            .flatten(),
    })
}

/// Which snapshot answers. A snapshot is looked up in the caller's repository only, so the number of
/// another repository's generation is a missing one. Only a `ready` snapshot answers; a fenced or
/// purged one has its own gap. A revision with a snapshot must be the revision it was built for.
async fn resolve_snapshot(
    scope: &TenantScope,
    conn: &mut PgConnection,
    budget: Budget,
    request: &QueryRequest,
    repository: i64,
) -> Result<Resolved, Stop> {
    budget.arm(conn).await?;
    let revision = request.revision.as_ref().map(CodeRevision::as_str);
    let row = match (&request.snapshot, revision) {
        (None, None) => {
            return match latest_ready(scope, conn, repository).await? {
                Some(row) => Ok(Resolved::Snapshot(pin_of(&row, false)?)),
                None => Ok(Resolved::NoSnapshot),
            };
        }
        (None, Some(revision)) => {
            latest_ready_for_revision(scope, conn, repository, revision).await?
        }
        (Some(snapshot), _) => match i64::try_from(snapshot.generation) {
            Ok(generation) => get(scope, conn, repository, generation).await?,
            Err(_) => None,
        },
    };
    let Some(row) = row else {
        return Ok(Resolved::Gap(GAP_SNAPSHOT_UNAVAILABLE));
    };
    Ok(match row.state.as_str() {
        "ready" if revision.is_some_and(|r| r != row.git_sha) => {
            Resolved::Gap(GAP_SNAPSHOT_UNAVAILABLE)
        }
        "ready" => Resolved::Snapshot(pin_of(&row, true)?),
        "fenced" | "purged" => Resolved::Gap(GAP_SNAPSHOT_FENCED),
        _ => Resolved::Gap(GAP_SNAPSHOT_UNAVAILABLE),
    })
}

/// The first check: the role, the repository and the purpose and audience. A repository of another
/// tenant, one the client is not bound to and one that does not exist all give the same `NotFound`.
/// Returns the ID of the repository.
async fn authorize(
    conn: &mut PgConnection,
    budget: Budget,
    principal: &Principal,
    request: &QueryRequest,
) -> Result<i64, Stop> {
    let Role::Reader {
        repository_id: bound,
        purposes,
        audiences,
    } = &principal.role
    else {
        return Err(ApiError::Forbidden.into());
    };
    budget.arm(conn).await?;
    let found = repository_id(&principal.scope, conn, &request.repo).await?;
    if found != Some(*bound) {
        return Err(ApiError::NotFound.into());
    }
    let allowed = |list: &[String], wanted: &NonEmpty| list.iter().any(|v| v == wanted.as_str());
    if allowed(purposes, &request.purpose) && allowed(audiences, &request.audience) {
        Ok(*bound)
    } else {
        Err(ApiError::UnsupportedAudience.into())
    }
}

fn reply(items: Vec<kb_contract::QueryItem>, gaps: Vec<&'static str>) -> QueryResponse {
    let gaps: Vec<NonEmpty> = gaps
        .into_iter()
        .filter_map(|gap| NonEmpty::parse(gap).ok())
        .collect();
    QueryResponse {
        schema: Tag::new(),
        snapshot: None,
        revision: None,
        complete: gaps.is_empty(),
        gaps,
        items,
    }
}

/// What the guarded read found.
struct Read {
    rows: Vec<EvidenceRow>,
    /// The gaps of what the query found itself.
    gaps: Vec<&'static str>,
    /// The gaps that only the neighbors caused. They go with the neighbors when these are dropped.
    neighbor_gaps: Vec<&'static str>,
    /// The bindings the reader may see that are behind in their sync, as the text of each gap
    /// (`db::sync::SyncGap`). A fact about the bindings, not about the rows, so no row decides it.
    sync_gaps: Vec<String>,
    /// Evidence that is there because an edge of the snapshot touches a requested object.
    related: HashSet<String>,
    /// The generation of an unpinned query was fenced during the read: it is not reported.
    fenced: bool,
}

/// What the guarded read ended with.
enum Guarded {
    Read(Read),
    /// Everything read is dropped, for the reason of this gap.
    Dropped(&'static str),
}

/// Everything the answer is built from: [`read_permissions`], then the excerpts, guarded by the
/// policy epoch of the repository, read before the first evidence read and again after the last
/// one; the snapshot's state is the very last read of the transaction. A revocation commits its epoch together with everything it revoked, so if
/// the two differ one was committed in between, and what was read, an excerpt included, may be
/// what it withdrew. Then everything is dropped and the one gap `policy_changed` says why. A
/// revocation that committed before the first read is seen by every read, and one that commits
/// after the last is after the answer: neither changes the epoch between them.
///
/// A second guard is the state of the snapshot, read after the epoch: a fence does not change the
/// epoch. A snapshot the caller named, fenced since it was chosen, answers nothing, so the answer
/// is dropped with the gap `snapshot_fenced`. A query that named none only borrowed the latest
/// ready generation for its neighbors: it keeps what it found itself, loses the neighbors and
/// says `relations_unavailable`.
async fn read_guarded(
    scope: &TenantScope,
    conn: &mut PgConnection,
    budget: Budget,
    request: &QueryRequest,
    repository: i64,
    pin: Option<&Pin>,
) -> Result<Guarded, Stop> {
    budget.arm(conn).await?;
    let before = policy_epoch(scope, conn, repository).await?;
    // First, so a timeout here loses nothing that was found.
    let sync_gaps = sync_gap_texts(scope, conn, budget, request, pin).await?;
    let mut read = read_permissions(scope, conn, budget, request, pin).await?;
    read.sync_gaps = sync_gaps;
    fetch_excerpts(scope, conn, budget, request, &mut read.rows).await?;
    budget.arm(conn).await?;
    if policy_epoch(scope, conn, repository).await? != before {
        return Ok(Guarded::Dropped(GAP_POLICY_CHANGED));
    }
    if let Some(pin) = pin {
        budget.arm(conn).await?;
        if !is_ready(scope, conn, repository, pin.generation_db).await? {
            if pin.cutoff.is_some() {
                return Ok(Guarded::Dropped(GAP_SNAPSHOT_FENCED));
            }
            // The caller named no snapshot: what the query found itself stands, and only what
            // came through the fenced generation goes.
            let related = std::mem::take(&mut read.related);
            read.rows.retain(|row| !related.contains(&row.evidence_id));
            read.fenced = true;
            read.neighbor_gaps.clear();
            // A query with no object reads no neighbors, so it has nothing to report.
            if request.objects.as_ref().is_some_and(|o| !o.is_empty()) {
                read.neighbor_gaps.push(GAP_RELATIONS_UNAVAILABLE);
            }
        }
    }
    Ok(Guarded::Read(read))
}

/// The time to look at: the request's `as_of` (never in the future), and for a pinned query no
/// later than the cutoff of its snapshot.
fn window_of(request: &QueryRequest, now: Timestamp, pin: Option<&Pin>) -> Result<Window, Stop> {
    if request
        .as_of
        .is_some_and(|as_of| as_of_is_future(as_of, now))
    {
        return Err(ApiError::InvalidRequest.into());
    }
    let as_of = match pin.and_then(|pin| pin.cutoff) {
        Some(cutoff) => Some(request.as_of.unwrap_or(now).min(cutoff)),
        None => request.as_of,
    };
    Ok(Window {
        as_of,
        now,
        max_ingest_seq: pin
            .filter(|pin| pin.cutoff.is_some())
            .and_then(|pin| pin.cutoff_seq),
    })
}

/// The neighbors found, with what is needed to check them again, and the gaps that say what they
/// leave out.
struct Neighbors {
    rows: Vec<EvidenceRow>,
    /// For a neighbor found through outgoing edges: the evidence of those edges. It is read again
    /// with the neighbors, and the neighbor stays only if one of them still may be shared.
    via: HashMap<String, Vec<String>>,
    gaps: Vec<&'static str>,
}

/// The rows, and for those found through outgoing edges the evidence of the edges.
fn split_via(related: Vec<RelatedRow>) -> (Vec<EvidenceRow>, HashMap<String, Vec<String>>) {
    let mut via = HashMap::new();
    let mut rows = Vec::with_capacity(related.len());
    for neighbor in related {
        if !neighbor.via.is_empty() {
            via.insert(neighbor.row.evidence_id.clone(), neighbor.via);
        }
        rows.push(neighbor.row);
    }
    (rows, via)
}

impl Neighbors {
    fn none(gaps: Vec<&'static str>) -> Self {
        Self {
            rows: Vec::new(),
            via: HashMap::new(),
            gaps,
        }
    }
}

/// The neighbors of the requested objects in the generation of `pin`, and the gaps that say what
/// they leave out. Nothing is read, and nothing is reported, when no object is requested.
///
/// - The graph is what was known at the cutoff of the generation, so a time before it is not
///   answered from it: no neighbors and `relations_unavailable`.
/// - A code object is a node only at the revision the generation was built for (its edges exist
///   only there). At another revision it has no neighbors, with the same gap.
/// - The request's `limit` counts the neighbors too: they fill what the direct hits left. They are
///   never more than [`MAX_RELATED`], and when the cap cuts some off, `relations_truncated`.
async fn related_rows(
    scope: &TenantScope,
    conn: &mut PgConnection,
    budget: Budget,
    request: &QueryRequest,
    filter: &Filter<'_>,
    pin: &Pin,
    direct: &[EvidenceRow],
) -> Result<Neighbors, Stop> {
    let Some(objects) = filter.objects.filter(|objects| !objects.is_empty()) else {
        return Ok(Neighbors::none(Vec::new()));
    };
    if request.as_of.is_some_and(|as_of| as_of < pin.built_at) {
        return Ok(Neighbors::none(vec![GAP_RELATIONS_UNAVAILABLE]));
    }
    let nodes: Vec<Object> = objects
        .iter()
        .filter(|object| !object.is_code() || object.revision.as_str() == pin.git_sha)
        .cloned()
        .collect();
    let mut gaps = Vec::new();
    if nodes.len() < objects.len() {
        gaps.push(GAP_RELATIONS_UNAVAILABLE);
    }
    let direct_count = u32::try_from(direct.len()).unwrap_or(u32::MAX);
    let allowance = filter.limit.min(MAX_LIMIT).saturating_sub(direct_count);
    let cap = allowance.min(MAX_RELATED);
    let exclude: Vec<String> = direct.iter().map(|row| row.evidence_id.clone()).collect();
    budget.arm(conn).await?;
    // One row more than the cap shows whether the cap cut something off. No allowance, no read.
    let fetch = if cap == 0 { 0 } else { cap + 1 };
    let around = Neighborhood {
        nodes: &nodes,
        generation: Generation {
            number: pin.generation_db,
            git_sha: &pin.git_sha,
        },
        exclude: &exclude,
        recipients: request.recipients.as_deref().unwrap_or_default(),
        max_edge_evidence: MAX_EDGE_EVIDENCE,
    };
    let found = find_related_rows(scope, conn, filter, &around, fetch).await?;
    let mut related = found.rows;
    let service_cap = cap == MAX_RELATED;
    let cap = usize::try_from(cap).unwrap_or(usize::MAX);
    let cut = related.len() > cap;
    related.truncate(cap);
    // Only the service's own cap is reported: a cut at the caller's `limit` is the caller's choice.
    // A cut of the edges read is the service's too.
    if (cut && service_cap) || found.edges_truncated {
        gaps.push(GAP_RELATIONS_TRUNCATED);
    }
    let (rows, via) = split_via(related);
    Ok(Neighbors { rows, via, gaps })
}

/// Both reads of permission: `find` (and, for a query with objects and a snapshot, the evidence
/// one hop away in its relations), then `recheck` with a fresh clock. Returns the rows that passed
/// both, with the binding settings and sensitivity the second read saw, and the gaps found on the
/// way. A pinned query is replayed no later than the cutoff of its snapshot. Each statement gets
/// what is left of the deadline.
async fn read_permissions(
    scope: &TenantScope,
    conn: &mut PgConnection,
    budget: Budget,
    request: &QueryRequest,
    pin: Option<&Pin>,
) -> Result<Read, Stop> {
    budget.arm(conn).await?;
    let window = window_of(request, database_now(conn).await?, pin)?;
    let filter = Filter {
        repo: &request.repo,
        window: &window,
        objects: request.objects.as_deref(),
        text: request.text.as_ref().map(NonEmpty::as_str),
        purpose: request.purpose.as_str(),
        limit: request.limit.map_or(DEFAULT_LIMIT, NonZeroU32::get),
        // A caller that named a snapshot or a revision gets the code of that revision only. One
        // that named neither is answered from the latest generation for its neighbors only.
        code_revision: pin
            .filter(|pin| pin.cutoff.is_some())
            .map(|pin| pin.git_sha.as_str()),
    };
    budget.arm(conn).await?;
    let items = find_rows(scope, conn, &filter).await?;
    budget.arm(conn).await?;
    let mut gaps = find_gaps(scope, conn, &filter).await?;
    let neighbors = match pin {
        Some(pin) => related_rows(scope, conn, budget, request, &filter, pin, &items).await?,
        None => Neighbors::none(Vec::new()),
    };
    let mut neighbor_gaps = neighbors.gaps;
    let related_ids: HashSet<String> = neighbors
        .rows
        .iter()
        .map(|row| row.evidence_id.clone())
        .collect();
    let direct_before = items.len();
    let items: Vec<EvidenceRow> = items.into_iter().chain(neighbors.rows).collect();
    let before = items.len();
    let rows = recheck_items(scope, conn, budget, request, &window, items, &neighbors.via).await?;
    // A direct hit dropped by the recheck is a gap of the query itself; if only neighbors were
    // dropped, the gap goes with them.
    let direct_kept = rows
        .iter()
        .filter(|row| !related_ids.contains(&row.evidence_id))
        .count();
    if direct_kept < direct_before && !gaps.contains(&GAP_PERMISSION_UNVERIFIED) {
        gaps.push(GAP_PERMISSION_UNVERIFIED);
    } else if rows.len() < before && !gaps.contains(&GAP_PERMISSION_UNVERIFIED) {
        neighbor_gaps.push(GAP_PERMISSION_UNVERIFIED);
    }
    Ok(Read {
        rows,
        gaps,
        neighbor_gaps,
        sync_gaps: Vec::new(),
        related: related_ids,
        fenced: false,
    })
}

/// The text of each sync gap of the repository for the request's purpose (`find_sync_gaps`), as
/// of now. None for a historical query, one with `as_of` or pinned to a snapshot or revision:
/// today's freshness says nothing about a past generation.
async fn sync_gap_texts(
    scope: &TenantScope,
    conn: &mut PgConnection,
    budget: Budget,
    request: &QueryRequest,
    pin: Option<&Pin>,
) -> Result<Vec<String>, Stop> {
    if request.as_of.is_some() || pin.is_some_and(|pin| pin.cutoff.is_some()) {
        return Ok(Vec::new());
    }
    budget.arm(conn).await?;
    let gaps = find_sync_gaps(scope, conn, &request.repo, request.purpose.as_str(), None).await?;
    Ok(gaps.texts())
}

/// The second permission read, with a fresh clock, for the rows of the first and for the evidence
/// of the outgoing edges that brought some of them (`via`). Gives the rows that passed, with the
/// settings it saw. A neighbor found through outgoing edges stays only if the evidence of one of
/// them still passes, and may still be shared with the recipients (the edge's own settings are the
/// ones read now, not the ones the first read saw).
async fn recheck_items(
    scope: &TenantScope,
    conn: &mut PgConnection,
    budget: Budget,
    request: &QueryRequest,
    window: &Window,
    items: Vec<EvidenceRow>,
    via: &HashMap<String, Vec<String>>,
) -> Result<Vec<EvidenceRow>, Stop> {
    budget.arm(conn).await?;
    let recheck_window = Window {
        now: database_now(conn).await?,
        ..*window
    };
    let mut ids: Vec<String> = items.iter().map(|row| row.evidence_id.clone()).collect();
    ids.extend(via.values().flatten().cloned());
    ids.sort_unstable();
    ids.dedup();
    budget.arm(conn).await?;
    let checked = recheck(
        scope,
        conn,
        &request.repo,
        &recheck_window,
        request.purpose.as_str(),
        &ids,
    )
    .await?;
    let recipients = request.recipients.as_deref().unwrap_or_default();
    let followable: HashSet<&str> = checked
        .iter()
        .filter(|c| shareable_now(c, recipients))
        .map(|c| c.evidence_id.as_str())
        .collect();
    let items: Vec<EvidenceRow> = items
        .into_iter()
        .filter(|row| {
            via.get(&row.evidence_id)
                .is_none_or(|edges| edges.iter().any(|edge| followable.contains(edge.as_str())))
        })
        .collect();
    Ok(apply_recheck(items, checked))
}

fn shareable_now(checked: &Rechecked, recipients: &[Recipient]) -> bool {
    shareable(
        &checked.sensitivity,
        checked.external_model,
        &checked.model_regions,
        recipients,
    )
}

fn share_context<'a>(scope: &'a TenantScope, request: &'a QueryRequest) -> ShareContext<'a> {
    let reason = match (&request.objects, &request.text) {
        (Some(_), _) => "requested_object",
        (None, Some(_)) => "text_match",
        (None, None) => "recent",
    };
    ShareContext {
        tenant: scope.tenant_key(),
        repo: &request.repo,
        recipients: request.recipients.as_deref().unwrap_or_default(),
        max_excerpt_chars: request.max_excerpt_chars.map(NonZeroU32::get),
        reason,
    }
}

/// Reads the bodies of the rows that may be shared, after both permission reads and only for them,
/// each cut in the database to what is left of the excerpt budget. Each statement gets what is
/// left of the deadline. A query that may share nothing reads no body at all.
async fn fetch_excerpts(
    scope: &TenantScope,
    conn: &mut PgConnection,
    budget: Budget,
    request: &QueryRequest,
    rows: &mut [EvidenceRow],
) -> Result<(), Stop> {
    let ctx = share_context(scope, request);
    let mut source = PgBodies {
        scope,
        conn,
        budget,
    };
    attach_bodies(rows, &ctx, &mut source).await?;
    Ok(())
}

/// Bodies from the database, each statement limited to what is left of the deadline.
struct PgBodies<'a> {
    scope: &'a TenantScope,
    conn: &'a mut PgConnection,
    budget: Budget,
}

impl BodySource for PgBodies<'_> {
    type Error = sqlx::Error;

    async fn fetch(
        &mut self,
        evidence_id: &str,
        max_chars: usize,
    ) -> Result<Option<String>, sqlx::Error> {
        self.budget.arm(self.conn).await?;
        excerpt(self.scope, self.conn, evidence_id, max_chars).await
    }
}

fn share_rows(scope: &TenantScope, request: &QueryRequest, read: Read) -> QueryResponse {
    let Read {
        rows,
        mut gaps,
        neighbor_gaps,
        sync_gaps,
        related,
        fenced: _,
    } = read;
    for gap in neighbor_gaps {
        if !gaps.contains(&gap) {
            gaps.push(gap);
        }
    }
    let ctx = share_context(scope, request);
    let shared = share_by(rows, &ctx, |row| {
        if related.contains(&row.evidence_id) {
            REASON_RELATION
        } else {
            ctx.reason
        }
    });
    for gap in shared.gaps {
        if !gaps.contains(&gap) {
            gaps.push(gap);
        }
    }
    let mut response = reply(shared.items, gaps);
    response
        .gaps
        .extend(sync_gaps.iter().filter_map(|gap| NonEmpty::parse(gap).ok()));
    response.complete = response.gaps.is_empty();
    response
}
