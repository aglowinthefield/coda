//! Artist browsing: name search, the artist header, and an artist's full
//! discography.
//!
//! Discovery (`artist_release_groups`) applies a watch's [`TypeFilter`] in SQL
//! because it only wants what it will queue. The artist page wants the
//! opposite: every group, with enough per-group facts that the UI and the
//! completeness counts can apply the filter afterwards via
//! [`TypeFilter::accepts`].

use uuid::Uuid;

use crate::{Error, MbReplica, TypeFilter};

/// Name, type, area and life span of an artist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistInfo {
    pub mbid: Uuid,
    pub name: String,
    pub sort_name: String,
    /// MB's `comment` column. `None` rather than the empty string MB stores.
    pub disambiguation: Option<String>,
    /// `Person`, `Group`, `Orchestra`, ...
    pub artist_type: Option<String>,
    pub area: Option<String>,
    pub begin_year: Option<i32>,
    pub end_year: Option<i32>,
}

/// One release group on an artist page, unfiltered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistReleaseGroup {
    pub mbid: Uuid,
    pub title: String,
    pub primary_type: Option<String>,
    /// Sorted by name.
    pub secondary_types: Vec<String>,
    pub first_year: Option<i32>,
    /// Whether any release in the group has status Official. Kept so
    /// `TypeFilter::official_only` can be applied without another query.
    pub has_official_release: bool,
    /// Every release in the group. beets stores the *release* MBID in
    /// `mb_albumid`, so ownership needs these for albums whose release-group
    /// id is missing or different.
    pub release_mbids: Vec<Uuid>,
}

impl TypeFilter {
    /// The Rust twin of `ARTIST_SQL`'s WHERE clause, for groups that were
    /// fetched unfiltered.
    ///
    /// Same semantics: a NULL primary type is rejected, any excluded secondary
    /// type rejects, and `official_only` needs at least one Official release.
    /// `exclude_various_artists` does not apply: `ARTIST_SQL` ignores it too,
    /// since an artist's own groups are credited to that artist.
    pub fn accepts(&self, g: &ArtistReleaseGroup) -> bool {
        let primary_ok = g
            .primary_type
            .as_ref()
            .is_some_and(|p| self.primary.contains(p));
        let secondary_ok = !g
            .secondary_types
            .iter()
            .any(|s| self.excluded_secondary.contains(s));
        primary_ok && secondary_ok && (!self.official_only || g.has_official_release)
    }
}

impl MbReplica {
    /// Search artists by name, sort name or alias. Latin and CJK alike.
    ///
    /// Ranking: exact name, then exact sort name or alias (so "Faye Wong"
    /// finds 王菲 first), then prefix, then anything containing the query.
    /// Within the two exact tiers the artist credited on the most releases
    /// wins, which is what puts the grunge Nirvana above the four others.
    /// Elsewhere trigram similarity orders the rest.
    ///
    /// Indexes: `coda_artist_lower_name` (btree on the folded name,
    /// `text_pattern_ops`) serves the exact and prefix branches, so neither
    /// depends on how common the query's trigrams are;
    /// `coda_artist_lower_trgm` (GIN trigram on the folded name) the contains
    /// branch; `coda_artist_alias_lower_name` the alias branch; MusicBrainz's
    /// `artist_idx_txt` and `artist_idx_txt_sort` the word branch. coda adds
    /// its three to the mirror with `mirror-setup.sql` (ADR 0011). Each fuzzy
    /// branch is capped at 200 candidates before ranking so a one-letter
    /// query cannot rank half the table.
    ///
    /// EXPLAIN ANALYZE against the mirror (warm, limit 3, Nov 2026): "the"
    /// 33 ms, "Boards of Canada" 53 ms, "王菲" 20 ms, "Faye Wong" 29 ms,
    /// "鈴木昭男" 33 ms, "ólafur arnalds" 61 ms, "aphex" 21 ms, "a" 40 ms.
    /// The worst case is still a query made only of very common trigrams:
    /// "the the" at 394 ms (177 ms on the old local replica), where the
    /// contains branch rechecks 136k trigram hits to find its 55 matches.
    pub async fn search_artists(&self, query: &str, limit: i64) -> Result<Vec<ArtistInfo>, Error> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let esc = escape_like(query);
        let rows: Vec<ArtistInfo> = sqlx::query_as(SEARCH_SQL)
            .bind(query)
            .bind(format!("{esc}%"))
            .bind(format!("%{esc}%"))
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// The artist header, or `None` when the MBID is not in the replica.
    ///
    /// EXPLAIN ANALYZE: 0.1 ms (`ux_artist_gid` plus two primary-key joins).
    pub async fn artist_info(&self, mbid: Uuid) -> Result<Option<ArtistInfo>, Error> {
        let row: Option<ArtistInfo> = sqlx::query_as(ARTIST_INFO_SQL)
            .bind(mbid)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }

