//! slskd HTTP client (read-only).
//!
//! Only endpoints needed for capture and M3 dry-run: search initiation,
//! search result polling, and directory listing.  No enqueue / cancel / delete.
//!
//! Wire types are checked against `crates/coda-slskd/slskd-openapi.json`,
//! slskd 0.26.1's own spec.  To regenerate it without touching the live
//! instance, run a throwaway container of the same image with swagger on and
//! no Soulseek credentials:
//!
//! ```sh
//! docker run -d --rm --name slskd-swagger -p 127.0.0.1:15030:5030 \
//!   -e SLSKD_SWAGGER=true -v "$(mktemp -d)":/app "$(docker inspect slskd --format '{{.Image}}')"
//! curl -s http://127.0.0.1:15030/swagger/v0/swagger.json \
//!   | python3 -m json.tool --indent 2 > crates/coda-slskd/slskd-openapi.json
//! docker rm -f slskd-swagger
//! ```

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::{Client, StatusCode};
use uuid::Uuid;

use crate::types::{
    DirectoryListing, SearchRequest, ServerState, SlskdSearch, SlskdSearchResponse,
};

/// Failure of `POST /api/v0/searches`.  429 is split out because the
/// governor retries it and nothing else.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("slskd rate-limited the search (HTTP 429)")]
    RateLimited,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Retry schedule for a rate-limited search start (plan §Stage 4 Governor).
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    /// Total POSTs, including the first.
    pub attempts: u32,
    pub min_jitter: Duration,
    pub max_jitter: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            attempts: 3,
            min_jitter: Duration::from_millis(50),
            max_jitter: Duration::from_millis(500),
        }
    }
}

impl RetryPolicy {
    fn jitter(&self) -> Duration {
        let span = self.max_jitter.saturating_sub(self.min_jitter).as_nanos() as u64;
        // RandomState is randomly keyed per instance: enough entropy for
        // jitter without pulling in `rand`.
        let r = RandomState::new().build_hasher().finish();
        self.min_jitter + Duration::from_nanos(r % (span + 1))
    }
}

/// A minimal read-only client for the slskd API.
///
/// No `Debug`: it holds the API key.
#[derive(Clone)]
pub struct SlskdClient {
    pub(crate) client: Client,
    pub(crate) base_url: String,
    pub(crate) api_key: String,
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

    /// Whether slskd is connected and logged in, read from the `server` field
    /// of `GET /api/v0/application`.
    ///
    /// Not `GET /api/v0/server`: since slskd 0.26.2 that endpoint returns 403
    /// to an API key without the administrator role, and coda's key is
    /// deliberately not an administrator.
    pub async fn server_state(&self) -> Result<ServerState> {
        #[derive(serde::Deserialize)]
        struct Application {
            server: ServerState,
        }
        let app: Application = self
            .client
            .get(format!("{}/api/v0/application", self.base_url))
            .header("X-API-Key", &self.api_key)
            .send()
            .await
            .context("GET /api/v0/application")?
            .error_for_status()
            .context("GET /api/v0/application (status)")?
            .json()
            .await
            .context("GET /api/v0/application (parse)")?;
        Ok(app.server)
    }

    /// Start a search once.  Returns the search id, which is `req.id`.
    ///
    /// The search runs asynchronously in slskd.  Poll [`Self::get_search`]
    /// until `state` contains `"Completed"`, then fetch
    /// [`Self::get_search_responses`].
    pub async fn start_search(&self, req: &SearchRequest) -> Result<Uuid, SearchError> {
        let resp = self
            .client
            .post(format!("{}/api/v0/searches", self.base_url))
            .header("X-API-Key", &self.api_key)
            .json(req)
            .send()
            .await
            .context("POST /api/v0/searches")?;

        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            return Err(SearchError::RateLimited);
        }

        let search: SlskdSearch = resp
            .error_for_status()
            .context("POST /api/v0/searches (status)")?
            .json()
            .await
            .context("POST /api/v0/searches (parse)")?;
        Ok(search.id)
    }

    /// [`Self::start_search`], retrying only a 429 with jittered sleeps until
    /// `policy.attempts` POSTs have been made.
    pub async fn start_search_with_retry(
        &self,
        req: &SearchRequest,
        policy: RetryPolicy,
    ) -> Result<Uuid, SearchError> {
        let mut attempt = 1;
        loop {
            match self.start_search(req).await {
                Err(SearchError::RateLimited) if attempt < policy.attempts => {
                    tokio::time::sleep(policy.jitter()).await;
                    attempt += 1;
                }
                r => return r,
            }
        }
    }

    /// Fetch a search's state and counts.  `responses` is left empty: slskd
    /// only includes them with `includeResponses=true`, and the plan fetches
    /// them once, after completion, via [`Self::get_search_responses`].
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

    /// Poll until the search is complete.
    ///
    /// Returns the final `SlskdSearch` without responses.
    pub async fn wait_for_search(&self, id: Uuid, poll_ms: u64) -> Result<SlskdSearch> {
        loop {
            let s = self.get_search(id).await?;
            if s.state.contains("Completed") || s.state.contains("Errored") {
                return Ok(s);
            }
            tokio::time::sleep(Duration::from_millis(poll_ms)).await;
        }
    }

    /// `GET /api/v0/searches/{id}/responses`: every response collected so far.
    /// Responses that arrive after this call are lost; the plan accepts that.
    pub async fn get_search_responses(&self, id: Uuid) -> Result<Vec<SlskdSearchResponse>> {
        self.client
            .get(format!("{}/api/v0/searches/{id}/responses", self.base_url))
            .header("X-API-Key", &self.api_key)
            .send()
            .await
            .context("GET /api/v0/searches/{id}/responses")?
            .error_for_status()
            .context("GET /api/v0/searches/{id}/responses (status)")?
            .json()
            .await
            .context("GET /api/v0/searches/{id}/responses (parse)")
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
pub(crate) fn urlencoded(s: &str) -> String {
    s.replace('%', "%25").replace('/', "%2F")
}
