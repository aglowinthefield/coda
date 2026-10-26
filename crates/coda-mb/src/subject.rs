//! Everything the search ladder and the matcher need about one release group.
//!
//! Plain data owned by coda-mb, loaded fresh per decision: track lengths and
//! aliases are MB facts, so nothing here is ever persisted in coda.db.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Error, MbReplica};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchSubject {
    pub rg_mbid: Uuid,
    pub title: String,
    /// The group's `artist_credit.name`, e.g. "Radiohead" or "A & B".
    pub artist_credit: String,
    /// Credited artists in position order.
    pub artist_mbids: Vec<Uuid>,
    /// Aliases of every credited artist, grouped by credit position.
    pub aliases: Vec<ArtistAlias>,
    /// Official releases first, then earliest date.
    pub releases: Vec<ReleaseTracklist>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistAlias {
    pub artist_mbid: Uuid,
    pub name: String,
    pub sort_name: String,
    /// MB locale tag, e.g. "en", "ja", "ja_Latn".
    pub locale: Option<String>,
    pub primary_for_locale: bool,
    /// `artist_alias_type.name`, e.g. "Artist name", "Search hint".
    pub alias_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseTracklist {
    pub release_mbid: Uuid,
    pub title: String,
    pub status: Option<String>,
    /// ISO 3166-1 code of the earliest release event; None if unknown country.
    pub country: Option<String>,
    /// Earliest release event as "YYYY", "YYYY-MM" or "YYYY-MM-DD".
    pub date: Option<String>,
    /// Medium formats in position order, e.g. "CD", "Digital Media".
    pub formats: Vec<String>,
    /// Per medium, per track, in position order: `track.length` in ms.
    pub media: Vec<Vec<Option<u32>>>,
}

impl MbReplica {
    /// Load the [`MatchSubject`] for one release group; `None` if the MBID is
    /// absent from the replica. Three indexed queries, none of them per-release.
    pub async fn match_subject(&self, rg: Uuid) -> Result<Option<MatchSubject>, Error> {
        let Some((title, artist_credit, artist_mbids)) =
            sqlx::query_as::<_, (String, String, Vec<Uuid>)>(SUBJECT_SQL)
                .bind(rg)
                .fetch_optional(&self.pool)
                .await?
        else {
            return Ok(None);
        };

        let aliases = sqlx::query_as::<_, AliasRow>(ALIASES_SQL)
            .bind(&artist_mbids)
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(|r| ArtistAlias {
                artist_mbid: r.0,
                name: r.1,
                sort_name: r.2,
                locale: r.3,
                primary_for_locale: r.4,
                alias_type: r.5,
            })
            .collect();

        // One row per medium, already in release-then-medium order, so
        // consecutive rows with the same release fold into one tracklist.
        let rows: Vec<MediumRow> = sqlx::query_as(MEDIA_SQL)
            .bind(rg)
            .fetch_all(&self.pool)
            .await?;
        let mut releases: Vec<ReleaseTracklist> = Vec::new();
        for (release_mbid, title, status, country, date, format, lengths) in rows {
            if releases
                .last()
                .is_none_or(|r| r.release_mbid != release_mbid)
            {
                releases.push(ReleaseTracklist {
                    release_mbid,
                    title,
                    status,
                    country,
                    date,
                    formats: Vec::new(),
                    media: Vec::new(),
                });
            }
            let release = releases.last_mut().expect("pushed above");
            // A release with no media still comes back once, via the LEFT JOIN,
            // with every medium column NULL.
            if let Some(lengths) = lengths {
                // Unknown format is "" rather than dropped, so formats[i]
                // stays aligned with media[i].
                release.formats.push(format.unwrap_or_default());
                release.media.push(
                    lengths
                        .into_iter()
                        .map(|l| l.and_then(|ms| u32::try_from(ms).ok()))
                        .collect(),
                );
            }
        }

        Ok(Some(MatchSubject {
            rg_mbid: rg,
            title,
            artist_credit,
            artist_mbids,
            aliases,
            releases,
        }))
    }
}

type AliasRow = (Uuid, String, String, Option<String>, bool, Option<String>);

type MediumRow = (
    Uuid,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<Vec<Option<i32>>>,
);

// ix_acn_artist_credit (artist_credit, position) serves the join; the dump
// gives artist_credit_name no primary key. Without the index this query was a
// 320 ms parallel seq scan.
const SUBJECT_SQL: &str = r#"
SELECT rg.name, ac.name, array_agg(a.gid ORDER BY acn.position)
FROM release_group rg
JOIN artist_credit ac       ON ac.id = rg.artist_credit
JOIN artist_credit_name acn ON acn.artist_credit = ac.id
JOIN artist a               ON a.id = acn.artist
WHERE rg.gid = $1
GROUP BY rg.id, rg.name, ac.name
"#;

// Ordered by credit position, then the aliases most likely to be the
// romanisation: primary-for-locale first. ended aliases are kept -- an old
// name is still what peers' folders are called.
const ALIASES_SQL: &str = r#"
SELECT a.gid, al.name, al.sort_name, al.locale, al.primary_for_locale, aat.name
FROM artist a
JOIN artist_alias al ON al.artist = a.id
LEFT JOIN artist_alias_type aat ON aat.id = al.type
WHERE a.gid = ANY($1::uuid[])
ORDER BY array_position($1::uuid[], a.gid), al.primary_for_locale DESC,
         al.locale NULLS LAST, al.name
"#;

// One row per (release, medium). The earliest event is taken across both date
// tables, as in FIRST_YEAR_SQL, so a release dated only in
// release_unknown_country does not sort as undated. Track lengths aggregate per
// medium through track(medium); a NULL length stays NULL in the array.
const MEDIA_SQL: &str = r#"
SELECT r.gid, r.name, rs.name AS status, ev.country,
       CASE WHEN ev.y IS NULL THEN NULL
            ELSE lpad(ev.y::text, 4, '0')
                 || coalesce('-' || lpad(ev.m::text, 2, '0'), '')
                 || CASE WHEN ev.m IS NULL THEN '' ELSE coalesce('-' || lpad(ev.d::text, 2, '0'), '') END
       END AS date,
       mf.name AS format,
       CASE WHEN m.id IS NULL THEN NULL ELSE
           (SELECT coalesce(array_agg(t.length ORDER BY t.position), '{}')
              FROM track t WHERE t.medium = m.id)
       END AS lengths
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
LEFT JOIN medium m        ON m.release = r.id
LEFT JOIN medium_format mf ON mf.id = m.format
WHERE rg.gid = $1
ORDER BY rs.name = 'Official' DESC NULLS LAST,
         ev.y NULLS LAST, ev.m NULLS LAST, ev.d NULLS LAST,
         r.id, m.position
"#;