    /// The release groups the artist leads (position 0 in the credit, as in
    /// discovery), with no type filtering, oldest first, at most `cap` of
    /// them, plus how many there are in all.
    ///
    /// The cap exists for the giants: Various Artists leads 294,490 groups
    /// (334,545 releases), Bach 5,779, Mozart 5,466. Unbounded, the old shape
    /// took 10.6 s for Various Artists and 2.2 s for a cold Bach, and shipped
    /// every release id to beets. Ordering by year still needs every group's
    /// first year, so the giants pay for that pass; the per-group details
    /// (types, status, release ids) run only for the groups kept.
    ///
    /// EXPLAIN ANALYZE against the live replica (warm, cap 2000): Boards of
    /// Canada 5-9 ms (41 groups), Philip Glass 32 ms (330), Bach 240-270 ms,
    /// Mozart 270-300 ms, Various Artists 3.9 s.
    pub async fn artist_all_release_groups(
        &self,
        artist: Uuid,
        cap: i64,
    ) -> Result<ArtistReleaseGroups, Error> {
        let rows: Vec<(ArtistReleaseGroup, i64)> = sqlx::query_as::<_, RgRow>(ARTIST_ALL_RG_SQL)
            .bind(artist)
            .bind(cap)
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(|r| (r.0, r.1))
            .collect();
        let total = rows.first().map_or(0, |(_, t)| *t);
        Ok(ArtistReleaseGroups {
            groups: rows.into_iter().map(|(g, _)| g).collect(),
            total,
        })
    }
}

impl MbReplica {
    /// Each artist's newest release group date, packed `YYYYMMDD` with 0 for
    /// an unknown month or day, from the `coda.coda_artist_latest_release`
    /// table that `src/derived.sql` builds (ADR 0009). Artists with no dated
    /// release group are absent from the map.
    ///
    /// Fails when the table does not exist, i.e. the `mb_derive` job has never
    /// run against this mirror: [`MbReplica::refresh_derived`] builds it.
    ///
    /// EXPLAIN ANALYZE against the live replica: 4,939 ids by primary key,
    /// see `docs/adr/0009-artist-latest-release-table.md` for the timing.
    pub async fn artist_latest_releases(
        &self,
        artists: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, i32>, Error> {
        if artists.is_empty() {
            return Ok(Default::default());
        }
        let rows: Vec<(Uuid, i32)> = sqlx::query_as(
            "SELECT artist_mbid, released FROM coda_artist_latest_release \
             WHERE artist_mbid = ANY($1)",
        )
        .bind(artists)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }
}

/// [`MbReplica::artist_all_release_groups`]: the kept groups and the count
/// before the cap. `groups.len() < total` means the list was cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistReleaseGroups {
    pub groups: Vec<ArtistReleaseGroup>,
    pub total: i64,
}

/// A group row plus the uncapped total the window function puts on every row.
struct RgRow(ArtistReleaseGroup, i64);

impl sqlx::FromRow<'_, sqlx::postgres::PgRow> for RgRow {
    fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;
        Ok(Self(
            ArtistReleaseGroup::from_row(row)?,
            row.try_get("total")?,
        ))
    }
}

/// Escape ILIKE wildcards so a query containing `%` or `_` matches literally.
fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

