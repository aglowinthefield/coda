-- coda's own state.
--
-- Governing rule: if a fact can be derived from the MusicBrainz replica, the
-- beets library, or slskd, it is NOT a column here. The 243 GiB duplicate
-- download incident under Lidarr/soularr was duplicated state drifting out of
-- sync, and every table below earns its place by holding something no other
-- system knows.
--
-- Times are ISO-8601 UTC strings; MBIDs are TEXT (SQLite has no uuid type).

-- What we watch. Only coda knows this.
CREATE TABLE watch (
    id              INTEGER PRIMARY KEY,
    kind            TEXT NOT NULL CHECK (kind IN ('label','series','artist','release_group')),
    mbid            TEXT NOT NULL,
    name            TEXT NOT NULL,          -- display only; MB is authoritative
    enabled         INTEGER NOT NULL DEFAULT 1,
    -- JSON, holding MusicBrainz type NAMES (e.g. {"primary":["Album","EP"]}).
    -- Deliberately not the Lidarr fork's enum integers: those are an encoding
    -- accident of the tool being replaced, and names are what the discovery
    -- queries match on anyway. The integer mapping is applied once, at seed
    -- time, and then forgotten.
    filters         TEXT NOT NULL DEFAULT '{}',
    created_at      TEXT NOT NULL,
    last_run_at     TEXT,
    UNIQUE (kind, mbid)
);

