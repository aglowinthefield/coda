-- A lease timestamp alone cannot distinguish the worker that originally claimed
-- a job from one that reclaimed it. The token makes completion, failure, and
-- renewal compare-and-set operations, so stale workers cannot overwrite a newer
-- attempt.
ALTER TABLE job ADD COLUMN claim_token TEXT;
