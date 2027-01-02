#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! The table of sync cursors (migration 0009): what the database itself refuses, whoever asks.

mod common;
use common::{TestDb, sqlstate};

const DENIED: &str = "42501";
const CHECK_VIOLATION: &str = "23514";
const FOREIGN_KEY: &str = "23503";

struct Fixture {
    db: TestDb,
    repository: i64,
    binding: i64,
}

async fn fixture() -> Fixture {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let binding = db
        .binding(
            repository,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            3600,
        )
        .await;
    Fixture {
        db,
        repository,
        binding,
    }
}

async fn insert(pool: &sqlx::PgPool, f: &Fixture, seq: i64, position: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO sync_cursors (binding_id, repository_id, seq, position) VALUES ($1, $2, $3, $4)",
    )
    .bind(f.binding)
    .bind(f.repository)
    .bind(seq)
    .bind(position)
    .execute(pool)
    .await
    .map(|_| ())
}

async fn update(pool: &sqlx::PgPool, f: &Fixture, seq: i64, position: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE sync_cursors SET seq = $2, position = $3 WHERE binding_id = $1")
        .bind(f.binding)
        .bind(seq)
        .bind(position)
        .execute(pool)
        .await
        .map(|_| ())
}

async fn state(f: &Fixture) -> (i64, String) {
    sqlx::query_as("SELECT seq, position FROM sync_cursors WHERE binding_id = $1")
        .bind(f.binding)
        .fetch_one(&f.db.owner)
        .await
        .unwrap()
}

fn code(result: sqlx::Result<()>) -> Option<String> {
    sqlstate(&result.unwrap_err())
}

#[tokio::test]
async fn a_cursor_starts_at_one_and_moves_by_one() {
    let f = fixture().await;
    // Not 0, not 2: the first cursor of a binding is seq 1 (the trigger runs before the CHECK).
    for seq in [0, 2] {
        assert_eq!(
            code(insert(&f.db.api, &f, seq, "p").await).as_deref(),
            Some(CHECK_VIOLATION),
            "seq {seq}"
        );
    }
    insert(&f.db.api, &f, 1, "page-1").await.unwrap();
    assert_eq!(state(&f).await, (1, "page-1".to_owned()));

    for (seq, why) in [(1, "same"), (3, "skip"), (0, "back")] {
        let result = update(&f.db.api, &f, seq, "x").await;
        assert!(result.is_err(), "{why}");
        assert_eq!(state(&f).await, (1, "page-1".to_owned()), "{why}");
    }
    update(&f.db.api, &f, 2, "page-2").await.unwrap();
    assert_eq!(state(&f).await, (2, "page-2".to_owned()));
    // The owner is held to the same rule.
    assert_eq!(
        code(update(&f.db.owner, &f, 4, "x").await).as_deref(),
        Some(CHECK_VIOLATION)
    );
    assert_eq!(state(&f).await, (2, "page-2".to_owned()));
    f.db.finish().await;
}

#[tokio::test]
async fn the_time_of_a_change_is_the_database_clock_and_no_caller_chooses_it() {
    let f = fixture().await;
    let insert_with_time = sqlx::query(
        "INSERT INTO sync_cursors (binding_id, repository_id, seq, position, updated_at) \
         VALUES ($1, $2, 1, 'p', '2000-01-01T00:00:00Z')",
    )
    .bind(f.binding)
    .bind(f.repository)
    .execute(&f.db.api)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&insert_with_time).as_deref(), Some(DENIED));

    insert(&f.db.api, &f, 1, "p").await.unwrap();
    // Even the owner, who may write the column, gets the database clock back.
    sqlx::query(
        "UPDATE sync_cursors SET seq = 2, updated_at = '2000-01-01T00:00:00Z' WHERE binding_id = $1",
    )
    .bind(f.binding)
    .execute(&f.db.owner)
    .await
    .unwrap();
    let recent: bool = sqlx::query_scalar(
        "SELECT updated_at > now() - interval '1 minute' AND updated_at = date_trunc('second', updated_at) \
         FROM sync_cursors WHERE binding_id = $1",
    )
    .bind(f.binding)
    .fetch_one(&f.db.owner)
    .await
    .unwrap();
    assert!(recent);
    let set_time = sqlx::query("UPDATE sync_cursors SET updated_at = now() WHERE binding_id = $1")
        .bind(f.binding)
        .execute(&f.db.api)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&set_time).as_deref(), Some(DENIED));
    f.db.finish().await;
}

