//! Downloads: batch enqueue, transfer listing, cancel, and the event log.
//!
//! Reads (`get_downloads`, `get_batch`, `get_events`) live on `SlskdClient`.
//! Writes (`enqueue_batch`, `cancel_download`) live on `SlskdWriter`, which only
//! `WriteGate::try_acquire` hands out, so the kill switch covers every one.
//!
//! Shapes follow `slskd-openapi.json` (slskd 0.26.1); the event log shape is
//! from a live capture (`tests/fixtures/transfers/events_live.json`), because
//! the spec types `data` as an opaque string.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::client::{SlskdClient, urlencoded};
use crate::gate::SlskdWriter;

/// How long `enqueue_batch` waits for slskd's answer.  slskd answers only
/// after it has tried the peer: on 2026-10-26 it took 10 s to give up on an
/// unreachable peer (HTTP 500).  coda only resubmits a `pending` grab once
/// it is older than this plus a margin, so the cap must exist and be known.
pub const ENQUEUE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// One file transfer, as `GET /transfers/downloads` and batches report it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transfer {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub batch_id: Option<String>,
    pub filename: String,
    #[serde(default)]
    pub size: i64,
    /// Flags rendered as text, e.g. `"Queued, Remotely"`, `"InProgress"`,
    /// `"Completed, Succeeded"`, `"Completed, Errored"`.
    pub state: String,
    #[serde(default)]
    pub bytes_transferred: i64,
    #[serde(default)]
    pub place_in_queue: Option<i64>,
    #[serde(default)]
    pub exception: Option<String>,
}

impl Transfer {
    /// slskd sets `Completed` on every end state: succeeded, cancelled,
    /// timed out, errored, rejected, aborted.
    pub fn is_terminal(&self) -> bool {
        self.state.contains("Completed")
    }

    pub fn succeeded(&self) -> bool {
        self.state.contains("Completed") && self.state.contains("Succeeded")
    }

    /// Waiting on the peer: `Requested` or `Queued`, not yet sending bytes.
    pub fn is_queued(&self) -> bool {
        !self.is_terminal() && (self.state.contains("Queued") || self.state.contains("Requested"))
    }
}

/// A batch: every transfer one enqueue created.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Batch {
    pub id: String,
    #[serde(default)]
    pub username: String,
    /// RFC 3339 with 7 fraction digits (`2026-10-26T17:04:59.8739264Z`).
    /// slskd stores the batch before it contacts the peer, so an empty
    /// batch is either an enqueue still in flight or one that failed; the
    /// age tells which.
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub transfers: Vec<Transfer>,
}

