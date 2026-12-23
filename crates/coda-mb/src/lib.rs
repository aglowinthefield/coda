//! Discovery over the local MusicBrainz subset.
//!
//! This replaces the fork's `MusicBrainzLabel` / `MusicBrainzSeries` import
//! lists. Those paged `musicbrainz.org/ws/2/release` at 1 req/s with a 500-item
//! cap and filtered client-side; here it is one indexed SQL query with no cap,
//! against the replicated MusicBrainz database on `mb-mirror` (ADR 0011).
//!
//! The filter semantics deliberately mirror `MusicBrainzLabelParser` so the
//! wanted list does not silently change meaning at cutover. The four that
//! matter, each verified against the fork source on branch `mochi`:
//!
//! 1. Release *status* lives on the release, not the group, so a group
//!    qualifies if ANY of its releases on that label is Official.
//! 2. Groups with a NULL primary type are EXCLUDED. The parser compares
//!    `PrimaryType ?? string.Empty` against the allowed set, and the empty
//!    string is never in it.
//! 3. A group is rejected if ANY of its secondary types is excluded.
//! 4. One item per release group -- a label issues many pressings of the same
//!    album.
//!
//! Types are matched BY NAME, never by id: the fork maps its own enum to MB's
//! JSON strings, and MB's numeric ids are ordered differently again (MB primary
//! is 1=Album 2=Single 3=EP 11=Other 12=Broadcast, while the fork's enum is
//! 0=Album 1=EP 2=Single 3=Broadcast 4=Other).

use sqlx::postgres::{PgPool, PgPoolOptions};
use time::Date;
use uuid::Uuid;

mod album;
mod artist;
mod label;
mod ladder;
mod subject;

pub use album::{Album, AlbumRelease, AlbumTrack, CreditedArtist, ReleaseLabel, format_summary};
pub use artist::{ArtistInfo, ArtistReleaseGroup, ArtistReleaseGroups};
pub use label::{LabelInfo, LabelReleaseGroup, LabelReleaseGroups};
pub use ladder::{max_track_count, min_track_count, search_ladder};
pub use subject::{ArtistAlias, MatchSubject, ReleaseTracklist};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
}

/// A release group surfaced by a watch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseGroupRef {
    pub mbid: Uuid,
    pub title: String,
    pub artist: String,
    pub primary_type: Option<String>,
    pub first_year: Option<i32>,
}

/// Which release types a watch accepts, as MusicBrainz type NAMES.
///
/// Defaults match the fork's: albums and EPs, minus the reissue and
/// compilation noise that makes a label list balloon.
#[derive(Debug, Clone)]
pub struct TypeFilter {
    pub primary: Vec<String>,
    pub excluded_secondary: Vec<String>,
    pub official_only: bool,
    pub exclude_various_artists: bool,
}

impl Default for TypeFilter {
    fn default() -> Self {
        Self {
            primary: vec!["Album".into(), "EP".into()],
            excluded_secondary: vec![
                "Compilation".into(),
                "Live".into(),
                "Remix".into(),
                "DJ-mix".into(),
            ],
            official_only: true,
            exclude_various_artists: true,
        }
    }
}

impl TypeFilter {
    /// Translate the fork's enum integers (as stored in Lidarr's ImportLists
    /// settings JSON) into MusicBrainz type names.
    ///
    /// These integers are the fork's own enum from `MusicBrainzLabelSettings.cs`
    /// -- NOT upstream Lidarr's `SecondaryAlbumType`, which starts at 0=Studio
    /// and orders the rest differently. Unknown values are dropped rather than
    /// guessed at.
    pub fn from_fork_enums(primary: &[i32], excluded_secondary: &[i32]) -> Self {
        let p = |v: &i32| match v {
            0 => Some("Album"),
            1 => Some("EP"),
            2 => Some("Single"),
            3 => Some("Broadcast"),
            4 => Some("Other"),
            _ => None,
        };
        let s = |v: &i32| match v {
            0 => Some("Compilation"),
            1 => Some("Live"),
            2 => Some("Remix"),
            3 => Some("Soundtrack"),
            4 => Some("DJ-mix"),
            5 => Some("Mixtape/Street"),
            6 => Some("Demo"),
            7 => Some("Interview"),
            8 => Some("Spokenword"),
            9 => Some("Audiobook"),
            10 => Some("Audio drama"),
            11 => Some("Field recording"),
            _ => None,
        };
        Self {
            primary: primary.iter().filter_map(p).map(str::to_string).collect(),
            excluded_secondary: excluded_secondary
                .iter()
                .filter_map(s)
                .map(str::to_string)
                .collect(),
            ..Default::default()
        }
    }
}