-- What we want.
--
-- Deliberately has NO artist, title, year or `owned` column. Metadata is read
-- from the MB replica at render time; ownership is asked of beets at decision
-- time. The absence of an `owned` column is the fix for the re-download loop:
-- there is no cached copy to go stale.
CREATE TABLE wanted (
    id                INTEGER PRIMARY KEY,
    rg_mbid           TEXT NOT NULL UNIQUE,
    -- Null once a watch is deleted, or for items added by hand / by API.
    source_watch_id   INTEGER REFERENCES watch(id) ON DELETE SET NULL,
    -- How it got here, kept because "why is this in my list" is a real question.
    source            TEXT NOT NULL DEFAULT 'watch'
                      CHECK (source IN ('watch','manual','api','seed')),
    state             TEXT NOT NULL DEFAULT 'wanted'
                      CHECK (state IN ('wanted','searching','candidates','grabbing',
                                       'handed_off','owned','unavailable','paused')),
    priority          INTEGER NOT NULL DEFAULT 0,
    added_at          TEXT NOT NULL,
    state_changed_at  TEXT NOT NULL,
    last_searched_at  TEXT,
    search_attempts   INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX ix_wanted_state ON wanted (state, priority DESC, added_at);
CREATE INDEX ix_wanted_watch ON wanted (source_watch_id);

-- Why we did what we did. Append-only; this is the anti-black-box table.
CREATE TABLE attempt (
    id               INTEGER PRIMARY KEY,
    wanted_id        INTEGER NOT NULL REFERENCES wanted(id) ON DELETE CASCADE,
    started_at       TEXT NOT NULL,
    finished_at      TEXT,
    queries          TEXT NOT NULL DEFAULT '[]',  -- JSON: the escalation ladder actually issued
    slskd_search_ids TEXT NOT NULL DEFAULT '[]',  -- JSON
    response_count   INTEGER,
    file_count       INTEGER,
    outcome          TEXT CHECK (outcome IN ('grabbed','no_results','all_rejected','error'))
);
CREATE INDEX ix_attempt_wanted ON attempt (wanted_id, started_at DESC);

-- Every candidate considered, including the rejected ones.
--
-- Lidarr's fixed 80% threshold stranded 5,132 files with no explanation. Here
-- the only hard filters are "folder contains no audio" and "peer offline at
-- enqueue"; everything else is scored, kept, and shown with its reasons.
CREATE TABLE candidate (
    id                  INTEGER PRIMARY KEY,
    attempt_id          INTEGER NOT NULL REFERENCES attempt(id) ON DELETE CASCADE,
    username            TEXT NOT NULL,
    -- Raw, backslash-separated, original bytes. Never normalised: Soulseek
    -- paths are Windows-style and the exact string is needed to enqueue.
    remote_folder       TEXT NOT NULL,
    files               TEXT NOT NULL,   -- JSON [{filename,size,length,bitRate,...}]
    score               REAL NOT NULL,
    score_breakdown     TEXT NOT NULL DEFAULT '{}',  -- JSON, per component
    -- JSON [{code,detail,delta}], populated for ACCEPTED candidates too so the
    -- UI can always answer "why this one".
    reasons             TEXT NOT NULL DEFAULT '[]',
    matched_release_mbid TEXT,           -- which MB release the durations fit best
    verdict             TEXT NOT NULL
                        CHECK (verdict IN ('auto_grab','below_floor','rejected',
                                           'superseded','manual_grab'))
);
CREATE INDEX ix_candidate_attempt ON candidate (attempt_id, score DESC);

-- What we enqueued. batch_id is OUR minted uuid, and slskd returns 409 on a
-- duplicate -- a free idempotency token. (slskd accepts an ExternalId field but
-- silently drops it, so the batch id is the only durable handle.)
CREATE TABLE grab (
    id                INTEGER PRIMARY KEY,
    wanted_id         INTEGER NOT NULL REFERENCES wanted(id),
    candidate_id      INTEGER NOT NULL REFERENCES candidate(id),
    batch_id          TEXT NOT NULL UNIQUE,
    -- Per-grab relative subfolder. Also how we tell our own
    -- DownloadDirectoryComplete events apart from soularr's during parallel
    -- running, which is what makes cutover safe.
    destination       TEXT NOT NULL UNIQUE,
    state             TEXT NOT NULL DEFAULT 'enqueued'
                      CHECK (state IN ('enqueued','downloading','complete',
                                       'stalled','failed','cancelled')),
    enqueued_at       TEXT NOT NULL,
    bytes_transferred INTEGER NOT NULL DEFAULT 0,
    bytes_total       INTEGER NOT NULL DEFAULT 0,
    -- Stall watchdog anchor. Stall is measured in bytes, not wall clock: a
    -- queued transfer behind a slow uploader can sit for hours legitimately.
    last_progress_at  TEXT NOT NULL
);
CREATE INDEX ix_grab_state ON grab (state, last_progress_at);
CREATE INDEX ix_grab_wanted ON grab (wanted_id);

-- Hand-offs to betanin. The UNIQUE on local_dir IS the idempotency lock: insert
-- first, then POST, then record status. A crash in between leaves
-- betanin_status NULL for a reconciler to retry -- strictly better than
-- soulport's read-modify-write state.json, which loses entries on unclean exit.
CREATE TABLE handoff (
    id             INTEGER PRIMARY KEY,
    grab_id        INTEGER REFERENCES grab(id),
    local_dir      TEXT NOT NULL UNIQUE,
    betanin_status INTEGER,
    betanin_body   TEXT,
    at             TEXT NOT NULL
);

-- Durable cursors, e.g. the slskd event-log offset. Events come newest-first,
-- so the cursor is (timestamp, id) and consumers dedupe by event id.
CREATE TABLE cursor (
    name  TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

-- Background work. Deliberately a table plus tokio tasks rather than a job
-- framework: apalis' SQLite backend is release-candidate only, and this gives
-- exactly the retry/backoff/visibility semantics the UI needs to show.
CREATE TABLE job (
    id         INTEGER PRIMARY KEY,
    kind       TEXT NOT NULL,
    payload    TEXT NOT NULL DEFAULT '{}',
    status     TEXT NOT NULL DEFAULT 'pending'
               CHECK (status IN ('pending','running','done','failed')),
    run_after  TEXT NOT NULL,
    attempts   INTEGER NOT NULL DEFAULT 0,
    locked_at  TEXT,
    last_error TEXT,
    created_at TEXT NOT NULL
);
CREATE INDEX ix_job_queue ON job (status, run_after);

CREATE TABLE setting (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE session (
    token      TEXT PRIMARY KEY,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);
CREATE INDEX ix_session_expiry ON session (expires_at);
