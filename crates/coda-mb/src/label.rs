//! Label browsing: name search, the label header, and every release group a
//! label issued.
//!
//! Like the artist page (see `artist.rs`), the label page fetches groups
//! unfiltered and applies the watch's [`TypeFilter`] afterwards, through
//! [`TypeFilter::accepts_label`], the Rust twin of `LABEL_SQL`.

use uuid::Uuid;

use crate::{ArtistReleaseGroup, Error, MbReplica, TypeFilter, VARIOUS_ARTISTS};

/// Name, type, area and dates of a label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelInfo {
    pub mbid: Uuid,
    pub name: String,
    /// MB's `comment` column. `None` rather than the empty string MB stores.
    pub disambiguation: Option<String>,
    /// `Original Production`, `Imprint`, ...
    pub label_type: Option<String>,
    pub area: Option<String>,
    pub begin_year: Option<i32>,
    pub end_year: Option<i32>,
    /// Releases carrying this label, so search can tell two "Warp"s apart.
    pub release_count: i64,
}

/// One release group on a label page, unfiltered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelReleaseGroup {
    /// `has_official_release` here means an Official release *on this
    /// label*, which is what `LABEL_SQL`'s status check tests.
    /// `release_mbids` holds every release in the group, on any label,
    /// since ownership does not care which pressing beets has.
    pub group: ArtistReleaseGroup,
    /// The artist credit as MB prints it.
    pub artist: String,
    /// The first credited artist, for linking to the artist page.
    pub artist_mbid: Option<Uuid>,
    /// Various Artists is in the credit.
    pub various_artists: bool,
}

/// [`MbReplica::label_all_release_groups`]: the kept groups and the count
/// before the cap. `groups.len() < total` means the list was cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelReleaseGroups {
    pub groups: Vec<LabelReleaseGroup>,
    pub total: i64,
}

impl TypeFilter {
    /// The Rust twin of `LABEL_SQL`'s WHERE clause: [`TypeFilter::accepts`]
    /// plus the Various Artists exclusion, which labels apply and artists do
    /// not.
    pub fn accepts_label(&self, g: &LabelReleaseGroup) -> bool {
        self.accepts(&g.group) && !(self.exclude_various_artists && g.various_artists)
    }
}

impl MbReplica {
    /// Search labels by name: exact, then prefix, then anything containing
    /// the query; ties go to the label on more releases.
    ///
    /// `label` has no name index, so this is a sequential scan of 354k rows:
    /// 43-45 ms warm for "warp" (140 ms cold), under the 100 ms budget
    /// without an import-mb.sh change.
    pub async fn search_labels(&self, query: &str, limit: i64) -> Result<Vec<LabelInfo>, Error> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let esc = escape_like(query);
        let rows = sqlx::query_as(SEARCH_LABELS_SQL)
            .bind(query)
            .bind(format!("{esc}%"))
            .bind(format!("%{esc}%"))
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// The label header, or `None` when the MBID is not in the replica.
    pub async fn label_info(&self, mbid: Uuid) -> Result<Option<LabelInfo>, Error> {
        let row = sqlx::query_as(LABEL_INFO_SQL)
            .bind(mbid)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }

    /// Every release group with a release on the label, newest first, at
    /// most `cap` of them, plus how many there are in all.
    ///
    /// EXPLAIN ANALYZE against the live replica (warm, cap 2000): Western
    /// Vinyl 12 ms (264 groups), Music From Memory 6 ms (91), Warp
    /// 46f0f4cd 49 ms (1,245).
    pub async fn label_all_release_groups(
        &self,
        label: Uuid,
        cap: i64,
    ) -> Result<LabelReleaseGroups, Error> {
        let rows: Vec<LabelRow> = sqlx::query_as(LABEL_ALL_RG_SQL)
            .bind(label)
            .bind(cap)
            .bind(Uuid::parse_str(VARIOUS_ARTISTS).expect("constant uuid"))
            .fetch_all(&self.pool)
            .await?;
        let total = rows.first().map_or(0, |r| r.1);
        Ok(LabelReleaseGroups {
            groups: rows.into_iter().map(|r| r.0).collect(),
            total,
        })
    }