/// `GET /transfers/downloads` groups by peer, then by remote directory.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserTransfers {
    pub username: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub directories: Vec<TransferDirectory>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferDirectory {
    #[serde(default)]
    pub directory: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub files: Vec<Transfer>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnqueueBatchRequest {
    /// Our minted id: slskd answers a duplicate with 409, which makes the
    /// enqueue idempotent across a crash.
    pub id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_id: Option<Uuid>,
    pub username: String,
    pub files: Vec<EnqueueFile>,
    pub options: EnqueueOptions,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnqueueFile {
    pub filename: String,
    pub size: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnqueueOptions {
    pub destination: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct EnqueueFailure {
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Deserialize)]
struct EnqueueBatchResponse {
    #[serde(default)]
    batch: Option<Batch>,
    #[serde(default, deserialize_with = "null_as_empty")]
    failures: Vec<EnqueueFailure>,
}

/// What `POST /transfers/downloads/batches` said.
#[derive(Debug, Clone, PartialEq)]
pub enum EnqueueOutcome {
    /// 201: every file enqueued.
    Enqueued(Batch),
    /// 207: some files enqueued, some failed.
    Partial {
        batch: Option<Batch>,
        failures: Vec<EnqueueFailure>,
    },
    /// 200: nothing enqueued.
    AllFailed(Vec<EnqueueFailure>),
    /// 409: a batch with this id already exists.  Reconcile, never retry.
    Conflict,
    /// Any other status, with slskd's body.
    Rejected { status: u16, body: String },
}

/// One entry of `GET /events`.  `data` is itself a JSON document in a string.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventRecord {
    pub timestamp: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub data: String,
    pub id: String,
}

pub const DOWNLOAD_DIRECTORY_COMPLETE: &str = "DownloadDirectoryComplete";

/// `data` of a `DownloadDirectoryComplete` event.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryComplete {
    /// Absolute, inside slskd's container.  Correct bytes: use verbatim.
    pub local_directory_name: String,
    pub remote_directory_name: String,
    pub username: String,
}

impl EventRecord {
    /// The second parse: `Ok(None)` for any other event type.
    pub fn directory_complete(&self) -> Result<Option<DirectoryComplete>> {
        if self.kind != DOWNLOAD_DIRECTORY_COMPLETE {
            return Ok(None);
        }
        serde_json::from_str(&self.data)
            .map(Some)
            .with_context(|| format!("event {} data", self.id))
    }
}

fn null_as_empty<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

impl SlskdClient {
    /// Every download slskd still lists, grouped by peer and directory.
    pub async fn get_downloads(&self) -> Result<Vec<UserTransfers>> {
        self.client
            .get(format!("{}/api/v0/transfers/downloads", self.base_url))
            .header("X-API-Key", &self.api_key)
            .send()
            .await
            .context("GET /api/v0/transfers/downloads")?
            .error_for_status()
            .context("transfers/downloads (status)")?
            .json()
            .await
            .context("transfers/downloads (parse)")
    }

    /// One batch with its transfers, `None` when slskd does not know it.
    pub async fn get_batch(&self, id: &str) -> Result<Option<Batch>> {
        let resp = self
            .client
            .get(format!(
                "{}/api/v0/transfers/downloads/batches/{}",
                self.base_url,
                urlencoded(id)
            ))
            .header("X-API-Key", &self.api_key)
            .send()
            .await
            .context("GET /api/v0/transfers/downloads/batches/{id}")?;
        if resp.status().as_u16() == 404 {
            return Ok(None);
        }
        Ok(Some(
            resp.error_for_status()
                .context("batch (status)")?
                .json()
                .await
                .context("batch (parse)")?,
        ))
    }

    /// A page of the persisted event log, newest first.
    pub async fn get_events(&self, offset: u32, limit: u32) -> Result<Vec<EventRecord>> {
        self.client
            .get(format!("{}/api/v0/events", self.base_url))
            .query(&[("offset", offset), ("limit", limit)])
            .header("X-API-Key", &self.api_key)
            .send()
            .await
            .context("GET /api/v0/events")?
            .error_for_status()
            .context("events (status)")?
            .json()
            .await
            .context("events (parse)")
    }
}

impl SlskdWriter {
    /// `POST /api/v0/transfers/downloads/batches`.  A transport error is an
    /// `Err`: the request may or may not have landed, so the caller keeps the
    /// grab pending and reconciles by batch id.
    pub async fn enqueue_batch(&self, req: &EnqueueBatchRequest) -> Result<EnqueueOutcome> {
        let c = self.client();
        let resp = c
            .client
            .post(format!("{}/api/v0/transfers/downloads/batches", c.base_url))
            .header("X-API-Key", &c.api_key)
            .json(req)
            .timeout(ENQUEUE_TIMEOUT)
            .send()
            .await
            .context("POST /api/v0/transfers/downloads/batches")?;
        let status = resp.status().as_u16();
        let text = resp.text().await.context("batch enqueue (body)")?;
        let parse = |t: &str| -> Result<EnqueueBatchResponse> {
            serde_json::from_str(t).context("batch enqueue (parse)")
        };
        Ok(match status {
            201 => {
                let r = parse(&text)?;
                EnqueueOutcome::Enqueued(r.batch.context("201 without a batch")?)
            }
            207 => {
                let r = parse(&text)?;
                EnqueueOutcome::Partial {
                    batch: r.batch,
                    failures: r.failures,
                }
            }
            200 => EnqueueOutcome::AllFailed(parse(&text)?.failures),
            409 => EnqueueOutcome::Conflict,
            _ => EnqueueOutcome::Rejected { status, body: text },
        })
    }

    /// Cancel one download, leaving it listed as cancelled.  `Ok(false)`
    /// when slskd no longer has it.
    pub async fn cancel_download(&self, username: &str, id: &str) -> Result<bool> {
        self.delete_download(username, id, false).await
    }

    /// Take a finished download off slskd's downloads list.  The files stay
    /// on disk.  slskd 0.26 only removes a transfer whose state is already
    /// `Completed` (cancelled counts); for one still running it cancels and
    /// answers 204 without removing, and the cancel lands asynchronously, so
    /// callers remove on a later pass, after the list shows it finished.
    pub async fn remove_download(&self, username: &str, id: &str) -> Result<bool> {
        self.delete_download(username, id, true).await
    }

    async fn delete_download(&self, username: &str, id: &str, remove: bool) -> Result<bool> {
        let c = self.client();
        let resp = c
            .client
            .delete(format!(
                "{}/api/v0/transfers/downloads/{}/{}",
                c.base_url,
                urlencoded(username),
                urlencoded(id)
            ))
            .query(&[("remove", if remove { "true" } else { "false" })])
            .header("X-API-Key", &c.api_key)
            .send()
            .await
            .context("DELETE /api/v0/transfers/downloads/{username}/{id}")?;
        if resp.status().as_u16() == 404 {
            return Ok(false);
        }
        resp.error_for_status()
            .context("cancel download (status)")?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_states() {
        let t = |s: &str| Transfer {
            id: "x".into(),
            username: "u".into(),
            batch_id: None,
            filename: "f".into(),
            size: 1,
            state: s.into(),
            bytes_transferred: 0,
            place_in_queue: None,
            exception: None,
        };
        assert!(t("Completed, Succeeded").succeeded());
        assert!(t("Completed, Errored").is_terminal());
        assert!(!t("Completed, Errored").succeeded());
        assert!(t("Queued, Remotely").is_queued());
        assert!(t("Requested").is_queued());
        assert!(!t("InProgress").is_queued());
        assert!(!t("InProgress").is_terminal());
    }
}
