use std::process::{Child, Command};
use std::time::{Duration, Instant};

use coda_core::Store;
use coda_core::job::{JobQueue, JobRunner, JobRunnerConfig};
use sqlx::Row;
use tokio::sync::watch;
use uuid::Uuid;

const CHILD_DB: &str = "CODA_JOB_CRASH_DB";
const CHILD_MARKER: &str = "CODA_JOB_CRASH_MARKER";
const CHILD_PAUSE: &str = "CODA_JOB_CRASH_PAUSE";

fn test_config() -> JobRunnerConfig {
    JobRunnerConfig {
        poll_interval: Duration::from_millis(25),
        lease_duration: Duration::from_millis(300),
        retry_base: Duration::from_millis(25),
        retry_max: Duration::from_millis(100),
        max_attempts: 3,
        healthcheck_url: None,
    }
}

// This ignored test is a dedicated subprocess harness. The parent selects it
// explicitly, kills the first process after its application write, then starts
// a fresh process against the same SQLite file.
#[test]
#[ignore]
fn crash_child() {
    let Ok(db) = std::env::var(CHILD_DB) else {
        return;
    };
    let marker = std::env::var(CHILD_MARKER).unwrap();
    let pause = std::env::var_os(CHILD_PAUSE).is_some();
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(async move {
            let queue = JobQueue::new(Store::open(db).await.unwrap());
            let pool = queue.store().pool().clone();
            let (stop_tx, stop_rx) = watch::channel(false);
            let runner = JobRunner::new(
                queue,
                move |_job| {
                    let pool = pool.clone();
                    let marker = marker.clone();
                    let stop_tx = stop_tx.clone();
                    async move {
                        // This is the application-level idempotency boundary: replay
                        // observes the same unique key and does not create a second row.
                        sqlx::query(
                            "INSERT INTO crash_side_effect (application_key, value)
                         VALUES ('only-application', 'committed')
                         ON CONFLICT (application_key) DO NOTHING",
                        )
                        .execute(&pool)
                        .await?;
                        std::fs::write(marker, b"handler began")?;
                        if pause {
                            std::future::pending::<()>().await;
                        }
                        let delayed_stop = stop_tx.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            let _ = delayed_stop.send(true);
                        });
                        Ok(())
                    }
                },
                test_config(),
            );
            runner.run(stop_rx).await;
        });
}

fn spawn_child(db: &std::path::Path, marker: &std::path::Path, pause: bool) -> Child {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .arg("--ignored")
        .arg("--exact")
        .arg("crash_child")
        .arg("--nocapture")
        .env(CHILD_DB, db)
        .env(CHILD_MARKER, marker);
    if pause {
        command.env(CHILD_PAUSE, "1");
    }
    command.spawn().unwrap()
}

#[tokio::test]
async fn killed_job_is_replayed_without_duplicate_application_record() {
    let dir = std::env::temp_dir().join(format!("coda-crash-test-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("coda.db");
    let marker = dir.join("began");

    let queue = JobQueue::new(Store::open(&db).await.unwrap());
    sqlx::query(
        "CREATE TABLE crash_side_effect (
             application_key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         )",
    )
    .execute(queue.store().pool())
    .await
    .unwrap();
    let job_id = queue.enqueue("crash-proof", "{}").await.unwrap();
    drop(queue);

    let mut first = spawn_child(&db, &marker, true);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(marker.exists(), "first process never began the handler");
    first.kill().unwrap();
    first.wait().unwrap();

    // Let the dead process's lease expire, then restart with the same database.
    tokio::time::sleep(Duration::from_millis(400)).await;
    std::fs::remove_file(&marker).unwrap();
    let mut second = spawn_child(&db, &marker, false);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = second.try_wait().unwrap() {
            assert!(status.success(), "restart harness failed: {status}");
            break;
        }
        if Instant::now() >= deadline {
            let _ = second.kill();
            panic!("restart harness did not finish the reclaimed job");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let store = Store::open(&db).await.unwrap();
    let job = sqlx::query("SELECT status, attempts FROM job WHERE id = ?1")
        .bind(job_id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(job.get::<String, _>("status"), "done");
    assert_eq!(job.get::<i64, _>("attempts"), 2);

    let side_effects: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM crash_side_effect
          WHERE application_key = 'only-application' AND value = 'committed'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(side_effects, 1);
}
