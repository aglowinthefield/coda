-- no-transaction
-- A dry-run search (M3) ends with candidates found but nothing grabbed, which
-- the attempt.outcome CHECK has no value for; it also needs somewhere to say
-- why an attempt errored.  SQLite cannot alter a CHECK, so this rebuilds the
-- table (https://www.sqlite.org/lang_altertable.html#otheralter).
--
-- The rebuild runs outside sqlx's transaction because foreign_keys must be
-- OFF while the old table is dropped: DROP TABLE runs an implicit DELETE, and
-- with foreign keys on that cascades into candidate and deletes every row.
-- PRAGMA foreign_keys is a no-op inside a transaction, so it is set first and
-- the rebuild itself gets its own BEGIN/COMMIT.  candidate's REFERENCES
-- attempt(id) names the table, so it binds to the rebuilt one unchanged.
PRAGMA foreign_keys = OFF;

BEGIN;

CREATE TABLE attempt_new (
    id               INTEGER PRIMARY KEY,
    wanted_id        INTEGER NOT NULL REFERENCES wanted(id) ON DELETE CASCADE,
    started_at       TEXT NOT NULL,
    finished_at      TEXT,
    queries          TEXT NOT NULL DEFAULT '[]',
    slskd_search_ids TEXT NOT NULL DEFAULT '[]',
    response_count   INTEGER,
    file_count       INTEGER,
    outcome          TEXT CHECK (outcome IN
                       ('grabbed', 'candidates', 'no_results', 'all_rejected', 'error')),
    reason           TEXT
);

INSERT INTO attempt_new
    (id, wanted_id, started_at, finished_at, queries, slskd_search_ids,
     response_count, file_count, outcome)
SELECT id, wanted_id, started_at, finished_at, queries, slskd_search_ids,
       response_count, file_count, outcome
FROM attempt;

DROP TABLE attempt;
ALTER TABLE attempt_new RENAME TO attempt;

CREATE INDEX ix_attempt_wanted ON attempt (wanted_id, started_at DESC);
CREATE INDEX ix_attempt_finished_at ON attempt (finished_at);

COMMIT;

PRAGMA foreign_keys = ON;