/// MusicBrainz' single canonical "Various Artists" artist.
const VARIOUS_ARTISTS: &str = "89ad4ac3-39f7-470e-963a-56509c546377";

/// How long a query waits to get a connection, not how long it may run. The
/// wait covers opening a new connection and, when all are busy, waiting for a
/// free one. It must outlast a slow healthy query, or a busy pool fails good
/// requests: Various Artists takes 3.9 s warm. sqlx's default of 30 s would
/// hold every page and job that long in an outage.
const ACQUIRE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Clone is cheap: `PgPool` is internally reference-counted.
#[derive(Clone)]
pub struct MbReplica {
    pool: PgPool,
}

impl MbReplica {
    /// Test-only: returns an MbReplica backed by a lazy pool that never connects.
    ///
    /// Safe as long as no handler actually executes a query. This exists so
    /// auth-layer tests can build the real router without a live Postgres
    /// instance. Do not use in production code.
    pub fn for_testing() -> Self {
        // Nothing listens there: fail in a second, not the default 30 s of
        // reconnect attempts, so handler tests that degrade past MB stay fast.
        let pool = PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_secs(1))
            .connect_lazy("postgresql://localhost/coda_test")
            .expect("URL parses for lazy pool");
        Self { pool }
    }

    /// The server's pool. Nothing connects until the first query, so coda
    /// starts while the replica is unreachable; only a malformed URL fails.
    ///
    /// No query here names a schema. The `coda` role's `search_path` (`coda,
    /// musicbrainz, public`) finds coda's derived tables and the replicated
    /// MusicBrainz tables (ADR 0011).
    pub fn connect_lazy(url: &str) -> Result<Self, Error> {
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .acquire_timeout(ACQUIRE_TIMEOUT)
            .connect_lazy(url)?;
        Ok(Self { pool })
    }

    /// Connect now, giving up after `timeout` instead of sqlx's 30 s default.
    ///
    /// sqlx retries a refused connection until its acquire timeout, so with
    /// no replica (CI) each live test sat 30 s before skipping: 54 tests made
    /// a 14-minute CI run. The live tests connect through this.
    pub async fn connect_within(url: &str, timeout: std::time::Duration) -> Result<Self, Error> {
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .acquire_timeout(timeout)
            .connect(url)
            .await?;
        Ok(Self { pool })
    }

    /// Verify connectivity and return the round-trip latency.
    ///
    /// Job handlers call this before doing work so a replica outage is
    /// recorded as a transient error rather than a data-not-found result.
    pub async fn ping(&self) -> Result<std::time::Duration, Error> {
        let start = std::time::Instant::now();
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(start.elapsed())
    }

    /// Release groups issued by a label. Replaces `MusicBrainzLabel`.
    pub async fn label_release_groups(
        &self,
        label: Uuid,
        f: &TypeFilter,
    ) -> Result<Vec<ReleaseGroupRef>, Error> {
        let mut groups: Vec<ReleaseGroupRef> = sqlx::query_as(LABEL_SQL)
            .bind(label)
            .bind(&f.primary)
            .bind(&f.excluded_secondary)
            .bind(f.official_only)
            .bind(f.exclude_various_artists)
            .bind(Uuid::parse_str(VARIOUS_ARTISTS).expect("constant uuid"))
            .fetch_all(&self.pool)
            .await?;
        self.hydrate_first_years(&mut groups).await?;
        Ok(groups)
    }

    /// Fill in `first_year` for an already-narrowed result set.
    ///
    /// Deliberately a second query rather than a column on the first: computed
    /// inline it costs a `release` traversal per pre-DISTINCT row, whereas this
    /// runs once across the few hundred groups that survived filtering.
    ///
    /// Both date tables are consulted because a release dated only in
    /// `release_unknown_country` would otherwise look undated. MB degrades dates
    /// gracefully (year, year-month, full date), so only the year is taken.
    async fn hydrate_first_years(&self, groups: &mut [ReleaseGroupRef]) -> Result<(), Error> {
        if groups.is_empty() {
            return Ok(());
        }
        let ids: Vec<Uuid> = groups.iter().map(|g| g.mbid).collect();
        let rows: Vec<(Uuid, Option<i32>)> = sqlx::query_as(FIRST_YEAR_SQL)
            .bind(&ids)
            .fetch_all(&self.pool)
            .await?;
        let years: std::collections::HashMap<Uuid, Option<i32>> = rows.into_iter().collect();
        for g in groups.iter_mut() {
            // Absent from the map means no dated release at all, not an error.
            g.first_year = years.get(&g.mbid).copied().flatten();
        }
        Ok(())
    }

    /// Release groups in a series, whether attached at group or release level.
    /// Replaces `MusicBrainzSeries`, which had no type filtering at all -- its
    /// settings carry only a series id -- so none is applied here.
    pub async fn series_release_groups(&self, series: Uuid) -> Result<Vec<ReleaseGroupRef>, Error> {
        let mut groups: Vec<ReleaseGroupRef> = sqlx::query_as(SERIES_SQL)
            .bind(series)
            .fetch_all(&self.pool)
            .await?;
        self.hydrate_first_years(&mut groups).await?;
        Ok(groups)
    }

    /// Hydrate a set of release groups by MBID, in one query.
    ///
    /// This is the only way the API layer should turn stored `rg_mbid` values
    /// into something displayable. coda's own state holds no artist, title or
    /// year, so every list view is two hops -- page ids out of SQLite, then one
    /// batched lookup here. Doing it per row instead is how N+1 queries get
    /// into a dozen route handlers.
    ///
    /// Order follows the caller's list; unknown MBIDs are simply absent.
    pub async fn release_groups_by_mbids(
        &self,
        mbids: &[Uuid],
    ) -> Result<Vec<ReleaseGroupRef>, Error> {
        if mbids.is_empty() {
            return Ok(Vec::new());
        }
        let mut groups: Vec<ReleaseGroupRef> = sqlx::query_as(BY_MBID_SQL)
            .bind(mbids)
            .fetch_all(&self.pool)
            .await?;
        self.hydrate_first_years(&mut groups).await?;

        let order: std::collections::HashMap<Uuid, usize> =
            mbids.iter().enumerate().map(|(i, m)| (*m, i)).collect();
        groups.sort_by_key(|g| order.get(&g.mbid).copied().unwrap_or(usize::MAX));
        Ok(groups)
    }

    /// Release groups by a single artist, applying the same type filter as
    /// label watches.
    ///
    /// Only release groups where the artist holds position 0 in the artist
    /// credit are returned: that excludes featured credits where the artist
    /// appears alongside others (e.g. "Various Artists feat. X").
    ///
    /// EXPLAIN ANALYZE against the live replica: 79.4 ms for Boards of Canada
    /// with the default filter (11 groups), including 26.3 ms planning time.
    /// Uses the `ix_acn_artist` and `ix_rg_ac` indexes.
    pub async fn artist_release_groups(
        &self,
        artist: Uuid,
        f: &TypeFilter,
    ) -> Result<Vec<ReleaseGroupRef>, Error> {
        let mut groups: Vec<ReleaseGroupRef> = sqlx::query_as(ARTIST_SQL)
            .bind(artist)
            .bind(&f.primary)
            .bind(f.official_only)
            .bind(&f.excluded_secondary)
            .fetch_all(&self.pool)
            .await?;
        self.hydrate_first_years(&mut groups).await?;
        Ok(groups)
    }

    /// Canonical name of any watchable entity — label, artist, series, or
    /// release group.
    ///
    /// Returns `None` when the MBID is absent from the replica, so the caller
    /// can return a 404 rather than silently storing a watch with no MB backing.
    /// An unrecognised kind string is also `None`.
    pub async fn entity_name(&self, kind: &str, mbid: Uuid) -> Result<Option<String>, Error> {
        let sql = match kind {
            "label" => "SELECT name FROM label WHERE gid = $1",
            "artist" => "SELECT name FROM artist WHERE gid = $1",
            "series" => "SELECT name FROM series WHERE gid = $1",
            "release_group" => "SELECT name FROM release_group WHERE gid = $1",
            _ => return Ok(None),
        };
        let row: Option<(String,)> = sqlx::query_as(sql)
            .bind(mbid)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|(name,)| name))
    }

    /// Every release MBID in a group.
    ///
    /// beets stores the MB *release* id in `mb_albumid`, so the ownership check
    /// needs these to match a library entry whose release-group id is absent or
    /// different. See `coda_beets::BeetsLibrary::owns_release_group`.
    pub async fn release_mbids(&self, release_group: Uuid) -> Result<Vec<String>, Error> {
        let rows: Vec<(Uuid,)> = sqlx::query_as(
            "SELECT r.gid FROM release r \
             JOIN release_group rg ON rg.id = r.release_group \
             WHERE rg.gid = $1",
        )
        .bind(release_group)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(g,)| g.to_string()).collect())
    }

    /// When the mirror last applied a MusicBrainz replication packet.
    ///
    /// The mirror replicates hourly, so this is the age of its data. Reads
    /// `replication_control`, the single row MusicBrainz's replication updates,
    /// and names the schema it lives in. A mirror that has never replicated
    /// has a NULL date and is an error.
    pub async fn snapshot_info(&self) -> Result<SnapshotInfo, Error> {
        // As text: the workspace's sqlx has no `time` feature, and the date is
        // all the UI shows.
        let row: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT n.nspname::text, to_char(rc.last_replication_date AT TIME ZONE 'UTC', 'YYYYMMDD') \
             FROM replication_control rc \
             JOIN pg_class c ON c.oid = 'replication_control'::regclass \
             JOIN pg_namespace n ON n.oid = c.relnamespace",
        )
        .fetch_optional(&self.pool)
        .await?;

        let Some((schema_name, Some(date_part))) = row else {
            return Err(sqlx::Error::RowNotFound.into());
        };

        let snapshot_date = Date::parse(
            &date_part,
            time::macros::format_description!("[year][month][day]"),
        )
        .map_err(|e| sqlx::Error::ColumnDecode {
            index: "last_replication_date".into(),
            source: Box::new(e),
        })?;

        let age_days = (time::OffsetDateTime::now_utc().date() - snapshot_date).whole_days();

        Ok(SnapshotInfo {
            schema_name,
            snapshot_date,
            age_days,
        })
    }

    /// Rebuild the tables coda derives from MusicBrainz (`src/derived.sql`,
    /// ADR 0009) in the `coda` schema. About a minute on the mirror.
    ///
    /// Runs on a dedicated connection that is closed on failure rather than
    /// returned to the pool: the script ends in an explicit transaction, and a
    /// connection left inside an aborted one would fail every later query.
    pub async fn refresh_derived(&self) -> Result<(), Error> {
        let mut conn = self.pool.acquire().await?;
        match sqlx::raw_sql(include_str!("derived.sql"))
            .execute(&mut *conn)
            .await
        {
            Ok(_) => Ok(()),
            Err(e) => {
                // Best effort: the error being reported is the script's.
                let _ = conn.close().await;
                Err(e.into())
            }
        }
    }
}

