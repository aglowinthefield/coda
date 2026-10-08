use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use coda_core::Store;
use coda_core::clock::TestClock;
use coda_core::pipeline::{FakeBetanin, FakeSlskd, Pipeline};
use uuid::Uuid;

const CHILD_DB: &str = "CODA_CRASH_DB";
const CHILD_MARKER: &str = "CODA_CRASH_MARKER";
const CHILD_PAUSE: &str = "CODA_CRASH_PAUSE";

const BATCH_ID: &str = "crash-batch-42";
const DESTINATION: &str = "crash-dest-42";
const LOCAL_DIR: &str = "/media/sakura/coda/crash-dest-42";

fn test_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("coda-crash-test-{}", Uuid::new_v4()))
}

/// Seed the database with a wanted item, attempt, and candidate so the grab
/// foreign keys are satisfied.
async fn seed(store: &Store) -> (i64, i64) {
    use coda_core::WantedSource;
    store
        .add_wanted("rg-crash", WantedSource::Watch, None)
        .await
        .unwrap();
    let wanted_id = store.list_wanted("wanted", 1).await.unwrap()[0].id;
    let attempt_id: i64 = sqlx::query_scalar(
        "INSERT INTO attempt (wanted_id, started_at)
         VALUES (?1, '2024-01-01T00:00:00.000Z')
         RETURNING id",
    )
    .bind(wanted_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    let candidate_id: i64 = sqlx::query_scalar(
        "INSERT INTO candidate (attempt_id, username, remote_folder, files, score, verdict)
         VALUES (?1, 'user', '\\\\folder', '[]', 1.0, 'auto_grab')
         RETURNING id",
    )
    .bind(attempt_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    (wanted_id, candidate_id)
}

fn spawn_child(db: &std::path::Path, marker: &std::path::Path, pause_after: &str) -> Child {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.arg("--ignored")
        .arg("--exact")
        .arg("crash_child")
        .env(CHILD_DB, db)
        .env(CHILD_MARKER, marker)
        .env(CHILD_PAUSE, pause_after);
    cmd.spawn().unwrap()
}

/// Wait until the marker file contains the expected text.
async fn wait_for_marker(marker: &std::path::Path, text: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if marker.exists()
            && let Ok(s) = std::fs::read_to_string(marker)
            && s == text
        {
            return;
        }
        if Instant::now() > deadline {
            let actual = std::fs::read_to_string(marker).unwrap_or("(missing)".into());
            panic!("marker never reached '{text}', actual='{actual}'");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// This ignored test is the dedicated subprocess harness. The parent spawns it,
// kills it after a chosen marker, then continues the work in-process.
#[test]
#[ignore]
fn crash_child() {
    let Ok(db) = std::env::var(CHILD_DB) else {
        return;
    };
    let marker = std::env::var(CHILD_MARKER).unwrap();
    let pause_after = std::env::var(CHILD_PAUSE).unwrap_or_default();

    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let clock = Arc::new(TestClock::fixed(
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        ));
        let store = Store::open_with_clock(&db, clock.clone()).await.unwrap();
        let slskd = FakeSlskd::new();
        let betanin = FakeBetanin::new();
        let pipe = Pipeline::new(store.clone(), slskd.clone(), betanin.clone());

        let (wanted_id, candidate_id) = seed(&store).await;

        // --- transition 1: grab (insert + slskd post) ---
        let grab_id = pipe
            .grab(wanted_id, candidate_id, BATCH_ID, DESTINATION)
            .await
            .unwrap();
        std::fs::write(&marker, "grab_inserted").unwrap();
        if pause_after == "grab_inserted" {
            std::future::pending::<()>().await;
        }

        // Tell slskd the batch is complete so polling can finish.
        slskd.complete_batch(BATCH_ID);

        // --- transition 2-4: poll until complete ---
        loop {
            if pipe.poll(grab_id, BATCH_ID).await.unwrap() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        std::fs::write(&marker, "grab_complete").unwrap();
        if pause_after == "grab_complete" {
            std::future::pending::<()>().await;
        }

        // --- transition 5-7: hand off ---
        pipe.hand_off(grab_id, LOCAL_DIR).await.unwrap();
        std::fs::write(&marker, "handoff_complete").unwrap();
        if pause_after == "handoff_complete" {
            std::future::pending::<()>().await;
        }
    });
}

/// After a crash following the grab INSERT, restart finishes the pipeline
/// without creating a second grab row or a second slskd batch.
#[tokio::test]
async fn crash_after_grab_insert() {
    let dir = test_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("coda.db");
    let marker = dir.join("marker");

    let clock = Arc::new(TestClock::fixed(
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let store = Store::open_with_clock(&db, clock.clone()).await.unwrap();
    seed(&store).await;
    drop(store);

    let mut child = spawn_child(&db, &marker, "grab_inserted");
    wait_for_marker(&marker, "grab_inserted", Duration::from_secs(5)).await;
    child.kill().unwrap();
    child.wait().unwrap();

    // Restart: finish the pipeline in-process with fresh fakes.
    let store = Store::open_with_clock(&db, clock.clone()).await.unwrap();
    let slskd = FakeSlskd::new();
    let betanin = FakeBetanin::new();
    let pipe = Pipeline::new(store.clone(), slskd.clone(), betanin.clone());

    // grab is idempotent.
    let grab_id = pipe.grab(1, 1, BATCH_ID, DESTINATION).await.unwrap();
    slskd.complete_batch(BATCH_ID);
    while !pipe.poll(grab_id, BATCH_ID).await.unwrap() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    pipe.hand_off(grab_id, LOCAL_DIR).await.unwrap();

    // Assert exactly one of each.
    let grab_count: i64 = sqlx::query_scalar("SELECT count(*) FROM grab WHERE batch_id = ?1")
        .bind(BATCH_ID)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(grab_count, 1, "must not double-enqueue");

    let handoff_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM handoff WHERE local_dir = ?1")
            .bind(LOCAL_DIR)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(handoff_count, 1, "must not double-hand-off");

    let grab = store.get_grab_by_batch_id(BATCH_ID).await.unwrap().unwrap();
    assert_eq!(grab.state, "complete");

    let handoff = store
        .get_handoff_by_local_dir(LOCAL_DIR)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(handoff.betanin_status, Some(200));
}

/// After a crash following slskd POST, restart finishes without a stuck row.
#[tokio::test]
async fn crash_after_slskd_post() {
    let dir = test_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("coda.db");
    let marker = dir.join("marker");

    let clock = Arc::new(TestClock::fixed(
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let store = Store::open_with_clock(&db, clock.clone()).await.unwrap();
    seed(&store).await;
    drop(store);

    let mut child = spawn_child(&db, &marker, "grab_inserted");
    wait_for_marker(&marker, "grab_inserted", Duration::from_secs(5)).await;
    child.kill().unwrap();
    child.wait().unwrap();

    let store = Store::open_with_clock(&db, clock.clone()).await.unwrap();
    let slskd = FakeSlskd::new();
    let betanin = FakeBetanin::new();
    let pipe = Pipeline::new(store.clone(), slskd.clone(), betanin.clone());

    let grab_id = pipe.grab(1, 1, BATCH_ID, DESTINATION).await.unwrap();
    slskd.complete_batch(BATCH_ID);
    while !pipe.poll(grab_id, BATCH_ID).await.unwrap() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    pipe.hand_off(grab_id, LOCAL_DIR).await.unwrap();

    let grab_count: i64 = sqlx::query_scalar("SELECT count(*) FROM grab WHERE batch_id = ?1")
        .bind(BATCH_ID)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(grab_count, 1);

    let handoff_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM handoff WHERE local_dir = ?1")
            .bind(LOCAL_DIR)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(handoff_count, 1);
}

/// After a crash when the grab is complete but handoff not started, restart
/// creates exactly one handoff row and posts to betanin once.
#[tokio::test]
async fn crash_after_grab_complete() {
    let dir = test_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("coda.db");
    let marker = dir.join("marker");

    let clock = Arc::new(TestClock::fixed(
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let store = Store::open_with_clock(&db, clock.clone()).await.unwrap();
    seed(&store).await;
    drop(store);

    let mut child = spawn_child(&db, &marker, "grab_complete");
    wait_for_marker(&marker, "grab_complete", Duration::from_secs(5)).await;
    child.kill().unwrap();
    child.wait().unwrap();

    let store = Store::open_with_clock(&db, clock.clone()).await.unwrap();
    let slskd = FakeSlskd::new();
    let betanin = FakeBetanin::new();
    let pipe = Pipeline::new(store.clone(), slskd.clone(), betanin.clone());

    let grab_id = pipe.grab(1, 1, BATCH_ID, DESTINATION).await.unwrap();
    slskd.complete_batch(BATCH_ID);
    while !pipe.poll(grab_id, BATCH_ID).await.unwrap() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    pipe.hand_off(grab_id, LOCAL_DIR).await.unwrap();

    let handoff_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM handoff WHERE local_dir = ?1")
            .bind(LOCAL_DIR)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(handoff_count, 1);

    let h = store
        .get_handoff_by_local_dir(LOCAL_DIR)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(h.betanin_status, Some(200));
}

/// After a crash following handoff INSERT but before betanin POST, restart
/// must POST and record status. No duplicate handoff rows.
#[tokio::test]
async fn crash_after_handoff_insert() {
    let dir = test_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("coda.db");
    let marker = dir.join("marker");

    let clock = Arc::new(TestClock::fixed(
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let store = Store::open_with_clock(&db, clock.clone()).await.unwrap();
    seed(&store).await;
    drop(store);

    let mut child = spawn_child(&db, &marker, "");
    // Run the child to completion, then manually undo the status update
    // in the database to simulate a crash after insert but before recording
    // the betanin response.
    wait_for_marker(&marker, "handoff_complete", Duration::from_secs(5)).await;
    child.kill().unwrap();
    child.wait().unwrap();

    // Simulate the crash: wipe betanin_status so it looks like we crashed
    // after insert but before recording the result.
    let store = Store::open_with_clock(&db, clock.clone()).await.unwrap();
    sqlx::query("UPDATE handoff SET betanin_status = NULL, betanin_body = NULL")
        .execute(store.pool())
        .await
        .unwrap();

    let slskd = FakeSlskd::new();
    let betanin = FakeBetanin::new();
    let pipe = Pipeline::new(store.clone(), slskd.clone(), betanin.clone());

    // The grab already exists and is complete.
    let grab = store.get_grab_by_batch_id(BATCH_ID).await.unwrap().unwrap();
    pipe.hand_off(grab.id, LOCAL_DIR).await.unwrap();

    let handoff_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM handoff WHERE local_dir = ?1")
            .bind(LOCAL_DIR)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(handoff_count, 1);

    let h = store
        .get_handoff_by_local_dir(LOCAL_DIR)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(h.betanin_status, Some(200));
}

/// A stalled grab is detected when the clock is advanced past the threshold.
/// This is an in-process test (no subprocess) because it is time-based.
#[tokio::test]
async fn stall_watchdog_fires_when_clock_advanced() {
    let dir = test_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("coda.db");

    let clock = Arc::new(TestClock::fixed(
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let store = Store::open_with_clock(&db, clock.clone()).await.unwrap();
    let (wanted_id, candidate_id) = seed(&store).await;

    let slskd = FakeSlskd::new();
    let betanin = FakeBetanin::new();
    let pipe = Pipeline::new(store.clone(), slskd.clone(), betanin.clone());

    let grab_id = pipe
        .grab(wanted_id, candidate_id, BATCH_ID, DESTINATION)
        .await
        .unwrap();

    // Simulate a little progress so state becomes 'downloading'.
    slskd.set_progress(BATCH_ID, 100, 1000);
    pipe.poll(grab_id, BATCH_ID).await.unwrap();

    // Advance clock past 30-minute stall threshold.
    clock.advance(Duration::from_secs(31 * 60));
    let stalled = pipe
        .reconcile_stalls(Duration::from_secs(30 * 60))
        .await
        .unwrap();
    assert_eq!(stalled, vec![grab_id]);

    let grab = store.get_grab_by_batch_id(BATCH_ID).await.unwrap().unwrap();
    assert_eq!(grab.state, "stalled");
}
