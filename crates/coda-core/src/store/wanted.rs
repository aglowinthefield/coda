use sqlx::Row;

use super::Store;
use crate::Error;

/// Every value the `wanted.state` column is allowed to hold.
///
/// Converting to/from the DB string is via `as_str` / `parse`; the exhaustive
/// match in `parse` means adding a ninth value here forces a compile error on
/// every switch that forgot to handle it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WantedState {
    Wanted,
    Searching,
    Candidates,
    Grabbing,
    HandedOff,
    Owned,
    Unavailable,
    Paused,
}

impl WantedState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wanted => "wanted",
            Self::Searching => "searching",
            Self::Candidates => "candidates",
            Self::Grabbing => "grabbing",
            Self::HandedOff => "handed_off",
            Self::Owned => "owned",
            Self::Unavailable => "unavailable",
            Self::Paused => "paused",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "wanted" => Some(Self::Wanted),
            "searching" => Some(Self::Searching),
            "candidates" => Some(Self::Candidates),
            "grabbing" => Some(Self::Grabbing),
            "handed_off" => Some(Self::HandedOff),
            "owned" => Some(Self::Owned),
            "unavailable" => Some(Self::Unavailable),
            "paused" => Some(Self::Paused),
            _ => None,
        }
    }

    /// Every legal (from, to) pair. This is the single source of truth; the DB
    /// CHECK constraint is only a last resort against direct SQL writes.
    ///
    /// Design notes (one line per edge, grouped by from-state):
    /// - Paused is reachable from any active state (wanted/searching/candidates/
    ///   grabbing) and from `unavailable`, which the search sweep re-searches,
    ///   so it must be unmonitorable too; it always unpauses back to `wanted` because the previous
    ///   state is not stored.
    /// - `owned` is reachable from `wanted` (pre-search ownership check) and
    ///   from `handed_off` (betanin confirmed import).
    /// - `handed_off → wanted` covers the betanin-rejected / re-search path.
    fn is_valid_transition(from: WantedState, to: WantedState) -> bool {
        matches!(
            (from, to),
            // ── from wanted ─────────────────────────────────────────────────
            (Self::Wanted,     Self::Searching)   // search initiated
            | (Self::Wanted,   Self::Owned)        // pre-search ownership check
            | (Self::Wanted,   Self::Unavailable)  // immediate no-results
            | (Self::Wanted,   Self::Paused)       // user pauses
            // ── from searching ──────────────────────────────────────────────
            | (Self::Searching, Self::Candidates)  // search returned results
            | (Self::Searching, Self::Unavailable) // all escalations exhausted
            | (Self::Searching, Self::Wanted)      // error / timeout, back to queue
            | (Self::Searching, Self::Paused)      // user pauses
            // ── from candidates ─────────────────────────────────────────────
            | (Self::Candidates, Self::Grabbing)   // auto-grab or manual-grab
            | (Self::Candidates, Self::Unavailable)// all candidates rejected
            | (Self::Candidates, Self::Wanted)     // rejected, reset for retry
            | (Self::Candidates, Self::Paused)     // user pauses
            | (Self::Candidates, Self::Owned)      // owned at the pre-enqueue check
            // ── from grabbing ────────────────────────────────────────────────
            | (Self::Grabbing, Self::HandedOff)    // download complete, importer took it
            | (Self::Grabbing, Self::Candidates)   // stall re-source: more candidates
            | (Self::Grabbing, Self::Wanted)       // stall, all candidates tried
            | (Self::Grabbing, Self::Unavailable)  // stall, max attempts reached
            | (Self::Grabbing, Self::Paused)       // user pauses
            // ── from handed_off ──────────────────────────────────────────────
            | (Self::HandedOff, Self::Owned)       // betanin confirmed import
            | (Self::HandedOff, Self::Wanted)      // betanin rejected, re-search
            // ── from owned ───────────────────────────────────────────────────
            | (Self::Owned, Self::Wanted)          // user resets to re-acquire
            // ── from unavailable ─────────────────────────────────────────────
            | (Self::Unavailable, Self::Wanted)    // user resets / search sweep retries
            | (Self::Unavailable, Self::Paused)    // user unmonitors
            | (Self::Unavailable, Self::Grabbing)  // manual grab of a below-floor candidate
            | (Self::Unavailable, Self::Owned)     // owned at the pre-enqueue check
            // ── from paused ──────────────────────────────────────────────────
            | (Self::Paused, Self::Wanted) // user unpauses
        )
    }
}

