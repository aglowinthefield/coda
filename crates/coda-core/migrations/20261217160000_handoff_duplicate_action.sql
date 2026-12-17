-- A person's answer on the Imports page when beets skipped an import because
-- the library holds an album of the same names (ADR 0012): 'remove' replaces
-- that album, 'keep' imports beside it. NULL leaves the importer's own
-- duplicate setting. Set on every retry, so it applies to that import only.
ALTER TABLE handoff ADD COLUMN duplicate_action TEXT
    CHECK (duplicate_action IN ('keep', 'remove'));