// $1 raw query, $2 escaped prefix, $3 escaped contains, $4 limit.
//
// The mirror's database is C-collated, where lower() and ILIKE fold ASCII
// only: "ólafur arnalds" missed Ólafur Arnalds. Every comparison therefore
// folds through `COLLATE "pg_c_utf8"`, written exactly as in the
// `coda_artist_*` indexes of `mirror-setup.sql`; a different spelling of the
// expression silently loses the index.
//
// Rejected shapes, measured on the old local replica: an unbounded contains
// branch took 4.8 s for "the", and the exact branch as `name ILIKE $1`
// through the trigram index rechecked every trigram hit (135k for "the")
// however few were exact. So the exact branch is an equality and the prefix
// branch a LIKE, both on `coda_artist_lower_name`, and every fuzzy branch is
// LIMITed. The word branch uses MusicBrainz's own `mb_simple_tsvector`
// indexes, which also fold accents.
//
// In C, pg_trgm takes trigrams from ASCII letters and digits only, so an
// all-CJK query has none and the contains branch became a parallel seq scan
// of `artist` (750 ms for 鈴木昭男). It is skipped for such queries. CJK
// still matches whole names, prefixes (鈴木昭 finds 鈴木昭男) and
// aliases; what is lost is a CJK fragment from the middle of a name.
const SEARCH_SQL: &str = r#"
WITH alias_hit AS MATERIALIZED (
    SELECT DISTINCT al.artist AS id FROM artist_alias al
    WHERE lower(al.name COLLATE "pg_c_utf8") = lower($1 COLLATE "pg_c_utf8")
), cand AS (
    (SELECT a.id FROM artist a
     WHERE lower(a.name COLLATE "pg_c_utf8") = lower($1 COLLATE "pg_c_utf8"))
    UNION
    (SELECT id FROM alias_hit)
    UNION
    (SELECT a.id FROM artist a
     WHERE lower(a.name COLLATE "pg_c_utf8") LIKE lower($2 COLLATE "pg_c_utf8") LIMIT 200)
    UNION
    (SELECT a.id FROM artist a
     WHERE char_length($1) >= 3
       AND cardinality(show_trgm($1)) > 0
       AND lower(a.name COLLATE "pg_c_utf8") LIKE lower($3 COLLATE "pg_c_utf8") LIMIT 200)
    UNION
    (SELECT a.id FROM artist a
     WHERE mb_simple_tsvector(a.name) @@ plainto_tsquery('mb_simple', $1)
        OR mb_simple_tsvector(a.sort_name) @@ plainto_tsquery('mb_simple', $1)
     LIMIT 200)
), ranked AS (
    SELECT a.id,
        CASE WHEN lower(a.name COLLATE "pg_c_utf8") = lower($1 COLLATE "pg_c_utf8") THEN 0
             WHEN lower(a.sort_name COLLATE "pg_c_utf8") = lower($1 COLLATE "pg_c_utf8")
               OR a.id IN (SELECT id FROM alias_hit) THEN 1
             WHEN lower(a.name COLLATE "pg_c_utf8") LIKE lower($2 COLLATE "pg_c_utf8") THEN 2
             ELSE 3 END AS tier,
        similarity(a.name, $1) AS sim
    FROM cand JOIN artist a ON a.id = cand.id
)
SELECT a.gid AS mbid, a.name, a.sort_name, a.comment AS disambiguation,
       t.name AS artist_type, ar.name AS area,
       a.begin_date_year::int AS begin_year, a.end_date_year::int AS end_year
FROM ranked r
JOIN artist a ON a.id = r.id
LEFT JOIN artist_type t ON t.id = a.type
LEFT JOIN area ar ON ar.id = a.area
ORDER BY r.tier,
         CASE WHEN r.tier <= 1 THEN
             (SELECT count(*) FROM artist_credit_name acn WHERE acn.artist = a.id)
         END DESC NULLS LAST,
         r.sim DESC, a.name
LIMIT $4
"#;

const ARTIST_INFO_SQL: &str = r#"
SELECT a.gid AS mbid, a.name, a.sort_name, a.comment AS disambiguation,
       t.name AS artist_type, ar.name AS area,
       a.begin_date_year::int AS begin_year, a.end_date_year::int AS end_year
FROM artist a
LEFT JOIN artist_type t ON t.id = a.type
LEFT JOIN area ar ON ar.id = a.area
WHERE a.gid = $1
"#;