/// What the MusicBrainz replica reports about its own freshness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub schema_name: String,
    pub snapshot_date: Date,
    pub age_days: i64,
}

// `first_year` is selected as NULL here and filled in by a second, batched
// query -- see hydrate_first_years.
//
// Two dead ends, both measured, worth not repeating:
//
//  * A correlated subquery taking min(date_year) over release_country and
//    release_unknown_country runs once per PRE-DISTINCT row, scanning `release`
//    twice each time: 5.3s for a 206-row result, versus 8ms without it.
//  * release_group_meta holds first_release_date_year ready-made, but it is
//    DERIVED data: it lives in mbdump-derived.tar.bz2 (CC-BY-NC-SA), not in the
//    CC0 core dump, so it is not ours to ship. Joining it against an empty
//    table looks fast and silently returns NULL for every row.
const LABEL_SQL: &str = r#"
SELECT DISTINCT
    rg.gid  AS mbid,
    rg.name AS title,
    ac.name AS artist,
    pt.name AS primary_type,
    NULL::int AS first_year   -- filled in by hydrate_first_years
FROM label l
JOIN release_label rl ON rl.label = l.id
JOIN release r        ON r.id = rl.release
JOIN release_group rg ON rg.id = r.release_group
JOIN artist_credit ac ON ac.id = rg.artist_credit
-- inner join: a NULL primary type is excluded, matching the fork's parser
JOIN release_group_primary_type pt ON pt.id = rg.type
JOIN release_status rs ON rs.id = r.status
WHERE l.gid = $1
  AND pt.name = ANY($2::text[])
  AND (NOT $4 OR rs.name = 'Official')
  AND NOT EXISTS (
      SELECT 1 FROM release_group_secondary_type_join j
      JOIN release_group_secondary_type st ON st.id = j.secondary_type
      WHERE j.release_group = rg.id AND st.name = ANY($3::text[]))
  AND (NOT $5 OR NOT EXISTS (
      SELECT 1 FROM artist_credit_name acn
      JOIN artist a ON a.id = acn.artist
      WHERE acn.artist_credit = rg.artist_credit AND a.gid = $6))
