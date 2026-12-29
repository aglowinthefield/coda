//! The acquisition monitor (plan §Stage 5; issues #19, #20, #21): one loop
//! that, every 15 seconds,
//!
//! 1. resubmits `pending` grabs whose POST is not running (a crash between
//!    insert and POST, or a POST with no answer),
//! 2. reads slskd's `/events` from a persisted cursor (Loop B) for
//!    `DownloadDirectoryComplete` under coda's own destinations,
//! 3. polls `/transfers/downloads` (Loop A) into each grab's bytes, state
//!    and progress timestamps, and broadcasts them on `/api/events`,
//! 4. runs the stall watchdog, cancelling and re-sourcing stuck grabs,
//! 5. hands finished albums to the configured importer and retries the
//!    hand-offs that have no answer yet.
//!
//! One tick, in that order, rather than separate tasks: each step reads what
//! the previous one wrote (an event names the folder before the poll marks
//! the grab downloaded), and a single writer means no two steps race on the
//! same grab row.  Everything a step needs survives a restart in coda.db:
//! grab rows, the event cursor, handoff rows.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::Context;
use coda_core::{Grab, Handoff, WantedState};
use coda_slskd::{DirectoryDelete, EventRecord, Transfer, UserTransfers};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::grab::{EMPTY_BATCH, GrabMode, GrabOutcome, Grabber, RESUBMIT_AFTER, grab_event};
use crate::importer::{ImportOutcome, ImportRequest, PathMap, map_path};
use crate::importer_settings::ImporterSlot;
use crate::search::Catalog;

/// Hand-offs in a row the importer may be unavailable for before a pass ends.
const MAX_OUTAGES_PER_PASS: u32 = 3;

pub(crate) const POLL: Duration = Duration::from_secs(15);
/// Plan §Stage 5: no byte progress for 30 minutes is a stall, unless every
/// transfer is queued and the queue is moving.
pub(crate) const STALL_AFTER: Duration = Duration::from_secs(30 * 60);
const ACTOR: &str = "monitor";
const CURSOR: &str = "slskd.events";
const EVENT_PAGE: u32 = 200;
/// slskd keeps every event; on a first run (no cursor) read back this far
/// and no further.  Older events cannot name a grab coda.db knows about.
const EVENT_SCAN_LIMIT: u32 = 5_000;

#[derive(Clone)]
pub(crate) struct Monitor<C> {
    pub grabber: Grabber<C>,
    /// Read on every pass, so the settings page takes effect without a
    /// restart.  No importer: finished grabs wait as `downloaded`.
    pub importer: ImporterSlot,
    pub stall_after: Duration,
}

/// Where `/events` reading stopped: the newest timestamp seen and every id
/// at that timestamp, so an equal-timestamp event is neither lost nor
/// handled twice.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
struct Cursor {
    /// RFC 3339.  Compared as instants, never as strings: slskd trims
    /// trailing zeros from the fraction, so the strings do not sort.
    timestamp: String,
    ids: Vec<String>,
}

fn instant(s: &str) -> anyhow::Result<OffsetDateTime> {
    OffsetDateTime::parse(s, &Rfc3339).with_context(|| format!("timestamp {s:?}"))
}

