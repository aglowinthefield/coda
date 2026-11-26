-- The release a person chose on the Imports page ("Import as"), used in
-- place of the candidate's matched release on the next hand-off. NULL means
-- coda's own match. A decision coda makes, so it is stored; nothing outside
-- coda knows it.
ALTER TABLE handoff ADD COLUMN release_mbid TEXT;
