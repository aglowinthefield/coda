use std::path::Path;

use coda_core::Store;

/// Smoke-test a production copy of coda.db after applying pending migrations.
///
/// Run from `scripts/test-migration.sh`, which copies the live database to a
/// temp file and sets `CODA_DB` to that path. This test must not run against
/// the live database itself.
#[tokio::test]
#[ignore = "requires CODA_DB"]
async fn migration_smoke() {
    let db_path = std::env::var("CODA_DB").expect("set CODA_DB to the test copy");
    assert!(
        Path::new(&db_path).exists(),
        "database file does not exist: {db_path}"
    );

    // Opening applies any pending migrations.
    let store = Store::open(&db_path).await.expect("open + migrate");

    // Verify every embedded migration is recorded as applied.
    let migrator = sqlx::migrate!("./migrations");
    let mut conn = store.pool().acquire().await.expect("acquire");
    let applied: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut *conn)
            .await
            .expect("list applied migrations");

    assert_eq!(
        applied.len(),
        migrator.migrations.len(),
        "expected {} applied migrations, found {}",
        migrator.migrations.len(),
        applied.len()
    );

    for (expected, actual) in migrator.migrations.iter().zip(applied.iter()) {
        assert_eq!(expected.version, actual.0, "migration version mismatch");
        assert_eq!(
            expected.checksum.as_ref(),
            actual.1.as_slice(),
            "migration checksum mismatch for version {} — an applied migration was edited",
            expected.version
        );
    }

    // Smoke queries: basic operations that touch every major table shape.
    let counts = store.count_wanted_by_state().await.expect("count wanted");
    // Accept empty or non-empty; the point is the query does not error post-migration.
    let _ = counts;

    let watches = store.list_watches().await.expect("list watches");
    let _ = watches;

    // Verify WAL mode and foreign keys are still set (Store::open sets them).
    let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&mut *conn)
        .await
        .expect("pragma journal_mode");
    assert_eq!(journal, "wal", "journal_mode must be WAL");

    let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&mut *conn)
        .await
        .expect("pragma foreign_keys");
    assert_eq!(fk, 1, "foreign_keys must be enabled");
}