/// How a wanted item came to be. Kept because "why is this in my list?" is a
/// question the UI must be able to answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WantedSource {
    Watch,
    Manual,
    Api,
    Seed,
}

impl WantedSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Watch => "watch",
            Self::Manual => "manual",
            Self::Api => "api",
            Self::Seed => "seed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct WantedItem {
    pub id: i64,
    pub rg_mbid: String,
    pub source: String,
    pub state: String,
    pub priority: i64,
    pub added_at: String,
}

/// A wanted row with every column the album page shows, including the name
/// of the watch that added it.
#[derive(Debug, Clone)]
pub struct WantedRecord {
    pub id: i64,
    pub rg_mbid: String,
    pub source: String,
    pub state: String,
    /// Null once the watch is deleted, and for manual/API/seed items.
    pub source_watch_id: Option<i64>,
    /// coda's own display copy from `watch.name`.
    pub watch_name: Option<String>,
    pub added_at: String,
    pub state_changed_at: String,
    pub last_searched_at: Option<String>,
    pub search_attempts: i64,
}

/// One row from `wanted_state_history`. `from_state` is None only for the
/// initial "added as wanted" row; all transitions have both states.
#[derive(Debug, Clone)]
pub struct WantedStateHistoryRow {
    pub id: i64,
    pub wanted_id: i64,
    pub from_state: Option<String>,
    pub to_state: String,
    pub reason: String,
    pub actor: String,
    pub at: String,
}

impl Store {
    /// Add a wanted item if it is not already tracked. Appends a genesis row
    /// to `wanted_state_history` (from_state = NULL) so the full lifecycle is
    /// visible from day one.
    ///
    /// Returns true when a row was created. Existing rows are left untouched:
    /// re-running discovery must never reset state or lose a grab in flight.
    pub async fn add_wanted(
        &self,
        rg_mbid: &str,
        source: WantedSource,
        source_watch_id: Option<i64>,
    ) -> Result<bool, Error> {
        let now = self.now_iso();
        let mut tx = self.pool.begin().await?;

        let res = sqlx::query(
            "INSERT INTO wanted (rg_mbid, source, source_watch_id, added_at, state_changed_at)
             VALUES (?1, ?2, ?3, ?4, ?4)
             ON CONFLICT (rg_mbid) DO NOTHING",
        )
        .bind(rg_mbid)
        .bind(source.as_str())
        .bind(source_watch_id)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        if res.rows_affected() > 0 {
            let id: i64 = sqlx::query_scalar("SELECT last_insert_rowid()")
                .fetch_one(&mut *tx)
                .await?;

            sqlx::query(
                "INSERT INTO wanted_state_history
                     (wanted_id, from_state, to_state, reason, actor, at)
                 VALUES (?1, NULL, 'wanted', ?2, ?3, ?4)",
            )
            .bind(id)
            .bind(source.as_str())
            .bind("discovery")
            .bind(&now)
            .execute(&mut *tx)
            .await?;

            tx.commit().await?;
            Ok(true)
        } else {
            tx.rollback().await?;
            Ok(false)
        }
    }

