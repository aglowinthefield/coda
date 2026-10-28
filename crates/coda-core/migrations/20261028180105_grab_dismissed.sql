-- dismissed_at: when the user cleared a stalled or failed grab from the
-- Activity page's "Needs attention" list.  The row and its reason stay, so
-- the album page still says why the source was dropped; Activity skips it.
ALTER TABLE grab ADD COLUMN dismissed_at TEXT;