// Position 0 only, matching ARTIST_SQL, so the page and discovery agree on
// what "this artist's release groups" means. The primary type is a LEFT join
// here: the page shows untyped groups even though no filter accepts them.
//
// `page` computes only the first year, per group by index, and cuts to $2;
// `count(*) OVER ()` runs before the LIMIT, so `total` is the uncapped count.
// rg.id breaks ties so the cut is deterministic. Measured alternative: a
// hash join of every release against release_country for the years is
// faster for Various Artists alone (2.7 s vs 2.0 s for the year pass) but
// 3x slower for Bach, and normal artists matter more.
const ARTIST_ALL_RG_SQL: &str = r#"
WITH page AS MATERIALIZED (
    SELECT rg.id, d.first_year, count(*) OVER () AS total
    FROM artist a
    JOIN artist_credit_name acn ON acn.artist = a.id AND acn.position = 0
    JOIN release_group rg ON rg.artist_credit = acn.artist_credit
    CROSS JOIN LATERAL (
        SELECT min(u.y)::int AS first_year FROM release r, LATERAL (
            SELECT rc.date_year AS y FROM release_country rc WHERE rc.release = r.id
            UNION ALL
            SELECT ruc.date_year FROM release_unknown_country ruc WHERE ruc.release = r.id
        ) u
        WHERE r.release_group = rg.id
    ) d
    WHERE a.gid = $1
    ORDER BY d.first_year NULLS LAST, rg.name, rg.id
    LIMIT $2
)
SELECT rg.gid AS mbid, rg.name AS title, pt.name AS primary_type,
       ARRAY(SELECT st.name FROM release_group_secondary_type_join j
             JOIN release_group_secondary_type st ON st.id = j.secondary_type
             WHERE j.release_group = rg.id ORDER BY st.name)::text[] AS secondary_types,
       page.first_year, rel.has_official_release,
       coalesce(rel.release_mbids, '{}') AS release_mbids, page.total
FROM page
JOIN release_group rg ON rg.id = page.id
LEFT JOIN release_group_primary_type pt ON pt.id = rg.type
CROSS JOIN LATERAL (
    SELECT coalesce(bool_or(rs.name = 'Official'), false) AS has_official_release,
           array_agg(r.gid) AS release_mbids
    FROM release r
    LEFT JOIN release_status rs ON rs.id = r.status
    WHERE r.release_group = rg.id
) rel
ORDER BY page.first_year NULLS LAST, rg.name, rg.id
"#;

impl sqlx::FromRow<'_, sqlx::postgres::PgRow> for ArtistInfo {
    fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;
        let comment: Option<String> = row.try_get("disambiguation")?;
        Ok(Self {
            mbid: row.try_get("mbid")?,
            name: row.try_get("name")?,
            sort_name: row.try_get("sort_name")?,
            disambiguation: comment.filter(|c| !c.is_empty()),
            artist_type: row.try_get("artist_type")?,
            area: row.try_get("area")?,
            begin_year: row.try_get("begin_year")?,
            end_year: row.try_get("end_year")?,
        })
    }
}

impl sqlx::FromRow<'_, sqlx::postgres::PgRow> for ArtistReleaseGroup {
    fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;
        Ok(Self {
            mbid: row.try_get("mbid")?,
            title: row.try_get("title")?,
            primary_type: row.try_get("primary_type")?,
            secondary_types: row.try_get("secondary_types")?,
            first_year: row.try_get("first_year")?,
            has_official_release: row.try_get("has_official_release")?,
            release_mbids: row.try_get("release_mbids")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rg(primary: Option<&str>, secondary: &[&str], official: bool) -> ArtistReleaseGroup {
        ArtistReleaseGroup {
            mbid: Uuid::nil(),
            title: "t".into(),
            primary_type: primary.map(str::to_string),
            secondary_types: secondary.iter().map(|s| s.to_string()).collect(),
            first_year: None,
            has_official_release: official,
            release_mbids: vec![],
        }
    }

    #[test]
    fn default_filter_accepts_official_albums_and_eps() {
        let f = TypeFilter::default();
        assert!(f.accepts(&rg(Some("Album"), &[], true)));
        assert!(f.accepts(&rg(Some("EP"), &[], true)));
        assert!(!f.accepts(&rg(Some("Single"), &[], true)));
    }

    #[test]
    fn any_excluded_secondary_type_rejects() {
        let f = TypeFilter::default();
        assert!(!f.accepts(&rg(Some("Album"), &["Compilation", "Demo"], true)));
        // Demo is not in the default exclusions.
        assert!(f.accepts(&rg(Some("Album"), &["Demo"], true)));
    }

    #[test]
    fn untyped_groups_are_rejected_like_in_sql() {
        assert!(!TypeFilter::default().accepts(&rg(None, &[], true)));
    }

    #[test]
    fn official_only_needs_an_official_release() {
        let mut f = TypeFilter::default();
        assert!(!f.accepts(&rg(Some("Album"), &[], false)));
        f.official_only = false;
        assert!(f.accepts(&rg(Some("Album"), &[], false)));
    }

    #[test]
    fn like_wildcards_are_escaped() {
        assert_eq!(escape_like("100%_a\\b"), "100\\%\\_a\\\\b");
        assert_eq!(escape_like("王菲"), "王菲");
    }
}
