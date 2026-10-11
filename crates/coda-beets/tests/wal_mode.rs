//! coda's read-only connection against a beets library in WAL mode (ADR 0005).
//!
//! Hermetic: builds a throwaway library in the temp directory, so it runs in
//! CI without the real one. What it proves is the reason to opt in: in WAL
//! mode a writer holding an exclusive transaction does not block an ownership
//! check, and the check sees committed rows only. In `journal_mode=delete` the
//! same exclusive lock blocks readers until `busy_timeout` expires.

use std::time::{Duration, Instant};

use coda_beets::{BeetsLibrary, OwnedBy};
use sqlx::Connection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection, SqliteJournalMode};

const COMMITTED: &str = "11111111-1111-4111-8111-111111111111";
const UNCOMMITTED: &str = "22222222-2222-4222-8222-222222222222";

/// A fresh directory per test, so the `-wal` and `-shm` files of one test
/// cannot leak into another.
fn scratch_db(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("coda-beets-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("library.db")
}

/// The columns coda reads from beets' `albums` table, plus one committed album.
async fn seed(path: &std::path::Path, mode: SqliteJournalMode) -> SqliteConnection {
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(mode);
    let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
    sqlx::query(
        "CREATE TABLE albums (id INTEGER PRIMARY KEY, mb_albumid TEXT, \
         mb_releasegroupid TEXT, albumartist TEXT, album TEXT)",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    sqlx::query("INSERT INTO albums (mb_releasegroupid, albumartist, album) VALUES (?1, 'a', 'b')")
        .bind(COMMITTED)
        .execute(&mut conn)
        .await
        .unwrap();
    conn
}

#[tokio::test]
async fn reads_through_an_exclusive_writer_in_wal_mode() {
    let path = scratch_db("wal");
    let mut writer = seed(&path, SqliteJournalMode::Wal).await;

    // What betanin does mid-import: an open write transaction with a row not
    // yet committed. EXCLUSIVE is the strongest lock a writer can take.
    sqlx::query("BEGIN EXCLUSIVE")
        .execute(&mut writer)
        .await
        .unwrap();
    sqlx::query("INSERT INTO albums (mb_releasegroupid, albumartist, album) VALUES (?1, 'c', 'd')")
        .bind(UNCOMMITTED)
        .execute(&mut writer)
        .await
        .unwrap();

    let lib = BeetsLibrary::open(&path).await.unwrap();
    assert_eq!(lib.journal_mode().await.unwrap(), "wal");

    let start = Instant::now();
    let committed = lib.owns_release_group(COMMITTED, &[]).await.unwrap();
    let uncommitted = lib.owns_release_group(UNCOMMITTED, &[]).await.unwrap();
    let elapsed = start.elapsed();

    assert_eq!(committed, Some(OwnedBy::ReleaseGroup));
    assert_eq!(
        uncommitted, None,
        "a reader must not see an open transaction"
    );
    // busy_timeout is 3 s; anything near it means the reader waited on the lock.
    assert!(
        elapsed < Duration::from_millis(500),
        "blocked for {elapsed:?}"
    );

    sqlx::query("COMMIT").execute(&mut writer).await.unwrap();
    assert_eq!(
        lib.owns_release_group(UNCOMMITTED, &[]).await.unwrap(),
        Some(OwnedBy::ReleaseGroup),
        "a commit must be visible to the next check, with no cache in between"
    );
}

/// After the last writer closes, SQLite checkpoints and removes `-wal` and
/// `-shm`. coda's read-only open must still work then, which is the state the
/// library sits in whenever betanin is idle.
#[tokio::test]
async fn opens_read_only_after_writers_close() {
    let path = scratch_db("wal-idle");
    let writer = seed(&path, SqliteJournalMode::Wal).await;
    writer.close().await.unwrap();

    let lib = BeetsLibrary::open(&path).await.unwrap();
    assert_eq!(lib.journal_mode().await.unwrap(), "wal");
    assert_eq!(
        lib.owns_release_group(COMMITTED, &[]).await.unwrap(),
        Some(OwnedBy::ReleaseGroup)
    );
}

/// Reading the mode must not change it. beets' default is `delete`, and coda
/// only reports it.
#[tokio::test]
async fn journal_mode_reads_without_changing_the_library() {
    let path = scratch_db("delete");
    let writer = seed(&path, SqliteJournalMode::Delete).await;
    writer.close().await.unwrap();

    let lib = BeetsLibrary::open(&path).await.unwrap();
    assert_eq!(lib.journal_mode().await.unwrap(), "delete");
    drop(lib);

    let mut check = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
        .await
        .unwrap();
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&mut check)
        .await
        .unwrap();
    assert_eq!(mode, "delete");
}
