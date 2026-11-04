-- Tables coda derives from a loaded MusicBrainz schema (ADR 0009). The caller
-- sets search_path to the target mb_<date> schema first; import-mb.sh runs this
-- as its `derive` stage, and it can be re-run by hand against a live schema:
--
--   { echo "SET search_path = mb_20261024, public;"; cat scripts/mb-derived.sql; } |
--     docker exec -i coda-mb psql -v ON_ERROR_STOP=1 -U coda -d coda_mb
--
-- Each table is built under a _new name and swapped in by rename, so a rebuild
-- against the live schema holds its exclusive lock for the rename only, not
-- for the build.

-- Each artist's newest release group, by the group's first release date, for
-- the Library's "newest in MusicBrainz" sort. Over the 4,939 library artists
-- the same query took 4.2 s warm and 15 s cold per request; built once for
-- every artist it takes ~26 s (mb_20261024).
--
-- "An artist's release groups" means position 0 in the credit, as on the
-- artist page and in discovery. A group's date is the earliest of its
-- releases' dates, packed as YYYYMMDD with 0 for an unknown month or day, the
-- same packing coda-beets uses for the library's own dates. Undated groups
-- are ignored; an artist with none is absent. Announced releases count (an
-- upcoming album is what this sort is for), but dates more than a year past
-- the build are dropped: in mb_20261024, 15 artists had a newest date in
-- 2031-3036, typos that would pin them to the top of a newest-first sort.
DROP TABLE IF EXISTS coda_artist_latest_release_new;
CREATE TABLE coda_artist_latest_release_new AS
WITH release_date AS (
    SELECT release, date_year * 10000 + coalesce(date_month, 0) * 100 + coalesce(date_day, 0) AS d
    FROM release_country WHERE date_year IS NOT NULL
    UNION ALL
    SELECT release, date_year * 10000 + coalesce(date_month, 0) * 100 + coalesce(date_day, 0)
    FROM release_unknown_country WHERE date_year IS NOT NULL
), rg_first AS (
    SELECT r.release_group, min(rd.d) AS released
    FROM release_date rd JOIN release r ON r.id = rd.release
    WHERE rd.d <= to_char(current_date + interval '1 year', 'YYYYMMDD')::int
    GROUP BY r.release_group
)
-- rg.id breaks a tie between same-day groups so a rebuild is deterministic.
SELECT DISTINCT ON (acn.artist)
       a.gid AS artist_mbid, rg.gid AS release_group_mbid, f.released
FROM rg_first f
JOIN release_group rg ON rg.id = f.release_group
JOIN artist_credit_name acn ON acn.artist_credit = rg.artist_credit AND acn.position = 0
JOIN artist a ON a.id = acn.artist
ORDER BY acn.artist, f.released DESC, rg.id;
ALTER TABLE coda_artist_latest_release_new
    ADD CONSTRAINT coda_artist_latest_release_new_pkey PRIMARY KEY (artist_mbid);
ANALYZE coda_artist_latest_release_new;

BEGIN;
DROP TABLE IF EXISTS coda_artist_latest_release;
ALTER TABLE coda_artist_latest_release_new RENAME TO coda_artist_latest_release;
ALTER TABLE coda_artist_latest_release
    RENAME CONSTRAINT coda_artist_latest_release_new_pkey TO coda_artist_latest_release_pkey;
COMMIT;