ORDER BY artist, title
"#;

const SERIES_SQL: &str = r#"
SELECT DISTINCT
    rg.gid  AS mbid,
    rg.name AS title,
    ac.name AS artist,
    pt.name AS primary_type,
    NULL::int AS first_year   -- filled in by hydrate_first_years
FROM series s
JOIN (
    -- attached directly to the release group ...
    SELECT lrgs.entity1 AS series, lrgs.entity0 AS release_group
      FROM l_release_group_series lrgs
    UNION
    -- ... or to one of its releases
    SELECT lrs.entity1, r.release_group
      FROM l_release_series lrs
      JOIN release r ON r.id = lrs.entity0
) m ON m.series = s.id
JOIN release_group rg ON rg.id = m.release_group
JOIN artist_credit ac ON ac.id = rg.artist_credit
LEFT JOIN release_group_primary_type pt ON pt.id = rg.type
WHERE s.gid = $1
ORDER BY artist, title
"#;

// Hydration by MBID. No status/type filtering: the caller already decided these
// groups are interesting, and a wanted item must still render even if its type
// would not pass a watch's filter today.
const BY_MBID_SQL: &str = r#"
SELECT
    rg.gid  AS mbid,
    rg.name AS title,
    ac.name AS artist,
    pt.name AS primary_type,
    NULL::int AS first_year   -- filled in by hydrate_first_years
