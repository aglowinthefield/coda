//! End-to-end backup and restore verification.
//!
//! Creates a live database with a mix of watches and wanted items, takes a
//! snapshot with `VACUUM INTO`, then opens that snapshot read-only and asserts
//! that the wanted counts are identical. This is the acceptance test for the
//! nightly backup drill.

use std::collections::HashMap;

use coda_core::{Store, WantedSource, WantedState, WatchKind, backup};
use sqlx::Row;

#[tokio::test]
async fn vacuum_into_snapshot_restores_identical_wanted_counts() {
    let dir = std::env::temp_dir().join(format!("coda-backup-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("coda.db");
    let backup_dir = dir.join("backups");

    let store = Store::open(&db_path).await.expect("open store");

    // Seed some watches.
    let label_12th = store
        .upsert_watch(WatchKind::Label, "12th-isle-mbid", "12th Isle", "{}")
        .await
        .unwrap();
    let artist = store
        .upsert_watch(WatchKind::Artist, "faye-wong-mbid", "Faye Wong", "{}")
        .await
        .unwrap();

    // Seed wanted items from different sources and in different states.
    store
        .add_wanted("rg-1", WantedSource::Watch, Some(label_12th))
        .await
        .unwrap();
    store
        .add_wanted("rg-2", WantedSource::Watch, Some(label_12th))
        .await
        .unwrap();
    store
        .add_wanted("rg-3", WantedSource::Watch, Some(artist))
        .await
        .unwrap();
    store
        .add_wanted("rg-4", WantedSource::Manual, None)
        .await
        .unwrap();
    store
        .add_wanted("rg-5", WantedSource::Api, None)
        .await
        .unwrap();

    // Move one item to a different state so the counts are not all "wanted".
    let grabbing = store.list_wanted("wanted", 10).await.unwrap();
    let to_move = &grabbing[0];
    // The state machine only reaches grabbing through searching and candidates.
    for state in [
        WantedState::Searching,
        WantedState::Candidates,
        WantedState::Grabbing,
    ] {
        store
            .set_wanted_state(to_move.id, state, "backup test", "test")
            .await
            .unwrap();
    }

    let live_counts = count_wanted_by_state(store.pool()).await;

    // Take a snapshot.
    let config = backup::BackupConfig {
        dir: backup_dir.clone(),
        retention_days: 7,
        healthcheck_url: None,
    };
    let snapshot = backup::run_backup(store.pool(), &config)
        .await
        .expect("backup should succeed");

    // Verify the snapshot exists and is a valid SQLite file.
    let meta = tokio::fs::metadata(&snapshot).await.unwrap();
    assert!(meta.len() > 0, "snapshot must not be empty");

    let header = tokio::fs::read(&snapshot).await.unwrap();
    assert_eq!(
        &header[..16],
        b"SQLite format 3\0",
        "snapshot must be a valid SQLite database"
    );

    // Verify restore: counts must match exactly.
    backup::verify_restore(store.pool(), &snapshot)
        .await
        .expect("restore verification should pass");

    // Verify retention: a second backup should not delete the first because
    // retention_days is generous, but the file count should be exactly 2.
    let snapshot2 = backup::run_backup(store.pool(), &config)
        .await
        .expect("second backup should succeed");
    let mut entries = tokio::fs::read_dir(&backup_dir).await.unwrap();
    let mut count = 0;
    while entries.next_entry().await.unwrap().is_some() {
        count += 1;
    }
    assert_eq!(
        count, 2,
        "two snapshots should exist before retention kicks in"
    );

    // Verify that the latest backup finder works.
    let latest = backup::find_latest_backup(&backup_dir)
        .await
        .expect("should find latest backup");
    assert_eq!(latest, snapshot2, "latest backup should be the second one");

    // Tidy up: sanity-check that the live counts are what we expect.
    let mut expected = HashMap::new();
    expected.insert("wanted".to_string(), 4);
    expected.insert("grabbing".to_string(), 1);
    assert_eq!(
        live_counts, expected,
        "live wanted counts should match seeded data"
    );
}

async fn count_wanted_by_state(pool: &sqlx::SqlitePool) -> HashMap<String, i64> {
    let rows = sqlx::query("SELECT state, count(*) AS n FROM wanted GROUP BY state ORDER BY state")
        .fetch_all(pool)
        .await
        .unwrap();
    rows.into_iter()
        .map(|r| (r.get::<String, _>("state"), r.get::<i64, _>("n")))
        .collect()
}
