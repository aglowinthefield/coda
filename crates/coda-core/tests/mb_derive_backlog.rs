//! The backlog migration keeps one pending `mb_derive` and touches nothing
//! else: not its history, not other kinds' pending rows (#141).

use coda_core::Store;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use uuid::Uuid;

/// The last migration before the merge.
const BEFORE_MERGE: i64 = 20261217160000;

#[tokio::test]
async fn merge_keeps_only_the_earliest_pending_rebuild() {
    let path = std::env::temp_dir().join(format!("coda-backlog-{}.db", Uuid::new_v4()));
    let opts = SqliteConnectOptions::new()
        .filename(&path)
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new().connect_with(opts).await.unwrap();
    sqlx::migrate!("./migrations")
        .run_to(BEFORE_MERGE, &pool)
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO job (id, kind, status, run_after, created_at) VALUES
             (1, 'mb_derive',   'failed',  '2026-12-18', 't'),
             (2, 'mb_derive',   'running', '2026-12-19', 't'),
             (3, 'mb_derive',   'pending', '2026-12-22', 't'),
             (4, 'mb_derive',   'pending', '2026-12-20', 't'),
             (5, 'mb_derive',   'pending', '2026-12-20', 't'),
             (6, 'owned_sweep', 'pending', '2026-12-21', 't'),
             (7, 'search',      'pending', '2026-12-21', 't'),
             (8, 'search',      'pending', '2026-12-21', 't');",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    let store = Store::open(&path).await.unwrap();
    let left: Vec<i64> = sqlx::query_scalar("SELECT id FROM job ORDER BY id")
        .fetch_all(store.pool())
        .await
        .unwrap();
    assert_eq!(left, [1, 2, 4, 6, 7, 8]);
    let _ = std::fs::remove_file(&path);
}