FROM release_group rg
JOIN artist_credit ac ON ac.id = rg.artist_credit
LEFT JOIN release_group_primary_type pt ON pt.id = rg.type
WHERE rg.gid = ANY($1::uuid[])
"#;

// Artist watch: release groups where this artist holds position 0 in the
// artist credit. Position 0 is the primary (lead) credit; higher positions
// are featured credits. A release group where the searched artist appears only
// as a guest (e.g. "Various Artists feat. X") is excluded.
//
// The official_only filter ($3) uses an EXISTS subquery against release because
// there is no release join here: we route from artist → artist_credit →
// release_group directly, bypassing releases. The release(release_group) index
// from the plan keeps that subquery to a few rows.
//
// Parameter order: $1 artist gid, $2 primary types, $3 official_only bool,
// $4 excluded secondary types.
const ARTIST_SQL: &str = r#"
SELECT DISTINCT
    rg.gid  AS mbid,
    rg.name AS title,
    ac.name AS artist,
    pt.name AS primary_type,
    NULL::int AS first_year   -- filled in by hydrate_first_years
FROM artist a
JOIN artist_credit_name acn ON acn.artist = a.id AND acn.position = 0
JOIN artist_credit ac ON ac.id = acn.artist_credit
JOIN release_group rg ON rg.artist_credit = ac.id
-- inner join: a NULL primary type is excluded
JOIN release_group_primary_type pt ON pt.id = rg.type
WHERE a.gid = $1
  AND pt.name = ANY($2::text[])
  AND (NOT $3 OR EXISTS (
      SELECT 1 FROM release r
      JOIN release_status rs ON rs.id = r.status
      WHERE r.release_group = rg.id AND rs.name = 'Official'))
  AND NOT EXISTS (
      SELECT 1 FROM release_group_secondary_type_join j
      JOIN release_group_secondary_type st ON st.id = j.secondary_type
      WHERE j.release_group = rg.id AND st.name = ANY($4::text[]))
