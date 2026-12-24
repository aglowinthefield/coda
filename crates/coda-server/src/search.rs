//! The search pipeline for one wanted item (plan §Stage 4, M3 dry run).
//!
//! Ownership first, then the MB subject, then the search ladder through the
//! governor, escalating only while a query yields no candidate folders.  The
//! folders are grouped, scored, the best five re-listed from the peer and
//! rescored, and every one of them is stored with its verdict and reasons.
//! Nothing is enqueued: slskd calls here are searches, responses and folder
//! listings only.
//!
//! Every failure after the attempt row exists ends as an attempt with outcome
//! `error` and a reason, and the job itself succeeds: retrying would spend
//! search budget on a fault (pause, missing MB data, slskd down) that a retry
//! does not fix.  The user re-runs it, or the background sweep does.

use std::time::Duration;

use anyhow::Context;
use coda_beets::OwnedBy;
use coda_core::governor::{GovernorError, SearchGovernor, SearchPriority};
use coda_core::job::{Job, JobEvent, JobEventKind};
use coda_core::{AttemptResult, NewCandidate, Store, WantedState};
use coda_mb::MatchSubject;
use coda_slskd::grouper::{CandidateFolder, group_candidates, listing_folders, merge_listing};
use coda_slskd::score::{
    MatchTarget, Reason, ScoreCard, ScoreConfig, TargetRelease, Verdict, score_candidate,
};
use coda_slskd::{RetryPolicy, SearchRequest, SlskdClient};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::grab::Grabber;
use crate::hydrator::MbHydrator;