impl<C: Catalog + Clone + Send + Sync + 'static> Monitor<C> {
    pub(crate) async fn run(self, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        tracing::info!(
            importer = self.importer.get().name(),
            "acquisition monitor started"
        );
        loop {
            if let Err(e) = self.tick().await {
                tracing::warn!("acquisition monitor: {e:#}");
            }
            tokio::select! {
                () = tokio::time::sleep(POLL) => {}
                _ = shutdown.changed() => return,
            }
        }
    }

    /// One pass of every step.  A failing step does not stop the others;
    /// the first error is returned after all have run.
    pub(crate) async fn tick(&self) -> anyhow::Result<()> {
        let mut first = None;
        let mut note = |r: anyhow::Result<()>, step: &str| {
            if let Err(e) = r {
                let e = e.context(step.to_string());
                tracing::warn!("{e:#}");
                first.get_or_insert(e);
            }
        };
        note(self.resubmit_pending().await, "resubmitting pending grabs");
        note(self.consume_events().await, "reading slskd events");
        let listing = match self.grabber.slskd.get_downloads().await {
            Ok(l) => l,
            Err(e) => {
                note(Err(e), "listing slskd downloads");
                Vec::new()
            }
        };
        let snapshot = match self.poll_progress(&listing).await {
            Ok(s) => s,
            Err(e) => {
                note(Err(e), "polling transfers");
                HashMap::new()
            }
        };
        note(self.watchdog(&snapshot).await, "stall watchdog");
        note(
            self.clear_dropped(&listing).await,
            "clearing dropped transfers",
        );
        note(self.hand_off().await, "hand-off");
        first.map_or(Ok(()), Err)
    }

    fn store(&self) -> &coda_core::Store {
        &self.grabber.store
    }

    // ------------------------------------------------------------ pending

    /// Only rows whose first POST cannot still be running: not in this
    /// process's in-flight set, and older than `RESUBMIT_AFTER` (longer than
    /// the POST's timeout, which also covers a POST from a process that has
    /// since restarted).  Grab 1 (2026-10-26) was resubmitted 2 s into a
    /// manual POST that slskd took 10 s to fail; the resubmit's 409 was
    /// misread as "enqueued" and nothing ever downloaded.
    async fn resubmit_pending(&self) -> anyhow::Result<()> {
        if self.grabber.gate.is_paused().await? {
            return Ok(());
        }
        let cutoff = coda_core::clock::to_iso(self.store().clock().now() - RESUBMIT_AFTER);
        for grab in self.store().grabs_in_states(&["pending"]).await? {
            if self.grabber.in_flight.contains(grab.id)
                || grab.enqueued_at.as_str() > cutoff.as_str()
            {
                continue;
            }
            let out = self.grabber.submit(grab.id).await?;
            self.grabber.follow(out).await?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ Loop B

    /// Read every event newer than the cursor (newest first, paged), then
    /// handle them oldest first.  The cursor is saved only after all were
    /// handled, so a crash re-reads them; handling is idempotent.
    async fn consume_events(&self) -> anyhow::Result<()> {
        // An unreadable cursor reads back to the scan limit; handling is
        // idempotent, so that costs time, not correctness.
        let cursor: Option<(OffsetDateTime, Vec<String>)> = self
            .store()
            .get_cursor(CURSOR)
            .await?
            .and_then(|s| serde_json::from_str::<Cursor>(&s).ok())
            .and_then(|c| Some((instant(&c.timestamp).ok()?, c.ids)));
        let mut fresh: Vec<(OffsetDateTime, EventRecord)> = Vec::new();
        let mut seen = HashSet::new();
        let mut offset = 0;
        'pages: while offset < EVENT_SCAN_LIMIT {
            let page = self.grabber.slskd.get_events(offset, EVENT_PAGE).await?;
            for ev in &page {
                let at = instant(&ev.timestamp).with_context(|| format!("event {}", ev.id))?;
                if let Some((c_at, c_ids)) = &cursor
                    && (at < *c_at || (at == *c_at && c_ids.contains(&ev.id)))
                {
                    break 'pages;
                }
                // New events arriving while paging shift the offsets, so a
                // page can repeat the tail of the previous one.
                if seen.insert(ev.id.clone()) {
                    fresh.push((at, ev.clone()));
                }
            }
            if page.len() < EVENT_PAGE as usize {
                break;
            }
            offset += EVENT_PAGE;
        }
        if fresh.is_empty() {
            return Ok(());
        }
        fresh.sort_by_key(|(at, _)| *at);
        for (_, ev) in &fresh {
            match ev.directory_complete() {
                Ok(Some(done)) => {
                    self.directory_complete(&done.local_directory_name, &done.remote_directory_name)
                        .await?
                }
                Ok(None) => {}
                // One malformed event must not wedge the cursor forever.
                Err(e) => tracing::warn!("skipping event: {e:#}"),
            }
        }
        let newest = fresh.last().map(|(at, _)| *at).expect("non-empty");
        let mut ids: Vec<String> = fresh
            .iter()
            .filter(|(at, _)| *at == newest)
            .map(|(_, e)| e.id.clone())
            .collect();
        if let Some((c_at, c_ids)) = cursor
            && c_at == newest
        {
            ids.extend(c_ids);
        }
        let next = Cursor {
            timestamp: newest.format(&Rfc3339)?,
            ids,
        };
        self.store()
            .set_cursor(CURSOR, &serde_json::to_string(&next)?)
            .await?;
        Ok(())
    }

    /// A directory finished.  Ours only if it lies under a `coda/<id>-<hex>`
    /// destination that names a grab; everything else is soularr's.  The
    /// event only records the album folder: the grab is not done until
    /// every transfer of its batch is terminal (the poll decides that).
    async fn directory_complete(&self, local: &str, remote: &str) -> anyhow::Result<()> {
        let Some((destination, dest_end)) = our_destination(local) else {
            return Ok(());
        };
        let Some(grab) = self.store().get_grab_by_destination(&destination).await? else {
            tracing::debug!(%local, "directory under coda/ names no grab; ignored");
            return Ok(());
        };
        let Some(ctx) = self.store().get_candidate(grab.candidate_id).await? else {
            return Ok(());
        };
        let album = album_dir(local, dest_end, remote, &ctx.row.candidate.remote_folder);
        let stored = self.store().set_grab_album_dir(grab.id, &album).await?;
        tracing::info!(grab_id = grab.id, %local, album = ?stored, "download directory complete");
        Ok(())
    }

    // ------------------------------------------------------------ Loop A

    /// Fold slskd's transfer list into every grab in flight.  Returns each
    /// grab's transfers for the watchdog.
    async fn poll_progress(
        &self,
        listing: &[UserTransfers],
    ) -> anyhow::Result<HashMap<i64, Vec<Transfer>>> {
        let grabs = self
            .store()
            .grabs_in_states(&["enqueued", "downloading"])
            .await?;
        let mut out = HashMap::new();
        if grabs.is_empty() {
            return Ok(out);
        }
        let mut by_batch: HashMap<String, Vec<Transfer>> = HashMap::new();
        for t in listed(listing) {
            if let Some(b) = t.batch_id.clone() {
                by_batch.entry(b).or_default().push(t.clone());
            }
        }
        for grab in grabs {
            let transfers = match by_batch.remove(&grab.batch_id) {
                Some(t) => t,
                // Not in the list (removed from slskd's UI, say): ask for
                // the batch itself.
                None => match self.grabber.slskd.get_batch(&grab.batch_id).await? {
                    // slskd stores a batch before it contacts the peer and
                    // keeps it empty when the enqueue fails.  An `enqueued`
                    // grab on such a batch (grab 1, 2026-10-26, reconciled
                    // from a 409 before that rule existed) will never
                    // download: fail it now, not after the 30-minute stall.
                    Some(b)
                        if b.transfers.is_empty()
                            && grab.state == "enqueued"
                            && grab.bytes_transferred == 0 =>
                    {
                        tracing::info!(grab_id = grab.id, batch = %grab.batch_id, "empty slskd batch");
                        self.re_source(&grab, "failed", EMPTY_BATCH).await?;
                        continue;
                    }
                    b => b.map(|b| b.transfers).unwrap_or_default(),
                },
            };
            if transfers.is_empty() {
                continue;
            }
            self.fold(&grab, &transfers).await?;
            out.insert(grab.id, transfers);
        }
        Ok(out)
    }

    async fn fold(&self, grab: &Grab, transfers: &[Transfer]) -> anyhow::Result<()> {
        let bytes: i64 = transfers.iter().map(|t| t.bytes_transferred).sum();
        let total: i64 = transfers.iter().map(|t| t.size).sum();
        let min_place = transfers
            .iter()
            .filter(|t| t.is_queued())
            .filter_map(|t| t.place_in_queue)
            .min();
        self.store()
            .record_grab_progress(grab.id, bytes, total, min_place)
            .await?;
        let done = transfers.iter().filter(|t| t.is_terminal()).count();
        let _ = self.grabber.events.send(grab_event(
            grab.id,
            serde_json::json!({
                "step": "progress", "grab_id": grab.id, "wanted_id": grab.wanted_id,
                "bytes_transferred": bytes, "bytes_total": total,
                "files_done": done, "files": transfers.len(), "min_place_in_queue": min_place,
            }),
        ));
        if done < transfers.len() {
            return Ok(());
        }
        let now = self
            .store()
            .get_grab(grab.id)
            .await?
            .context("grab vanished")?;
        let failed: Vec<&Transfer> = transfers.iter().filter(|t| !t.succeeded()).collect();
        if let Some(t) = failed.first() {
            let reason = format!(
                "{} of {} files did not download ({}: {}{})",
                failed.len(),
                transfers.len(),
                t.filename,
                t.state,
                t.exception
                    .as_deref()
                    .map(|e| format!(", {e}"))
                    .unwrap_or_default()
            );
            return self.re_source(&now, "failed", &reason).await;
        }
        // Every file is in.  Hand-off waits for the folder name, which only
        // the directory event carries.
        if now.album_dir.is_none() {
            tracing::info!(
                grab_id = grab.id,
                "all files done; waiting for the directory event"
            );
            return Ok(());
        }
        if self
            .store()
            .set_grab_state_if(
                grab.id,
                &now.state,
                "downloaded",
                Some("every file downloaded"),
            )
            .await?
        {
            self.grabber.emit(grab.id, "downloaded", None);
        }
        Ok(())
    }

    // ------------------------------------------------------------ watchdog

    async fn watchdog(&self, snapshot: &HashMap<i64, Vec<Transfer>>) -> anyhow::Result<()> {
        // Cancelling is a write; the kill switch stops the watchdog too.
        if self.grabber.gate.is_paused().await? {
            return Ok(());
        }
        let now = self.store().clock().now();
        let cutoff = coda_core::clock::to_iso(now - self.stall_after);
        for grab in self
            .store()
            .grabs_in_states(&["enqueued", "downloading"])
            .await?
        {
            // Set at insert, so a grab that never moved stalls from then.
            if grab.last_progress_at.as_str() > cutoff.as_str() {
                continue;
            }
            let transfers = snapshot.get(&grab.id).map(Vec::as_slice).unwrap_or(&[]);
            let waiting: Vec<&Transfer> = transfers.iter().filter(|t| !t.is_terminal()).collect();
            let queue_moving = grab
                .queue_progress_at
                .as_deref()
                .is_some_and(|q| q > cutoff.as_str());
            if !waiting.is_empty() && waiting.iter().all(|t| t.is_queued()) && queue_moving {
                continue;
            }
            let mins = self.stall_after.as_secs() / 60;
            let reason = if waiting.iter().all(|t| t.is_queued()) && !waiting.is_empty() {
                format!(
                    "stalled: queued with no move up the queue (best place {}) for {mins} min",
                    grab.min_place_in_queue
                        .map_or_else(|| "unknown".into(), |p| p.to_string())
                )
            } else {
                format!(
                    "stalled: no bytes for {mins} min ({} of {} bytes)",
                    grab.bytes_transferred, grab.bytes_total
                )
            };
            let writer = self.grabber.gate.try_acquire().await?;
            for t in &waiting {
                if let Err(e) = writer.cancel_download(&t.username, &t.id).await {
                    tracing::warn!(grab_id = grab.id, id = %t.id, "cancel: {e:#}");
                }
            }
            tracing::info!(grab_id = grab.id, %reason, cancelled = waiting.len(), "stall");
            self.re_source(&grab, "stalled", &reason).await?;
        }
        Ok(())
    }

    /// End `grab` as `to`, supersede its candidate and move on, auto-grabbing
    /// the next one when it clears the floor.
    /// Take the finished transfers of grabs coda gave up on (stalled,
    /// failed, cancelled) off slskd's downloads list, so they do not pile up
    /// there.  Works from the listing taken at the start of the tick: a
    /// transfer the watchdog cancels this tick still shows as running and
    /// is removed on the next, once slskd has marked it cancelled.
    async fn clear_dropped(&self, listing: &[UserTransfers]) -> anyhow::Result<()> {
        let finished: Vec<&Transfer> = listed(listing)
            .filter(|t| t.is_terminal() && t.batch_id.is_some())
            .collect();
        if finished.is_empty() {
            return Ok(());
        }
        let mut batches: Vec<String> = finished.iter().filter_map(|t| t.batch_id.clone()).collect();
        batches.sort();
        batches.dedup();
        let dropped = self.store().dropped_grab_batches(&batches).await?;
        if dropped.is_empty() {
            return Ok(());
        }
        // Removing is a write; the kill switch stops it.
        if self.grabber.gate.is_paused().await? {
            return Ok(());
        }
        let writer = self.grabber.gate.try_acquire().await?;
        // A batch whose transfers are all finished has nothing writing into
        // its folder, so the half-album left there can go.  Only coda's own
        // single-segment destination is ever sent to slskd.  Delete before
        // removing the transfers: a failed delete leaves them listed, so the
        // next tick tries again.
        let mut deletable: HashSet<&str> = dropped.keys().map(String::as_str).collect();
        for t in listed(listing).filter(|t| !t.is_terminal()) {
            if let Some(b) = &t.batch_id {
                deletable.remove(b.as_str());
            }
        }
        let mut stuck: HashSet<&str> = HashSet::new();
        for batch in &deletable {
            let destination = &dropped[*batch];
            let safe = our_destination(destination).is_some_and(|(d, _)| &d == destination);
            if !safe {
                tracing::warn!(%destination, "not a coda destination; folder left alone");
                continue;
            }
            match writer.delete_download_directory(destination).await {
                Ok(DirectoryDelete::Deleted) => {
                    tracing::info!(%destination, "deleted the folder of a dropped grab");
                }
                Ok(DirectoryDelete::Missing) => {}
                Ok(DirectoryDelete::Forbidden) => tracing::warn!(
                    %destination,
                    "slskd refused to delete the folder (remote_file_management off?)"
                ),
                Err(e) => {
                    tracing::warn!(%destination, "delete folder: {e:#}");
                    stuck.insert(batch);
                }
            }
        }
        let mut removed = 0;
        for t in finished.iter().filter(|t| {
            t.batch_id
                .as_deref()
                .is_some_and(|b| dropped.contains_key(b) && !stuck.contains(b))
        }) {
            match writer.remove_download(&t.username, &t.id).await {
                Ok(_) => removed += 1,
                Err(e) => tracing::warn!(id = %t.id, "remove: {e:#}"),
            }
        }
        tracing::info!(removed, "cleared dropped transfers from slskd");
        Ok(())
    }

    async fn re_source(&self, grab: &Grab, to: &str, reason: &str) -> anyhow::Result<()> {
        if !self
            .store()
            .set_grab_state_if(grab.id, &grab.state, to, Some(reason))
            .await?
        {
            return Ok(());
        }
        self.grabber.emit(grab.id, to, Some(reason));
        let next = self
            .grabber
            .give_up_on(grab.wanted_id, grab.candidate_id, reason)
            .await?;
        if let Some(next) = next {
            let out = self.grabber.grab(next, GrabMode::Auto).await?;
            if let GrabOutcome::Refused(why) = out {
                tracing::info!(grab_id = grab.id, %why, "next candidate not grabbed");
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ hand-off

    /// Claim a handoff row for every downloaded grab, then call the importer
    /// for every row it has not answered.  The UNIQUE `local_dir` is the
    /// lock: whoever inserts the row owns the call, and a restart finds the
    /// row and never inserts a second.
    async fn hand_off(&self) -> anyhow::Result<()> {
        let active = self.importer.get();
        let Some(importer) = &active.importer else {
            return Ok(());
        };
        if self.store().is_acquisition_paused().await? {
            return Ok(());
        }
        for grab in self.store().grabs_in_states(&["downloaded"]).await? {
            let Some(dir) = &grab.album_dir else { continue };
            if self.store().handoff_for_grab(grab.id).await?.is_some() {
                continue;
            }
            if self
                .store()
                .claim_handoff(grab.id, dir, importer.name())
                .await?
                .is_none()
            {
                tracing::warn!(grab_id = grab.id, %dir, "folder already handed off by another grab");
            }
        }
        // An outage fails every row, up to 30 s each while beets retries
        // MusicBrainz, and transfers are not watched during a pass.  Three in
        // a row rather than one, so an album that alone trips the importer
        // does not block those behind it.
        let mut outages = 0;
        for h in self.store().unanswered_handoffs().await? {
            if outages == MAX_OUTAGES_PER_PASS {
                break;
            }
            let Some(grab) = self.store().get_grab(h.grab_id).await? else {
                continue;
            };
            let req = match self.request(&grab, &h, active.path_map.as_ref()).await {
                Ok(r) => r,
                Err(reason) => {
                    self.store()
                        .record_handoff_outcome(h.id, "failed", &reason, None)
                        .await?;
                    self.grabber.emit(grab.id, "handoff_failed", Some(&reason));
                    continue;
                }
            };
            self.store().dispatch_handoff(h.id, importer.name()).await?;
            let answer = importer.import(&req).await;
            outages = match answer {
                ImportOutcome::Retry { .. } => outages + 1,
                _ => 0,
            };
            match answer {
                ImportOutcome::Accepted {
                    detail,
                    external_id,
                } => {
                    self.store()
                        .record_handoff_outcome(h.id, "accepted", &detail, external_id.as_deref())
                        .await?;
                    self.store()
                        .set_grab_state_if(grab.id, "downloaded", "complete", None)
                        .await?;
                    self.store()
                        .set_wanted_state_if(
                            grab.wanted_id,
                            WantedState::Grabbing,
                            WantedState::HandedOff,
                            &format!("handed {} to {}", req.path, importer.name()),
                            ACTOR,
                        )
                        .await?;
                    self.grabber.emit(grab.id, "handed_off", None);
                }
                // The importer said no: kept for a person (retry button);
                // the files are on disk and the next step is a judgement.
                ImportOutcome::Failed { reason } => {
                    self.store()
                        .record_handoff_outcome(h.id, "failed", &reason, None)
                        .await?;
                    self.grabber.emit(grab.id, "handoff_failed", Some(&reason));
                }
                ImportOutcome::Retry { reason } => {
                    self.store().note_handoff_retry(h.id, &reason).await?;
                    tracing::info!(handoff = h.id, %reason, "importer unavailable; will retry");
                }
            }
        }
        Ok(())
    }

    async fn request(
        &self,
        grab: &Grab,
        h: &Handoff,
        path_map: Option<&PathMap>,
    ) -> Result<ImportRequest, String> {
        let local_dir = h.local_dir.as_str();
        let path = map_path(path_map, local_dir)?;
        let store = self.store();
        let wanted = store
            .get_wanted(grab.wanted_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("wanted item deleted")?;
        // A release chosen on the Imports page beats the duration match.
        let release = match &h.release_mbid {
            Some(chosen) => Some(chosen.clone()),
            None => store
                .get_candidate(grab.candidate_id)
                .await
                .map_err(|e| e.to_string())?
                .and_then(|c| c.row.candidate.matched_release_mbid),
        };
        // Names are a courtesy for scripts; MB being down must not block.
        let subject = match wanted.rg_mbid.parse::<Uuid>() {
            Ok(rg) => self.grabber.catalog.match_subject(rg).await.ok().flatten(),
            Err(_) => None,
        };
        Ok(ImportRequest {
            path,
            slskd_path: local_dir.to_string(),
            wanted_id: grab.wanted_id,
            rg_mbid: wanted.rg_mbid,
            release_mbid: release,
            artist: subject.as_ref().map(|s| s.artist_credit.clone()),
            album: subject.map(|s| s.title),
            batch_id: grab.batch_id.clone(),
            duplicate_action: h.duplicate_action.clone(),
        })
    }
}

/// Find `coda/<wanted_id>-<8 hex>` among the path's components.  Returns the
/// destination and the index of its last component.
/// Every transfer in a `GET /transfers/downloads` listing.
fn listed(listing: &[UserTransfers]) -> impl Iterator<Item = &Transfer> {
    listing
        .iter()
        .flat_map(|u| &u.directories)
        .flat_map(|d| &d.files)
}

fn our_destination(local: &str) -> Option<(String, usize)> {
    let comps: Vec<&str> = local.split('/').collect();
    comps.windows(2).enumerate().find_map(|(i, w)| {
        (w[0] == "coda" && is_grab_segment(w[1])).then(|| (format!("coda/{}", w[1]), i + 1))
    })
}

/// `<id>-<8 hex>`, optionally followed by a space and a readable name.
pub(crate) fn is_grab_segment(s: &str) -> bool {
    let s = s.split_once(' ').map_or(s, |(head, _)| head);
    let Some((id, hex)) = s.split_once('-') else {
        return false;
    };
    !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_digit())
        && hex.len() == 8
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The album folder for one finished directory: `local` with as many
/// trailing components dropped as the remote directory sits below the
/// candidate's folder (one for `Album\CD1`), never above the destination.
/// Built by splitting and re-joining on `/` only, so the bytes slskd
/// reported survive untouched (no Unicode normalisation).
fn album_dir(local: &str, dest_end: usize, remote_dir: &str, remote_folder: &str) -> String {
    let depth = remote_dir
        .strip_prefix(remote_folder)
        .map_or(0, |rest| rest.split('\\').filter(|c| !c.is_empty()).count());
    let comps: Vec<&str> = local.trim_end_matches('/').split('/').collect();
    let keep = comps.len().saturating_sub(depth).max(dest_end + 1);
    comps[..keep.min(comps.len())].join("/")
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};

    use super::*;
    use crate::grab::tests::{Fx, MockTransfers, cand, files_json, fixture, posts, state};
    use crate::importer::{ImportFuture, ImportRequest, Importer};

    /// Records every call; answers with a scripted outcome.
    #[derive(Default)]
    struct FakeImporter {
        calls: Mutex<Vec<ImportRequest>>,
        answers: Mutex<Vec<ImportOutcome>>,
    }

    impl Importer for FakeImporter {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn import<'a>(&'a self, req: &'a ImportRequest) -> ImportFuture<'a> {
            self.calls.lock().unwrap().push(req.clone());
            let out = self
                .answers
                .lock()
                .unwrap()
                .pop()
                .unwrap_or(ImportOutcome::Accepted {
                    detail: "ok".into(),
                    external_id: Some("42".into()),
                });
            Box::pin(async move { out })
        }
    }

    fn monitor(
        fx: &Fx,
        importer: Option<Arc<FakeImporter>>,
    ) -> Monitor<crate::search::tests::StubCatalog> {
        Monitor {
            grabber: fx.g.clone(),
            importer: ImporterSlot::new(crate::importer_settings::Active {
                importer: importer.map(|i| i as Arc<dyn Importer>),
                path_map: Some(PathMap::parse("/downloads:/slsk-downloads").unwrap()),
                error: None,
            }),
            stall_after: STALL_AFTER,
        }
    }

    fn event(id: &str, at: &str, kind: &str, data: Value) -> Value {
        json!({"timestamp": at, "type": kind, "data": data.to_string(), "id": id})
    }

    fn dir_done(id: &str, at: &str, local: &str, remote: &str) -> Value {
        event(
            id,
            at,
            "DownloadDirectoryComplete",
            json!({"version": 0, "localDirectoryName": local, "remoteDirectoryName": remote, "username": "alice"}),
        )
    }

    /// Manually grab candidate 0 and return the grab.
    async fn grabbed(fx: &Fx) -> Grab {
        let out = fx.g.grab(fx.cands[0], GrabMode::Manual).await.unwrap();
        let GrabOutcome::Enqueued { grab_id } = out else {
            panic!("{out:?}")
        };
        fx.g.store.get_grab(grab_id).await.unwrap().unwrap()
    }

    fn finish_all(fx: &Fx, batch: &str) {
        fx.mock.set_batch(batch, |t| {
            t["state"] = json!("Completed, Succeeded");
            t["bytesTransferred"] = t["size"].clone();
            t["placeInQueue"] = Value::Null;
        });
    }

    fn one_album() -> Vec<coda_core::NewCandidate> {
        vec![
            cand(
                "alice",
                0.95,
                "auto_grab",
                files_json(2, "@@alice\\Music\\Album"),
            ),
            cand(
                "bob",
                0.90,
                "auto_grab",
                files_json(2, "@@bob\\Music\\Album"),
            ),
        ]
    }

    #[test]
    fn destination_and_album_dir_are_taken_verbatim() {
        // NFD "é" (e + U+0301) must survive as is.
        let local = "/downloads/coda/7-0a1b2c3d/Pe\u{301}po/CD1";
        let (dest, end) = our_destination(local).unwrap();
        assert_eq!(dest, "coda/7-0a1b2c3d");
        assert_eq!(
            album_dir(local, end, "@@x\\Pe\u{301}po\\CD1", "@@x\\Pe\u{301}po"),
            "/downloads/coda/7-0a1b2c3d/Pe\u{301}po"
        );
        // A flat folder is itself the album.
        assert_eq!(
            album_dir(
                "/downloads/coda/7-0a1b2c3d/Album",
                end,
                "@@x\\Album",
                "@@x\\Album"
            ),
            "/downloads/coda/7-0a1b2c3d/Album"
        );
        // slskd that drops the album level: never climb above the destination.
        assert_eq!(
            album_dir(
                "/downloads/coda/7-0a1b2c3d/CD2",
                end,
                "@@x\\A\\CD2",
                "@@x\\A"
            ),
            "/downloads/coda/7-0a1b2c3d"
        );
        // soularr's downloads are not ours.
        assert_eq!(
            our_destination("/downloads/music/DJ Seinfeld/The Wave (2026)"),
            None
        );
        assert_eq!(our_destination("/downloads/coda/notours/x"), None);
        // A readable name after the id is part of the destination.
        let (dest, end) = our_destination("/dl/coda/7-0a1b2c3d Artist - Album/CD1").unwrap();
        assert_eq!(dest, "coda/7-0a1b2c3d Artist - Album");
        assert_eq!(end, 3);
    }

    #[tokio::test]
    async fn events_are_parsed_twice_filtered_by_prefix_and_deduped() {
        let fx = fixture(MockTransfers::default(), one_album()).await;
        let grab = grabbed(&fx).await;
        let ours = format!("/downloads/{}/Album", grab.destination);
        // Newest first, as slskd returns them; the live fixture's soularr
        // directory event is in there too.
        let live: Vec<Value> = serde_json::from_str(include_str!(
            "../../coda-slskd/tests/fixtures/transfers/events_live.json"
        ))
        .unwrap();
        let mut evs = vec![
            dir_done(
                "e3",
                "2026-10-26T10:00:02.5Z",
                &ours,
                "@@alice\\Music\\Album",
            ),
            event(
                "e2",
                "2026-10-26T10:00:01Z",
                "DownloadFileComplete",
                json!({"localFilename": "x"}),
            ),
        ];
        evs.extend(live);
        *fx.mock.events.lock().unwrap() = evs.clone();
        let m = monitor(&fx, None);
        m.consume_events().await.unwrap();
        let g = fx.g.store.get_grab(grab.id).await.unwrap().unwrap();
        assert_eq!(g.album_dir.as_deref(), Some(ours.as_str()));

        // A second read stops at the cursor on the first page.
        fx.mock.log.lock().unwrap().clear();
        m.consume_events().await.unwrap();
        assert_eq!(fx.mock.log(), ["GET events 0 200"]);
        let cursor = fx.g.store.get_cursor(CURSOR).await.unwrap().unwrap();
        assert!(cursor.contains("e3"), "{cursor}");

        // A new event at the same timestamp as the cursor is still read.
        let other = format!("/downloads/{}/Other", grab.destination);
        evs.insert(
            0,
            dir_done(
                "e4",
                "2026-10-26T10:00:02.5Z",
                &other,
                "@@alice\\Music\\Album",
            ),
        );
        *fx.mock.events.lock().unwrap() = evs;
        m.consume_events().await.unwrap();
        let cursor: Cursor =
            serde_json::from_str(&fx.g.store.get_cursor(CURSOR).await.unwrap().unwrap()).unwrap();
        assert_eq!(cursor.ids.len(), 2);
        // First folder wins.
        let g = fx.g.store.get_grab(grab.id).await.unwrap().unwrap();
        assert_eq!(g.album_dir.as_deref(), Some(ours.as_str()));
    }

    #[tokio::test]
    async fn multi_disc_waits_for_the_whole_batch_then_hands_off_the_parent_once() {
        let fx = fixture(
            MockTransfers::default(),
            vec![cand(
                "alice",
                0.95,
                "auto_grab",
                serde_json::to_string(&json!([
                    {"filename": "@@alice\\Music\\Album\\CD1\\01 A.flac", "size": 10, "code": 1, "extension": "flac", "isLocked": false},
                    {"filename": "@@alice\\Music\\Album\\CD2\\01 B.flac", "size": 20, "code": 1, "extension": "flac", "isLocked": false},
                ]))
                .unwrap(),
            )],
        )
        .await;
        let grab = grabbed(&fx).await;
        let imp = Arc::new(FakeImporter::default());
        let m = monitor(&fx, Some(imp.clone()));
        let cd1 = format!("/downloads/{}/Album/CD1", grab.destination);
        *fx.mock.events.lock().unwrap() = vec![dir_done(
            "d1",
            "2026-10-26T10:00:00Z",
            &cd1,
            "@@alice\\Music\\Album\\CD1",
        )];
        // CD1 done, CD2 still downloading: hold.
        fx.mock.set_batch(&grab.batch_id, |t| {
            if t["filename"].as_str().unwrap().contains("CD1") {
                t["state"] = json!("Completed, Succeeded");
                t["bytesTransferred"] = json!(10);
            } else {
                t["state"] = json!("InProgress");
                t["bytesTransferred"] = json!(5);
            }
        });
        m.tick().await.unwrap();
        let g = fx.g.store.get_grab(grab.id).await.unwrap().unwrap();
        assert_eq!(g.state, "downloading");
        assert_eq!((g.bytes_transferred, g.bytes_total), (15, 30));
        assert!(imp.calls.lock().unwrap().is_empty());

        finish_all(&fx, &grab.batch_id);
        m.tick().await.unwrap();
        m.tick().await.unwrap();
        let calls = imp.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "one hand-off across ticks");
        assert_eq!(
            calls[0].path,
            format!("/slsk-downloads/{}/Album", grab.destination)
        );
        assert_eq!(
            calls[0].slskd_path,
            format!("/downloads/{}/Album", grab.destination)
        );
        assert_eq!(
            calls[0].release_mbid.as_deref(),
            Some(crate::search::tests::RELEASE)
        );
        assert_eq!(calls[0].batch_id, grab.batch_id);
        let g = fx.g.store.get_grab(grab.id).await.unwrap().unwrap();
        assert_eq!(g.state, "complete");
        let h = fx.g.store.handoff_for_grab(grab.id).await.unwrap().unwrap();
        assert_eq!(
            (
                h.importer.as_deref(),
                h.outcome.as_deref(),
                h.external_id.as_deref()
            ),
            (Some("fake"), Some("accepted"), Some("42"))
        );
        assert_eq!(state(&fx.g, fx.wanted).await, "handed_off");
    }

    #[tokio::test]
    async fn crash_between_claim_and_call_is_retried_and_a_restart_never_doubles() {
        let fx = fixture(MockTransfers::default(), one_album()).await;
        let grab = grabbed(&fx).await;
        let dir = format!("/downloads/{}/Album", grab.destination);
        *fx.mock.events.lock().unwrap() = vec![dir_done(
            "d1",
            "2026-10-26T10:00:00Z",
            &dir,
            "@@alice\\Music\\Album",
        )];
        finish_all(&fx, &grab.batch_id);
        // Hand-off off: the grab sits downloaded, nothing claimed.
        monitor(&fx, None).tick().await.unwrap();
        assert_eq!(
            fx.g.store.get_grab(grab.id).await.unwrap().unwrap().state,
            "downloaded"
        );
        assert!(
            fx.g.store
                .handoff_for_grab(grab.id)
                .await
                .unwrap()
                .is_none()
        );

        // Crash right after the claim: the row exists with no outcome.
        fx.g.store
            .claim_handoff(grab.id, &dir, "fake")
            .await
            .unwrap()
            .unwrap();
        // Importer down at first: the row stays unanswered.
        let imp = Arc::new(FakeImporter::default());
        imp.answers.lock().unwrap().push(ImportOutcome::Retry {
            reason: "connection refused".into(),
        });
        let m = monitor(&fx, Some(imp.clone()));
        m.tick().await.unwrap();
        let h = fx.g.store.handoff_for_grab(grab.id).await.unwrap().unwrap();
        assert_eq!(
            (h.outcome, h.detail.as_deref()),
            (None, Some("connection refused"))
        );
        // A restart: a fresh monitor over the same db re-reads events too.
        fx.g.store.set_cursor(CURSOR, "garbage").await.unwrap();
        let m2 = monitor(&fx, Some(imp.clone()));
        m2.tick().await.unwrap();
        m2.tick().await.unwrap();
        assert_eq!(
            imp.calls.lock().unwrap().len(),
            2,
            "one retry after the outage, then done"
        );
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM handoff")
            .fetch_one(fx.g.store.pool())
            .await
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(state(&fx.g, fx.wanted).await, "handed_off");
    }

    #[tokio::test]
    async fn an_outage_ends_the_pass_instead_of_trying_the_whole_queue() {
        let fx = fixture(MockTransfers::default(), one_album()).await;
        let grab = grabbed(&fx).await;
        for i in 0..6 {
            fx.g.store
                .claim_handoff(grab.id, &format!("/downloads/coda/{i}"), "fake")
                .await
                .unwrap()
                .unwrap();
        }
        let down = || ImportOutcome::Retry {
            reason: "down".into(),
        };
        let imp = Arc::new(FakeImporter::default());
        *imp.answers.lock().unwrap() = (0..3).map(|_| down()).collect();
        let m = monitor(&fx, Some(imp.clone()));
        m.hand_off().await.unwrap();
        assert_eq!(imp.calls.lock().unwrap().len(), 3);
        // Back up: the next pass takes all six.
        m.hand_off().await.unwrap();
        assert_eq!(imp.calls.lock().unwrap().len(), 9);
    }

    #[tokio::test]
    async fn importer_refusal_is_kept_for_a_person_and_retry_resets_it() {
        let fx = fixture(MockTransfers::default(), one_album()).await;
        let grab = grabbed(&fx).await;
        let dir = format!("/downloads/{}/Album", grab.destination);
        *fx.mock.events.lock().unwrap() = vec![dir_done(
            "d1",
            "2026-10-26T10:00:00Z",
            &dir,
            "@@alice\\Music\\Album",
        )];
        finish_all(&fx, &grab.batch_id);
        let imp = Arc::new(FakeImporter::default());
        imp.answers.lock().unwrap().push(ImportOutcome::Failed {
            reason: "no match".into(),
        });
        let m = monitor(&fx, Some(imp.clone()));
        m.tick().await.unwrap();
        m.tick().await.unwrap();
        assert_eq!(imp.calls.lock().unwrap().len(), 1);
        let h = fx.g.store.handoff_for_grab(grab.id).await.unwrap().unwrap();
        assert_eq!(h.outcome.as_deref(), Some("failed"));
        assert_eq!(state(&fx.g, fx.wanted).await, "grabbing");
        assert!(fx.g.store.reset_handoff(h.id, None, None).await.unwrap());
        m.tick().await.unwrap();
        assert_eq!(imp.calls.lock().unwrap().len(), 2);
        assert_eq!(state(&fx.g, fx.wanted).await, "handed_off");
    }

    #[tokio::test]
    async fn stall_cancels_supersedes_and_moves_on() {
        let fx = fixture(MockTransfers::default(), one_album()).await;
        let grab = grabbed(&fx).await;
        let m = monitor(&fx, None);
        fx.mock.set_batch(&grab.batch_id, |t| {
            t["state"] = json!("InProgress");
            t["bytesTransferred"] = json!(1);
            t["placeInQueue"] = Value::Null;
        });
        m.tick().await.unwrap();
        fx.clock.advance(STALL_AFTER - Duration::from_secs(60));
        m.tick().await.unwrap();
        assert_eq!(
            fx.g.store.get_grab(grab.id).await.unwrap().unwrap().state,
            "downloading"
        );
        fx.clock.advance(Duration::from_secs(120));
        m.tick().await.unwrap();
        let g = fx.g.store.get_grab(grab.id).await.unwrap().unwrap();
        assert_eq!(g.state, "stalled");
        assert!(g.reason.unwrap().contains("no bytes for 30 min"));
        let deletes: Vec<String> = fx
            .mock
            .log()
            .into_iter()
            .filter(|l| l.starts_with("DELETE"))
            .collect();
        assert_eq!(deletes.len(), 2);
        // The cancelled transfers leave slskd's list on the next pass; the
        // pass after that finds nothing left to remove.
        let removes = |fx: &Fx| {
            fx.mock
                .log()
                .iter()
                .filter(|l| l.starts_with("REMOVE"))
                .count()
        };
        let rmdirs = |fx: &Fx| -> Vec<String> {
            fx.mock
                .log()
                .into_iter()
                .filter(|l| l.starts_with("RMDIR"))
                .collect()
        };
        assert_eq!(removes(&fx), 0, "cancel lands asynchronously in slskd");
        assert!(rmdirs(&fx).is_empty(), "a transfer was still running");
        m.tick().await.unwrap();
        assert_eq!(removes(&fx), 2);
        assert_eq!(rmdirs(&fx), [format!("RMDIR {}", grab.destination)]);
        assert!(fx.g.slskd.get_downloads().await.unwrap().is_empty());
        m.tick().await.unwrap();
        assert_eq!(removes(&fx), 2);
        assert_eq!(rmdirs(&fx).len(), 1, "the folder is deleted once");
        let verdict: String = sqlx::query_scalar("SELECT verdict FROM candidate WHERE id = ?1")
            .bind(fx.cands[0])
            .fetch_one(fx.g.store.pool())
            .await
            .unwrap();
        assert_eq!(verdict, "superseded");
        // bob is auto_grab but the floor is unreachable: wait for a person,
        // and no new search (the list is fresh).
        assert_eq!(state(&fx.g, fx.wanted).await, "candidates");
    }

    #[tokio::test]
    async fn failed_folder_delete_keeps_the_transfers_listed_to_retry() {
        let fx = fixture(MockTransfers::default(), one_album()).await;
        let grab = grabbed(&fx).await;
        let m = monitor(&fx, None);
        fx.mock.set_batch(&grab.batch_id, |t| {
            t["state"] = json!("Completed, Cancelled");
        });
        fx.g.store
            .set_grab_state_if(grab.id, "enqueued", "failed", Some("test"))
            .await
            .unwrap();
        *fx.mock.rmdir.lock().unwrap() = 500;
        m.tick().await.unwrap();
        assert!(!fx.g.slskd.get_downloads().await.unwrap().is_empty());
        *fx.mock.rmdir.lock().unwrap() = 204;
        m.tick().await.unwrap();
        assert!(fx.g.slskd.get_downloads().await.unwrap().is_empty());
        let rmdirs = fx.mock.log().into_iter().filter(|l| l.starts_with("RMDIR"));
        assert_eq!(rmdirs.count(), 2);
    }

    #[tokio::test]
    async fn stall_with_floor_set_auto_grabs_the_next_candidate() {
        let fx = fixture(MockTransfers::default(), one_album()).await;
        fx.g.store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.8")
            .await
            .unwrap();
        let grab = grabbed(&fx).await;
        let m = monitor(&fx, None);
        fx.mock
            .set_batch(&grab.batch_id, |t| t["placeInQueue"] = Value::Null);
        fx.clock.advance(STALL_AFTER + Duration::from_secs(1));
        m.tick().await.unwrap();
        let grabs = fx.g.store.grabs_for_wanted(fx.wanted).await.unwrap();
        assert_eq!(grabs.len(), 2);
        assert_eq!(
            (grabs[0].candidate_id, grabs[0].state.as_str()),
            (fx.cands[1], "enqueued")
        );
        assert_eq!(state(&fx.g, fx.wanted).await, "grabbing");
    }

    #[tokio::test]
    async fn stall_with_a_full_disk_leaves_the_item_in_candidates() {
        let mut fx = fixture(MockTransfers::default(), one_album()).await;
        let store = fx.g.store.clone();
        store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.8")
            .await
            .unwrap();
        let grab = grabbed(&fx).await;
        fx.mock
            .set_batch(&grab.batch_id, |t| t["placeInQueue"] = Value::Null);
        fx.g.download_dir = Some(std::env::temp_dir());
        crate::grab::tests::set_disk_floor(&store, 1 << 62).await;
        fx.clock.advance(STALL_AFTER + Duration::from_secs(1));
        monitor(&fx, None).tick().await.unwrap();
        let grabs = store.grabs_for_wanted(fx.wanted).await.unwrap();
        assert_eq!(grabs.len(), 1);
        assert_eq!(grabs[0].state, "stalled");
        assert_eq!(state(&fx.g, fx.wanted).await, "candidates");
    }

    #[tokio::test]
    async fn queued_and_advancing_is_not_a_stall_but_a_stuck_queue_is() {
        let fx = fixture(MockTransfers::default(), one_album()).await;
        let grab = grabbed(&fx).await;
        let m = monitor(&fx, None);
        let place = |p: i64| {
            fx.mock
                .set_batch(&grab.batch_id, |t| t["placeInQueue"] = json!(p));
        };
        place(50);
        m.tick().await.unwrap();
        for p in [40, 30, 20] {
            fx.clock.advance(Duration::from_secs(20 * 60));
            place(p);
            m.tick().await.unwrap();
            assert_eq!(
                fx.g.store.get_grab(grab.id).await.unwrap().unwrap().state,
                "enqueued",
                "an hour with no bytes, but the queue moves"
            );
        }
        // The queue stops moving for 30 minutes.
        fx.clock.advance(Duration::from_secs(31 * 60));
        m.tick().await.unwrap();
        let g = fx.g.store.get_grab(grab.id).await.unwrap().unwrap();
        assert_eq!(g.state, "stalled");
        assert!(g.reason.unwrap().contains("best place 20"));
    }

    #[tokio::test]
    async fn pause_stops_writes_and_hand_off_but_not_reads() {
        let fx = fixture(MockTransfers::default(), one_album()).await;
        let grab = grabbed(&fx).await;
        let dir = format!("/downloads/{}/Album", grab.destination);
        *fx.mock.events.lock().unwrap() = vec![dir_done(
            "d1",
            "2026-10-26T10:00:00Z",
            &dir,
            "@@alice\\Music\\Album",
        )];
        fx.g.store.set_acquisition_paused(true).await.unwrap();
        fx.clock.advance(STALL_AFTER * 2);
        let imp = Arc::new(FakeImporter::default());
        let m = monitor(&fx, Some(imp.clone()));
        m.tick().await.unwrap();
        // Not cancelled although it is stalled.
        assert!(!fx.mock.log().iter().any(|l| l.starts_with("DELETE")));
        assert_eq!(
            fx.g.store.get_grab(grab.id).await.unwrap().unwrap().state,
            "enqueued"
        );
        finish_all(&fx, &grab.batch_id);
        m.tick().await.unwrap();
        // Read side ran (downloaded) but no hand-off while paused.
        assert_eq!(
            fx.g.store.get_grab(grab.id).await.unwrap().unwrap().state,
            "downloaded"
        );
        assert!(imp.calls.lock().unwrap().is_empty());
        fx.g.store.set_acquisition_paused(false).await.unwrap();
        m.tick().await.unwrap();
        assert_eq!(imp.calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn pending_grab_is_resubmitted_after_a_crash() {
        let fx = fixture(MockTransfers::default(), one_album()).await;
        // A crash after the insert, before the POST.
        fx.g.store
            .set_wanted_state_if(
                fx.wanted,
                WantedState::Candidates,
                WantedState::Grabbing,
                "t",
                "test",
            )
            .await
            .unwrap();
        let id =
            fx.g.store
                .insert_pending_grab(
                    fx.wanted,
                    fx.cands[0],
                    &Uuid::new_v4().to_string(),
                    "coda/1-0a1b2c3d",
                )
                .await
                .unwrap();
        // Younger than the margin: its first POST may still be running.
        let m = monitor(&fx, None);
        m.tick().await.unwrap();
        assert_eq!(
            fx.g.store.get_grab(id).await.unwrap().unwrap().state,
            "pending"
        );
        assert!(fx.mock.log().iter().all(|l| !l.starts_with("POST")));
        fx.clock.advance(RESUBMIT_AFTER + Duration::from_secs(1));
        m.tick().await.unwrap();
        assert_eq!(
            fx.g.store.get_grab(id).await.unwrap().unwrap().state,
            "enqueued"
        );
        assert_eq!(
            fx.mock
                .log()
                .iter()
                .filter(|l| l.starts_with("POST"))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn failed_transfers_re_source() {
        let fx = fixture(MockTransfers::default(), one_album()).await;
        let grab = grabbed(&fx).await;
        fx.mock.set_batch(&grab.batch_id, |t| {
            t["state"] = json!("Completed, Rejected");
            t["exception"] = json!("Banned");
        });
        monitor(&fx, None).tick().await.unwrap();
        let g = fx.g.store.get_grab(grab.id).await.unwrap().unwrap();
        assert_eq!(g.state, "failed");
        assert!(g.reason.unwrap().contains("Completed, Rejected, Banned"));
        assert_eq!(state(&fx.g, fx.wanted).await, "candidates");
    }

    async fn pending_row(fx: &Fx) -> Grab {
        fx.g.store
            .set_wanted_state_if(
                fx.wanted,
                WantedState::Candidates,
                WantedState::Grabbing,
                "t",
                "test",
            )
            .await
            .unwrap();
        let batch = Uuid::new_v4();
        let id =
            fx.g.store
                .insert_pending_grab(
                    fx.wanted,
                    fx.cands[0],
                    &batch.to_string(),
                    &crate::grab::destination(fx.wanted, batch, "@@x\\Music\\Artist - Album"),
                )
                .await
                .unwrap();
        fx.g.store.get_grab(id).await.unwrap().unwrap()
    }

    fn empty_batch(fx: &Fx, grab: &Grab) {
        fx.mock.batches.lock().unwrap().insert(
            grab.batch_id.clone(),
            json!({"id": grab.batch_id, "username": "alice", "direction": "Download",
                   "createdAt": "2026-01-01T00:00:00Z", "transfers": [],
                   "options": {"destination": grab.destination}}),
        );
    }

    /// The 2026-10-26 incident replayed: a manual POST to an unreachable
    /// peer takes 10 s while the monitor ticks.  The tick must not resubmit
    /// it (no 409, no false "enqueued"), even with the clock past the margin.
    #[tokio::test]
    async fn a_pending_grab_in_flight_is_not_resubmitted() {
        let fx = fixture(
            MockTransfers {
                offline: Mutex::new(vec!["alice".into()]),
                delay: Mutex::new(Duration::from_millis(400)),
                ..Default::default()
            },
            one_album(),
        )
        .await;
        let g = fx.g.clone();
        let cand = fx.cands[0];
        let call = tokio::spawn(async move { g.grab(cand, GrabMode::Manual).await });
        posts(&fx.mock, 1).await;
        let id = fx.g.store.grabs_for_wanted(fx.wanted).await.unwrap()[0].id;
        fx.clock.advance(RESUBMIT_AFTER * 2);
        monitor(&fx, None).tick().await.unwrap();
        assert_eq!(
            fx.mock
                .log()
                .iter()
                .filter(|l| l.starts_with("POST"))
                .count(),
            1,
            "no resubmit while the first POST runs"
        );
        let out = call.await.unwrap().unwrap();
        assert!(matches!(out, GrabOutcome::Failed { .. }), "{out:?}");
        let row = fx.g.store.get_grab(id).await.unwrap().unwrap();
        assert_eq!(
            (row.state.as_str(), row.reason.as_deref()),
            ("failed", Some("peer alice unreachable"))
        );
        // bob is left for a person (floor unreachable).
        assert_eq!(state(&fx.g, fx.wanted).await, "candidates");
    }

    /// A pending row whose first POST failed after slskd stored the batch:
    /// the resubmit gets a 409 on an empty batch, which is a failed enqueue.
    #[tokio::test]
    async fn resubmit_onto_an_empty_batch_fails_the_grab_and_moves_on() {
        let fx = fixture(MockTransfers::default(), one_album()).await;
        fx.g.store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.8")
            .await
            .unwrap();
        let grab = pending_row(&fx).await;
        empty_batch(&fx, &grab);
        fx.clock.advance(RESUBMIT_AFTER + Duration::from_secs(1));
        monitor(&fx, None).tick().await.unwrap();
        let row = fx.g.store.get_grab(grab.id).await.unwrap().unwrap();
        assert_eq!(
            (row.state.as_str(), row.reason.as_deref()),
            ("failed", Some(EMPTY_BATCH))
        );
        let grabs = fx.g.store.grabs_for_wanted(fx.wanted).await.unwrap();
        assert_eq!(
            (grabs[0].candidate_id, grabs[0].state.as_str()),
            (fx.cands[1], "enqueued"),
            "bob clears the floor and is grabbed next"
        );
        let verdict: String = sqlx::query_scalar("SELECT verdict FROM candidate WHERE id = ?1")
            .bind(fx.cands[0])
            .fetch_one(fx.g.store.pool())
            .await
            .unwrap();
        assert_eq!(verdict, "superseded");
    }

    /// Grab 1 as it sits in production: `enqueued` by a 409 reconcile onto
    /// an empty batch.  The next pass fails it, without waiting out the
    /// 30-minute stall, and the item goes back to the person.
    #[tokio::test]
    async fn enqueued_grab_on_an_empty_batch_fails_on_the_next_pass() {
        let fx = fixture(MockTransfers::default(), one_album()).await;
        let grab = pending_row(&fx).await;
        fx.g.store
            .set_grab_state_if(
                grab.id,
                "pending",
                "enqueued",
                Some("slskd already had this batch (409); reconciled"),
            )
            .await
            .unwrap();
        empty_batch(&fx, &grab);
        monitor(&fx, None).tick().await.unwrap();
        let row = fx.g.store.get_grab(grab.id).await.unwrap().unwrap();
        assert_eq!(
            (row.state.as_str(), row.reason.as_deref()),
            ("failed", Some(EMPTY_BATCH))
        );
        assert!(row.finished_at.is_some());
        let verdicts: Vec<String> = sqlx::query_scalar("SELECT verdict FROM candidate ORDER BY id")
            .fetch_all(fx.g.store.pool())
            .await
            .unwrap();
        assert_eq!(verdicts, ["superseded", "auto_grab"]);
        assert_eq!(state(&fx.g, fx.wanted).await, "candidates");
        assert!(
            !fx.mock
                .log()
                .iter()
                .any(|l| l.starts_with("POST") || l.starts_with("DELETE")),
            "{:?}",
            fx.mock.log()
        );
    }
}
