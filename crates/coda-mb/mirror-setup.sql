-- What coda needs on the MusicBrainz mirror (ADR 0011). Run once, and again
-- after a mirror rebuild, as the database owner:
--
--   ssh root@mb-mirror 'docker exec -i musicbrainz-docker-db-1 \
--     psql -U musicbrainz -d musicbrainz_db' < crates/coda-mb/mirror-setup.sql
--
-- then set the role's password by hand (`ALTER ROLE coda PASSWORD '...'`) and
-- put it in CODA_MB_URL. Every statement is idempotent.
--
-- The mirror's database is C-collated, as musicbrainz-docker creates it. In C,
-- lower() and ILIKE fold ASCII only and pg_trgm finds no trigrams in CJK, so
-- coda's search folds case through the pg_c_utf8 collation and indexes those
-- exact expressions. A query must repeat an index's expression verbatim, so
-- change the two together (crates/coda-mb/src/artist.rs, SEARCH_SQL).

\set ON_ERROR_STOP on

CREATE EXTENSION IF NOT EXISTS pg_trgm WITH SCHEMA public;

DO $$ BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'coda') THEN
    CREATE ROLE coda LOGIN;
  END IF;
END $$;
-- coda's own tables first, then the replicated ones.
ALTER ROLE coda SET search_path = coda, musicbrainz, public;
-- The slowest legitimate statement is the derived-table rebuild, about a
-- minute (src/derived.sql).
ALTER ROLE coda SET statement_timeout = '5min';
ALTER ROLE coda CONNECTION LIMIT 20;
GRANT CONNECT ON DATABASE musicbrainz_db TO coda;
GRANT USAGE ON SCHEMA musicbrainz TO coda;
GRANT SELECT ON ALL TABLES IN SCHEMA musicbrainz TO coda;
-- Tables a MusicBrainz schema upgrade adds.
ALTER DEFAULT PRIVILEGES FOR ROLE musicbrainz IN SCHEMA musicbrainz
  GRANT SELECT ON TABLES TO coda;
-- coda writes only here: the derived tables, owned by coda so it can rebuild
-- them. Replication never touches this schema.
CREATE SCHEMA IF NOT EXISTS coda AUTHORIZATION coda;

-- Artist search indexes. Extra indexes on replicated tables are maintained by
-- the inserts replication makes like any other; a schema upgrade that
-- rebuilds `artist` would drop them, so re-run this file after one.
SET maintenance_work_mem = '1GB';
-- Exact and prefix branches.
CREATE INDEX CONCURRENTLY IF NOT EXISTS coda_artist_lower_name
  ON musicbrainz.artist (lower(name COLLATE "pg_c_utf8") text_pattern_ops);
-- Contains branch. Trigrams of the folded name, so the LIKE needs no ILIKE.
CREATE INDEX CONCURRENTLY IF NOT EXISTS coda_artist_lower_trgm
  ON musicbrainz.artist USING gin (lower(name COLLATE "pg_c_utf8") gin_trgm_ops);
-- Alias branch: without it, a parallel seq scan of artist_alias (96 ms).
CREATE INDEX CONCURRENTLY IF NOT EXISTS coda_artist_alias_lower_name
  ON musicbrainz.artist_alias (lower(name COLLATE "pg_c_utf8"));
-- Label search's contains match (src/label.rs, SEARCH_LABELS_SQL).
CREATE INDEX CONCURRENTLY IF NOT EXISTS coda_label_lower_trgm
  ON musicbrainz.label USING gin (lower(name COLLATE "pg_c_utf8") gin_trgm_ops);
-- The word branch uses MusicBrainz's own artist_idx_txt and
-- artist_idx_txt_sort (mb_simple_tsvector), which fold accents too.
ANALYZE musicbrainz.artist;
ANALYZE musicbrainz.artist_alias;
ANALYZE musicbrainz.label;
