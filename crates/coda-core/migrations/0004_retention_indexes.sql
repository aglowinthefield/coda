-- Indexes to make retention pruning efficient.
--
-- The prune query filters on finished_at, finds the latest attempt per wanted
-- via the existing ix_attempt_wanted index, and checks whether any candidate
-- in the attempt was grabbed.

CREATE INDEX IF NOT EXISTS ix_attempt_finished_at ON attempt (finished_at);
CREATE INDEX IF NOT EXISTS ix_grab_candidate ON grab (candidate_id);