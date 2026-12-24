//! Grabbing one stored candidate: the only code that enqueues on slskd
//! (plan §Stage 4 Enqueue, issue #18).
//!
//! Order matters and is the crash-safety argument:
//!
//! 1. the downloads filesystem must have room (`space_shortage`), and
//!    ownership is asked of beets again (check point 3; a betanin import may
//!    have landed since the search),
//! 2. the wanted item moves `candidates -> grabbing` by compare-and-set, so a
//!    user's pause between the click and the write is never undone,
//! 3. the grab row is inserted as `pending` with a batch id coda minted,
//! 4. only then is `POST /transfers/downloads/batches` sent, through the
//!    write gate so the kill switch holds.
//!
//! A crash between 3 and 4 leaves a `pending` row that the monitor resubmits
//! with the same batch id; if the first POST did land, slskd answers 409 and
//! the grab is reconciled from the batch instead of enqueued twice.
//!
//! Resubmitting is only safe once the first POST has returned.  On
//! 2026-10-26 (grab 1, peer potate) the monitor resubmitted a pending grab
//! 2 s into a manual POST that slskd took 10 s to fail: slskd stores the
//! batch row before it contacts the peer, so the resubmit got a 409, coda
//! reconciled to "enqueued", and the first POST's 500 came back to a row that
//! had moved on.  slskd keeps that batch, empty, forever.  Hence the
//! in-flight set, the resubmit margin, and "409 on an empty batch is not
//! enqueued".
//!
//! Space is checked before the row exists and never on a resubmit: a `pending`
//! row may already be downloading.  A grab that does not fit writes nothing,
//! so an album waiting for space stays in `candidates` for the search sweep.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use coda_core::disk_space::check_space;
use coda_core::job::{JobEvent, JobEventKind, JobQueue};
use coda_core::{ACTIVE_GRAB_STATES, Grab, Store, WantedState};
use coda_slskd::{
    EnqueueBatchRequest, EnqueueFailure, EnqueueFile, EnqueueOptions, EnqueueOutcome, SlskdClient,
    SlskdFile, WriteGate, WriteGateError,
};
use serde::Serialize;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::search::{self, Catalog, Priority, SearchJob};

const ACTOR: &str = "acquire";
/// The job_kind on grab events sent over `/api/events`.
pub(crate) const EVENT_KIND: &str = "grab";
/// Plan §Stage 4: no fresh search while the stored candidate list is under
/// a day old; the next candidate is tried, or the item waits.
pub(crate) const FRESH_CANDIDATES: Duration = Duration::from_secs(24 * 3600);
/// A run of auto-grabs stops here even if every candidate fails at once, so
/// a broken slskd cannot burn through a long candidate list in one call.
const MAX_CHAIN: usize = 5;
/// A `pending` grab is resubmitted, and an empty slskd batch is judged
/// failed rather than in flight, only once it is older than this.  It must
/// exceed the enqueue POST's timeout so no first POST can still be running.
pub(crate) const RESUBMIT_AFTER: Duration = Duration::from_secs(120);
const _: () = assert!(RESUBMIT_AFTER.as_secs() > coda_slskd::ENQUEUE_TIMEOUT.as_secs());

/// Grab ids whose enqueue POST is running in this process, shared by every
/// clone of the `Grabber` (the API's and the monitor's).  The DB cannot say
/// this: a `pending` row looks the same whether its POST is in flight or
/// was lost in a crash.
#[derive(Clone, Default)]
pub(crate) struct InFlight(Arc<Mutex<HashSet<i64>>>);

impl InFlight {
    pub(crate) fn contains(&self, grab_id: i64) -> bool {
        self.0.lock().expect("in-flight lock").contains(&grab_id)
    }

    /// `None` when the grab is already in flight.  The guard releases the
    /// id when the call returns, errors, or is cancelled.
    fn claim(&self, grab_id: i64) -> Option<InFlightGuard> {
        self.0
            .lock()
            .expect("in-flight lock")
            .insert(grab_id)
            .then(|| InFlightGuard {
                set: self.clone(),
                grab_id,
            })
    }
}