    /// Every release group on each of these labels, for the watched-labels
    /// list: enough to apply the filter and check ownership, without the
    /// per-group date lookup. `first_year` and `artist_mbid` are `None`.
    ///
    /// EXPLAIN ANALYZE against the live replica for the 32 watched labels
    /// (2,133 rows): 62-66 ms warm.
    pub async fn labels_release_groups(
        &self,
        labels: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, Vec<LabelReleaseGroup>>, Error> {
        let mut out: std::collections::HashMap<Uuid, Vec<LabelReleaseGroup>> =
            std::collections::HashMap::new();
        if labels.is_empty() {
            return Ok(out);
        }
        let rows: Vec<LabelRow> = sqlx::query_as(LABELS_RG_SQL)
            .bind(labels)
            .bind(Uuid::parse_str(VARIOUS_ARTISTS).expect("constant uuid"))
            .fetch_all(&self.pool)
            .await?;
        for LabelRow(g, _, label) in rows {
            out.entry(label.expect("selected")).or_default().push(g);
        }
        Ok(out)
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

/// A group row, the uncapped total the window function puts on every row
/// (0 where the query has none), and the label (batched query only).
struct LabelRow(LabelReleaseGroup, i64, Option<Uuid>);

impl sqlx::FromRow<'_, sqlx::postgres::PgRow> for LabelRow {
    fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;
        Ok(Self(
            LabelReleaseGroup {
                group: ArtistReleaseGroup::from_row(row)?,
                artist: row.try_get("artist")?,
                artist_mbid: row.try_get("artist_mbid")?,
                various_artists: row.try_get("various_artists")?,
            },
            optional(row, "total")?.unwrap_or(0),
            optional(row, "label")?,
        ))
    }
}

/// A column only one of the two group queries selects: absent is `None`, a
/// type mismatch is still an error.
fn optional<'r, T>(row: &'r sqlx::postgres::PgRow, col: &str) -> Result<Option<T>, sqlx::Error>
where
    T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    use sqlx::Row;
    match row.try_get(col) {
        Ok(v) => Ok(Some(v)),
        Err(sqlx::Error::ColumnNotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

impl sqlx::FromRow<'_, sqlx::postgres::PgRow> for LabelInfo {
    fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;
        let comment: Option<String> = row.try_get("disambiguation")?;
        Ok(Self {
            mbid: row.try_get("mbid")?,
            name: row.try_get("name")?,
            disambiguation: comment.filter(|c| !c.is_empty()),
            label_type: row.try_get("label_type")?,
            area: row.try_get("area")?,
            begin_year: row.try_get("begin_year")?,
            end_year: row.try_get("end_year")?,
            release_count: row.try_get("release_count")?,
        })
    }
}

// $1 raw query, $2 escaped prefix, $3 escaped contains, $4 limit. The
// candidate cap keeps a one-letter query from counting releases for half
// the table.
// Folds case through `COLLATE "pg_c_utf8"`, as artist search does and for
// the same reason: the mirror is C-collated, where ILIKE folds ASCII only.
// `coda_label_lower_trgm` (mirror-setup.sql) indexes exactly this expression.
const SEARCH_LABELS_SQL: &str = r#"
WITH hits AS MATERIALIZED (
    SELECT l.id,
        (lower(l.name COLLATE "pg_c_utf8") = lower($1 COLLATE "pg_c_utf8")) AS exact,
        (lower(l.name COLLATE "pg_c_utf8") LIKE lower($2 COLLATE "pg_c_utf8")) AS prefix
    FROM label l
    WHERE lower(l.name COLLATE "pg_c_utf8") LIKE lower($3 COLLATE "pg_c_utf8")
    ORDER BY 2 DESC, 3 DESC, length(l.name)
    LIMIT 200
)
SELECT l.gid AS mbid, l.name, l.comment AS disambiguation, t.name AS label_type,
       ar.name AS area, l.begin_date_year::int AS begin_year,
       l.end_date_year::int AS end_year,
       (SELECT count(*) FROM release_label rl WHERE rl.label = l.id) AS release_count
FROM hits
JOIN label l ON l.id = hits.id
LEFT JOIN label_type t ON t.id = l.type
LEFT JOIN area ar ON ar.id = l.area
ORDER BY hits.exact DESC, hits.prefix DESC, release_count DESC, l.name
LIMIT $4
"#;

const LABEL_INFO_SQL: &str = r#"
SELECT l.gid AS mbid, l.name, l.comment AS disambiguation, t.name AS label_type,
       ar.name AS area, l.begin_date_year::int AS begin_year,
       l.end_date_year::int AS end_year,
       (SELECT count(*) FROM release_label rl WHERE rl.label = l.id) AS release_count
