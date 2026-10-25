//! The attempt-table rebuild must keep every row it had, keep candidate and
//! grab rows pointing at them, and keep the cascade.  A rebuild that ran with
//! foreign keys on would cascade-delete every candidate when the old table is
//! dropped, and an empty production table would never show it.

use coda_core::Store;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use uuid::Uuid;

/// The last migration before the rebuild.
const BEFORE_REBUILD: i64 = 4;

#[tokio::test]
async fn rebuild_preserves_attempts_candidates_and_grabs() {
    let path = std::env::temp_dir().join(format!("coda-rebuild-{}.db", Uuid::new_v4()));
    let opts = SqliteConnectOptions::new()
        .filename(&path)
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new().connect_with(opts).await.unwrap();
    sqlx::migrate!("./migrations")
        .run_to(BEFORE_REBUILD, &pool)
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO wanted (id, rg_mbid, source, added_at, state_changed_at)
             VALUES (1, 'rg', 'manual', 't', 't');
         INSERT INTO attempt (id, wanted_id, started_at, finished_at, queries,
                              slskd_search_ids, response_count, file_count, outcome)
             VALUES (7, 1, 's', 'f', '[\"q\"]', '[\"id\"]', 3, 12, 'all_rejected');
         INSERT INTO candidate (id, attempt_id, username, remote_folder, files, score, verdict)
             VALUES (9, 7, 'peer', 'a\\b', '[]', 0.5, 'rejected');
         INSERT INTO grab (wanted_id, candidate_id, batch_id, destination, enqueued_at,
                               last_progress_at)
             VALUES (1, 9, 'b', 'd', 't', 't');",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    let store = Store::open(&path).await.unwrap();
    let p = store.pool();
    let attempt: (i64, String, String, i64, i64, String, Option<String>) = sqlx::query_as(
        "SELECT wanted_id, queries, slskd_search_ids, response_count, file_count, outcome, reason
         FROM attempt WHERE id = 7",
    )
    .fetch_one(p)
    .await
    .unwrap();
    assert_eq!(
        attempt,
        (
            1,
            r#"["q"]"#.into(),
            r#"["id"]"#.into(),
            3,
            12,
            "all_rejected".into(),
            None
        )
    );
    let candidate: (i64, String) =
        sqlx::query_as("SELECT attempt_id, remote_folder FROM candidate WHERE id = 9")
            .fetch_one(p)
            .await
            .unwrap();
    assert_eq!(candidate, (7, r"a\b".into()));
    let fk_violations: Vec<(String,)> = sqlx::query_as("PRAGMA foreign_key_check")
        .fetch_all(p)
        .await
        .unwrap();
    assert!(fk_violations.is_empty(), "{fk_violations:?}");
    let indexes: Vec<(String,)> = sqlx::query_as(
        "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'attempt'
         ORDER BY name",
    )
    .fetch_all(p)
    .await
    .unwrap();
    assert_eq!(
        indexes,
        [
            ("ix_attempt_finished_at".to_string(),),
            ("ix_attempt_wanted".to_string(),)
        ]
    );
    let fk_on: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(p)
        .await
        .unwrap();
    assert_eq!(fk_on, 1);

    // The new outcome is accepted, and the cascade still reaches candidates.
    sqlx::query("UPDATE attempt SET outcome = 'candidates' WHERE id = 7")
        .execute(p)
        .await
        .unwrap();
    sqlx::query("DELETE FROM grab").execute(p).await.unwrap();
    sqlx::query("DELETE FROM attempt WHERE id = 7")
        .execute(p)
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM candidate")
        .fetch_one(p)
        .await
        .unwrap();
    assert_eq!(left, 0, "ON DELETE CASCADE must survive the rebuild");
    let _ = std::fs::remove_file(&path);
}
