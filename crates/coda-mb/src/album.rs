//! The album page: one release group's header, every release in it, and the
//! tracklist of one release.
//!
//! Read at request time like everything else from the replica. Three queries
//! per page, none of them per release: [`MbReplica::album`] issues two (header,
//! releases) and [`MbReplica::release_tracks`] one.

use uuid::Uuid;

use crate::{Error, MbReplica};

/// A release group as the album page shows it, with every release in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Album {
    pub rg_mbid: Uuid,
    pub title: String,
    /// The group's `artist_credit.name`, e.g. "Boards of Canada" or "A & B".
    pub artist_credit: String,
    /// Credited artists in position order.
    pub artists: Vec<CreditedArtist>,
    pub primary_type: Option<String>,
    /// Alphabetical, e.g. ["Compilation", "Live"].
    pub secondary_types: Vec<String>,
    /// Earliest year across every release event; None when nothing is dated.
    pub first_year: Option<i32>,
    /// Earliest release event first; undated releases last.
    pub releases: Vec<AlbumRelease>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreditedArtist {
    pub mbid: Uuid,
    /// The artist's own name.
    pub name: String,
    /// The name as printed on this credit, which can differ ("Aphex Twin" as
    /// "AFX").
    pub credited_as: String,
    /// Text after this artist in the credit, e.g. " & "; empty for the last.
    pub join_phrase: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumRelease {
    pub mbid: Uuid,
    pub title: String,
    pub status: Option<String>,
    /// ISO 3166-1 code of the earliest release event; None if unknown country.
    pub country: Option<String>,
    /// Earliest release event as "YYYY", "YYYY-MM" or "YYYY-MM-DD".
    pub date: Option<String>,
    /// Medium formats in position order; "" where MB has no format.
    pub formats: Vec<String>,
    /// Sum of `medium.track_count`; None for a release with no media.
    pub track_count: Option<i32>,
    /// In `release_label` order. Either side can be missing: MB records a
    /// catalogue number without a label ("[no label]") and vice versa.
    pub labels: Vec<ReleaseLabel>,
}

impl AlbumRelease {
    /// [`format_summary`] of this release's media.
    pub fn format_summary(&self) -> Option<String> {
        format_summary(&self.formats)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseLabel {
    pub mbid: Option<Uuid>,
    pub name: Option<String>,
    pub catalog_number: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumTrack {
    /// 1-based medium position.
    pub medium: i32,
    /// "" where MB has no format.
    pub medium_format: String,
    /// Medium title, usually "".
    pub medium_title: String,
    /// 1-based position within the medium.
    pub position: i32,
    /// As printed: "1", "A1", "B2".
    pub number: String,
    pub title: String,
    pub length_ms: Option<u32>,
    /// Track-level credit; differs from the group's on splits and compilations.
    pub artist_credit: String,
}

impl Album {
    /// The release whose tracklist the page shows when none is asked for: the
    /// earliest Official release, else the earliest of any status.
    ///
    /// This is the release `MatchSubject::releases` puts first (Official, then
    /// earliest event, then MB row id), so the page shows the tracklist the
    /// scorer tries first. Releases arrive in date order with the same row-id
    /// tie-break, so the first Official one in the list is that release.
    pub fn representative_release(&self) -> Option<&AlbumRelease> {
        self.releases
            .iter()
            .find(|r| r.status.as_deref() == Some("Official"))
            .or_else(|| self.releases.first())
    }
}

/// Media formats as one label: runs of the same format collapse to a count,
/// distinct formats join with " + ". `["CD", "CD"]` is "2×CD",
/// `["CD", "DVD-Video"]` is "CD + DVD-Video". None for a release with no media.
pub fn format_summary(formats: &[String]) -> Option<String> {
    let mut runs: Vec<(&str, usize)> = Vec::new();
    for f in formats {
        let f = if f.is_empty() { "Unknown" } else { f.as_str() };
        match runs.last_mut() {
            Some((last, n)) if *last == f => *n += 1,
            _ => runs.push((f, 1)),
        }
    }
    if runs.is_empty() {
        return None;
    }
    Some(
        runs.iter()
            .map(|(f, n)| {
                if *n == 1 {
                    (*f).to_string()
                } else {
                    format!("{n}×{f}")
                }
            })
            .collect::<Vec<_>>()
            .join(" + "),
    )
}

impl MbReplica {
    /// Header and releases for one release group; `None` if the MBID is absent
    /// from the replica.
    ///
    /// EXPLAIN ANALYZE against the live replica, Music Has the Right to
    /// Children (16 releases), warm: header 0.4 ms, releases 2.3 ms (+2 ms
    /// planning each). OK Computer (39 releases): releases 3.5 ms warm, 245 ms
    /// with a cold page cache. Both depend on indexes added for this page:
    /// `ix_acn_artist_credit` (header was a 2.2 s parallel seq scan of
    /// artist_credit_name without it) and `ix_release_label_release` (releases
    /// was 7.1 s, one release_label seq scan per release).
    pub async fn album(&self, rg: Uuid) -> Result<Option<Album>, Error> {
        let Some(h) = sqlx::query_as::<_, HeaderRow>(HEADER_SQL)
            .bind(rg)
            .fetch_optional(&self.pool)
            .await?
        else {
            return Ok(None);
        };
        let rows: Vec<ReleaseRow> = sqlx::query_as(RELEASES_SQL)
            .bind(rg)
            .fetch_all(&self.pool)
            .await?;

        let mut first_year = None;
        let releases = rows
            .into_iter()
            .map(|r| {
                // Rows arrive date-ordered, so the first dated one holds the
                // group's earliest year: no separate FIRST_YEAR_SQL round trip.
                if first_year.is_none() {
                    first_year = r.date_year;
                }
                AlbumRelease {
                    mbid: r.mbid,
                    title: r.title,
                    status: r.status,
                    country: r.country,
                    date: r.date,
                    formats: r.formats,
                    track_count: r.track_count,
                    labels: zip_labels(r.label_mbids, r.label_names, r.catalog_numbers),
                }
            })
            .collect();

        Ok(Some(Album {
            rg_mbid: rg,
            title: h.title,
            artist_credit: h.artist_credit,
            artists: h
                .artist_mbids
                .into_iter()
                .zip(h.artist_names)
                .zip(h.credited_names)
                .zip(h.join_phrases)
                .map(
                    |(((mbid, name), credited_as), join_phrase)| CreditedArtist {
                        mbid,
                        name,
                        credited_as,
                        join_phrase,
                    },
                )
                .collect(),
            primary_type: h.primary_type,
            secondary_types: h.secondary_types,
            first_year,
            releases,
        }))
    }

    /// Every track of one release, medium then position. Empty for an unknown
    /// MBID or a release without media.
    ///
    /// EXPLAIN ANALYZE against the live replica: 0.3 ms warm (+1.5 ms
    /// planning) for Music Has the Right to Children's 18 tracks, via
    /// `ux_release_gid`, `ix_medium_release` and `ix_track_medium`.
    pub async fn release_tracks(&self, release: Uuid) -> Result<Vec<AlbumTrack>, Error> {
        let rows: Vec<TrackRow> = sqlx::query_as(TRACKS_SQL)
            .bind(release)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .into_iter()
            .map(|t| AlbumTrack {
                medium: t.0,
                medium_format: t.1,
                medium_title: t.2,
                position: t.3,
                number: t.4,
                title: t.5,
                length_ms: t.6.and_then(|ms| u32::try_from(ms).ok()),
                artist_credit: t.7,
            })
            .collect())
    }
}

/// The three label arrays are aggregated in the same `ORDER BY`, so they are
/// parallel. A release with no labels aggregates to NULL, not `{}`.
fn zip_labels(
    mbids: Option<Vec<Option<Uuid>>>,
    names: Option<Vec<Option<String>>>,
    catnos: Option<Vec<Option<String>>>,
) -> Vec<ReleaseLabel> {
    mbids
        .unwrap_or_default()
        .into_iter()
        .zip(names.unwrap_or_default())
        .zip(catnos.unwrap_or_default())
        .map(|((mbid, name), catalog_number)| ReleaseLabel {
            mbid,
            name,
            catalog_number,
        })
        .collect()
}

#[derive(sqlx::FromRow)]
struct HeaderRow {
    title: String,
    artist_credit: String,
    primary_type: Option<String>,
    secondary_types: Vec<String>,
    artist_mbids: Vec<Uuid>,
    artist_names: Vec<String>,
    credited_names: Vec<String>,
    join_phrases: Vec<String>,
}

#[derive(sqlx::FromRow)]
struct ReleaseRow {
    mbid: Uuid,
    title: String,
    status: Option<String>,
    country: Option<String>,
    date: Option<String>,
    date_year: Option<i32>,
    formats: Vec<String>,
    track_count: Option<i32>,
    label_mbids: Option<Vec<Option<Uuid>>>,
    label_names: Option<Vec<Option<String>>>,
    catalog_numbers: Option<Vec<Option<String>>>,
}

type TrackRow = (
    i32,
    String,
    String,
    i32,
    String,
    String,
    Option<i32>,
    String,
);

// The credit joins ride ix_acn_artist_credit (artist_credit, position);
// without it the planner seq-scans all 7.3M artist_credit_name rows.
const HEADER_SQL: &str = r#"
SELECT rg.name AS title, ac.name AS artist_credit, pt.name AS primary_type,
       ARRAY(SELECT st.name::text FROM release_group_secondary_type_join j
               JOIN release_group_secondary_type st ON st.id = j.secondary_type
              WHERE j.release_group = rg.id ORDER BY st.name) AS secondary_types,
       array_agg(a.gid ORDER BY acn.position)          AS artist_mbids,
       array_agg(a.name::text ORDER BY acn.position)   AS artist_names,
       array_agg(acn.name::text ORDER BY acn.position) AS credited_names,
       array_agg(acn.join_phrase ORDER BY acn.position) AS join_phrases
FROM release_group rg
JOIN artist_credit ac       ON ac.id = rg.artist_credit
JOIN artist_credit_name acn ON acn.artist_credit = ac.id
JOIN artist a               ON a.id = acn.artist
LEFT JOIN release_group_primary_type pt ON pt.id = rg.type
WHERE rg.gid = $1
GROUP BY rg.id, rg.name, ac.name, pt.name
"#;

// One row per release. The earliest event comes from both date tables, as in
// subject.rs's MEDIA_SQL, and the order (date, then r.id) matches its
// tie-break so Album::representative_release agrees with MatchSubject.
// Labels aggregate in one lateral over ix_release_label_release; two separate
// ARRAY(...) subqueries would read release_label twice per release.
const RELEASES_SQL: &str = r#"
SELECT r.gid AS mbid, r.name AS title, rs.name AS status, ev.country,
       CASE WHEN ev.y IS NULL THEN NULL
            ELSE lpad(ev.y::text, 4, '0')
                 || coalesce('-' || lpad(ev.m::text, 2, '0'), '')
                 || CASE WHEN ev.m IS NULL THEN '' ELSE coalesce('-' || lpad(ev.d::text, 2, '0'), '') END
       END AS date,
       ev.y::int AS date_year,
       ARRAY(SELECT coalesce(mf.name, '') FROM medium m
               LEFT JOIN medium_format mf ON mf.id = m.format
              WHERE m.release = r.id ORDER BY m.position) AS formats,
       (SELECT sum(m.track_count)::int FROM medium m WHERE m.release = r.id) AS track_count,
       lb.label_mbids, lb.label_names, lb.catalog_numbers
FROM release_group rg
JOIN release r ON r.release_group = rg.id
LEFT JOIN release_status rs ON rs.id = r.status
LEFT JOIN LATERAL (
    SELECT (SELECT min(i.code) FROM iso_3166_1 i WHERE i.area = e.country) AS country,
           e.y, e.m, e.d
    FROM (
        SELECT rc.country, rc.date_year AS y, rc.date_month AS m, rc.date_day AS d
          FROM release_country rc WHERE rc.release = r.id
        UNION ALL
        SELECT NULL, ruc.date_year, ruc.date_month, ruc.date_day
          FROM release_unknown_country ruc WHERE ruc.release = r.id
    ) e
    ORDER BY e.y NULLS LAST, e.m NULLS LAST, e.d NULLS LAST
    LIMIT 1
) ev ON true
LEFT JOIN LATERAL (
    SELECT array_agg(l.gid ORDER BY rl.id)            AS label_mbids,
           array_agg(l.name::text ORDER BY rl.id)     AS label_names,
           array_agg(rl.catalog_number::text ORDER BY rl.id) AS catalog_numbers
      FROM release_label rl
      LEFT JOIN label l ON l.id = rl.label
     WHERE rl.release = r.id
) lb ON true
WHERE rg.gid = $1
ORDER BY ev.y NULLS LAST, ev.m NULLS LAST, ev.d NULLS LAST, r.id
"#;

const TRACKS_SQL: &str = r#"
SELECT m.position::int, coalesce(mf.name, '')::text, coalesce(m.name, '')::text,
       t.position::int, t.number::text, t.name::text, t.length, ac.name::text
FROM release r
JOIN medium m         ON m.release = r.id
JOIN track t          ON t.medium = m.id
JOIN artist_credit ac ON ac.id = t.artist_credit
LEFT JOIN medium_format mf ON mf.id = m.format
WHERE r.gid = $1
ORDER BY m.position, t.position
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn format_summary_counts_runs_and_joins_distinct_formats() {
        assert_eq!(format_summary(&s(&["CD"])).as_deref(), Some("CD"));
        assert_eq!(format_summary(&s(&["CD", "CD"])).as_deref(), Some("2×CD"));
        assert_eq!(
            format_summary(&s(&["12\" Vinyl", "12\" Vinyl", "CD"])).as_deref(),
            Some("2×12\" Vinyl + CD")
        );
        assert_eq!(format_summary(&s(&["", ""])).as_deref(), Some("2×Unknown"));
        assert_eq!(format_summary(&[]), None);
    }

    fn release(n: u128, status: Option<&str>) -> AlbumRelease {
        AlbumRelease {
            mbid: Uuid::from_u128(n),
            title: "t".into(),
            status: status.map(str::to_string),
            country: None,
            date: None,
            formats: vec![],
            track_count: None,
            labels: vec![],
        }
    }

    fn album(releases: Vec<AlbumRelease>) -> Album {
        Album {
            rg_mbid: Uuid::nil(),
            title: "t".into(),
            artist_credit: "a".into(),
            artists: vec![],
            primary_type: None,
            secondary_types: vec![],
            first_year: None,
            releases,
        }
    }

    #[test]
    fn representative_is_earliest_official_else_earliest() {
        let a = album(vec![
            release(1, Some("Promotion")),
            release(2, Some("Official")),
            release(3, Some("Official")),
        ]);
        assert_eq!(a.representative_release().unwrap().mbid, Uuid::from_u128(2));

        let a = album(vec![release(4, Some("Bootleg")), release(5, None)]);
        assert_eq!(a.representative_release().unwrap().mbid, Uuid::from_u128(4));

        assert!(album(vec![]).representative_release().is_none());
    }

    #[test]
    fn labels_without_any_rows_are_empty() {
        assert!(zip_labels(None, None, None).is_empty());
        let l = zip_labels(
            Some(vec![None]),
            Some(vec![None]),
            Some(vec![Some("WARPCD55".into())]),
        );
        assert_eq!(
            l,
            [ReleaseLabel {
                mbid: None,
                name: None,
                catalog_number: Some("WARPCD55".into())
            }]
        );
    }
}
