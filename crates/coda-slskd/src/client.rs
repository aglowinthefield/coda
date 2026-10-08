//! slskd HTTP client (read-only).
//!
//! Only endpoints needed for capture and M3 dry-run: search initiation,
//! search result polling, and directory listing.  No enqueue / cancel / delete.

use anyhow::{Context, Result};
use reqwest::Client;
use serde_json::Value;
use uuid::Uuid;

use crate::types::{DirectoryListing, SlskdSearch};

/// A minimal read-only client for the slskd API.
///
/// No `Debug`: it holds the API key.
#[derive(Clone)]
pub struct SlskdClient {
    client: Client,
    base_url: String,
    api_key: String,
}

impl SlskdClient {
    /// Construct a client.  `base_url` should be e.g. `http://localhost:5030`.
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            client: Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
        }
    }

    /// Start a search.  Returns the search `id` (UUID) slskd assigned.
    ///
    /// The search runs asynchronously in slskd.  Poll [`Self::get_search`]
    /// until `state` contains `"Completed"`.
    pub async fn start_search(
        &self,
        text: &str,
        timeout_secs: u32,
        response_limit: u32,
        min_response_file_count: u32,
    ) -> Result<Uuid> {
        let body = serde_json::json!({
            "searchText": text,
            "searchTimeout": timeout_secs,
            "responseLimit": response_limit,
            "filterResponses": true,
            "minimumResponseFileCount": min_response_file_count,
            "minimumPeerUploadSpeed": 30_000,
            "maximumPeerQueueLength": 500,
            "fileLimit": 10_000,
        });

        let res: Value = self
            .client
            .post(format!("{}/api/v0/searches", self.base_url))
            .header("X-API-Key", &self.api_key)
            .json(&body)
            .send()
            .await
            .context("POST /api/v0/searches")?
            .error_for_status()
            .context("POST /api/v0/searches (status)")?
            .json()
            .await
            .context("POST /api/v0/searches (parse)")?;

        let id_str = res["id"]
            .as_str()
            .context("no 'id' field in search response")?;
        Uuid::parse_str(id_str).context("bad uuid in search response")
    }

    /// Fetch a search result, including all responses collected so far.
    pub async fn get_search(&self, id: Uuid) -> Result<SlskdSearch> {
        self.client
            .get(format!("{}/api/v0/searches/{id}", self.base_url))
            .header("X-API-Key", &self.api_key)
            .send()
            .await
            .context("GET /api/v0/searches/{id}")?
            .error_for_status()
            .context("GET /api/v0/searches/{id} (status)")?
            .json()
            .await
            .context("GET /api/v0/searches/{id} (parse)")
    }

    /// Poll until the search is complete or the deadline elapses.
    ///
    /// Returns the final `SlskdSearch` (which may have 0 responses if the
    /// network returned nothing, e.g. a non-privileged account or NAT issue).
    pub async fn wait_for_search(&self, id: Uuid, poll_ms: u64) -> Result<SlskdSearch> {
        loop {
            let s = self.get_search(id).await?;
            if s.state.contains("Completed") || s.state.contains("Errored") {
                return Ok(s);
            }
            tokio::time::sleep(std::time::Duration::from_millis(poll_ms)).await;
        }
    }

    /// Fetch the directory listing for a specific folder from a peer.
    ///
    /// `directory` is the full Windows-style folder path, e.g.
    /// `@@peer\Music\Artist\Album`.
    ///
    /// Returns `None` when the peer is offline (404).
    pub async fn get_directory(
        &self,
        username: &str,
        directory: &str,
    ) -> Result<Option<Vec<DirectoryListing>>> {
        let body = serde_json::json!({ "directory": directory });

        let resp = self
            .client
            .post(format!(
                "{}/api/v0/users/{}/directory",
                self.base_url,
                urlencoded(username)
            ))
            .header("X-API-Key", &self.api_key)
            .json(&body)
            .send()
            .await
            .context("POST /api/v0/users/{username}/directory")?;

        if resp.status().as_u16() == 404 {
            return Ok(None);
        }

        Ok(Some(
            resp.error_for_status()
                .context("directory (status)")?
                .json()
                .await
                .context("directory (parse)")?,
        ))
    }
}

/// Minimal percent-encoding for the username in the URL path.
///
/// Soulseek usernames consist of ASCII alnum + a few symbols; encoding only
/// `%` and `/` to avoid path confusion is sufficient for this use case.
fn urlencoded(s: &str) -> String {
    s.replace('%', "%25").replace('/', "%2F")
}