ORDER BY artist, title
"#;

// Earliest release year per release group, over a bounded set of groups.
// Groups with no dated release simply do not come back, and the caller leaves
// their first_year as None.
const FIRST_YEAR_SQL: &str = r#"
SELECT rg.gid, min(d.y)::int AS first_year
FROM release_group rg
JOIN release rr ON rr.release_group = rg.id
JOIN LATERAL (
    SELECT rc.date_year AS y
      FROM release_country rc WHERE rc.release = rr.id
    UNION ALL
    SELECT ruc.date_year
      FROM release_unknown_country ruc WHERE ruc.release = rr.id
) d ON true
WHERE rg.gid = ANY($1::uuid[])
GROUP BY rg.gid
"#;

impl sqlx::FromRow<'_, sqlx::postgres::PgRow> for ReleaseGroupRef {
    fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;
        Ok(Self {
            mbid: row.try_get("mbid")?,
            title: row.try_get("title")?,
            artist: row.try_get("artist")?,
            primary_type: row.try_get("primary_type")?,
            first_year: row.try_get("first_year")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The server must start during a replica outage, but not on a bad URL.
    #[tokio::test]
    async fn lazy_connect_needs_a_valid_url_but_no_replica() {
        let mb = MbReplica::connect_lazy("postgres://coda@127.0.0.1:1/none").unwrap();
        assert_eq!(mb.pool.size(), 0, "nothing connects until a query runs");
        assert!(MbReplica::connect_lazy("mb-mirror/musicbrainz_db").is_err());
    }

    #[test]
    fn fork_enums_map_to_musicbrainz_names() {
        // The pairing 32 of the 33 seeded watches use.
        let f = TypeFilter::from_fork_enums(&[0, 1], &[0, 1, 2, 4]);
        assert_eq!(f.primary, ["Album", "EP"]);
        assert_eq!(
            f.excluded_secondary,
            ["Compilation", "Live", "Remix", "DJ-mix"]
        );
    }

    #[test]
    fn music_from_memory_allows_compilations() {
        // MFM is a reissue label; its watch excludes only Live and DJ-mix.
        let f = TypeFilter::from_fork_enums(&[0, 1], &[1, 4]);
        assert_eq!(f.excluded_secondary, ["Live", "DJ-mix"]);
        assert!(!f.excluded_secondary.iter().any(|s| s == "Compilation"));
    }

    #[test]
    fn ep_and_single_are_not_confused() {
        // The fork's 1=EP / 2=Single is the reverse of MusicBrainz' own ids,
        // and of upstream Lidarr's PrimaryAlbumType. Getting this backwards
        // would silently swap EPs for singles across every label watch.
        assert_eq!(TypeFilter::from_fork_enums(&[1], &[]).primary, ["EP"]);
        assert_eq!(TypeFilter::from_fork_enums(&[2], &[]).primary, ["Single"]);
    }

    #[test]
    fn unknown_enum_values_are_dropped_not_guessed() {
        let f = TypeFilter::from_fork_enums(&[0, 99], &[99]);
        assert_eq!(f.primary, ["Album"]);
        assert!(f.excluded_secondary.is_empty());
    }
}