    /// Wanted items in a given state, highest priority first.
    pub async fn list_wanted(&self, state: &str, limit: i64) -> Result<Vec<WantedItem>, Error> {
        let rows = sqlx::query(
            "SELECT id, rg_mbid, source, state, priority, added_at
             FROM wanted WHERE state = ?1
             ORDER BY priority DESC, added_at
             LIMIT ?2",
        )
        .bind(state)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| WantedItem {
                id: r.get("id"),
                rg_mbid: r.get("rg_mbid"),
                source: r.get("source"),
                state: r.get("state"),
                priority: r.get("priority"),
                added_at: r.get("added_at"),
            })
            .collect())
    }

    /// `(id, rg_mbid, state)` of every item the ownership sweep may close:
    /// those still waiting (`wanted`) or given up on (`unavailable`). Items
    /// in flight, paused or already owned are left to their own flow.
    pub async fn wanted_open_for_ownership(
        &self,
    ) -> Result<Vec<(i64, String, WantedState)>, Error> {
        let rows = sqlx::query(
            "SELECT id, rg_mbid, state FROM wanted
             WHERE state IN ('wanted', 'unavailable') ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let state = WantedState::parse(&r.get::<String, _>("state"))?;
                Some((r.get("id"), r.get("rg_mbid"), state))
            })
            .collect())
    }

    /// Items the background search sweep should queue now, best first.
    ///
    /// Eligible: `wanted` or `unavailable`, with no search job already
    /// pending or running for them, and not searched since their backoff
    /// began. Backoff is a day after the first search, doubling to a week
    /// (`search_attempts` counts every search, so a run of empty results
    /// slows down). `candidates` is left for a person to pick from, and
    /// paused items are unmonitored. Order: never searched first, then
    /// watch-sourced ahead of seed rows, then priority, then longest since
    /// last searched.
    pub async fn wanted_due_for_search(&self, limit: i64) -> Result<Vec<i64>, Error> {
        let rows = sqlx::query_scalar(
            "SELECT w.id FROM wanted w
             WHERE w.state IN ('wanted', 'unavailable')
               AND NOT EXISTS (
                   SELECT 1 FROM job j
                   WHERE j.kind = 'search' AND j.status IN ('pending', 'running')
                     AND json_extract(j.payload, '$.wanted_id') = w.id)
               AND (w.last_searched_at IS NULL
                    OR strftime('%Y-%m-%dT%H:%M:%fZ', w.last_searched_at,
                         '+' || (24 * min(1 << (max(w.search_attempts, 1) - 1), 7)) || ' hours')
                       <= ?1)
             ORDER BY w.last_searched_at IS NOT NULL,
                      w.source = 'seed',
                      w.priority DESC,
                      w.last_searched_at,
                      w.id
             LIMIT ?2",
        )
        .bind(self.now_iso())
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_wanted(&self, id: i64) -> Result<Option<WantedItem>, Error> {
        let row = sqlx::query(
            "SELECT id, rg_mbid, source, state, priority, added_at FROM wanted WHERE id = ?1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| WantedItem {
            id: r.get("id"),
            rg_mbid: r.get("rg_mbid"),
            source: r.get("source"),
            state: r.get("state"),
            priority: r.get("priority"),
            added_at: r.get("added_at"),
        }))
    }

    /// The wanted row for a release group, if coda tracks it. Served by the
    /// UNIQUE index on `rg_mbid`.
    pub async fn wanted_by_rg_mbid(&self, rg_mbid: &str) -> Result<Option<WantedRecord>, Error> {
        let row = sqlx::query(
            "SELECT w.id, w.rg_mbid, w.source, w.state, w.source_watch_id,
                    wt.name AS watch_name, w.added_at, w.state_changed_at,
                    w.last_searched_at, w.search_attempts
             FROM wanted w
             LEFT JOIN watch wt ON wt.id = w.source_watch_id
             WHERE w.rg_mbid = ?1",
        )
        .bind(rg_mbid)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| WantedRecord {
            id: r.get("id"),
            rg_mbid: r.get("rg_mbid"),
            source: r.get("source"),
            state: r.get("state"),
            source_watch_id: r.get("source_watch_id"),
            watch_name: r.get("watch_name"),
            added_at: r.get("added_at"),
            state_changed_at: r.get("state_changed_at"),
            last_searched_at: r.get("last_searched_at"),
            search_attempts: r.get("search_attempts"),
        }))
    }

    /// Stamp a search start: `last_searched_at` and `search_attempts` feed the
    /// background scheduler's backoff, so they move whenever a search runs.
    pub async fn mark_searched(&self, id: i64) -> Result<(), Error> {
        sqlx::query(
            "UPDATE wanted SET last_searched_at = ?2, search_attempts = search_attempts + 1
             WHERE id = ?1",
        )
        .bind(id)
        .bind(self.now_iso())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn count_wanted_by_state(&self) -> Result<Vec<(String, i64)>, Error> {
        let rows =
            sqlx::query("SELECT state, count(*) AS n FROM wanted GROUP BY state ORDER BY n DESC")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.get("state"), r.get("n")))
            .collect())
    }

    /// Move a wanted item to a new state, recording the reason and actor.
    ///
    /// This is the ONLY writer of `wanted.state`. Every caller — discovery,
    /// the search loop, the grab watchdog, the stall watchdog, and the user API
    /// — must go through here. The transition table in `WantedState` is the
    /// enforcement point; the DB CHECK is a last-resort guard against direct
    /// SQL writes.
    ///
    /// On success, a row is appended to `wanted_state_history` before the
    /// column is updated, so the history is always at least as current as the
    /// state column.
    pub async fn set_wanted_state(
        &self,
        id: i64,
        to: WantedState,
        reason: &str,
        actor: &str,
    ) -> Result<(), Error> {
        let now = self.now_iso();
        let mut tx = self.pool.begin().await?;

        // Read the current state inside the transaction so the check and the
        // write are a single unit (SQLite serialises all writers).
        let current_str: Option<String> =
            sqlx::query_scalar("SELECT state FROM wanted WHERE id = ?1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;

        let current_str = current_str.ok_or(Error::WantedNotFound(id))?;

        // The DB CHECK guarantees the stored value is one we know; unwrap is safe.
        let from = WantedState::parse(&current_str).unwrap_or_else(|| {
            panic!("wanted.state {current_str:?} in DB is not a known WantedState value");
        });

        if !WantedState::is_valid_transition(from, to) {
            return Err(Error::IllegalTransition { from, to });
        }

        sqlx::query(
            "INSERT INTO wanted_state_history
                 (wanted_id, from_state, to_state, reason, actor, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(id)
        .bind(from.as_str())
        .bind(to.as_str())
        .bind(reason)
        .bind(actor)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE wanted
                SET state = ?2, state_changed_at = ?3
              WHERE id = ?1",
        )
        .bind(id)
        .bind(to.as_str())
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(())
    }

    /// Move a wanted item from `from` to `to` only if it is still in `from`.
    ///
    /// Returns `Ok(false)`, writing nothing, when the row has moved on: the
    /// caller decided on a state that no longer holds. Every write that
    /// decides from an earlier read goes through here, because a plain
    /// `set_wanted_state` after a read lets a job overwrite a pause that
    /// landed in between (paused -> wanted is a legal edge, so the
    /// transition table alone does not catch it).
    pub async fn set_wanted_state_if(
        &self,
        id: i64,
        from: WantedState,
        to: WantedState,
        reason: &str,
        actor: &str,
    ) -> Result<bool, Error> {
        if !WantedState::is_valid_transition(from, to) {
            return Err(Error::IllegalTransition { from, to });
        }
        let now = self.now_iso();
        let mut tx = self.pool.begin().await?;
        // The WHERE on state is the compare; SQLite serialises writers, so
        // nothing can change the row between it and the history insert.
        let res = sqlx::query(
            "UPDATE wanted SET state = ?3, state_changed_at = ?4
             WHERE id = ?1 AND state = ?2",
        )
        .bind(id)
        .bind(from.as_str())
        .bind(to.as_str())
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() == 0 {
            let exists: Option<i64> = sqlx::query_scalar("SELECT id FROM wanted WHERE id = ?1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
            tx.rollback().await?;
            return match exists {
                Some(_) => Ok(false),
                None => Err(Error::WantedNotFound(id)),
            };
        }
        sqlx::query(
            "INSERT INTO wanted_state_history
                 (wanted_id, from_state, to_state, reason, actor, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(id)
        .bind(from.as_str())
        .bind(to.as_str())
        .bind(reason)
        .bind(actor)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Full state history for one wanted item, newest first.
    pub async fn wanted_state_history(
        &self,
        wanted_id: i64,
    ) -> Result<Vec<WantedStateHistoryRow>, Error> {
        let rows = sqlx::query(
            "SELECT id, wanted_id, from_state, to_state, reason, actor, at
             FROM wanted_state_history
             WHERE wanted_id = ?1
             ORDER BY at DESC, id DESC",
        )
        .bind(wanted_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| WantedStateHistoryRow {
                id: r.get("id"),
                wanted_id: r.get("wanted_id"),
                from_state: r.get("from_state"),
                to_state: r.get("to_state"),
                reason: r.get("reason"),
                actor: r.get("actor"),
                at: r.get("at"),
            })
            .collect())
    }
}

impl Store {
    /// Wanted items for these release groups, keyed by `rg_mbid`, in one
    /// query. For the artist page, which marks each group wanted or not.
    pub async fn wanted_by_rg_mbids(
        &self,
        rg_mbids: &[String],
    ) -> Result<std::collections::HashMap<String, WantedItem>, Error> {
        if rg_mbids.is_empty() {
            return Ok(Default::default());
        }
        let ids = serde_json::to_string(rg_mbids).expect("strings serialise");
        let rows = sqlx::query(
            "SELECT id, rg_mbid, source, state, priority, added_at
             FROM wanted WHERE rg_mbid IN (SELECT value FROM json_each(?1))",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| {
                let w = WantedItem {
                    id: r.get("id"),
                    rg_mbid: r.get("rg_mbid"),
                    source: r.get("source"),
                    state: r.get("state"),
                    priority: r.get("priority"),
                    added_at: r.get("added_at"),
                };
                (w.rg_mbid.clone(), w)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::test_store;

    #[tokio::test]
    async fn sweep_picks_unsearched_watch_items_before_seed_and_skips_the_rest() {
        let s = test_store().await;
        let add = |rg: &'static str, src| {
            let s = s.clone();
            async move {
                s.add_wanted(rg, src, None).await.unwrap();
                s.wanted_by_rg_mbid(rg).await.unwrap().unwrap().id
            }
        };
        let seed = add("seed", WantedSource::Seed).await;
        let watch = add("watch", WantedSource::Watch).await;
        let recent = add("recent", WantedSource::Watch).await;
        let paused = add("paused", WantedSource::Watch).await;
        let queued = add("queued", WantedSource::Watch).await;
        let cand = add("cand", WantedSource::Watch).await;
        s.mark_searched(recent).await.unwrap();
        s.set_wanted_state(paused, WantedState::Paused, "t", "t")
            .await
            .unwrap();
        s.set_wanted_state(cand, WantedState::Searching, "t", "t")
            .await
            .unwrap();
        s.set_wanted_state(cand, WantedState::Candidates, "t", "t")
            .await
            .unwrap();
        sqlx::query("INSERT INTO job (kind, payload, run_after, created_at) VALUES ('search', ?1, '1970-01-01', '1970-01-01')")
            .bind(format!("{{\"wanted_id\":{queued},\"priority\":\"background\"}}"))
            .execute(&s.pool)
            .await
            .unwrap();

        assert_eq!(s.wanted_due_for_search(10).await.unwrap(), [watch, seed]);
        assert_eq!(s.wanted_due_for_search(1).await.unwrap(), [watch]);

        // Searched long ago: due again, behind the never-searched.
        sqlx::query(
            "UPDATE wanted SET last_searched_at = '2020-01-01T00:00:00.000Z' WHERE id = ?1",
        )
        .bind(recent)
        .execute(&s.pool)
        .await
        .unwrap();
        assert_eq!(
            s.wanted_due_for_search(10).await.unwrap(),
            [watch, seed, recent]
        );
    }

    /// Re-running discovery must not disturb items already in flight -- this is
    /// the property that stops the re-request loop.
    #[tokio::test]
    async fn adding_a_wanted_item_twice_does_not_reset_it() {
        let s = test_store().await;
        assert!(
            s.add_wanted("rg-1", WantedSource::Watch, None)
                .await
                .unwrap()
        );

        let id = s.list_wanted("wanted", 10).await.unwrap()[0].id;
        // Advance through a valid path to get the item in-flight.
        // (The exact intermediate states are not what this test cares about.)
        s.set_wanted_state(id, WantedState::Searching, "search started", "system")
            .await
            .unwrap();
        s.set_wanted_state(id, WantedState::Candidates, "3 folders found", "system")
            .await
            .unwrap();
        s.set_wanted_state(id, WantedState::Grabbing, "auto-grab score 0.9", "system")
            .await
            .unwrap();

        // Discovery runs again and sees the same release group.
        assert!(
            !s.add_wanted("rg-1", WantedSource::Watch, None)
                .await
                .unwrap(),
            "second add must be a no-op"
        );

        assert!(s.list_wanted("wanted", 10).await.unwrap().is_empty());
    }

    /// A paused item stays paused when its watch rediscovers it: unmonitoring
    /// is the user's decision, and discovery only ever inserts.
    #[tokio::test]
    async fn rediscovery_does_not_unpause() {
        let s = test_store().await;
        let watch = s
            .upsert_watch(crate::WatchKind::Label, "label-1", "Warp", "{}")
            .await
            .unwrap();
        assert!(
            s.add_wanted("rg-p", WantedSource::Watch, Some(watch))
                .await
                .unwrap()
        );
        let w = s.wanted_by_rg_mbid("rg-p").await.unwrap().unwrap();
        assert_eq!(w.source_watch_id, Some(watch));
        assert_eq!(w.watch_name.as_deref(), Some("Warp"));
        assert_eq!(w.search_attempts, 0);
        assert!(w.last_searched_at.is_none());
        s.set_wanted_state(w.id, WantedState::Paused, "unmonitored", "user")
            .await
            .unwrap();

        assert!(
            !s.add_wanted("rg-p", WantedSource::Watch, Some(watch))
                .await
                .unwrap()
        );
        let after = s.wanted_by_rg_mbid("rg-p").await.unwrap().unwrap();
        assert_eq!(after.id, w.id);
        assert_eq!(after.state, "paused");
        assert_eq!(s.wanted_state_history(w.id).await.unwrap().len(), 2);
        assert!(s.wanted_by_rg_mbid("rg-none").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn rejects_illegal_transition() {
        let s = test_store().await;
        s.add_wanted("rg-2", WantedSource::Seed, None)
            .await
            .unwrap();
        let id = s.list_wanted("wanted", 10).await.unwrap()[0].id;

        // wanted → handed_off skips the whole search+grab pipeline.
        let err = s
            .set_wanted_state(id, WantedState::HandedOff, "test", "test")
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::IllegalTransition { .. }),
            "expected IllegalTransition, got {err}"
        );

        // State must not have changed.
        let items = s.list_wanted("wanted", 10).await.unwrap();
        assert_eq!(items.len(), 1, "item must still be in 'wanted'");
    }

    /// The history table records genesis + every subsequent transition; the UI
    /// can reconstruct the full lifecycle from it.
    #[tokio::test]
    async fn history_is_recorded_for_each_transition() {
        let s = test_store().await;
        s.add_wanted("rg-3", WantedSource::Watch, None)
            .await
            .unwrap();
        let id = s.list_wanted("wanted", 10).await.unwrap()[0].id;

        s.set_wanted_state(id, WantedState::Searching, "search loop started", "system")
            .await
            .unwrap();
        s.set_wanted_state(
            id,
            WantedState::Candidates,
            "search returned 3 folders",
            "system",
        )
        .await
        .unwrap();
        s.set_wanted_state(id, WantedState::Grabbing, "auto-grab score 0.92", "system")
            .await
            .unwrap();

        let history = s.wanted_state_history(id).await.unwrap();
        // 1 genesis row + 3 transition rows
        assert_eq!(
            history.len(),
            4,
            "expected 4 history rows, got {}",
            history.len()
        );

        // Newest first: last transition is at index 0.
        let newest = &history[0];
        assert_eq!(newest.from_state.as_deref(), Some("candidates"));
        assert_eq!(newest.to_state, "grabbing");
        assert_eq!(newest.reason, "auto-grab score 0.92");

        // Genesis row is last; from_state is NULL.
        let genesis = history.last().unwrap();
        assert!(
            genesis.from_state.is_none(),
            "genesis from_state must be NULL"
        );
        assert_eq!(genesis.to_state, "wanted");
    }

    /// set_wanted_state returns WantedNotFound for a non-existent id, and
    /// does not write any history row.
    #[tokio::test]
    async fn set_wanted_state_rejects_unknown_id() {
        let s = test_store().await;
        let err = s
            .set_wanted_state(9999, WantedState::Searching, "test", "test")
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::WantedNotFound(9999)),
            "expected WantedNotFound, got {err}"
        );
    }

    /// Every state in the WantedState enum is reachable from at least one
    /// other state. This guards against accidentally deleting or forgetting a
    /// state from the transition table.
    #[tokio::test]
    async fn every_state_is_reachable_from_at_least_one_predecessor() {
        use WantedState::*;
        let all = [
            Wanted,
            Searching,
            Candidates,
            Grabbing,
            HandedOff,
            Owned,
            Unavailable,
            Paused,
        ];
        for target in all {
            let has_predecessor = all
                .iter()
                .any(|&from| WantedState::is_valid_transition(from, target));
            assert!(
                has_predecessor || target == Wanted,
                "{:?} has no predecessor in the transition table",
                target
            );
        }
    }

    /// Every state that has at least one successor can actually be left.
    /// Combined with the predecessor test above, this catches isolated states.
    #[tokio::test]
    async fn every_non_terminal_state_has_at_least_one_successor() {
        use WantedState::*;
        // Owned and Unavailable are terminal unless the user resets them.
        // Both have `→ Wanted` as their single outgoing edge, so they are not
        // truly terminal. Only a deliberately dead state would have zero
        // successors and that would be a bug.
        let all = [
            Wanted,
            Searching,
            Candidates,
            Grabbing,
            HandedOff,
            Owned,
            Unavailable,
            Paused,
        ];
        for from in all {
            let has_successor = all
                .iter()
                .any(|&to| WantedState::is_valid_transition(from, to));
            assert!(
                has_successor,
                "{:?} has no successor in the transition table — is it deliberately terminal?",
                from
            );
        }
    }

    /// The search job re-searches unavailable items, so a user must be able
    /// to stop that by unmonitoring them.
    #[tokio::test]
    async fn unavailable_can_be_unmonitored() {
        let s = test_store().await;
        s.add_wanted("rg-u", WantedSource::Manual, None)
            .await
            .unwrap();
        let id = s.wanted_by_rg_mbid("rg-u").await.unwrap().unwrap().id;
        s.set_wanted_state(id, WantedState::Unavailable, "no results", "search")
            .await
            .unwrap();
        s.set_wanted_state(id, WantedState::Paused, "unmonitored", "user")
            .await
            .unwrap();
        assert_eq!(
            s.wanted_by_rg_mbid("rg-u").await.unwrap().unwrap().state,
            "paused"
        );
    }

    /// wanted → grabbing is not a valid direct transition; it must go through
    /// searching → candidates → grabbing.
    #[tokio::test]
    async fn wanted_to_grabbing_is_not_direct() {
        assert!(!WantedState::is_valid_transition(
            WantedState::Wanted,
            WantedState::Grabbing
        ));
    }

    /// The compare-and-set writes only when the row is still in `from`, and
    /// records history only for the write that happened.
    #[tokio::test]
    async fn set_if_writes_only_from_the_expected_state() {
        let s = test_store().await;
        s.add_wanted("rg-cas", WantedSource::Manual, None)
            .await
            .unwrap();
        let id = s.wanted_by_rg_mbid("rg-cas").await.unwrap().unwrap().id;
        // A pause lands after a job read `wanted`.
        s.set_wanted_state(id, WantedState::Paused, "unmonitored", "user")
            .await
            .unwrap();
        let wrote = s
            .set_wanted_state_if(
                id,
                WantedState::Wanted,
                WantedState::Searching,
                "go",
                "search",
            )
            .await
            .unwrap();
        assert!(!wrote);
        let w = s.wanted_by_rg_mbid("rg-cas").await.unwrap().unwrap();
        assert_eq!(w.state, "paused");
        let to: Vec<_> = s
            .wanted_state_history(id)
            .await
            .unwrap()
            .into_iter()
            .map(|h| h.to_state)
            .collect();
        assert_eq!(to, ["paused", "wanted"]);

        assert!(
            s.set_wanted_state_if(
                id,
                WantedState::Paused,
                WantedState::Wanted,
                "monitored",
                "user"
            )
            .await
            .unwrap()
        );
        let h = &s.wanted_state_history(id).await.unwrap()[0];
        assert_eq!(
            (
                h.from_state.as_deref(),
                h.to_state.as_str(),
                h.reason.as_str(),
                h.actor.as_str()
            ),
            (Some("paused"), "wanted", "monitored", "user")
        );

        assert!(matches!(
            s.set_wanted_state_if(id, WantedState::Wanted, WantedState::HandedOff, "x", "x")
                .await,
            Err(Error::IllegalTransition { .. })
        ));
        assert!(matches!(
            s.set_wanted_state_if(9999, WantedState::Wanted, WantedState::Paused, "x", "x")
                .await,
            Err(Error::WantedNotFound(9999))
        ));
    }

    #[tokio::test]
    async fn wanted_by_rg_mbids_returns_only_tracked_groups() {
        let s = test_store().await;
        s.add_wanted("rg-a", WantedSource::Manual, None)
            .await
            .unwrap();
        s.add_wanted("rg-b", WantedSource::Watch, None)
            .await
            .unwrap();

        let got = s
            .wanted_by_rg_mbids(&["rg-a".into(), "rg-missing".into()])
            .await
            .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got["rg-a"].state, "wanted");
        assert_eq!(got["rg-a"].source, "manual");
    }
}