struct InFlightGuard {
    set: InFlight,
    grab_id: i64,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut s) = self.set.0.lock() {
            s.remove(&self.grab_id);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum GrabMode {
    /// A person chose this candidate; any verdict but superseded goes.
    Manual,
    /// coda chose it; only `auto_grab` verdicts at or above the floor go.
    Auto,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum GrabOutcome {
    /// slskd accepted the batch (201, or 409 reconciled to an existing batch).
    Enqueued {
        grab_id: i64,
    },
    /// The POST did not get an answer (transport error, or the kill switch
    /// went on between the state write and the POST).  The row stays
    /// `pending` and the monitor resubmits it with the same batch id.
    Pending {
        grab_id: i64,
        reason: String,
    },
    /// slskd took none of it, or only part and coda cancelled the rest.
    /// `next` is the candidate to try next, when one qualifies for auto.
    Failed {
        grab_id: i64,
        reason: String,
        next: Option<i64>,
    },
    /// beets has the album now; the item became `owned` without a download.
    Owned(String),
    /// Nothing was written: paused, wrong state, wrong verdict, no disk space.
    Refused(String),
    NotFound,
}

#[derive(Clone)]
pub(crate) struct Grabber<C> {
    pub store: Store,
    pub gate: WriteGate,
    /// Reads only (batch lookups); writes go through `gate`.
    pub slskd: SlskdClient,
    pub catalog: C,
    /// For the re-search once the candidate list is exhausted and stale.
    pub jobs: Option<JobQueue>,
    pub events: broadcast::Sender<JobEvent>,
    pub in_flight: InFlight,
    /// `CODA_DOWNLOAD_DIR`, whose filesystem must have room for a grab.
    pub download_dir: Option<PathBuf>,
    /// Held from the checks that count grab rows to the insert of a new one,
    /// so two grabs cannot both take the last space.  Shared by every clone.
    pub starting: Arc<tokio::sync::Mutex<()>>,
}

impl<C: Catalog> Grabber<C> {
    /// Grab `candidate_id`, then follow failures down the candidate list
    /// while the next one qualifies for auto-grab.
    pub(crate) async fn grab(
        &self,
        candidate_id: i64,
        mode: GrabMode,
    ) -> anyhow::Result<GrabOutcome> {
        let first = self.grab_once(candidate_id, mode).await?;
        self.follow(first).await
    }

    /// How many auto-grabs may start now: the free simultaneous slots or the
    /// rest of today's budget, whichever is smaller.  Manual grabs ignore it.
    pub(crate) async fn auto_capacity(&self) -> anyhow::Result<i64> {
        let (max_active, per_day) = self.store.auto_grab_limits().await?;
        // No limit on a side leaves the other to decide.
        let day_ago = coda_core::clock::to_iso(self.store.clock().now() - FRESH_CANDIDATES);
        let active = self.store.active_grab_count().await?;
        let today = self.store.auto_grabs_since(&day_ago).await?;
        Ok(max_active
            .map_or(i64::MAX, |m| m - active)
            .min(per_day.map_or(i64::MAX, |m| m - today)))
    }

    /// After a search: grab the best stored candidate if it clears the floor.
    pub(crate) async fn auto_grab(&self, wanted_id: i64) -> anyhow::Result<Option<GrabOutcome>> {
        let Some(item) = self.store.get_wanted(wanted_id).await? else {
            return Ok(None);
        };
        if item.state != WantedState::Candidates.as_str() || self.gate.is_paused().await? {
            return Ok(None);
        }
        let Some(next) = self.next_auto(wanted_id).await? else {
            return Ok(None);
        };
        Ok(Some(self.grab(next, GrabMode::Auto).await?))
    }

    /// Chase `Failed { next }` through the candidate list.
    pub(crate) async fn follow(&self, mut out: GrabOutcome) -> anyhow::Result<GrabOutcome> {
        for _ in 0..MAX_CHAIN {
            match out {
                GrabOutcome::Failed {
                    next: Some(next), ..
                } => out = self.grab_once(next, GrabMode::Auto).await?,
                _ => break,
            }
        }
        Ok(out)
    }

    /// Why `batch_bytes` more may not be downloaded now; `None` when it may, or
    /// when `CODA_DOWNLOAD_DIR` is unset and nothing is checked.
    pub(crate) async fn space_shortage(&self, batch_bytes: i64) -> anyhow::Result<Option<String>> {
        let Some(dir) = self.download_dir.clone() else {
            return Ok(None);
        };
        let floor = self.store.disk_floor_bytes().await?;
        let reserved = self.store.reserved_download_bytes().await?;
        let batch = u64::try_from(batch_bytes).unwrap_or(0);
        let checked =
            tokio::task::spawn_blocking(move || check_space(&dir, floor, batch, reserved)).await?;
        Ok(checked.err().map(|e| e.to_string()))
    }

    async fn grab_once(&self, candidate_id: i64, mode: GrabMode) -> anyhow::Result<GrabOutcome> {
        let Some(ctx) = self.store.get_candidate(candidate_id).await? else {
            return Ok(GrabOutcome::NotFound);
        };
        let c = &ctx.row.candidate;
        let refuse = |msg: String| Ok(GrabOutcome::Refused(msg));
        if c.verdict == "superseded" {
            return refuse("this candidate was superseded by an earlier grab".into());
        }
        if mode == GrabMode::Auto {
            let floor = self.store.auto_grab_floor().await?;
            if !c.auto_grab_eligible(floor) {
                return refuse(format!(
                    "auto-grab needs score >= {floor} with duration evidence, got {} {:.3}",
                    c.verdict, c.score
                ));
            }
        }
        if self.gate.is_paused().await? {
            return refuse("acquisition is paused".into());
        }
        let starting = self.starting.lock().await;
        if mode == GrabMode::Auto && self.auto_capacity().await? <= 0 {
            return refuse("auto-grab limit reached; waiting for a free slot".into());
        }
        let Some(item) = self.store.get_wanted(ctx.wanted_id).await? else {
            return Ok(GrabOutcome::NotFound);
        };
        let from = match WantedState::parse(&item.state) {
            Some(s @ WantedState::Candidates) => s,
            // Nothing cleared the floor, but a person may still pick one.
            Some(s @ WantedState::Unavailable) if mode == GrabMode::Manual => s,
            _ => return refuse(format!("not grabbable while {}", item.state)),
        };
        let active = self.store.grabs_for_wanted(ctx.wanted_id).await?;
        if let Some(g) = active
            .iter()
            .find(|g| ACTIVE_GRAB_STATES.contains(&g.state.as_str()))
        {
            return refuse(format!("grab {} is still {}", g.id, g.state));
        }
        // Before the ownership check, which queries beets and MusicBrainz: on
        // a full disk the search sweep gets here for every waiting album.
        let files: Vec<SlskdFile> = serde_json::from_str(&c.files).context("candidate.files")?;
        if let Some(short) = self
            .space_shortage(
                files
                    .iter()
                    .map(|f| f.size.max(0))
                    .fold(0, i64::saturating_add),
            )
            .await?
        {
            return refuse(short);
        }

        // Check point 3: beets may have imported it since the search.
        let rg: Uuid = item.rg_mbid.parse().context("wanted.rg_mbid")?;
        if let Some(by) = self.catalog.owned(rg).await? {
            let reason = format!("owned in beets ({by:?}) at grab time; nothing enqueued");
            if !self
                .store
                .set_wanted_state_if(ctx.wanted_id, from, WantedState::Owned, &reason, ACTOR)
                .await?
            {
                return self.moved(ctx.wanted_id).await;
            }
            return Ok(GrabOutcome::Owned(reason));
        }

        let why = format!(
            "{} grab of {}'s {} (score {:.2})",
            match mode {
                GrabMode::Manual => "manual",
                GrabMode::Auto => "auto",
            },
            c.username,
            c.remote_folder,
            c.score
        );
        if !self
            .store
            .set_wanted_state_if(ctx.wanted_id, from, WantedState::Grabbing, &why, ACTOR)
            .await?
        {
            return self.moved(ctx.wanted_id).await;
        }
        // The verdict records who decided: a person, or auto-grab taking a
        // candidate that was below the floor when it was scored.
        let decided = match mode {
            GrabMode::Manual => "manual_grab",
            GrabMode::Auto => "auto_grab",
        };
        if c.verdict != "auto_grab" && c.verdict != decided {
            self.store
                .set_candidate_verdict(candidate_id, decided)
                .await?;
        }
        let batch = Uuid::new_v4();
        let destination = destination(ctx.wanted_id, batch, &c.remote_folder);
        let grab_id = self
            .store
            .insert_pending_grab(
                ctx.wanted_id,
                candidate_id,
                &batch.to_string(),
                &destination,
            )
            .await?;
        drop(starting);
        self.emit(grab_id, "pending", None);
        self.submit(grab_id).await
    }

    /// POST a `pending` grab's batch.  Safe to repeat: the batch id is fixed
    /// at insert, so a second POST of a batch that landed is a 409.
    pub(crate) async fn submit(&self, grab_id: i64) -> anyhow::Result<GrabOutcome> {
        let Some(_flight) = self.in_flight.claim(grab_id) else {
            return Ok(GrabOutcome::Refused(format!(
                "grab {grab_id}'s enqueue is already in flight"
            )));
        };
        let grab = self
            .store
            .get_grab(grab_id)
            .await?
            .context("grab row vanished")?;
        if grab.state != "pending" {
            return Ok(GrabOutcome::Refused(format!(
                "grab {grab_id} is {}",
                grab.state
            )));
        }
        let ctx = self
            .store
            .get_candidate(grab.candidate_id)
            .await?
            .context("grab's candidate vanished")?;
        let files: Vec<SlskdFile> =
            serde_json::from_str(&ctx.row.candidate.files).context("candidate.files")?;
        let req = EnqueueBatchRequest {
            id: grab.batch_id.parse().context("grab.batch_id")?,
            // Candidates do not keep their search id, and slskd does not
            // need it: it only links the batch to the search in its UI.
            search_id: None,
            username: ctx.row.candidate.username.clone(),
            files: files
                .iter()
                .map(|f| EnqueueFile {
                    filename: f.filename.clone(),
                    size: f.size,
                })
                .collect(),
            options: EnqueueOptions {
                destination: grab.destination.clone(),
            },
        };
        let writer = match self.gate.try_acquire().await {
            Ok(w) => w,
            Err(WriteGateError::Paused { reason }) => {
                return Ok(GrabOutcome::Pending {
                    grab_id,
                    reason: format!("acquisition paused before the enqueue: {reason}"),
                });
            }
            Err(e) => return Err(e.into()),
        };
        // No answer, or a 5xx: the batch may or may not exist.  Keep the row
        // pending; the resubmit either enqueues it or gets the 409.  Except
        // an unreachable peer: slskd has already stored the batch empty, so
        // a resubmit can only 409, and the peer is offline now anyway.
        let unsure = match writer.enqueue_batch(&req).await {
            Ok(EnqueueOutcome::Rejected { status, body })
                if status >= 500 && peer_unreachable(&body) =>
            {
                tracing::warn!(grab_id, %body, "enqueue: peer unreachable");
                return self
                    .fail(&grab, &format!("peer {} unreachable", req.username))
                    .await;
            }
            Ok(EnqueueOutcome::Rejected { status, body }) if status >= 500 => {
                format!("slskd answered HTTP {status} ({body}); will resubmit")
            }
            Ok(o) => return self.answered(&grab, &ctx, &req, &writer, o).await,
            Err(e) => format!("no answer from slskd; will resubmit: {e:#}"),
        };
        tracing::warn!(grab_id, reason = %unsure, "enqueue");
        self.store
            .set_grab_state_if(grab_id, "pending", "pending", Some(&unsure))
            .await?;
        Ok(GrabOutcome::Pending {
            grab_id,
            reason: unsure,
        })
    }

    async fn answered(
        &self,
        grab: &Grab,
        ctx: &coda_core::CandidateContext,
        req: &EnqueueBatchRequest,
        writer: &coda_slskd::SlskdWriter,
        sent: EnqueueOutcome,
    ) -> anyhow::Result<GrabOutcome> {
        match sent {
            EnqueueOutcome::Enqueued(_) => {
                self.enqueued(grab, ctx.row.attempt_id, "slskd enqueued every file")
                    .await
            }
            // Plan: 409 means the batch exists, i.e. an earlier POST of this
            // very row reached slskd.  Reconcile from the batch; never retry.
            // slskd stores the batch before it contacts the peer and keeps
            // it empty when that fails, so only transfers mean "enqueued".
            EnqueueOutcome::Conflict => match self.slskd.get_batch(&grab.batch_id).await? {
                Some(b) if b.transfers.is_empty() => {
                    let created = b
                        .created_at
                        .as_deref()
                        .and_then(parse_instant)
                        .or_else(|| parse_instant(&grab.enqueued_at));
                    let now = self.store.clock().now();
                    let age = created.and_then(|c| now.duration_since(c).ok());
                    if age.is_none_or(|a| a < RESUBMIT_AFTER) {
                        return Ok(GrabOutcome::Pending {
                            grab_id: grab.id,
                            reason: "slskd has this batch with no files yet; its first enqueue may still be running".into(),
                        });
                    }
                    self.fail(grab, EMPTY_BATCH).await
                }
                Some(_) => {
                    self.enqueued(
                        grab,
                        ctx.row.attempt_id,
                        "slskd already had this batch (409); reconciled",
                    )
                    .await
                }
                None => {
                    self.fail(
                        grab,
                        "slskd answered 409 for this batch id but has no such batch",
                    )
                    .await
                }
            },
            // 207: cancel what was enqueued and move on.  A partial album
            // cannot import as the album that was wanted, and the files
            // that failed will not appear later on their own; keeping the
            // rest would fill the disk with a folder no importer accepts.
            EnqueueOutcome::Partial { batch, failures } => {
                let transfers = match batch {
                    Some(b) => b.transfers,
                    None => self
                        .slskd
                        .get_batch(&grab.batch_id)
                        .await?
                        .map(|b| b.transfers)
                        .unwrap_or_default(),
                };
                let mut cancelled = 0;
                for t in transfers.iter().filter(|t| !t.is_terminal()) {
                    match writer.cancel_download(&t.username, &t.id).await {
                        Ok(_) => cancelled += 1,
                        Err(e) => tracing::warn!(grab_id = grab.id, id = %t.id, "cancel: {e:#}"),
                    }
                }
                let reason = format!(
                    "slskd enqueued {} of {} files; cancelled {cancelled} to keep no partial album: {}",
                    req.files.len().saturating_sub(failures.len()),
                    req.files.len(),
                    first_failure(&failures)
                );
                self.fail(grab, &reason).await
            }
            EnqueueOutcome::AllFailed(failures) => {
                let reason = format!(
                    "slskd enqueued none of {} files: {}",
                    req.files.len(),
                    first_failure(&failures)
                );
                self.fail(grab, &reason).await
            }
            // 400/403/429: slskd refused the request, not the candidate;
            // keep the candidate and give the item back to the user.
            EnqueueOutcome::Rejected { status, body } => {
                let reason = format!("slskd rejected the enqueue (HTTP {status}): {body}");
                if !self
                    .store
                    .set_grab_state_if(grab.id, &grab.state, "failed", Some(&reason))
                    .await?
                {
                    return self.lost(grab.id).await;
                }
                self.store
                    .set_wanted_state_if(
                        grab.wanted_id,
                        WantedState::Grabbing,
                        WantedState::Candidates,
                        &reason,
                        ACTOR,
                    )
                    .await?;
                self.emit(grab.id, "failed", Some(&reason));
                Ok(GrabOutcome::Failed {
                    grab_id: grab.id,
                    reason,
                    next: None,
                })
            }
        }
    }

    async fn enqueued(
        &self,
        grab: &Grab,
        attempt_id: i64,
        reason: &str,
    ) -> anyhow::Result<GrabOutcome> {
        if !self
            .store
            .set_grab_state_if(grab.id, &grab.state, "enqueued", Some(reason))
            .await?
        {
            return self.lost(grab.id).await;
        }
        self.store.mark_attempt_grabbed(attempt_id).await?;
        self.emit(grab.id, "enqueued", Some(reason));
        Ok(GrabOutcome::Enqueued { grab_id: grab.id })
    }

    /// The candidate did not work out: record why, supersede it, and settle
    /// the item on what comes next.
    async fn fail(&self, grab: &Grab, reason: &str) -> anyhow::Result<GrabOutcome> {
        if !self
            .store
            .set_grab_state_if(grab.id, &grab.state, "failed", Some(reason))
            .await?
        {
            return self.lost(grab.id).await;
        }
        self.emit(grab.id, "failed", Some(reason));
        let next = self
            .give_up_on(grab.wanted_id, grab.candidate_id, reason)
            .await?;
        Ok(GrabOutcome::Failed {
            grab_id: grab.id,
            reason: reason.to_string(),
            next,
        })
    }

    /// Supersede `candidate_id` and move the `grabbing` item on.  Returns the
    /// candidate to auto-grab next, with the item already in `candidates`.
    ///
    /// - an untried `auto_grab` candidate above the floor: try it,
    /// - other untried candidates: wait in `candidates` for a person,
    /// - none, list under 24h old: `unavailable`, no new search (plan),
    /// - none, list older: `wanted` and a background search.
    pub(crate) async fn give_up_on(
        &self,
        wanted_id: i64,
        candidate_id: i64,
        reason: &str,
    ) -> anyhow::Result<Option<i64>> {
        self.store.supersede_candidate(candidate_id, reason).await?;
        let (left, finished_at) = self.store.untried_candidates(wanted_id).await?;
        let next = if self.gate.is_paused().await? {
            None
        } else {
            self.next_auto(wanted_id).await?
        };
        let cas = |to: WantedState, why: String| {
            let store = self.store.clone();
            async move {
                store
                    .set_wanted_state_if(wanted_id, WantedState::Grabbing, to, &why, ACTOR)
                    .await
            }
        };
        if let Some(next) = next {
            let ok = cas(
                WantedState::Candidates,
                format!("{reason}; trying the next auto-grab candidate"),
            )
            .await?;
            return Ok(ok.then_some(next));
        }
        if !left.is_empty() {
            cas(
                WantedState::Candidates,
                format!(
                    "{reason}; {} stored candidate(s) left for you to choose from",
                    left.len()
                ),
            )
            .await?;
            return Ok(None);
        }
        let cutoff = coda_core::clock::to_iso(self.store.clock().now() - FRESH_CANDIDATES);
        if finished_at.as_deref().is_some_and(|f| f > cutoff.as_str()) {
            cas(
                WantedState::Unavailable,
                format!(
                    "{reason}; no candidates left, and the list is under 24h old, so no new search yet"
                ),
            )
            .await?;
            return Ok(None);
        }
        let moved = cas(
            WantedState::Wanted,
            format!("{reason}; no candidates left; searching again"),
        )
        .await?;
        if moved && let Some(jobs) = &self.jobs {
            let payload = serde_json::to_string(&SearchJob {
                wanted_id,
                priority: Priority::Background,
            })?;
            jobs.enqueue(search::JOB_KIND, &payload).await?;
        }
        Ok(None)
    }

    async fn next_auto(&self, wanted_id: i64) -> anyhow::Result<Option<i64>> {
        let floor = self.store.auto_grab_floor().await?;
        let (left, _) = self.store.untried_candidates(wanted_id).await?;
        Ok(left
            .iter()
            .find(|c| c.candidate.auto_grab_eligible(floor))
            .map(|c| c.id))
    }

    /// A late answer for a grab that moved on while the call ran (the
    /// compare-and-set from the state it started in failed): the newer state
    /// stands, and nothing else (candidate, wanted item) is touched.
    async fn lost(&self, grab_id: i64) -> anyhow::Result<GrabOutcome> {
        let now = self
            .store
            .get_grab(grab_id)
            .await?
            .map_or_else(|| "deleted".to_string(), |g| g.state);
        tracing::warn!(grab_id, %now, "late slskd answer ignored");
        Ok(GrabOutcome::Refused(format!(
            "grab {grab_id} became {now} while slskd answered; left as is"
        )))
    }

    async fn moved(&self, wanted_id: i64) -> anyhow::Result<GrabOutcome> {
        let now = self
            .store
            .get_wanted(wanted_id)
            .await?
            .map_or_else(|| "deleted".to_string(), |w| w.state);
        Ok(GrabOutcome::Refused(format!(
            "item became {now} before the grab; nothing enqueued"
        )))
    }

    /// Best effort, like every job event: no subscriber is not an error.
    /// Also logged: in the M4 acceptance run a replayed batch's 409 and its
    /// reconcile showed only in slskd's log, never in coda's journal.
    pub(crate) fn emit(&self, grab_id: i64, step: &str, reason: Option<&str>) {
        tracing::info!(grab_id, step, reason, "grab");
        let _ = self.events.send(grab_event(
            grab_id,
            serde_json::json!({
                "step": step, "grab_id": grab_id, "reason": reason,
            }),
        ));
    }
}

pub(crate) fn grab_event(grab_id: i64, detail: serde_json::Value) -> JobEvent {
    JobEvent {
        event_kind: JobEventKind::Progress,
        id: grab_id,
        job_kind: EVENT_KIND.into(),
        attempt: None,
        error: None,
        is_terminal: None,
        detail: Some(detail),
    }
}

/// `coda/<wanted_id>-<8 hex of the batch id> <folder name>`: one relative
/// segment under slskd's download dir, unique per grab, and recognisable in
/// events so soularr's downloads are never mistaken for coda's. The folder
/// name is the last component of the peer's folder, only so the importer's
/// list reads as an album and not as two numbers; the monitor looks a grab
/// up by the leading `<id>-<hex>` and the stored destination, never the name.
pub(crate) fn destination(wanted_id: i64, batch: Uuid, remote_folder: &str) -> String {
    let id = format!("{wanted_id}-{}", &batch.simple().to_string()[..8]);
    match readable_name(remote_folder) {
        Some(name) => format!("coda/{id} {name}"),
        None => format!("coda/{id}"),
    }
}

/// Longest name kept, in characters; paths stay well under filesystem limits.
const NAME_MAX: usize = 80;

/// The last component of a Soulseek path (`\`-separated), with characters
/// that are unsafe in a path segment replaced.
fn readable_name(remote_folder: &str) -> Option<String> {
    let last = remote_folder
        .rsplit(['\\', '/'])
        .find(|s| !s.trim().is_empty())?;
    let cleaned: String = last
        .chars()
        .map(|c| {
            if c.is_control() || ":*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .take(NAME_MAX)
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').trim();
    (!cleaned.is_empty()).then(|| cleaned.to_string())
}

/// Why a grab whose slskd batch has no transfers failed.  Shared with the
/// monitor, which finds such batches among `enqueued` grabs.
pub(crate) const EMPTY_BATCH: &str = "slskd stored this batch but enqueued no files: its enqueue failed (peer unreachable or refused), so nothing will download";

/// slskd's 5xx body when it could not reach the peer (slskd 0.26:
/// "Failed to connect to user ...", "Failed to establish a direct or
/// indirect message connection ...").
fn peer_unreachable(body: &str) -> bool {
    body.contains("Failed to connect to user")
        || body.contains("Failed to establish a direct or indirect message connection")
}

/// An RFC 3339 instant (slskd's `createdAt`, coda's own ISO strings).
fn parse_instant(s: &str) -> Option<SystemTime> {
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(SystemTime::from)
}

fn first_failure(failures: &[EnqueueFailure]) -> String {
    failures.first().map_or_else(
        || "no failure detail".into(),
        |f| format!("{}: {}", f.filename, f.message),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn destination_names_the_album_and_stays_one_safe_segment() {
        let b = Uuid::parse_str("44063318-0000-4000-8000-000000000000").unwrap();
        assert_eq!(
            destination(3764, b, "@@abc\\Music\\Artist - Album (2020)"),
            "coda/3764-44063318 Artist - Album (2020)"
        );
        assert_eq!(destination(1, b, "a/b:c*d"), "coda/1-44063318 b_c_d");
        assert_eq!(destination(1, b, "x\\a:b?c"), "coda/1-44063318 a_b_c");
        assert_eq!(destination(1, b, ""), "coda/1-44063318");
        assert_eq!(destination(1, b, ".."), "coda/1-44063318");
        let long = "é".repeat(200);
        assert_eq!(
            destination(1, b, &long).chars().count(),
            "coda/1-44063318 ".len() + 80
        );
        assert!(crate::monitor::is_grab_segment(
            destination(3764, b, "x\\Artist - Album")
                .strip_prefix("coda/")
                .unwrap()
        ));
    }

    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use axum::Json;
    use axum::extract::{Path, Query, State};
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};
    use axum::routing::{delete, get, post};
    use coda_core::clock::TestClock;
    use coda_core::{NewCandidate, WantedSource};
    use serde_json::{Value, json};

    use super::*;
    use crate::search::tests::{RG, StubCatalog, subject};

    /// A scripted slskd transfer API.  `enqueue` is the status to answer
    /// `POST /transfers/downloads/batches` with; `transfers` is what
    /// `GET /transfers/downloads` and the batch lookup return.
    pub(crate) struct MockTransfers {
        pub enqueue: Mutex<u16>,
        /// Files that fail on a 207.
        pub fail_files: Mutex<Vec<String>>,
        pub batches: Mutex<HashMap<String, Value>>,
        pub events: Mutex<Vec<Value>>,
        pub log: Mutex<Vec<String>>,
        /// Answer the enqueue with a dropped connection, after recording it.
        pub drop_enqueue: Mutex<bool>,
        /// Peers slskd cannot reach: the batch is stored empty, then 500.
        pub offline: Mutex<Vec<String>>,
        /// Any enqueue stores the batch empty and answers a plain 500.
        pub empty_500: Mutex<bool>,
        /// How long the enqueue takes to answer, after the batch is stored.
        pub delay: Mutex<Duration>,
        /// `createdAt` of batches the mock stores.
        pub created_at: Mutex<String>,
        /// Status of `DELETE /files/downloads/directories/{dir}`.
        pub rmdir: Mutex<u16>,
    }

    impl Default for MockTransfers {
        fn default() -> Self {
            Self {
                enqueue: Mutex::new(201),
                fail_files: Mutex::default(),
                batches: Mutex::default(),
                events: Mutex::default(),
                log: Mutex::default(),
                drop_enqueue: Mutex::new(false),
                offline: Mutex::default(),
                empty_500: Mutex::new(false),
                delay: Mutex::new(Duration::ZERO),
                created_at: Mutex::new("2026-01-01T00:00:00Z".into()),
                rmdir: Mutex::new(204),
            }
        }
    }

    impl MockTransfers {
        pub(crate) fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }

        /// Set every transfer of a batch to `state` with `bytes` done.
        pub(crate) fn set_batch(&self, batch_id: &str, f: impl Fn(&mut Value)) {
            let mut b = self.batches.lock().unwrap();
            for t in b
                .get_mut(batch_id)
                .unwrap()
                .get_mut("transfers")
                .unwrap()
                .as_array_mut()
                .unwrap()
            {
                f(t);
            }
        }
    }

    pub(crate) fn transfer(batch_id: &str, user: &str, i: usize, f: &Value) -> Value {
        json!({
            "id": format!("{batch_id}-{i}"), "batchId": batch_id, "username": user,
            "direction": "Download", "filename": f["filename"], "size": f["size"],
            "state": "Queued, Remotely", "bytesTransferred": 0, "placeInQueue": 5,
            "requestedAt": "2026-01-01T00:00:00Z", "averageSpeed": 0.0,
            "bytesRemaining": f["size"], "percentComplete": 0.0
        })
    }

    async fn enqueue(State(m): State<Arc<MockTransfers>>, Json(body): Json<Value>) -> Response {
        let id = body["id"].as_str().unwrap().to_string();
        let user = body["username"].as_str().unwrap().to_string();
        m.log.lock().unwrap().push(format!(
            "POST batches {id} dest={} files={}",
            body["options"]["destination"].as_str().unwrap(),
            body["files"].as_array().unwrap().len()
        ));
        if m.batches.lock().unwrap().contains_key(&id) {
            return (
                StatusCode::CONFLICT,
                "A batch with the same ID already exists",
            )
                .into_response();
        }
        let created = m.created_at.lock().unwrap().clone();
        let delay = *m.delay.lock().unwrap();
        let offline = m.offline.lock().unwrap().contains(&user);
        if offline || *m.empty_500.lock().unwrap() {
            // slskd stores the batch before it contacts the peer, and keeps
            // it, empty, when the enqueue fails.
            m.batches.lock().unwrap().insert(
                id.clone(),
                json!({"id": id, "username": user, "direction": "Download",
                       "createdAt": created, "transfers": []}),
            );
            tokio::time::sleep(delay).await;
            let body = if offline {
                format!("Failed to connect to user {user}: Connection refused (batch Id: {id})")
            } else {
                "boom".into()
            };
            return (StatusCode::INTERNAL_SERVER_ERROR, body).into_response();
        }
        let status = *m.enqueue.lock().unwrap();
        let failing = m.fail_files.lock().unwrap().clone();
        let files = body["files"].as_array().unwrap();
        let (ok, bad): (Vec<_>, Vec<_>) = files.iter().partition(|f| {
            status == 201
                || (status == 207
                    && !failing.contains(&f["filename"].as_str().unwrap().to_string()))
        });
        let transfers: Vec<Value> = ok
            .iter()
            .enumerate()
            .map(|(i, f)| transfer(&id, &user, i, f))
            .collect();
        let batch = json!({"id": id, "username": user, "direction": "Download",
                           "createdAt": created, "transfers": transfers});
        if !transfers.is_empty() {
            m.batches.lock().unwrap().insert(id.clone(), batch.clone());
        }
        tokio::time::sleep(delay).await;
        let dropped = *m.drop_enqueue.lock().unwrap();
        if dropped {
            *m.drop_enqueue.lock().unwrap() = false;
            // The batch landed, the answer did not.
            return (StatusCode::INTERNAL_SERVER_ERROR, "boom").into_response();
        }
        let failures: Vec<Value> = bad
            .iter()
            .map(|f| json!({"filename": f["filename"], "message": "File not shared."}))
            .collect();
        let code = StatusCode::from_u16(status).unwrap();
        match status {
            201 | 207 | 200 => {
                (code, Json(json!({"batch": batch, "failures": failures}))).into_response()
            }
            _ => (code, "nope").into_response(),
        }
    }

    async fn get_batch(State(m): State<Arc<MockTransfers>>, Path(id): Path<String>) -> Response {
        match m.batches.lock().unwrap().get(&id) {
            Some(b) => Json(b.clone()).into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        }
    }

    async fn downloads(State(m): State<Arc<MockTransfers>>) -> Json<Value> {
        let mut by_user: HashMap<String, Vec<Value>> = HashMap::new();
        for b in m.batches.lock().unwrap().values() {
            for t in b["transfers"].as_array().unwrap() {
                if t["removed"] == true {
                    continue;
                }
                by_user
                    .entry(t["username"].as_str().unwrap().into())
                    .or_default()
                    .push(t.clone());
            }
        }
        Json(Value::Array(
            by_user
                .into_iter()
                .map(|(u, files)| json!({"username": u, "directories": [{"directory": "d", "fileCount": files.len(), "files": files}]}))
                .collect(),
        ))
    }

    #[derive(serde::Deserialize)]
    struct Remove {
        remove: bool,
    }

    /// Like slskd 0.26: cancel always, and with `remove=true` hide a
    /// transfer that is already finished from the downloads list.
    async fn cancel(
        State(m): State<Arc<MockTransfers>>,
        Path((user, id)): Path<(String, String)>,
        Query(q): Query<Remove>,
    ) -> StatusCode {
        let verb = if q.remove { "REMOVE" } else { "DELETE" };
        m.log.lock().unwrap().push(format!("{verb} {user}/{id}"));
        for b in m.batches.lock().unwrap().values_mut() {
            for t in b["transfers"].as_array_mut().unwrap() {
                if t["id"] == id.as_str() {
                    let finished = t["state"].as_str().is_some_and(|s| s.contains("Completed"));
                    if q.remove && finished {
                        t["removed"] = json!(true);
                    } else if !finished {
                        t["state"] = json!("Completed, Cancelled");
                    }
                }
            }
        }
        StatusCode::NO_CONTENT
    }

    /// Logs the folder slskd would delete, decoded from the base64 segment.
    async fn rmdir(State(m): State<Arc<MockTransfers>>, Path(dir): Path<String>) -> StatusCode {
        use base64::Engine;
        let path = base64::engine::general_purpose::STANDARD
            .decode(&dir)
            .unwrap();
        m.log
            .lock()
            .unwrap()
            .push(format!("RMDIR {}", String::from_utf8(path).unwrap()));
        StatusCode::from_u16(*m.rmdir.lock().unwrap()).unwrap()
    }

    #[derive(serde::Deserialize)]
    struct Page {
        offset: usize,
        limit: usize,
    }

    async fn events(State(m): State<Arc<MockTransfers>>, Query(p): Query<Page>) -> Json<Value> {
        m.log
            .lock()
            .unwrap()
            .push(format!("GET events {} {}", p.offset, p.limit));
        let ev = m.events.lock().unwrap();
        Json(Value::Array(
            ev.iter().skip(p.offset).take(p.limit).cloned().collect(),
        ))
    }

    pub(crate) async fn serve_transfers(mock: MockTransfers) -> (String, Arc<MockTransfers>) {
        let mock = Arc::new(mock);
        let app = axum::Router::new()
            .route("/api/v0/transfers/downloads/batches", post(enqueue))
            .route("/api/v0/transfers/downloads/batches/{id}", get(get_batch))
            .route("/api/v0/transfers/downloads", get(downloads))
            .route("/api/v0/transfers/downloads/{user}/{id}", delete(cancel))
            .route("/api/v0/files/downloads/directories/{dir}", delete(rmdir))
            .route("/api/v0/events", get(events))
            .with_state(mock.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, mock)
    }

    pub(crate) fn files_json(n: usize, folder: &str) -> String {
        let files: Vec<Value> = (1..=n)
            .map(|i| json!({"filename": format!("{folder}\\{i:02} Track.flac"), "size": 1000 * i, "code": 1, "extension": "flac", "isLocked": false}))
            .collect();
        serde_json::to_string(&files).unwrap()
    }

    pub(crate) fn cand(user: &str, score: f64, verdict: &str, files: String) -> NewCandidate {
        NewCandidate {
            username: user.into(),
            remote_folder: format!("@@{user}\\Music\\Album"),
            files,
            score,
            score_breakdown: "{}".into(),
            reasons: "[]".into(),
            matched_release_mbid: Some(crate::search::tests::RELEASE.into()),
            verdict: verdict.into(),
        }
    }

    pub(crate) struct Fx {
        pub g: Grabber<StubCatalog>,
        pub wanted: i64,
        pub cands: Vec<i64>,
        pub mock: Arc<MockTransfers>,
        pub clock: Arc<TestClock>,
    }

    /// A wanted item in `candidates` with the given stored candidates (in
    /// the order given) on one finished attempt.
    pub(crate) async fn add_album(store: &Store, rg: &str, cands: &[NewCandidate]) -> i64 {
        store
            .add_wanted(rg, WantedSource::Manual, None)
            .await
            .unwrap();
        let wanted = store.list_wanted("wanted", 1).await.unwrap()[0].id;
        let attempt = store.add_attempt(wanted, &store.now_iso()).await.unwrap();
        let result = coda_core::AttemptResult {
            outcome: "candidates".into(),
            reason: None,
            queries: vec![],
            slskd_search_ids: vec![],
            response_count: 0,
            file_count: 0,
        };
        store
            .finish_attempt(attempt, &store.now_iso(), &result, cands)
            .await
            .unwrap();
        for (from, to) in [
            (WantedState::Wanted, WantedState::Searching),
            (WantedState::Searching, WantedState::Candidates),
        ] {
            store
                .set_wanted_state_if(wanted, from, to, "t", "test")
                .await
                .unwrap();
        }
        wanted
    }

    /// One such item, and a grabber whose slskd is the mock.
    pub(crate) async fn fixture(mock: MockTransfers, cands: Vec<NewCandidate>) -> Fx {
        let dir = std::env::temp_dir().join(format!("coda-grab-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let clock = Arc::new(TestClock::fixed(
            std::time::UNIX_EPOCH + Duration::from_secs(1_790_000_000),
        ));
        let store = Store::open_with_clock(dir.join("coda.db"), clock.clone())
            .await
            .unwrap();
        let wanted = add_album(&store, RG, &cands).await;
        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM candidate ORDER BY id")
            .fetch_all(store.pool())
            .await
            .unwrap();
        let (url, mock) = serve_transfers(mock).await;
        let slskd = SlskdClient::new(url, "k");
        let g = Grabber {
            gate: WriteGate::new(store.pool().clone(), slskd.clone()),
            slskd,
            store: store.clone(),
            catalog: StubCatalog {
                owned: false,
                subject: Some(subject()),
                pause_in: None,
                owned_delay: Duration::ZERO,
            },
            jobs: Some(JobQueue::new(store.clone())),
            events: JobQueue::new(store).event_sender(),
            in_flight: InFlight::default(),
            download_dir: None,
            starting: Arc::default(),
        };
        Fx {
            g,
            wanted,
            cands: ids,
            mock,
            clock,
        }
    }

    pub(crate) async fn state(g: &Grabber<StubCatalog>, id: i64) -> String {
        g.store.get_wanted(id).await.unwrap().unwrap().state
    }

    async fn verdicts(g: &Grabber<StubCatalog>) -> Vec<String> {
        sqlx::query_scalar("SELECT verdict FROM candidate ORDER BY id")
            .fetch_all(g.store.pool())
            .await
            .unwrap()
    }

    fn three() -> Vec<NewCandidate> {
        vec![
            cand(
                "alice",
                0.95,
                "auto_grab",
                files_json(3, "@@alice\\Music\\Album"),
            ),
            cand(
                "bob",
                0.90,
                "auto_grab",
                files_json(3, "@@bob\\Music\\Album"),
            ),
            cand(
                "carol",
                0.60,
                "below_floor",
                files_json(3, "@@carol\\Music\\Album"),
            ),
        ]
    }

    #[tokio::test]
    async fn manual_grab_201_records_the_row_first_and_enqueues_once() {
        let fx = fixture(MockTransfers::default(), three()).await;
        let out = fx.g.grab(fx.cands[2], GrabMode::Manual).await.unwrap();
        let GrabOutcome::Enqueued { grab_id } = out else {
            panic!("{out:?}")
        };
        let grab = fx.g.store.get_grab(grab_id).await.unwrap().unwrap();
        assert_eq!(grab.state, "enqueued");
        assert_eq!(grab.candidate_id, fx.cands[2]);
        assert_eq!(
            grab.destination,
            format!(
                "coda/{}-{} Album",
                fx.wanted,
                &grab.batch_id.replace('-', "")[..8]
            )
        );
        assert_eq!(
            fx.mock.log(),
            [format!(
                "POST batches {} dest={} files=3",
                grab.batch_id, grab.destination
            )]
        );
        assert_eq!(state(&fx.g, fx.wanted).await, "grabbing");
        assert_eq!(verdicts(&fx.g).await[2], "manual_grab");
        let outcome: String = sqlx::query_scalar("SELECT outcome FROM attempt")
            .fetch_one(fx.g.store.pool())
            .await
            .unwrap();
        assert_eq!(outcome, "grabbed");
        // A second grab while one is active is refused without a POST.
        let again = fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        assert!(matches!(again, GrabOutcome::Refused(_)), "{again:?}");
        assert_eq!(fx.mock.log().len(), 1);
    }

    #[tokio::test]
    async fn auto_grab_needs_the_floor_which_starts_unreachable() {
        let fx = fixture(MockTransfers::default(), three()).await;
        assert_eq!(fx.g.auto_grab(fx.wanted).await.unwrap(), None);
        let out = fx.g.grab(fx.cands[0], GrabMode::Auto).await.unwrap();
        assert!(
            matches!(&out, GrabOutcome::Refused(m) if m.contains(">= 2")),
            "{out:?}"
        );
        assert!(fx.mock.log().is_empty());
        fx.g.store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.8")
            .await
            .unwrap();
        let out = fx.g.auto_grab(fx.wanted).await.unwrap().unwrap();
        assert!(matches!(out, GrabOutcome::Enqueued { .. }), "{out:?}");
        // The best one, and its verdict stays auto_grab.
        let g = &fx.g.store.grabs_for_wanted(fx.wanted).await.unwrap()[0];
        assert_eq!(g.candidate_id, fx.cands[0]);
        assert_eq!(verdicts(&fx.g).await[0], "auto_grab");
    }

    /// A stored verdict reflects the floor at search time; lowering the
    /// floor must reach candidates already stored as `below_floor`, except
    /// those without duration evidence.
    #[tokio::test]
    async fn lowering_the_floor_reaches_stored_below_floor_candidates() {
        let no_lengths = NewCandidate {
            reasons: r#"[{"code":"no_duration_evidence","detail":"","delta":0.0}]"#.into(),
            ..cand(
                "dora",
                0.995,
                "below_floor",
                files_json(3, "@@dora\\Music\\Album"),
            )
        };
        let fx = fixture(
            MockTransfers::default(),
            vec![
                no_lengths,
                cand(
                    "erin",
                    0.989,
                    "below_floor",
                    files_json(3, "@@erin\\Music\\Album"),
                ),
                cand(
                    "finn",
                    0.90,
                    "below_floor",
                    files_json(3, "@@finn\\Music\\Album"),
                ),
            ],
        )
        .await;
        let store = &fx.g.store;
        store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.99")
            .await
            .unwrap();
        assert_eq!(
            fx.g.auto_grab(fx.wanted).await.unwrap(),
            None,
            "0.989 < 0.99"
        );
        assert!(
            store
                .wanted_awaiting_auto_grab(0.99)
                .await
                .unwrap()
                .is_empty()
        );

        store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.95")
            .await
            .unwrap();
        assert_eq!(
            store.wanted_awaiting_auto_grab(0.95).await.unwrap(),
            [(fx.wanted, 6000)]
        );
        let out = fx.g.grab(fx.cands[0], GrabMode::Auto).await.unwrap();
        assert!(
            matches!(&out, GrabOutcome::Refused(m) if m.contains("duration evidence")),
            "{out:?}"
        );
        let out = fx.g.auto_grab(fx.wanted).await.unwrap().unwrap();
        assert!(matches!(out, GrabOutcome::Enqueued { .. }), "{out:?}");
        let g = &store.grabs_for_wanted(fx.wanted).await.unwrap()[0];
        assert_eq!(g.candidate_id, fx.cands[1]);
        assert_eq!(
            verdicts(&fx.g).await,
            ["below_floor", "auto_grab", "below_floor"]
        );
    }

    #[tokio::test]
    async fn auto_grab_waits_at_the_limits_and_manual_grabs_ignore_them() {
        let fx = fixture(MockTransfers::default(), three()).await;
        let store = &fx.g.store;
        store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.8")
            .await
            .unwrap();
        store
            .set_setting(coda_core::MAX_AUTO_GRABS_PER_DAY_KEY, "0")
            .await
            .unwrap();
        let out = fx.g.auto_grab(fx.wanted).await.unwrap().unwrap();
        assert!(
            matches!(&out, GrabOutcome::Refused(m) if m.contains("limit reached")),
            "{out:?}"
        );
        assert!(fx.mock.log().is_empty());
        assert_eq!(state(&fx.g, fx.wanted).await, "candidates");
        // The deferred item is findable once there is room.
        assert_eq!(
            store.wanted_awaiting_auto_grab(0.8).await.unwrap(),
            [(fx.wanted, 6000)]
        );

        // A person is not rate-limited.
        let out = fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        assert!(matches!(out, GrabOutcome::Enqueued { .. }), "{out:?}");
    }

    #[tokio::test]
    async fn daily_budget_counts_auto_grabs_and_frees_up_after_a_day() {
        let fx = fixture(MockTransfers::default(), three()).await;
        let store = &fx.g.store;
        store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.8")
            .await
            .unwrap();
        store
            .set_setting(coda_core::MAX_AUTO_GRABS_PER_DAY_KEY, "1")
            .await
            .unwrap();
        assert_eq!(fx.g.auto_capacity().await.unwrap(), 1);
        fx.g.auto_grab(fx.wanted).await.unwrap();
        // One in flight (max 2) and one started today (max 1).
        assert_eq!(fx.g.auto_capacity().await.unwrap(), 0);
        fx.clock.advance(FRESH_CANDIDATES + Duration::from_secs(60));
        assert_eq!(fx.g.auto_capacity().await.unwrap(), 1);
        store
            .set_setting(coda_core::MAX_ACTIVE_GRABS_KEY, "1")
            .await
            .unwrap();
        assert_eq!(fx.g.auto_capacity().await.unwrap(), 0, "still downloading");

        // No daily limit: only the simultaneous cap applies.
        store
            .set_setting(coda_core::MAX_AUTO_GRABS_PER_DAY_KEY, coda_core::NO_LIMIT)
            .await
            .unwrap();
        store
            .set_setting(coda_core::MAX_ACTIVE_GRABS_KEY, "3")
            .await
            .unwrap();
        assert_eq!(fx.g.auto_capacity().await.unwrap(), 2);
    }

    #[tokio::test]
    async fn pause_is_respected_before_any_write() {
        let fx = fixture(MockTransfers::default(), three()).await;
        fx.g.store.set_acquisition_paused(true).await.unwrap();
        let out = fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        assert_eq!(out, GrabOutcome::Refused("acquisition is paused".into()));
        assert!(fx.mock.log().is_empty());
        assert_eq!(state(&fx.g, fx.wanted).await, "candidates");
        assert!(
            fx.g.store
                .grabs_for_wanted(fx.wanted)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn owned_at_grab_time_enqueues_nothing() {
        let mut fx = fixture(MockTransfers::default(), three()).await;
        fx.g.catalog.owned = true;
        let out = fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        assert!(matches!(out, GrabOutcome::Owned(_)), "{out:?}");
        assert_eq!(state(&fx.g, fx.wanted).await, "owned");
        assert!(fx.mock.log().is_empty());
    }

    #[tokio::test]
    async fn all_failed_200_supersedes_and_moves_to_the_next_auto_candidate() {
        let fx = fixture(
            MockTransfers {
                enqueue: Mutex::new(200),
                ..Default::default()
            },
            three(),
        )
        .await;
        fx.g.store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.8")
            .await
            .unwrap();
        let out = fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        // alice failed, bob (auto) was tried and failed too; carol is below
        // the floor, so the item waits for a person.
        assert!(
            matches!(&out, GrabOutcome::Failed { next: None, reason, .. } if reason.contains("none of 3")),
            "{out:?}"
        );
        assert_eq!(fx.mock.log().len(), 2);
        assert_eq!(
            verdicts(&fx.g).await,
            ["superseded", "superseded", "below_floor"]
        );
        assert_eq!(state(&fx.g, fx.wanted).await, "candidates");
        let reasons: String = sqlx::query_scalar("SELECT reasons FROM candidate WHERE id = ?1")
            .bind(fx.cands[0])
            .fetch_one(fx.g.store.pool())
            .await
            .unwrap();
        assert!(reasons.contains("File not shared."), "{reasons}");
    }

    #[tokio::test]
    async fn partial_207_cancels_what_was_enqueued() {
        let fx = fixture(
            MockTransfers {
                enqueue: Mutex::new(207),
                fail_files: Mutex::new(vec!["@@carol\\Music\\Album\\02 Track.flac".into()]),
                ..Default::default()
            },
            three(),
        )
        .await;
        let out = fx.g.grab(fx.cands[2], GrabMode::Manual).await.unwrap();
        let GrabOutcome::Failed {
            grab_id, reason, ..
        } = out
        else {
            panic!("{out:?}")
        };
        assert!(reason.contains("2 of 3"), "{reason}");
        let grab = fx.g.store.get_grab(grab_id).await.unwrap().unwrap();
        assert_eq!(grab.state, "failed");
        let log = fx.mock.log();
        assert_eq!(
            log[1..],
            [
                format!("DELETE carol/{}-0", grab.batch_id),
                format!("DELETE carol/{}-1", grab.batch_id)
            ]
        );
        // alice and bob are untried auto_grab candidates but the floor is
        // unreachable, so the item waits for a person.
        assert_eq!(state(&fx.g, fx.wanted).await, "candidates");
    }

    #[tokio::test]
    async fn conflict_409_is_reconciled_never_retried() {
        let fx = fixture(
            MockTransfers {
                drop_enqueue: Mutex::new(true),
                ..Default::default()
            },
            three(),
        )
        .await;
        // The POST lands but the answer is lost: the row stays pending.
        let out = fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        let GrabOutcome::Pending { grab_id, .. } = out else {
            panic!("{out:?}")
        };
        assert_eq!(
            fx.g.store.get_grab(grab_id).await.unwrap().unwrap().state,
            "pending"
        );
        // Resubmitting the same row: slskd says 409, coda reconciles.
        let out = fx.g.submit(grab_id).await.unwrap();
        assert_eq!(out, GrabOutcome::Enqueued { grab_id });
        let grab = fx.g.store.get_grab(grab_id).await.unwrap().unwrap();
        assert_eq!(grab.state, "enqueued");
        assert!(grab.reason.unwrap().contains("409"));
        assert_eq!(fx.mock.log().len(), 2, "one resubmit, no further retry");
        assert_eq!(fx.mock.batches.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn rejected_request_keeps_the_candidate() {
        let fx = fixture(
            MockTransfers {
                enqueue: Mutex::new(400),
                ..Default::default()
            },
            three(),
        )
        .await;
        let out = fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        assert!(
            matches!(out, GrabOutcome::Failed { next: None, .. }),
            "{out:?}"
        );
        assert_eq!(verdicts(&fx.g).await[0], "auto_grab");
        assert_eq!(state(&fx.g, fx.wanted).await, "candidates");
    }

    #[tokio::test]
    async fn exhausted_fresh_list_waits_without_a_new_search() {
        let fx = fixture(
            MockTransfers {
                enqueue: Mutex::new(200),
                ..Default::default()
            },
            vec![cand(
                "alice",
                0.95,
                "auto_grab",
                files_json(2, "@@alice\\Music\\Album"),
            )],
        )
        .await;
        fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        assert_eq!(state(&fx.g, fx.wanted).await, "unavailable");
        let searches: i64 = sqlx::query_scalar("SELECT count(*) FROM job WHERE kind = 'search'")
            .fetch_one(fx.g.store.pool())
            .await
            .unwrap();
        assert_eq!(searches, 0);
    }

    #[tokio::test]
    async fn exhausted_stale_list_searches_again() {
        let fx = fixture(
            MockTransfers {
                enqueue: Mutex::new(200),
                ..Default::default()
            },
            vec![cand(
                "alice",
                0.95,
                "auto_grab",
                files_json(2, "@@alice\\Music\\Album"),
            )],
        )
        .await;
        fx.clock.advance(FRESH_CANDIDATES + Duration::from_secs(60));
        fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        assert_eq!(state(&fx.g, fx.wanted).await, "wanted");
        let payload: String = sqlx::query_scalar("SELECT payload FROM job WHERE kind = 'search'")
            .fetch_one(fx.g.store.pool())
            .await
            .unwrap();
        assert_eq!(
            payload,
            format!(r#"{{"wanted_id":{},"priority":"background"}}"#, fx.wanted)
        );
    }

    async fn grab_row(g: &Grabber<StubCatalog>, id: i64) -> Grab {
        g.store.get_grab(id).await.unwrap().unwrap()
    }

    /// Wait until the mock has logged `n` POSTs.
    pub(crate) async fn posts(mock: &MockTransfers, n: usize) {
        for _ in 0..200 {
            if mock.log().iter().filter(|l| l.starts_with("POST")).count() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no POST: {:?}", mock.log());
    }

    #[tokio::test]
    async fn unreachable_peer_500_fails_and_moves_to_the_next_candidate() {
        let fx = fixture(
            MockTransfers {
                offline: Mutex::new(vec!["alice".into()]),
                ..Default::default()
            },
            three(),
        )
        .await;
        fx.g.store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.8")
            .await
            .unwrap();
        let out = fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        let GrabOutcome::Enqueued { grab_id } = out else {
            panic!("{out:?}")
        };
        let grabs = fx.g.store.grabs_for_wanted(fx.wanted).await.unwrap();
        let alice = grabs
            .iter()
            .find(|g| g.candidate_id == fx.cands[0])
            .unwrap();
        // Not left pending: a resubmit could only 409 on the empty batch.
        assert_eq!(
            (alice.state.as_str(), alice.reason.as_deref()),
            ("failed", Some("peer alice unreachable"))
        );
        assert_eq!(grab_row(&fx.g, grab_id).await.candidate_id, fx.cands[1]);
        assert_eq!(grab_row(&fx.g, grab_id).await.state, "enqueued");
        assert_eq!(
            verdicts(&fx.g).await,
            ["superseded", "auto_grab", "below_floor"]
        );
        assert_eq!(state(&fx.g, fx.wanted).await, "grabbing");
    }

    #[tokio::test]
    async fn conflict_on_an_empty_batch_waits_while_young_then_fails() {
        let fx = fixture(
            MockTransfers {
                empty_500: Mutex::new(true),
                ..Default::default()
            },
            three(),
        )
        .await;
        *fx.mock.created_at.lock().unwrap() = coda_core::clock::to_iso(fx.g.store.clock().now());
        // A plain 500: the batch may exist, so the row stays pending.
        let out = fx.g.grab(fx.cands[2], GrabMode::Manual).await.unwrap();
        let GrabOutcome::Pending { grab_id, .. } = out else {
            panic!("{out:?}")
        };
        let before = grab_row(&fx.g, grab_id).await;
        assert_eq!(before.state, "pending");
        // 409 on a batch with no files, created just now: maybe in flight.
        let out = fx.g.submit(grab_id).await.unwrap();
        assert!(matches!(out, GrabOutcome::Pending { .. }), "{out:?}");
        let g = grab_row(&fx.g, grab_id).await;
        assert_eq!((g.state, g.reason), ("pending".to_string(), before.reason));
        // Older than the margin: that enqueue failed.
        fx.clock.advance(RESUBMIT_AFTER + Duration::from_secs(1));
        let out = fx.g.submit(grab_id).await.unwrap();
        assert!(
            matches!(&out, GrabOutcome::Failed { reason, next: None, .. } if reason == EMPTY_BATCH),
            "{out:?}"
        );
        let g = grab_row(&fx.g, grab_id).await;
        assert_eq!(
            (g.state.as_str(), g.reason.as_deref()),
            ("failed", Some(EMPTY_BATCH))
        );
        assert_eq!(
            verdicts(&fx.g).await,
            ["auto_grab", "auto_grab", "superseded"]
        );
        // Back to the person: the auto floor is unreachable.
        assert_eq!(state(&fx.g, fx.wanted).await, "candidates");
        let outcome: Option<String> = sqlx::query_scalar("SELECT outcome FROM attempt")
            .fetch_one(fx.g.store.pool())
            .await
            .unwrap();
        assert_eq!(outcome.as_deref(), Some("candidates"), "never grabbed");
    }

    #[tokio::test]
    async fn submit_refuses_a_grab_already_in_flight() {
        let fx = fixture(
            MockTransfers {
                delay: Mutex::new(Duration::from_millis(300)),
                ..Default::default()
            },
            three(),
        )
        .await;
        let g = fx.g.clone();
        let cand = fx.cands[0];
        let first = tokio::spawn(async move { g.grab(cand, GrabMode::Manual).await });
        posts(&fx.mock, 1).await;
        let id = fx.g.store.grabs_for_wanted(fx.wanted).await.unwrap()[0].id;
        assert!(fx.g.in_flight.contains(id));
        let out = fx.g.submit(id).await.unwrap();
        assert!(
            matches!(&out, GrabOutcome::Refused(m) if m.contains("in flight")),
            "{out:?}"
        );
        assert_eq!(
            first.await.unwrap().unwrap(),
            GrabOutcome::Enqueued { grab_id: id }
        );
        assert!(
            !fx.g.in_flight.contains(id),
            "released when the call returns"
        );
        assert_eq!(fx.mock.log().len(), 1);
    }

    /// A late answer must not overwrite the state the row moved to while the
    /// POST ran: neither the 201 path nor the failure path.
    #[tokio::test]
    async fn late_answers_do_not_overwrite_a_newer_state() {
        for offline in [false, true] {
            let fx = fixture(
                MockTransfers {
                    delay: Mutex::new(Duration::from_millis(300)),
                    offline: Mutex::new(if offline {
                        vec!["alice".into()]
                    } else {
                        vec![]
                    }),
                    ..Default::default()
                },
                three(),
            )
            .await;
            let g = fx.g.clone();
            let cand = fx.cands[0];
            let call = tokio::spawn(async move { g.grab(cand, GrabMode::Manual).await });
            posts(&fx.mock, 1).await;
            let id = fx.g.store.grabs_for_wanted(fx.wanted).await.unwrap()[0].id;
            assert!(
                fx.g.store
                    .set_grab_state_if(id, "pending", "cancelled", Some("by hand"))
                    .await
                    .unwrap()
            );
            let out = call.await.unwrap().unwrap();
            assert!(
                matches!(&out, GrabOutcome::Refused(m) if m.contains("became cancelled")),
                "{offline}: {out:?}"
            );
            let row = grab_row(&fx.g, id).await;
            assert_eq!(
                (row.state.as_str(), row.reason.as_deref()),
                ("cancelled", Some("by hand")),
                "{offline}"
            );
            // Nothing downstream moved: candidate kept, attempt not grabbed.
            assert_eq!(verdicts(&fx.g).await[0], "auto_grab", "{offline}");
            let outcome: Option<String> = sqlx::query_scalar("SELECT outcome FROM attempt")
                .fetch_one(fx.g.store.pool())
                .await
                .unwrap();
            assert_eq!(outcome.as_deref(), Some("candidates"), "{offline}");
        }
    }

    // ------------------------------------------------------- disk space

    /// A candidate of one file of `size` bytes.
    pub(crate) fn sized(user: &str, size: u64) -> NewCandidate {
        let files = json!([{"filename": format!("@@{user}\\A\\01.flac"), "size": size, "code": 1}]);
        cand(user, 0.95, "auto_grab", files.to_string())
    }

    /// Fits on the disk once, but not twice.
    fn most_of_the_disk() -> u64 {
        coda_core::disk_space::available_bytes(&std::env::temp_dir()).unwrap() / 3 * 2
    }

    pub(crate) async fn set_disk_floor(store: &Store, bytes: u64) {
        store
            .set_setting(coda_core::disk_space::DISK_FLOOR_KEY, &bytes.to_string())
            .await
            .unwrap();
    }

    /// Auto-grab on, a readable download directory, and no floor under it.
    pub(crate) async fn space_checked(cands: Vec<NewCandidate>) -> Fx {
        let mut fx = fixture(MockTransfers::default(), cands).await;
        fx.g.download_dir = Some(std::env::temp_dir());
        set_disk_floor(&fx.g.store, 0).await;
        fx.g.store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.8")
            .await
            .unwrap();
        fx
    }

    async fn assert_waits_for_space(fx: &Fx, out: &GrabOutcome) {
        assert!(
            matches!(out, GrabOutcome::Refused(r) if r.starts_with("not enough disk space for ")),
            "{out:?}"
        );
        assert_eq!(state(&fx.g, fx.wanted).await, "candidates");
    }

    #[tokio::test]
    async fn a_grab_that_does_not_fit_writes_nothing_and_blames_nobody() {
        let mut fx = space_checked(three()).await;
        set_disk_floor(&fx.g.store, 1 << 62).await;
        // Were beets asked first, the item would become owned.
        fx.g.catalog.owned = true;
        let manual = fx.g.grab(fx.cands[2], GrabMode::Manual).await.unwrap();
        assert_waits_for_space(&fx, &manual).await;
        let auto = fx.g.auto_grab(fx.wanted).await.unwrap().unwrap();
        assert_waits_for_space(&fx, &auto).await;
        let grabs = fx.g.store.grabs_for_wanted(fx.wanted).await.unwrap();
        assert!(grabs.is_empty(), "{grabs:?}");
        assert!(fx.mock.log().is_empty(), "{:?}", fx.mock.log());
        assert_eq!(
            verdicts(&fx.g).await,
            ["auto_grab", "auto_grab", "below_floor"]
        );
        assert_eq!(fx.g.store.auto_grabs_since("").await.unwrap(), 0);

        fx.g.catalog.owned = false;
        set_disk_floor(&fx.g.store, 0).await;
        let out = fx.g.auto_grab(fx.wanted).await.unwrap().unwrap();
        assert!(matches!(out, GrabOutcome::Enqueued { .. }), "{out:?}");
    }

    #[tokio::test]
    async fn next_candidate_that_does_not_fit_leaves_the_item_in_candidates() {
        let fx = space_checked(vec![sized("alice", 1000), sized("bob", 1 << 60)]).await;
        *fx.mock.offline.lock().unwrap() = vec!["alice".into()];
        let out = fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        assert_waits_for_space(&fx, &out).await;
        assert_eq!(verdicts(&fx.g).await, ["superseded", "auto_grab"]);
        assert_eq!(
            fx.g.store.grabs_for_wanted(fx.wanted).await.unwrap().len(),
            1
        );
    }

    /// A later search that found nothing must not hide the item from the
    /// sweep, or nothing would ever try it again.
    #[tokio::test]
    async fn an_item_waiting_for_space_is_swept_after_an_empty_search() {
        let fx = space_checked(vec![sized("alice", 1000), sized("bob", 1 << 60)]).await;
        let store = &fx.g.store;
        let empty = store
            .add_attempt(fx.wanted, "2099-01-01T00:00:00Z")
            .await
            .unwrap();
        let result = coda_core::AttemptResult {
            outcome: "no_results".into(),
            reason: None,
            queries: vec![],
            slskd_search_ids: vec![],
            response_count: 0,
            file_count: 0,
        };
        store
            .finish_attempt(empty, "2099-01-01T00:01:00Z", &result, &[])
            .await
            .unwrap();
        *fx.mock.offline.lock().unwrap() = vec!["alice".into()];
        let out = fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        assert_waits_for_space(&fx, &out).await;
        assert_eq!(
            store.wanted_awaiting_auto_grab(0.8).await.unwrap(),
            [(fx.wanted, 1 << 60)]
        );
    }

    /// slskd may be downloading the batch, so its space stays taken and its
    /// resubmit goes out however full the disk is.
    #[tokio::test]
    async fn a_lost_answer_still_reserves_its_space() {
        let fx = space_checked(vec![sized("alice", most_of_the_disk())]).await;
        let other = sized("bob", most_of_the_disk());
        let other = add_album(&fx.g.store, &Uuid::new_v4().to_string(), &[other]).await;
        *fx.mock.drop_enqueue.lock().unwrap() = true;
        let out = fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        let GrabOutcome::Pending { grab_id, .. } = out else {
            panic!("{out:?}")
        };
        let out = fx.g.auto_grab(other).await.unwrap().unwrap();
        assert!(
            matches!(&out, GrabOutcome::Refused(r) if r.starts_with("not enough disk space")),
            "{out:?}"
        );
        set_disk_floor(&fx.g.store, 1 << 62).await;
        assert_eq!(
            fx.g.submit(grab_id).await.unwrap(),
            GrabOutcome::Enqueued { grab_id }
        );
    }

    #[tokio::test]
    async fn concurrent_grabs_cannot_both_take_the_last_space() {
        let mut fx = space_checked(vec![sized("alice", most_of_the_disk())]).await;
        let other = sized("bob", most_of_the_disk());
        let other = add_album(&fx.g.store, &Uuid::new_v4().to_string(), &[other]).await;
        // Between the space check and the insert: time for the other to look.
        fx.g.catalog.owned_delay = Duration::from_millis(100);
        let clone = fx.g.clone();
        let (a, b) = tokio::join!(fx.g.auto_grab(fx.wanted), clone.auto_grab(other));
        let outs = [a.unwrap().unwrap(), b.unwrap().unwrap()];
        let count = |f: fn(&GrabOutcome) -> bool| outs.iter().filter(|o| f(o)).count();
        assert_eq!(
            (
                count(|o| matches!(o, GrabOutcome::Enqueued { .. })),
                count(|o| matches!(o, GrabOutcome::Refused(_)))
            ),
            (1, 1),
            "{outs:?}"
        );
    }

    #[tokio::test]
    async fn an_unreadable_download_dir_stops_grabs_and_an_unset_one_does_not() {
        use std::os::unix::fs::PermissionsExt;
        let mut fx = space_checked(three()).await;
        let dir = std::env::temp_dir().join(format!("coda-space-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("file");
        std::fs::write(&file, b"x").unwrap();
        let closed = dir.join("closed");
        std::fs::create_dir(&closed).unwrap();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o600)).unwrap();
        for (path, why) in [
            (dir.join("missing"), "No such file or directory"),
            (file, "Not a directory"),
            (closed, "Permission denied"),
        ] {
            fx.g.download_dir = Some(path.clone());
            let out = fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
            let named = format!("CODA_DOWNLOAD_DIR ({}): {why}", path.display());
            assert!(
                matches!(&out, GrabOutcome::Refused(r) if r.contains(&named)),
                "{out:?}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();

        set_disk_floor(&fx.g.store, 1 << 62).await;
        fx.g.download_dir = None;
        let out = fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        assert!(matches!(out, GrabOutcome::Enqueued { .. }), "{out:?}");
    }
}