pub(crate) const JOB_KIND: &str = "search";
const ACTOR: &str = "search";
/// Plan §Stage 4: enumerate the top ~5 candidates.
const ENUMERATE_TOP: usize = 5;
/// Listings per search, counting the re-ranks that bring unlisted folders
/// into the top `ENUMERATE_TOP`.
const ENUMERATE_BUDGET: usize = 3 * ENUMERATE_TOP;
/// `wait_for_search` polls until slskd says Completed and has no deadline of
/// its own.  slskd's own search timeout is 20 s, so a minute means slskd is
/// stuck; what arrived by then is still scored.
const SEARCH_DEADLINE: Duration = Duration::from_secs(60);
const POLL_MS: u64 = 1_000;
/// A folder listing is a peer message; an unresponsive peer must not hold up
/// the other four.
const LISTING_DEADLINE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Priority {
    Interactive,
    Background,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SearchJob {
    pub wanted_id: i64,
    pub priority: Priority,
}

/// What the pipeline asks of MB and beets: the seam the tests stub.
pub(crate) trait Catalog {
    /// Decision-time ownership.  Never cached (plan §Stage 3, check point 2).
    async fn owned(&self, rg: Uuid) -> anyhow::Result<Option<OwnedBy>>;
    async fn match_subject(&self, rg: Uuid) -> anyhow::Result<Option<MatchSubject>>;
}

impl Catalog for MbHydrator {
    async fn owned(&self, rg: Uuid) -> anyhow::Result<Option<OwnedBy>> {
        Ok(self.ownership().at_decision_one(rg).await?)
    }

    async fn match_subject(&self, rg: Uuid) -> anyhow::Result<Option<MatchSubject>> {
        Ok(MbHydrator::match_subject(self, rg).await?)
    }
}

#[derive(Clone)]
pub(crate) struct Searcher<C> {
    pub store: Store,
    pub governor: SearchGovernor,
    pub slskd: SlskdClient,
    pub catalog: C,
    pub events: broadcast::Sender<JobEvent>,
    /// Auto-grab after a search; None leaves every grab to a person.
    pub grabber: Option<Grabber<C>>,
}

/// Why a search stopped short.  Each becomes an attempt with outcome `error`.
enum Failure {
    Paused,
    /// The item left `searching` under the job, e.g. the user unmonitored it.
    Moved(String),
    NoSubject,
    Other(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for Failure {
    fn from(e: E) -> Self {
        Self::Other(e.into())
    }
}

/// What the ladder gathered, kept as it goes so a failure part-way still
/// records the queries and search ids that were spent.
#[derive(Default)]
struct Gathered {
    queries: Vec<String>,
    search_ids: Vec<String>,
    responses: usize,
    files: usize,
    scored: Vec<(CandidateFolder, ScoreCard)>,
}

/// The scorer's view of an MB subject.  Release order is MB's, which the
/// scorer uses to break ties.
pub(crate) fn match_target(s: &MatchSubject) -> MatchTarget {
    MatchTarget {
        artist: s.artist_credit.clone(),
        title: s.title.clone(),
        releases: s
            .releases
            .iter()
            .map(|r| TargetRelease {
                release_mbid: r.release_mbid.to_string(),
                title: r.title.clone(),
                formats: r.formats.clone(),
                media: r.media.clone(),
            })
            .collect(),
    }
}

impl<C: Catalog> Searcher<C> {
    pub(crate) async fn handle(&self, job: Job) -> anyhow::Result<()> {
        let p: SearchJob = serde_json::from_str(&job.payload).context("search job payload")?;
        self.run(job.id, p.wanted_id, p.priority).await
    }

    async fn run(&self, job_id: i64, wanted_id: i64, priority: Priority) -> anyhow::Result<()> {
        let Some(item) = self.store.get_wanted(wanted_id).await? else {
            tracing::warn!(
                wanted_id,
                "search job for a wanted item that no longer exists"
            );
            return Ok(());
        };
        // `searching` here means an earlier run died mid-search; candidates
        // and unavailable are re-searches.  The state machine reaches
        // `searching` and `owned` only from `wanted`, so go through it.
        // Every write below is a compare-and-set against the state this job
        // read: a user's pause can land at any point, and a plain write
        // would undo it (paused -> wanted is a legal edge).
        let Some(from) = WantedState::parse(&item.state) else {
            anyhow::bail!("wanted.state {:?} is not a known state", item.state);
        };
        match from {
            WantedState::Wanted => {}
            WantedState::Searching | WantedState::Candidates | WantedState::Unavailable => {
                if !self
                    .set_state(wanted_id, from, WantedState::Wanted, "search requested")
                    .await?
                {
                    return self.moved_on(wanted_id).await;
                }
            }
            other => {
                tracing::info!(
                    wanted_id,
                    state = other.as_str(),
                    "not searching an item in this state"
                );
                return Ok(());
            }
        }
        let rg: Uuid = item.rg_mbid.parse().context("wanted.rg_mbid")?;
        if let Some(by) = self.catalog.owned(rg).await? {
            let reason = format!("owned in beets ({by:?}) at search time");
            if !self
                .set_state(wanted_id, WantedState::Wanted, WantedState::Owned, &reason)
                .await?
            {
                return self.moved_on(wanted_id).await;
            }
            return Ok(());
        }

        if !self
            .set_state(
                wanted_id,
                WantedState::Wanted,
                WantedState::Searching,
                &format!("{priority:?} search started").to_lowercase(),
            )
            .await?
        {
            return self.moved_on(wanted_id).await;
        }
        self.store.mark_searched(wanted_id).await?;
        let attempt_id = self
            .store
            .add_attempt(wanted_id, &self.store.now_iso())
            .await?;
        self.emit(job_id, serde_json::json!({"step": "started", "wanted_id": wanted_id, "attempt_id": attempt_id}));

        let mut got = Gathered::default();
        let result = self
            .gather(job_id, wanted_id, rg, priority.into(), &mut got)
            .await;
        let acceptable = got
            .scored
            .iter()
            .filter(|(_, card)| card.verdict != Verdict::Rejected)
            .count();
        let (outcome, mut reason, state) = match result {
            Ok(()) if got.scored.is_empty() => (
                "no_results",
                format!("no candidate folders from {} queries", got.queries.len()),
                Some(WantedState::Unavailable),
            ),
            // Nothing grabbable now: unavailable, like no results.  The
            // rejected folders stay on the attempt for a person to judge.
            Ok(()) if acceptable == 0 => (
                "all_rejected",
                format!("all {} candidate folders rejected", got.scored.len()),
                Some(WantedState::Unavailable),
            ),
            Ok(()) => (
                "candidates",
                format!(
                    "{acceptable} of {} candidate folders acceptable, best score {:.2}",
                    got.scored.len(),
                    got.scored[0].1.score
                ),
                Some(WantedState::Candidates),
            ),
            Err(f) => {
                // The state is the user's once it has left `searching`.
                let (reason, state) = match f {
                    Failure::Paused => (
                        "acquisition is paused".to_string(),
                        Some(WantedState::Wanted),
                    ),
                    Failure::NoSubject => (
                        "release group has no data in the MusicBrainz replica".to_string(),
                        Some(WantedState::Wanted),
                    ),
                    Failure::Moved(now) => (
                        format!(
                            "item became {now} during the search; stopped before the next query"
                        ),
                        None,
                    ),
                    Failure::Other(e) => (format!("{e:#}"), Some(WantedState::Wanted)),
                };
                tracing::warn!(wanted_id, attempt_id, %reason, "search stopped");
                ("error", reason, state)
            }
        };

        // Settle the state before the attempt so the attempt's reason can
        // say when a pause won the race against the finished search.
        if let Some(to) = state
            && !self
                .set_state(wanted_id, WantedState::Searching, to, &reason)
                .await?
        {
            let now = self.current_state(wanted_id).await?;
            tracing::info!(wanted_id, attempt_id, state = %now, "state moved during the search; left as is");
            reason = format!("{reason}; item became {now} during the search, so it was left {now}");
        }

        let candidates: Vec<NewCandidate> = got.scored.iter().map(to_new_candidate).collect();
        let attempt = AttemptResult {
            outcome: outcome.into(),
            reason: Some(reason.clone()),
            queries: got.queries,
            slskd_search_ids: got.search_ids,
            response_count: got.responses as i64,
            file_count: got.files as i64,
        };
        self.store
            .finish_attempt(attempt_id, &self.store.now_iso(), &attempt, &candidates)
            .await?;
        self.emit(
            job_id,
            serde_json::json!({
                "step": "done", "wanted_id": wanted_id, "attempt_id": attempt_id,
                "outcome": outcome, "candidates": candidates.len(),
            }),
        );
        if outcome == "candidates"
            && let Some(g) = &self.grabber
        {
            match g.auto_grab(wanted_id).await {
                Ok(Some(out)) => tracing::info!(wanted_id, ?out, "auto-grab"),
                Ok(None) => {}
                // The search itself succeeded; the grab is retried by hand.
                Err(e) => tracing::warn!(wanted_id, "auto-grab: {e:#}"),
            }
        }
        Ok(())
    }

    async fn gather(
        &self,
        job_id: i64,
        wanted_id: i64,
        rg: Uuid,
        priority: SearchPriority,
        got: &mut Gathered,
    ) -> Result<(), Failure> {
        let subject = self
            .catalog
            .match_subject(rg)
            .await?
            .ok_or(Failure::NoSubject)?;
        let target = match_target(&subject);
        let min_files = coda_mb::min_track_count(&subject).unwrap_or(1);
        let mut folders = Vec::new();
        for query in coda_mb::search_ladder(&subject) {
            // A user can unmonitor mid-ladder; don't spend searches on it.
            let now = self.current_state(wanted_id).await?;
            if now != WantedState::Searching.as_str() {
                return Err(Failure::Moved(now));
            }
            match self.governor.acquire(priority).await {
                Ok(_permit) => {}
                Err(GovernorError::Paused) => return Err(Failure::Paused),
                Err(e) => return Err(e.into()),
            }
            let mut req = SearchRequest::new(query.clone());
            req.minimum_response_file_count = min_files;
            let id = self
                .slskd
                .start_search_with_retry(&req, RetryPolicy::default())
                .await?;
            got.queries.push(query.clone());
            got.search_ids.push(id.to_string());
            self.emit(
                job_id,
                serde_json::json!({"step": "query", "query": query, "search_id": id}),
            );
            if tokio::time::timeout(SEARCH_DEADLINE, self.slskd.wait_for_search(id, POLL_MS))
                .await
                .is_err()
            {
                tracing::warn!(%id, "search not complete after {SEARCH_DEADLINE:?}; scoring what arrived");
            }
            let responses = self.slskd.get_search_responses(id).await?;
            got.responses += responses.len();
            got.files += responses.iter().map(|r| r.files.len()).sum::<usize>();
            folders = group_candidates(&responses);
            // Plan §Stage 4: escalate only on an empty result.
            if !folders.is_empty() {
                break;
            }
        }

        // The floor is a setting, unreachable by default (manual grabs only).
        let cfg = ScoreConfig {
            auto_grab_floor: self.store.auto_grab_floor().await?,
            ..ScoreConfig::default()
        };
        let mut scored: Vec<_> = folders
            .into_iter()
            .map(|c| {
                let card = score_candidate(&c, &target, &cfg);
                (c, card)
            })
            .collect();
        // Listing a folder rescores it, usually downwards (the search showed
        // only matching files), so a single pass over the first top 5 can
        // leave an unlisted folder on top. The M3 golden run did exactly
        // that: a one-file search hit inside a 13-track remix album ranked
        // first, never listed. Re-rank after each listing until the top 5
        // are all listed, within a budget.
        let mut budget = ENUMERATE_BUDGET;
        loop {
            rank(&mut scored);
            let next = scored
                .iter()
                .filter(|(_, card)| card.verdict != Verdict::Rejected)
                .take(ENUMERATE_TOP)
                .position(|(_, card)| !card.reasons.iter().any(is_listing_reason));
            let Some(skip) = next else { break };
            if budget == 0 {
                break;
            }
            budget -= 1;
            let (c, card) = scored
                .iter_mut()
                .filter(|(_, card)| card.verdict != Verdict::Rejected)
                .nth(skip)
                .expect("position came from the same filter");
            self.enumerate(c, card, &target, &cfg).await;
        }
        got.scored = scored;
        Ok(())
    }

    /// Replace a candidate's files with its full folder listing and rescore.
    /// The calls run one at a time, outside the governor: a listing is a
    /// peer message, not a server search.  A failed listing keeps the
    /// search-result files and says so in the reasons.
    async fn enumerate(
        &self,
        c: &mut CandidateFolder,
        card: &mut ScoreCard,
        target: &MatchTarget,
        cfg: &ScoreConfig,
    ) {
        let folders = listing_folders(c);
        let mut listings = Vec::new();
        let mut failure = None;
        for folder in &folders {
            let listed = tokio::time::timeout(
                LISTING_DEADLINE,
                self.slskd.get_directory(&c.username, folder),
            )
            .await;
            match listed {
                Ok(Ok(Some(dirs))) => listings.extend(dirs),
                Ok(Ok(None)) => failure = Some(format!("peer offline listing {folder}")),
                Ok(Err(e)) => failure = Some(format!("listing {folder}: {e:#}")),
                Err(_) => {
                    failure = Some(format!(
                        "listing {folder}: no reply in {LISTING_DEADLINE:?}"
                    ))
                }
            }
            if failure.is_some() {
                break;
            }
        }
        let reason = match failure {
            Some(detail) => Reason {
                code: "directory_unavailable".into(),
                detail: format!("{detail}; scored on the search-result files"),
                delta: 0.0,
            },
            None => {
                let before = c.files.len();
                c.files = merge_listing(c, &listings);
                *card = score_candidate(c, target, cfg);
                Reason {
                    code: "directory_enumerated".into(),
                    detail: format!(
                        "{before} audio files in search results, {} after listing {} folder(s)",
                        c.files.len(),
                        folders.len()
                    ),
                    delta: 0.0,
                }
            }
        };
        card.reasons.push(reason);
    }

    /// Compare-and-set: false when the item is no longer in `from`.
    async fn set_state(
        &self,
        id: i64,
        from: WantedState,
        to: WantedState,
        reason: &str,
    ) -> anyhow::Result<bool> {
        Ok(self
            .store
            .set_wanted_state_if(id, from, to, reason, ACTOR)
            .await?)
    }

    async fn current_state(&self, id: i64) -> anyhow::Result<String> {
        Ok(self
            .store
            .get_wanted(id)
            .await?
            .map_or_else(|| "deleted".to_string(), |w| w.state))
    }

    /// The item moved (usually a user pause) between this job's read and
    /// its write, before any attempt was opened: stop without searching.
    async fn moved_on(&self, wanted_id: i64) -> anyhow::Result<()> {
        let now = self.current_state(wanted_id).await?;
        tracing::info!(wanted_id, state = %now, "item changed state before the search; not searching");
        Ok(())
    }

    /// Best-effort, like every job event: no subscriber is not an error.
    fn emit(&self, job_id: i64, detail: serde_json::Value) {
        let _ = self.events.send(JobEvent {
            event_kind: JobEventKind::Progress,
            id: job_id,
            job_kind: JOB_KIND.into(),
            attempt: None,
            error: None,
            is_terminal: None,
            detail: Some(detail),
        });
    }
}

impl From<Priority> for SearchPriority {
    fn from(p: Priority) -> Self {
        match p {
            Priority::Interactive => SearchPriority::Interactive,
            Priority::Background => SearchPriority::Background,
        }
    }
}

/// Verdict first, then score, so an auto-grabbable folder never ranks under
/// one that scored higher only because missing durations shifted weight onto
/// the other components. A stable sort keeps grouping order among ties.
fn rank(scored: &mut [(CandidateFolder, ScoreCard)]) {
    scored.sort_by(|a, b| {
        verdict_rank(a.1.verdict)
            .cmp(&verdict_rank(b.1.verdict))
            .then(b.1.score.total_cmp(&a.1.score))
    });
}

/// Keep in step with the ORDER BY in `Store::candidates_for_attempts`.
fn verdict_rank(v: Verdict) -> u8 {
    match v {
        Verdict::AutoGrab => 0,
        Verdict::BelowFloor => 1,
        Verdict::Rejected => 2,
    }
}

fn is_listing_reason(r: &Reason) -> bool {
    r.code == "directory_enumerated" || r.code == "directory_unavailable"
}

fn to_new_candidate((c, card): &(CandidateFolder, ScoreCard)) -> NewCandidate {
    let json = |v: serde_json::Value| v.to_string();
    NewCandidate {
        username: c.username.clone(),
        remote_folder: c.folder.clone(),
        files: json(serde_json::json!(c.files)),
        score: card.score,
        score_breakdown: json(serde_json::json!({
            "components": card.components,
            "track_matches": card.track_matches,
        })),
        reasons: json(serde_json::json!(card.reasons)),
        matched_release_mbid: card.matched_release_mbid.clone(),
        verdict: card.verdict.as_str().into(),
    }
}

#[cfg(test)]
mod golden;

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use axum::Json;
    use axum::extract::{Path, State};
    use axum::http::StatusCode;
    use axum::routing::{get, post};
    use coda_core::WantedSource;
    use coda_mb::ReleaseTracklist;
    use coda_slskd::{SlskdFile, SlskdSearchResponse};
    use serde_json::{Value, json};

    use super::*;

    /// A scripted slskd: search text → responses, folder → listing (absent
    /// means peer offline, 404).  Logs every request as "METHOD path detail".
    #[derive(Default)]
    pub(crate) struct MockSlskd {
        pub responses: HashMap<String, Vec<SlskdSearchResponse>>,
        pub listings: HashMap<String, Value>,
        pub log: Mutex<Vec<String>>,
        pub(crate) texts: Mutex<HashMap<String, String>>,
        /// Unmonitor this item when responses are first fetched, to land a
        /// pause after the last query but before the job's final write.
        pub pause_on_responses: Mutex<Option<(Store, i64)>>,
    }

    fn search_json(id: &str, text: &str, state: &str) -> Value {
        json!({
            "id": id, "searchText": text, "state": state,
            "startedAt": "2026-01-01T00:00:00Z", "isComplete": state == "Completed",
            "token": 1, "fileCount": 0, "lockedFileCount": 0, "responseCount": 0,
            "responses": []
        })
    }

    async fn start(State(m): State<Arc<MockSlskd>>, Json(body): Json<Value>) -> Json<Value> {
        let id = body["id"].as_str().unwrap().to_string();
        let text = body["searchText"].as_str().unwrap().to_string();
        let min = &body["minimumResponseFileCount"];
        m.log
            .lock()
            .unwrap()
            .push(format!("POST /searches {text} min={min}"));
        m.texts.lock().unwrap().insert(id.clone(), text.clone());
        Json(search_json(&id, &text, "InProgress"))
    }

    async fn state(State(m): State<Arc<MockSlskd>>, Path(id): Path<String>) -> Json<Value> {
        let text = m.texts.lock().unwrap()[&id].clone();
        Json(search_json(&id, &text, "Completed, Succeeded"))
    }

    async fn responses(
        State(m): State<Arc<MockSlskd>>,
        Path(id): Path<String>,
    ) -> Json<Vec<SlskdSearchResponse>> {
        let text = m.texts.lock().unwrap()[&id].clone();
        let pause = m.pause_on_responses.lock().unwrap().take();
        if let Some((store, wanted_id)) = pause {
            store
                .set_wanted_state(wanted_id, WantedState::Paused, "unmonitored", "user")
                .await
                .unwrap();
        }
        Json(m.responses.get(&text).cloned().unwrap_or_default())
    }

    async fn directory(
        State(m): State<Arc<MockSlskd>>,
        Path(user): Path<String>,
        Json(body): Json<Value>,
    ) -> Result<Json<Value>, StatusCode> {
        let folder = body["directory"].as_str().unwrap();
        m.log
            .lock()
            .unwrap()
            .push(format!("POST /users/{user}/directory {folder}"));
        m.listings
            .get(folder)
            .cloned()
            .map(Json)
            .ok_or(StatusCode::NOT_FOUND)
    }

    pub(crate) async fn serve(mock: MockSlskd) -> (String, Arc<MockSlskd>) {
        let mock = Arc::new(mock);
        let app = axum::Router::new()
            .route("/api/v0/searches", post(start))
            .route("/api/v0/searches/{id}", get(state))
            .route("/api/v0/searches/{id}/responses", get(responses))
            .route("/api/v0/users/{user}/directory", post(directory))
            .with_state(mock.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, mock)
    }

    #[derive(Clone)]
    pub(crate) struct StubCatalog {
        pub owned: bool,
        pub subject: Option<MatchSubject>,
        /// Unmonitor the item from inside a catalog call: the ownership
        /// check runs between the job's read and its first write, the
        /// subject lookup after the attempt is open.
        pub pause_in: Option<(PauseIn, Store, i64)>,
        /// How long the ownership check takes.
        pub owned_delay: Duration,
    }

    #[derive(Clone, Copy, PartialEq)]
    pub(crate) enum PauseIn {
        Owned,
        Subject,
    }

    impl StubCatalog {
        async fn maybe_pause(&self, at: PauseIn) {
            if let Some((when, store, id)) = &self.pause_in
                && *when == at
            {
                store
                    .set_wanted_state(*id, WantedState::Paused, "unmonitored", "user")
                    .await
                    .unwrap();
            }
        }
    }

    impl Catalog for StubCatalog {
        async fn owned(&self, _: Uuid) -> anyhow::Result<Option<OwnedBy>> {
            self.maybe_pause(PauseIn::Owned).await;
            tokio::time::sleep(self.owned_delay).await;
            Ok(self.owned.then_some(OwnedBy::ReleaseGroup))
        }
        async fn match_subject(&self, _: Uuid) -> anyhow::Result<Option<MatchSubject>> {
            self.maybe_pause(PauseIn::Subject).await;
            Ok(self.subject.clone())
        }
    }

    pub(crate) const RG: &str = "0b0e1a3c-1111-4222-8333-444455556666";
    pub(crate) const RELEASE: &str = "aaaaaaaa-1111-4222-8333-444455556666";
    const STANDARD: &str = "bbbbbbbb-1111-4222-8333-444455556666";

    /// The deluxe release: three tracks of 200, 250 and 300 s.  The standard
    /// edition has the first two, so a two-file folder is in range.
    pub(crate) fn subject() -> MatchSubject {
        let deluxe = ReleaseTracklist {
            release_mbid: RELEASE.parse().unwrap(),
            title: "Big Album (Deluxe)".into(),
            status: Some("Official".into()),
            country: Some("GB".into()),
            date: Some("2001".into()),
            formats: vec!["CD".into()],
            media: vec![vec![Some(200_000), Some(250_000), Some(300_000)]],
        };
        let standard = ReleaseTracklist {
            release_mbid: STANDARD.parse().unwrap(),
            title: "Big Album".into(),
            media: vec![vec![Some(200_000), Some(250_000)]],
            ..deluxe.clone()
        };
        MatchSubject {
            rg_mbid: RG.parse().unwrap(),
            title: "Big Album (Deluxe)".into(),
            artist_credit: "Some Artist".into(),
            artist_mbids: vec![],
            aliases: vec![],
            releases: vec![deluxe, standard],
        }
    }

    fn file(path: &str, length: Option<i32>) -> SlskdFile {
        SlskdFile {
            code: 1,
            filename: path.into(),
            size: 30_000_000,
            extension: Some("flac".into()),
            attribute_count: 0,
            attributes: vec![],
            bit_rate: None,
            length,
            is_variable_bit_rate: None,
            sample_rate: Some(44_100),
            bit_depth: Some(16),
        }
    }

    fn peer(username: &str, files: Vec<SlskdFile>) -> SlskdSearchResponse {
        SlskdSearchResponse {
            username: username.into(),
            token: 1,
            has_free_upload_slot: true,
            upload_speed: 5_000_000,
            queue_length: 0,
            file_count: files.len() as i32,
            locked_file_count: 0,
            files,
            locked_files: vec![],
        }
    }

    /// alice: the album across two disc folders, the deluxe-only track
    /// missing from the search results but present in the listing.  bob: one file, so the
    /// track count rejects it.  carol: no lengths, and offline for listing.
    pub(crate) fn album_responses() -> Vec<SlskdSearchResponse> {
        vec![
            peer(
                "alice",
                vec![
                    file(
                        r"@@a\Music\Some Artist - Big Album\CD1\01 One.flac",
                        Some(200),
                    ),
                    file(
                        r"@@a\Music\Some Artist - Big Album\CD2\01 Two.flac",
                        Some(250),
                    ),
                ],
            ),
            peer("bob", vec![file(r"@@b\Big Album\01 One.flac", Some(200))]),
            peer(
                "carol",
                vec![
                    file(r"@@c\Some Artist\Big Album\01.flac", None),
                    file(r"@@c\Some Artist\Big Album\02.flac", None),
                    file(r"@@c\Some Artist\Big Album\03.flac", None),
                ],
            ),
        ]
    }

    pub(crate) fn alice_listings() -> HashMap<String, Value> {
        let dir = |name: &str, files: &[&str]| {
            json!([{"name": name, "fileCount": files.len(), "files": files.iter()
                .map(|f| json!({"code": 1, "filename": f, "size": 1, "extension": "",
                                "attributeCount": 0, "attributes": []}))
                .collect::<Vec<_>>()}])
        };
        HashMap::from([
            (
                r"@@a\Music\Some Artist - Big Album".to_string(),
                dir(r"@@a\Music\Some Artist - Big Album", &["cover.jpg"]),
            ),
            (
                r"@@a\Music\Some Artist - Big Album\CD1".to_string(),
                dir(r"@@a\Music\Some Artist - Big Album\CD1", &["01 One.flac"]),
            ),
            (
                r"@@a\Music\Some Artist - Big Album\CD2".to_string(),
                dir(
                    r"@@a\Music\Some Artist - Big Album\CD2",
                    &["01 Two.flac", "02 Three.flac"],
                ),
            ),
        ])
    }

    pub(crate) async fn fixture(
        mock: MockSlskd,
        catalog: StubCatalog,
    ) -> (Searcher<StubCatalog>, i64, Arc<MockSlskd>) {
        let dir = std::env::temp_dir().join(format!("coda-search-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("coda.db")).await.unwrap();
        store
            .add_wanted(RG, WantedSource::Manual, None)
            .await
            .unwrap();
        let id = store.list_wanted("wanted", 1).await.unwrap()[0].id;
        let (url, mock) = serve(mock).await;
        let searcher = Searcher {
            governor: SearchGovernor::new(store.clone()),
            events: coda_core::job::JobQueue::new(store.clone()).event_sender(),
            store,
            slskd: SlskdClient::new(url, "test-key"),
            catalog,
            grabber: None,
        };
        (searcher, id, mock)
    }

    fn found() -> StubCatalog {
        StubCatalog {
            owned: false,
            subject: Some(subject()),
            pause_in: None,
            owned_delay: Duration::ZERO,
        }
    }

    async fn state_of(s: &Searcher<StubCatalog>, id: i64) -> String {
        s.store.get_wanted(id).await.unwrap().unwrap().state
    }

    /// Five folders look like the album in search results but list as
    /// 12-track folders; the sixth, ranked below them by grouping order,
    /// becomes top-1 after their rescore and must be listed too rather than
    /// win on its search-result files alone.
    #[tokio::test]
    async fn lists_folders_that_rise_into_the_top_after_a_rescore() {
        let ladder = coda_mb::search_ladder(&subject());
        let tracks = |root: &str| {
            vec![
                file(&format!(r"{root}\01.flac"), Some(200)),
                file(&format!(r"{root}\02.flac"), Some(250)),
                file(&format!(r"{root}\03.flac"), Some(300)),
            ]
        };
        let listing = |root: &str, n: usize| {
            let files: Vec<Value> = (1..=n)
                .map(|i| {
                    let length = [200, 250, 300].get(i - 1).copied().unwrap_or(100);
                    json!({"code": 1, "filename": format!("{i:02}.flac"), "size": 1,
                           "extension": "", "attributeCount": 0, "attributes": [],
                           "length": length})
                })
                .collect();
            json!([{"name": root, "fileCount": n, "files": files}])
        };
        let users = ["p0", "p1", "p2", "p3", "p4", "zed"];
        let root = |u: &str| format!(r"@@{u}\Some Artist - Big Album");
        let mock = MockSlskd {
            responses: HashMap::from([(
                ladder[0].clone(),
                users.iter().map(|u| peer(u, tracks(&root(u)))).collect(),
            )]),
            listings: users
                .iter()
                .map(|u| (root(u), listing(&root(u), if *u == "zed" { 3 } else { 12 })))
                .collect(),
            ..Default::default()
        };
        let (s, id, mock) = fixture(mock, found()).await;
        // The verdict assertion below needs a reachable floor.
        s.store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.8")
            .await
            .unwrap();
        s.run(1, id, Priority::Interactive).await.unwrap();

        let listed: Vec<String> = mock
            .log
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.contains("/directory "))
            .cloned()
            .collect();
        assert_eq!(listed.len(), 6, "{listed:?}");
        assert!(listed[5].starts_with("POST /users/zed/"), "{listed:?}");

        let attempt = s.store.latest_attempts(id, 1).await.unwrap()[0].id;
        let stored = s.store.candidates_for_attempts(&[attempt]).await.unwrap();
        let top = &stored[0].candidate;
        assert_eq!(top.username, "zed");
        assert_eq!(top.verdict.as_str(), "auto_grab");
        assert!(
            top.reasons.contains("directory_enumerated"),
            "{}",
            top.reasons
        );
    }

    #[tokio::test]
    async fn stores_every_candidate_and_stops_escalating_at_the_first_hit() {
        let ladder = coda_mb::search_ladder(&subject());
        assert!(ladder.len() >= 3, "{ladder:?}");
        let mock = MockSlskd {
            // The first query finds nothing, the second finds the album, the
            // third would too but must never be sent.
            responses: HashMap::from([
                (ladder[1].clone(), album_responses()),
                (ladder[2].clone(), album_responses()),
            ]),
            listings: alice_listings(),
            ..Default::default()
        };
        let (s, id, mock) = fixture(mock, found()).await;
        // The default floor is unreachable; this test is about verdicts.
        s.store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.8")
            .await
            .unwrap();
        s.run(1, id, Priority::Interactive).await.unwrap();

        // min=2: the fewest tracks on any release.
        let log = mock.log.lock().unwrap().clone();
        assert_eq!(
            log,
            [
                format!("POST /searches {} min=2", ladder[0]),
                format!("POST /searches {} min=2", ladder[1]),
                // Top non-rejected candidates, in rank order: alice's folder
                // and both disc folders, then carol, who is offline.
                r"POST /users/alice/directory @@a\Music\Some Artist - Big Album".to_string(),
                r"POST /users/alice/directory @@a\Music\Some Artist - Big Album\CD1".to_string(),
                r"POST /users/alice/directory @@a\Music\Some Artist - Big Album\CD2".to_string(),
                r"POST /users/carol/directory @@c\Some Artist\Big Album".to_string(),
            ]
        );

        let a = &s.store.latest_attempts(id, 3).await.unwrap()[0];
        assert_eq!(a.queries, ladder[..2]);
        assert_eq!(a.slskd_search_ids.len(), 2);
        assert_eq!(a.outcome.as_deref(), Some("candidates"));
        assert_eq!((a.response_count, a.file_count), (Some(3), Some(6)));

        let stored = s.store.candidates_for_attempts(&[a.id]).await.unwrap();
        let got: Vec<_> = stored
            .iter()
            .map(|c| {
                let files: Vec<Value> = serde_json::from_str(&c.candidate.files).unwrap();
                (
                    c.candidate.username.as_str(),
                    c.candidate.remote_folder.as_str(),
                    c.candidate.verdict.as_str(),
                    files.len(),
                )
            })
            .collect();
        // Verdict first: alice auto-grabs, carol has no duration evidence.
        assert_eq!(
            got,
            [
                (
                    "alice",
                    r"@@a\Music\Some Artist - Big Album",
                    "auto_grab",
                    3
                ),
                ("carol", r"@@c\Some Artist\Big Album", "below_floor", 3),
                ("bob", r"@@b\Big Album", "rejected", 1),
            ]
        );
        let codes = |i: usize| -> Vec<String> {
            let reasons: Vec<Value> = serde_json::from_str(&stored[i].candidate.reasons).unwrap();
            reasons
                .iter()
                .map(|r| r["code"].as_str().unwrap().to_string())
                .collect()
        };
        assert!(
            codes(1).contains(&"no_duration_evidence".into()),
            "{:?}",
            codes(1)
        );
        assert_eq!(codes(1).last().unwrap(), "directory_unavailable");
        assert_eq!(codes(0).last().unwrap(), "directory_enumerated");
        assert!(
            codes(2).contains(&"track_count_out_of_range".into()),
            "{:?}",
            codes(2)
        );
        assert!(!codes(2).iter().any(|c| c.starts_with("directory_")));
        let carol: Vec<Value> = serde_json::from_str(&stored[1].candidate.reasons).unwrap();
        assert_eq!(
            carol.last().unwrap()["detail"],
            r"peer offline listing @@c\Some Artist\Big Album; scored on the search-result files"
        );

        let alice = &stored[0].candidate;
        // Listings carry no lengths (live slskd), so the listed-only third
        // track adds count evidence but no duration. A file without a length
        // is no data, not a mismatch, so the 3-file count picks the deluxe.
        assert_eq!(alice.matched_release_mbid.as_deref(), Some(RELEASE));
        let reasons: Vec<Value> = serde_json::from_str(&alice.reasons).unwrap();
        assert_eq!(
            reasons.last().unwrap()["detail"],
            "2 audio files in search results, 3 after listing 3 folder(s)"
        );
        // Listed-only file: full verbatim path, rebuilt from the folder name.
        let files: Vec<SlskdFile> = serde_json::from_str(&alice.files).unwrap();
        assert!(
            files
                .iter()
                .any(|f| f.filename == r"@@a\Music\Some Artist - Big Album\CD2\02 Three.flac")
        );
        let breakdown: Value = serde_json::from_str(&alice.score_breakdown).unwrap();
        // One row per deluxe track; the listed-only third has no length to pair.
        let tm = breakdown["track_matches"].as_array().unwrap();
        let paired: Vec<_> = tm.iter().map(|t| t["delta_s"].is_number()).collect();
        assert_eq!(paired, [true, true, false]);
        assert_eq!(breakdown["components"][0]["name"], "duration");

        assert_eq!(state_of(&s, id).await, "candidates");
        let history = s.store.wanted_state_history(id).await.unwrap();
        assert_eq!(
            history[0].reason,
            "2 of 3 candidate folders acceptable, best score ".to_string()
                + &format!("{:.2}", stored[0].candidate.score)
        );
        assert_eq!(history[1].to_state, "searching");
    }

    fn album_mock() -> MockSlskd {
        let ladder = coda_mb::search_ladder(&subject());
        MockSlskd {
            responses: HashMap::from([(ladder[0].clone(), album_responses())]),
            listings: alice_listings(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn default_floor_grabs_nothing_by_itself() {
        let (mut s, id, _) = fixture(album_mock(), found()).await;
        let (url, transfers) =
            crate::grab::tests::serve_transfers(crate::grab::tests::MockTransfers::default()).await;
        s.grabber = Some(grabber(&s, &url));
        s.run(1, id, Priority::Interactive).await.unwrap();
        let a = &s.store.latest_attempts(id, 1).await.unwrap()[0];
        let stored = s.store.candidates_for_attempts(&[a.id]).await.unwrap();
        assert_eq!(stored[0].candidate.username, "alice");
        assert_eq!(stored[0].candidate.verdict, "below_floor");
        assert!(transfers.log().is_empty());
        assert_eq!(state_of(&s, id).await, "candidates");
    }

    #[tokio::test]
    async fn a_reachable_floor_auto_grabs_the_best_candidate() {
        let (mut s, id, _) = fixture(album_mock(), found()).await;
        s.store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.8")
            .await
            .unwrap();
        let (url, transfers) =
            crate::grab::tests::serve_transfers(crate::grab::tests::MockTransfers::default()).await;
        s.grabber = Some(grabber(&s, &url));
        s.run(1, id, Priority::Interactive).await.unwrap();
        let log = transfers.log();
        assert_eq!(log.len(), 1, "{log:?}");
        assert!(log[0].ends_with("files=3"), "{log:?}");
        assert_eq!(state_of(&s, id).await, "grabbing");
        let a = &s.store.latest_attempts(id, 1).await.unwrap()[0];
        assert_eq!(a.outcome.as_deref(), Some("grabbed"));
    }

    fn grabber(s: &Searcher<StubCatalog>, url: &str) -> crate::grab::Grabber<StubCatalog> {
        let slskd = SlskdClient::new(url, "k");
        crate::grab::Grabber {
            store: s.store.clone(),
            gate: coda_slskd::WriteGate::new(s.store.pool().clone(), slskd.clone()),
            slskd,
            catalog: s.catalog.clone(),
            jobs: None,
            events: s.events.clone(),
            in_flight: crate::grab::InFlight::default(),
            download_dir: None,
            starting: std::sync::Arc::default(),
        }
    }

    #[tokio::test]
    async fn no_results_tries_every_query_and_marks_unavailable() {
        let ladder = coda_mb::search_ladder(&subject());
        let (s, id, mock) = fixture(MockSlskd::default(), found()).await;
        s.run(1, id, Priority::Interactive).await.unwrap();

        let posts = mock.log.lock().unwrap().len();
        assert_eq!(posts, ladder.len());
        let a = &s.store.latest_attempts(id, 3).await.unwrap()[0];
        assert_eq!(a.queries, ladder);
        assert_eq!(a.outcome.as_deref(), Some("no_results"));
        assert!(
            s.store
                .candidates_for_attempts(&[a.id])
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(state_of(&s, id).await, "unavailable");
    }

    #[tokio::test]
    async fn owned_item_stops_before_searching() {
        let catalog = StubCatalog {
            owned: true,
            subject: Some(subject()),
            pause_in: None,
            owned_delay: Duration::ZERO,
        };
        let (s, id, mock) = fixture(MockSlskd::default(), catalog).await;
        s.run(1, id, Priority::Interactive).await.unwrap();

        assert!(mock.log.lock().unwrap().is_empty());
        assert!(s.store.latest_attempts(id, 3).await.unwrap().is_empty());
        assert_eq!(state_of(&s, id).await, "owned");
        let history = s.store.wanted_state_history(id).await.unwrap();
        assert_eq!(
            history[0].reason,
            "owned in beets (ReleaseGroup) at search time"
        );
    }

    #[tokio::test]
    async fn paused_sends_no_search_and_records_why() {
        let (s, id, mock) = fixture(MockSlskd::default(), found()).await;
        s.store.set_acquisition_paused(true).await.unwrap();
        s.run(1, id, Priority::Interactive).await.unwrap();

        assert!(mock.log.lock().unwrap().is_empty());
        let a = &s.store.latest_attempts(id, 3).await.unwrap()[0];
        assert_eq!(a.outcome.as_deref(), Some("error"));
        assert_eq!(a.reason.as_deref(), Some("acquisition is paused"));
        assert!(a.queries.is_empty());
        assert_eq!(state_of(&s, id).await, "wanted");
    }

    #[tokio::test]
    async fn missing_mb_data_is_an_error_attempt() {
        let catalog = StubCatalog {
            owned: false,
            subject: None,
            pause_in: None,
            owned_delay: Duration::ZERO,
        };
        let (s, id, mock) = fixture(MockSlskd::default(), catalog).await;
        s.run(1, id, Priority::Background).await.unwrap();

        assert!(mock.log.lock().unwrap().is_empty());
        let a = &s.store.latest_attempts(id, 3).await.unwrap()[0];
        assert_eq!(a.outcome.as_deref(), Some("error"));
        assert_eq!(
            a.reason.as_deref(),
            Some("release group has no data in the MusicBrainz replica")
        );
        assert_eq!(state_of(&s, id).await, "wanted");
    }

    /// A second search of an item with candidates goes back through
    /// `wanted`, which is the only way into `searching`.
    #[tokio::test]
    async fn research_from_candidates_is_a_legal_path() {
        let (s, id, _) = fixture(MockSlskd::default(), found()).await;
        s.store
            .set_wanted_state(id, WantedState::Searching, "t", "test")
            .await
            .unwrap();
        s.store
            .set_wanted_state(id, WantedState::Candidates, "t", "test")
            .await
            .unwrap();
        s.run(1, id, Priority::Interactive).await.unwrap();
        assert_eq!(state_of(&s, id).await, "unavailable");
        let to: Vec<_> = s
            .store
            .wanted_state_history(id)
            .await
            .unwrap()
            .into_iter()
            .map(|h| h.to_state)
            .collect();
        assert_eq!(to[..3], ["unavailable", "searching", "wanted"]);
    }

    async fn history_to(s: &Searcher<StubCatalog>, id: i64) -> Vec<(String, String)> {
        s.store
            .wanted_state_history(id)
            .await
            .unwrap()
            .into_iter()
            .map(|h| (h.to_state, h.actor))
            .collect()
    }

    /// A pause landing between the job's read and its first write stops the
    /// job: nothing searched, no attempt, the pause stands.
    #[tokio::test]
    async fn pause_before_the_search_starts_is_kept() {
        let (mut s, id, mock) = fixture(MockSlskd::default(), found()).await;
        s.catalog.pause_in = Some((PauseIn::Owned, s.store.clone(), id));
        s.run(1, id, Priority::Background).await.unwrap();

        assert!(mock.log.lock().unwrap().is_empty());
        assert!(s.store.latest_attempts(id, 3).await.unwrap().is_empty());
        assert_eq!(state_of(&s, id).await, "paused");
        assert_eq!(
            history_to(&s, id).await,
            [
                ("paused".to_string(), "user".to_string()),
                ("wanted".to_string(), "discovery".to_string()),
            ]
        );
    }

    /// A pause once the attempt is open stops the ladder before its next
    /// query and closes the attempt saying why.
    #[tokio::test]
    async fn pause_during_the_search_stops_it_and_closes_the_attempt() {
        let (mut s, id, mock) = fixture(MockSlskd::default(), found()).await;
        s.catalog.pause_in = Some((PauseIn::Subject, s.store.clone(), id));
        s.run(1, id, Priority::Background).await.unwrap();

        assert!(mock.log.lock().unwrap().is_empty());
        let a = &s.store.latest_attempts(id, 3).await.unwrap()[0];
        assert_eq!(a.outcome.as_deref(), Some("error"));
        assert_eq!(
            a.reason.as_deref(),
            Some("item became paused during the search; stopped before the next query")
        );
        assert!(a.finished_at.is_some());
        assert!(a.queries.is_empty());
        assert_eq!(state_of(&s, id).await, "paused");
        assert_eq!(
            history_to(&s, id).await[0],
            ("paused".into(), "user".into())
        );
    }

    /// A pause after the last query: the results are kept on the attempt,
    /// and the job's final write does not undo the pause.
    #[tokio::test]
    async fn pause_after_the_last_query_survives_the_final_write() {
        let ladder = coda_mb::search_ladder(&subject());
        let mock = MockSlskd {
            responses: HashMap::from([(ladder[0].clone(), album_responses())]),
            listings: alice_listings(),
            ..Default::default()
        };
        let (s, id, mock) = fixture(mock, found()).await;
        *mock.pause_on_responses.lock().unwrap() = Some((s.store.clone(), id));
        s.run(1, id, Priority::Background).await.unwrap();

        assert_eq!(state_of(&s, id).await, "paused");
        let a = &s.store.latest_attempts(id, 3).await.unwrap()[0];
        assert_eq!(a.outcome.as_deref(), Some("candidates"));
        let reason = a.reason.as_deref().unwrap();
        assert!(
            reason.ends_with("; item became paused during the search, so it was left paused"),
            "{reason}"
        );
        assert_eq!(
            s.store
                .candidates_for_attempts(&[a.id])
                .await
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            history_to(&s, id).await[0],
            ("paused".into(), "user".into())
        );
    }
}