#[tokio::test]
async fn the_binding_and_the_repository_of_a_cursor_never_change() {
    let f = fixture().await;
    let other_repository =
        f.db.repository("tenant-a", "example-org", "scm.example.invalid", "repo-18")
            .await;
    let other_binding =
        f.db.binding(other_repository, "scm", ("scm", "scm.example.invalid"), 60)
            .await;
    insert(&f.db.api, &f, 1, "p").await.unwrap();
    // kb_api has no UPDATE grant on the ids at all.
    let moved = sqlx::query("UPDATE sync_cursors SET binding_id = $1")
        .bind(other_binding)
        .execute(&f.db.api)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&moved).as_deref(), Some(DENIED));
    // The owner has the grant, and the trigger stops it.
    let moved = sqlx::query(
        "UPDATE sync_cursors SET binding_id = $1, repository_id = $2, seq = 2 WHERE binding_id = $3",
    )
    .bind(other_binding)
    .bind(other_repository)
    .bind(f.binding)
    .execute(&f.db.owner)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&moved).as_deref(), Some(CHECK_VIOLATION));
    let moved = sqlx::query("UPDATE sync_cursors SET repository_id = $1, seq = 2")
        .bind(other_repository)
        .execute(&f.db.owner)
        .await
        .unwrap_err();
    assert!(sqlstate(&moved).is_some());
    assert_eq!(state(&f).await, (1, "p".to_owned()));
    f.db.finish().await;
}

#[tokio::test]
async fn a_cursor_names_the_repository_its_binding_belongs_to() {
    let f = fixture().await;
    let other_repository =
        f.db.repository("tenant-a", "example-org", "scm.example.invalid", "repo-18")
            .await;
    let wrong = sqlx::query(
        "INSERT INTO sync_cursors (binding_id, repository_id, seq, position) VALUES ($1, $2, 1, 'p')",
    )
    .bind(f.binding)
    .bind(other_repository)
    .execute(&f.db.api)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&wrong).as_deref(), Some(FOREIGN_KEY));
    f.db.finish().await;
}

#[tokio::test]
async fn a_position_is_one_to_one_thousand_and_twenty_four_bytes() {
    let f = fixture().await;
    assert_eq!(
        code(insert(&f.db.api, &f, 1, "").await).as_deref(),
        Some(CHECK_VIOLATION)
    );
    assert_eq!(
        code(insert(&f.db.api, &f, 1, &"p".repeat(1025)).await).as_deref(),
        Some(CHECK_VIOLATION)
    );
    // 342 characters of three bytes are 1026 bytes: the limit is in bytes.
    assert_eq!(
        code(insert(&f.db.api, &f, 1, &"訂".repeat(342)).await).as_deref(),
        Some(CHECK_VIOLATION)
    );
    insert(&f.db.api, &f, 1, &"p".repeat(1024)).await.unwrap();
    assert_eq!(
        code(update(&f.db.api, &f, 2, &"p".repeat(1025)).await).as_deref(),
        Some(CHECK_VIOLATION)
    );
    assert_eq!(
        code(update(&f.db.api, &f, 2, "").await).as_deref(),
        Some(CHECK_VIOLATION)
    );
    update(&f.db.api, &f, 2, &"訂".repeat(341)).await.unwrap();
    f.db.finish().await;
}

#[tokio::test]
async fn a_cursor_is_never_deleted_by_any_role_the_owner_included() {
    let f = fixture().await;
    insert(&f.db.api, &f, 1, "p").await.unwrap();
    for (pool, who) in [(&f.db.api, "kb_api"), (&f.db.owner, "kb_owner")] {
        for sql in ["DELETE FROM sync_cursors", "TRUNCATE sync_cursors"] {
            let error = sqlx::query(sql).execute(pool).await.unwrap_err();
            assert_eq!(sqlstate(&error).as_deref(), Some(DENIED), "{who}: {sql}");
        }
    }
    assert_eq!(state(&f).await, (1, "p".to_owned()));
    f.db.finish().await;
}

#[tokio::test]
async fn a_binding_that_has_a_cursor_can_not_be_deleted() {
    // There is no ON DELETE CASCADE: the cursor would have to be deleted first, and it never is.
    let f = fixture().await;
    insert(&f.db.api, &f, 1, "p").await.unwrap();
    let error = sqlx::query("DELETE FROM source_bindings WHERE binding_id = $1")
        .bind(f.binding)
        .execute(&f.db.owner)
        .await
        .unwrap_err();
    assert!(sqlstate(&error).is_some());
    assert_eq!(state(&f).await, (1, "p".to_owned()));
    f.db.finish().await;
}

#[tokio::test]
async fn seq_stops_at_the_largest_integer_the_contract_allows() {
    let f = fixture().await;
    insert(&f.db.api, &f, 1, "p").await.unwrap();
    // Walk the owner to the edge by hand: the trigger insists on steps of one, so set it with the
    // trigger off for this test's copy of the table only.
    let mut conn = f.db.owner.acquire().await.unwrap();
    sqlx::query("ALTER TABLE sync_cursors DISABLE TRIGGER USER")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("UPDATE sync_cursors SET seq = 9007199254740991")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE sync_cursors ENABLE TRIGGER USER")
        .execute(&mut *conn)
        .await
        .unwrap();
    let past = sqlx::query("UPDATE sync_cursors SET seq = 9007199254740992")
        .execute(&mut *conn)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&past).as_deref(), Some(CHECK_VIOLATION));
    drop(conn);
    f.db.finish().await;
}