FROM label l
LEFT JOIN label_type t ON t.id = l.type
LEFT JOIN area ar ON ar.id = l.area
WHERE l.gid = $1
"#;

// $1 label, $2 cap, $3 Various Artists. `lr` is the label's releases;
// `page` ranks their groups by first year (over every release in the group,
// as the artist page does) and cuts to $2 before the per-group details run.
const LABEL_ALL_RG_SQL: &str = r#"
WITH lr AS MATERIALIZED (
    SELECT DISTINCT r.release_group, r.status
    FROM label l
    JOIN release_label rl ON rl.label = l.id
    JOIN release r        ON r.id = rl.release
    WHERE l.gid = $1
), page AS MATERIALIZED (
    SELECT rg.id, g.has_official_release, d.first_year, count(*) OVER () AS total
    FROM (
        SELECT lr.release_group AS id,
               coalesce(bool_or(rs.name = 'Official'), false) AS has_official_release
        FROM lr LEFT JOIN release_status rs ON rs.id = lr.status
        GROUP BY lr.release_group
    ) g
    JOIN release_group rg ON rg.id = g.id
    CROSS JOIN LATERAL (
        SELECT min(u.y)::int AS first_year FROM release r, LATERAL (
            SELECT rc.date_year AS y FROM release_country rc WHERE rc.release = r.id
            UNION ALL
            SELECT ruc.date_year FROM release_unknown_country ruc WHERE ruc.release = r.id
        ) u
        WHERE r.release_group = rg.id
    ) d
    ORDER BY d.first_year DESC NULLS LAST, rg.name, rg.id
    LIMIT $2
)
SELECT rg.gid AS mbid, rg.name AS title, pt.name AS primary_type,
       ARRAY(SELECT st.name FROM release_group_secondary_type_join j
             JOIN release_group_secondary_type st ON st.id = j.secondary_type
             WHERE j.release_group = rg.id ORDER BY st.name)::text[] AS secondary_types,
       page.first_year, page.has_official_release,
       ARRAY(SELECT r.gid FROM release r WHERE r.release_group = rg.id) AS release_mbids,
       ac.name AS artist,
       (SELECT a.gid FROM artist_credit_name acn JOIN artist a ON a.id = acn.artist
         WHERE acn.artist_credit = rg.artist_credit ORDER BY acn.position LIMIT 1) AS artist_mbid,
       EXISTS (SELECT 1 FROM artist_credit_name acn JOIN artist a ON a.id = acn.artist
               WHERE acn.artist_credit = rg.artist_credit
                 AND a.gid = $3) AS various_artists,
       page.total
FROM page
JOIN release_group rg ON rg.id = page.id
JOIN artist_credit ac ON ac.id = rg.artist_credit
LEFT JOIN release_group_primary_type pt ON pt.id = rg.type
ORDER BY page.first_year DESC NULLS LAST, rg.name, rg.id
"#;

// $1 labels, $2 Various Artists. The status check is per label, as in
// LABEL_SQL: a group is official on a label when one of its releases on that
// label is.
const LABELS_RG_SQL: &str = r#"
WITH lr AS MATERIALIZED (
    SELECT l.gid AS label, r.release_group,
           coalesce(bool_or(rs.name = 'Official'), false) AS has_official_release
    FROM label l
    JOIN release_label rl ON rl.label = l.id
    JOIN release r        ON r.id = rl.release
    LEFT JOIN release_status rs ON rs.id = r.status
    WHERE l.gid = ANY($1)
    GROUP BY l.gid, r.release_group
)
SELECT lr.label, rg.gid AS mbid, rg.name AS title, pt.name AS primary_type,
       ARRAY(SELECT st.name FROM release_group_secondary_type_join j
             JOIN release_group_secondary_type st ON st.id = j.secondary_type
             WHERE j.release_group = rg.id ORDER BY st.name)::text[] AS secondary_types,
       NULL::int AS first_year, lr.has_official_release,
       ARRAY(SELECT r.gid FROM release r WHERE r.release_group = rg.id) AS release_mbids,
       ac.name AS artist, NULL::uuid AS artist_mbid,
       EXISTS (SELECT 1 FROM artist_credit_name acn JOIN artist a ON a.id = acn.artist
               WHERE acn.artist_credit = rg.artist_credit
                 AND a.gid = $2) AS various_artists
FROM lr
JOIN release_group rg ON rg.id = lr.release_group
JOIN artist_credit ac ON ac.id = rg.artist_credit
LEFT JOIN release_group_primary_type pt ON pt.id = rg.type
"#;
