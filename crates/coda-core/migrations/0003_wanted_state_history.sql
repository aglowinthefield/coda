-- Every change to wanted.state is routed through set_wanted_state, which
-- validates the transition and appends a row here before touching the column.
-- This table is the answer to "why is this album in this state": it is the
-- only record of the reason, so it passes the schema guard (not derivable from
-- MB, beets, or slskd).
--
-- from_state is NULL only for the initial "added as wanted" row written at
-- insert time (actor = creator, reason = source).  All subsequent rows have
-- both states populated.
CREATE TABLE wanted_state_history (
    id         INTEGER PRIMARY KEY,
    wanted_id  INTEGER NOT NULL REFERENCES wanted(id) ON DELETE CASCADE,
    from_state TEXT,
    to_state   TEXT NOT NULL,
    reason     TEXT NOT NULL,
    actor      TEXT NOT NULL,
    at         TEXT NOT NULL
);
CREATE INDEX ix_wanted_state_history_wanted ON wanted_state_history (wanted_id, at DESC);
