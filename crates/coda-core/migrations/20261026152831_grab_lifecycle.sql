-- no-transaction
-- M4 enqueue + monitor needs more of the grab row than 0001 gave it:
--
-- * state 'pending': the row is written with our minted batch id BEFORE the
--   POST to slskd.  A crash between the two leaves a pending row, which the
--   reconciler resolves by asking slskd for that batch id (found: enqueued;
--   404: re-POST, which 409s if it had landed after all).
-- * reason: why a grab ended failed / stalled / cancelled, shown on the album
--   page next to the candidate's own reasons.
-- * album_dir: the hand-off target, taken verbatim from the first
--   DownloadDirectoryComplete event for this grab.  The event log cursor
--   moves past the event, and a multi-disc batch may not be finished when
--   it arrives, so the directory has to be remembered until it is.
-- * min_place_in_queue / queue_progress_at: the stall watchdog's "queued and
--   advancing" test needs the last seen queue position and when it last
--   dropped, across restarts.
-- * finished_at: when the grab reached an end state.
-- * state 'downloaded': every transfer succeeded and the album folder is
--   known; the grab waits there for the configured importer (ADR 0007).
--   'complete' stays legal for rows the M3 crash-safety pipeline wrote.
--
-- handoff gains importer-neutral columns (ADR 0007): which importer took the
-- folder, its outcome, a reason, and the importer's own id for the job.  The
-- betanin_* columns from 0001 stay for old rows; new code writes these.
-- outcome NULL is "inserted, not yet answered": the reconciler's work list.
--
-- SQLite cannot alter a CHECK, so this rebuilds the table with the pattern
-- of 20261025055000: foreign keys off outside the transaction so DROP TABLE
-- does not cascade, then BEGIN/COMMIT.  handoff's REFERENCES grab(id) names
-- the table and binds to the rebuilt one.
PRAGMA foreign_keys = OFF;

BEGIN;

CREATE TABLE grab_new (
    id                 INTEGER PRIMARY KEY,
    wanted_id          INTEGER NOT NULL REFERENCES wanted(id),
    candidate_id       INTEGER NOT NULL REFERENCES candidate(id),
    batch_id           TEXT NOT NULL UNIQUE,
    destination        TEXT NOT NULL UNIQUE,
    state              TEXT NOT NULL DEFAULT 'pending'
                       CHECK (state IN ('pending','enqueued','downloading','downloaded',
                                        'complete','stalled','failed','cancelled')),
    enqueued_at        TEXT NOT NULL,
    bytes_transferred  INTEGER NOT NULL DEFAULT 0,
    bytes_total        INTEGER NOT NULL DEFAULT 0,
    last_progress_at   TEXT NOT NULL,
    reason             TEXT,
    album_dir          TEXT,
    min_place_in_queue INTEGER,
    queue_progress_at  TEXT,
    finished_at        TEXT
);

INSERT INTO grab_new
    (id, wanted_id, candidate_id, batch_id, destination, state, enqueued_at,
     bytes_transferred, bytes_total, last_progress_at)
SELECT id, wanted_id, candidate_id, batch_id, destination, state, enqueued_at,
       bytes_transferred, bytes_total, last_progress_at
FROM grab;

DROP TABLE grab;
ALTER TABLE grab_new RENAME TO grab;

CREATE INDEX ix_grab_state ON grab (state, last_progress_at);
CREATE INDEX ix_grab_wanted ON grab (wanted_id);

ALTER TABLE handoff ADD COLUMN importer TEXT;
ALTER TABLE handoff ADD COLUMN outcome TEXT CHECK (outcome IN ('accepted','failed'));
ALTER TABLE handoff ADD COLUMN detail TEXT;
ALTER TABLE handoff ADD COLUMN external_id TEXT;
ALTER TABLE handoff ADD COLUMN finished_at TEXT;
-- Rows written before this migration were answered when betanin_status was set.
UPDATE handoff SET importer = 'betanin',
                   outcome = CASE WHEN betanin_status BETWEEN 200 AND 299 THEN 'accepted'
                                  ELSE 'failed' END,
                   detail = betanin_body
 WHERE betanin_status IS NOT NULL;

COMMIT;

PRAGMA foreign_keys = ON;
