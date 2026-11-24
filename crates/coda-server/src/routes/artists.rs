//! Artist browsing: search MusicBrainz for an artist, then show everything
//! they released with what beets holds and what coda wants.
//!
//! Monitoring an artist is an artist watch, created and removed through
//! `/api/watches`; these routes only read.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use coda_core::WantedState;
use coda_mb::{ArtistInfo, TypeFilter};
use serde::{Deserialize, Serialize};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::Shared;
use crate::discovery::type_filter_from_json;
use crate::error::{ApiError, ApiResult};

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new()
        .routes(routes!(search_artists))
        .routes(routes!(get_artist))
}

/// Query parameters for artist search.
#[derive(Deserialize, utoipa::IntoParams)]
struct ArtistSearchQuery {
    /// Name, sort name or alias; Latin or CJK.
    q: String,
    #[serde(default = "default_limit")]
    limit: i64,
}

fn default_limit() -> i64 {
    25
}

/// Who an artist is, from MusicBrainz.
#[derive(Serialize, utoipa::ToSchema)]
struct ArtistHeader {
    mbid: String,
    name: String,
    sort_name: String,
    disambiguation: Option<String>,
    /// Person, Group, Orchestra, Choir, Character or Other.
    #[serde(rename = "type")]
    artist_type: Option<String>,
    area: Option<String>,
    begin_year: Option<i32>,
    end_year: Option<i32>,
}

impl From<ArtistInfo> for ArtistHeader {
    fn from(a: ArtistInfo) -> Self {
        Self {
            mbid: a.mbid.to_string(),
            name: a.name,
            sort_name: a.sort_name,
            disambiguation: a.disambiguation,
            artist_type: a.artist_type,
            area: a.area,
            begin_year: a.begin_year,
            end_year: a.end_year,
        }
    }
}

/// One artist search result.
#[derive(Serialize, utoipa::ToSchema)]
struct ArtistSearchHit {
    #[serde(flatten)]
    artist: ArtistHeader,
    /// Albums beets holds with this artist as album artist. Asked at request
    /// time.
    in_library: i64,
    /// The artist watch, if this artist is monitored.
    watch_id: Option<i64>,
}

/// Artist search results.
#[derive(Serialize, utoipa::ToSchema)]
struct ArtistSearchOut {
    /// False when beets could not be read: every `in_library` is then 0
    /// because nothing is known, not because nothing is held.
    library_available: bool,
    /// Best match first.
    artists: Vec<ArtistSearchHit>,
}

/// Search MusicBrainz artists by name.
///
/// Exact name matches rank first, then exact sort-name or alias matches (so
/// "Faye Wong" finds 王菲), then prefix and substring matches.
#[utoipa::path(
    get,
    path = "/api/artists/search",
    params(ArtistSearchQuery),
    responses(
        (status = 200, description = "Matching artists, best first", body = ArtistSearchOut),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "artists"
)]
async fn search_artists(
    State(state): State<Shared>,
    Query(q): Query<ArtistSearchQuery>,
) -> ApiResult<Json<ArtistSearchOut>> {
    let limit = q.limit.clamp(1, 100);
    let found = state.hydrator.search_artists(&q.q, limit).await?;

    let ids: Vec<String> = found.hits.iter().map(|(a, _)| a.mbid.to_string()).collect();
    let watches = state.store.artist_watches_by_mbids(&ids).await?;

    Ok(Json(ArtistSearchOut {
        library_available: found.library_available,
        artists: found
            .hits
            .into_iter()
            .map(|(a, in_library)| ArtistSearchHit {
                watch_id: watches.get(&a.mbid.to_string()).map(|w| w.id),
                in_library,
                artist: a.into(),
            })
            .collect(),
    }))
}

/// The artist watch behind the "monitor artist" toggle.
#[derive(Serialize, utoipa::ToSchema)]
struct ArtistWatchOut {
    id: i64,
    enabled: bool,
    filters: serde_json::Value,
    /// Discovery is running or due now: albums are still being added, so
    /// the page polls until this is false.
    discovering: bool,
}

/// A wanted item, as far as the artist and label pages need it.
#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct WantedRef {
    pub(crate) id: i64,
    pub(crate) state: String,
}

/// One release group by the artist.
#[derive(Serialize, utoipa::ToSchema)]
struct ArtistReleaseGroupOut {
    mbid: String,
    title: String,
    primary_type: Option<String>,
    secondary_types: Vec<String>,
    first_year: Option<i32>,
    /// beets holds it, matched by release group or by one of its releases.
    owned: bool,
    /// The wanted item for this group, in any state, or null.
    wanted: Option<WantedRef>,
    /// Whether the effective type filter accepts this group, i.e. whether an
    /// artist watch would queue it.
    in_filter: bool,
}

/// Completeness over a set of release groups.
#[derive(Serialize, utoipa::ToSchema, Default, Debug, PartialEq, Eq)]
pub(crate) struct Completeness {
    pub(crate) total: i64,
    /// Held by beets.
    pub(crate) owned: i64,
    /// Not held, and being acquired: wanted, searching, candidates or
    /// grabbing.
    pub(crate) wanted: i64,
    /// Not held, tracked but unmonitored (`paused`). Unavailable, handed-off
    /// and owned rows are in neither count.
    pub(crate) paused: i64,
}

/// Completeness for every listed group and for the listed groups passing
/// the filter. When the page is `truncated` these cover the listed groups
/// only: ownership of the rest is not checked.
#[derive(Serialize, utoipa::ToSchema)]
struct ArtistCompleteness {
    all: Completeness,
    filtered: Completeness,
}

/// The type filter the counts and `in_filter` were computed with: the
/// watch's own, or discovery's default when nothing is watched.
#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct EffectiveFilter {
    primary: Vec<String>,
    excluded_secondary: Vec<String>,
    official_only: bool,
    /// Label watches skip groups credited to Various Artists; artist
    /// watches ignore this.
    exclude_various_artists: bool,
}

/// An artist page.
#[derive(Serialize, utoipa::ToSchema)]
struct ArtistPageOut {
    artist: ArtistHeader,
    /// False when beets could not be read: every `owned` is then false and
    /// the owned counts 0 because nothing is known, not because nothing is
    /// held.
    library_available: bool,
    watch: Option<ArtistWatchOut>,
    filter: EffectiveFilter,
    completeness: ArtistCompleteness,
    /// How many release groups the artist leads in all.
    total_release_groups: i64,
    /// True when `release_groups` holds only the oldest of
    /// `total_release_groups` (the cap is 2000); `completeness` then covers
    /// the listed groups only.
    truncated: bool,
    /// The release groups the artist leads, oldest first. Unfiltered: the
    /// UI filters.
    release_groups: Vec<ArtistReleaseGroupOut>,
}

/// An artist and every release group they lead, with owned/wanted status.
#[utoipa::path(
    get,
    path = "/api/artists/{mbid}",
    params(("mbid" = Uuid, Path, description = "MusicBrainz artist id")),
    responses(
        (status = 200, description = "Artist page", body = ArtistPageOut),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "Artist not in the replica")
    ),
    security(("cookieAuth" = [])),
    tag = "artists"
)]
async fn get_artist(
    State(state): State<Shared>,
    Path(mbid): Path<Uuid>,
) -> ApiResult<Json<ArtistPageOut>> {
    let Some(page) = state.hydrator.artist_page(mbid).await? else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("artist {mbid} not found in the MusicBrainz replica"),
        ));
    };

    let watch = state
        .store
        .artist_watches_by_mbids(&[mbid.to_string()])
        .await?
        .remove(&mbid.to_string());
    let discovering = match &watch {
        Some(w) => crate::discovery::discovering_watch_ids(&state.store)
            .await?
            .contains(&w.id),
        None => false,
    };
    let rg_ids: Vec<String> = page
        .release_groups
        .iter()
        .map(|g| g.mbid.to_string())
        .collect();
    let mut wanted = state.store.wanted_by_rg_mbids(&rg_ids).await?;

    // The same parse discovery uses, so the page's "would be queued" agrees
    // with what discovery actually queues.
    let filter = watch
        .as_ref()
        .map(|w| type_filter_from_json(&w.filters))
        .unwrap_or_default();

    let total_release_groups = page.total_release_groups;
    let truncated = (page.release_groups.len() as i64) < total_release_groups;
    let release_groups: Vec<ArtistReleaseGroupOut> = page
        .release_groups
        .into_iter()
        .map(|g| ArtistReleaseGroupOut {
            owned: page.owned.contains(&g.mbid),
            wanted: wanted.remove(&g.mbid.to_string()).map(|w| WantedRef {
                id: w.id,
                state: w.state,
            }),
            in_filter: filter.accepts(&g),
            mbid: g.mbid.to_string(),
            title: g.title,
            primary_type: g.primary_type,
            secondary_types: g.secondary_types,
            first_year: g.first_year,
        })
        .collect();

    Ok(Json(ArtistPageOut {
        artist: page.artist.into(),
        library_available: page.library_available,
        completeness: ArtistCompleteness {
            all: completeness(release_groups.iter().map(|g| (g.owned, g.wanted.as_ref()))),
            filtered: completeness(
                release_groups
                    .iter()
                    .filter(|g| g.in_filter)
                    .map(|g| (g.owned, g.wanted.as_ref())),
            ),
        },
        filter: effective_filter(&filter),
        watch: watch.map(|w| ArtistWatchOut {
            id: w.id,
            enabled: w.enabled,
            filters: serde_json::from_str(&w.filters).unwrap_or(serde_json::Value::Null),
            discovering,
        }),
        total_release_groups,
        truncated,
        release_groups,
    }))
}

/// Counts over `(owned, wanted)` pairs, one per release group.
pub(crate) fn completeness<'a>(
    groups: impl Iterator<Item = (bool, Option<&'a WantedRef>)>,
) -> Completeness {
    groups.fold(Completeness::default(), |mut c, (owned, wanted)| {
        c.total += 1;
        let state = wanted.and_then(|w| WantedState::parse(&w.state));
        if owned {
            c.owned += 1;
        } else if let Some(s) = state {
            match s {
                WantedState::Wanted
                | WantedState::Searching
                | WantedState::Candidates
                | WantedState::Grabbing => c.wanted += 1,
                WantedState::Paused => c.paused += 1,
                WantedState::HandedOff | WantedState::Owned | WantedState::Unavailable => {}
            }
        }
        c
    })
}

pub(crate) fn effective_filter(f: &TypeFilter) -> EffectiveFilter {
    EffectiveFilter {
        primary: f.primary.clone(),
        excluded_secondary: f.excluded_secondary.clone(),
        official_only: f.official_only,
        exclude_various_artists: f.exclude_various_artists,
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::Request;
    use coda_core::{WantedSource, WatchKind};
    use serde_json::Value;
    use tower::ServiceExt;

    use super::*;
    use crate::hydrator::live_state;
    use crate::routes::build_app;

    const BOC: &str = "69158f97-4c07-4c4e-baf8-4e4ab1ed666e";
    /// Held by beets.
    const HI_SCORES: &str = "7600e51e-065c-39d2-bd0e-556a968cce02";
    /// Held by beets; an official album, so inside the default filter.
    const MHTRTC: &str = "17d74d52-c92b-3b8d-9f87-218ab2d1c4a0";
    /// Not held by beets (checked with sqlite3).
    const CATALOG_3: &str = "72541e70-52ce-41a6-aa79-8bd84526ce5c";

    async fn call(state: Shared, uri: &str) -> (StatusCode, Value) {
        let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let resp = build_app(state, false).oneshot(req).await.unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn search_reports_library_count_and_watch() {
        let Some(state) = live_state().await else {
            return;
        };
        let watch = state
            .store
            .upsert_watch(WatchKind::Artist, BOC, "Boards of Canada", "{}")
            .await
            .unwrap();
        let (status, body) =
            call(state, "/api/artists/search?q=Boards%20of%20Canada&limit=5").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["library_available"], true);
        let top = &body["artists"][0];
        assert_eq!(top["mbid"], BOC);
        assert_eq!(top["name"], "Boards of Canada");
        assert_eq!(top["type"], "Group");
        assert_eq!(top["area"], "United Kingdom");
        assert_eq!(top["begin_year"], 1986);
        assert_eq!(top["watch_id"], watch);
        assert!(top["in_library"].as_i64().unwrap() >= 10, "{top}");
    }

    /// Bach led 5,779 groups in mb_20261024 and more on the live mirror: the
    /// page keeps the oldest 2000 and says so, and completeness covers what
    /// is listed.
    #[tokio::test]
    async fn a_giant_artist_page_is_capped_and_flagged() {
        const BACH: &str = "24f1766e-9635-4d58-a4d4-9413f9f98a4c";
        let Some(state) = live_state().await else {
            return;
        };
        let (status, body) = call(state, &format!("/api/artists/{BACH}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["artist"]["name"], "Johann Sebastian Bach");
        assert_eq!(body["truncated"], true);
        let total = body["total_release_groups"].as_i64().unwrap();
        assert!(total >= 5779, "Bach leads {total} groups");
        let groups = body["release_groups"].as_array().unwrap();
        assert_eq!(groups.len(), 2000);
        assert_eq!(body["completeness"]["all"]["total"], 2000);
        let years: Vec<i64> = groups
            .iter()
            .map(|g| g["first_year"].as_i64().unwrap_or(i64::MAX))
            .collect();
        assert!(years.is_sorted(), "oldest first");
    }

    #[tokio::test]
    async fn artist_page_marks_owned_wanted_and_filter() {
        let Some(state) = live_state().await else {
            return;
        };
        state
            .store
            .add_wanted(CATALOG_3, WantedSource::Manual, None)
            .await
            .unwrap();
        let (status, body) = call(state, &format!("/api/artists/{BOC}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["artist"]["name"], "Boards of Canada");
        assert_eq!(body["library_available"], true);
        assert_eq!(body["watch"], Value::Null);
        // Not watched: discovery's default filter applies.
        assert_eq!(
            body["filter"]["primary"],
            serde_json::json!(["Album", "EP"])
        );

        let groups = body["release_groups"].as_array().unwrap();
        let find = |m: &str| groups.iter().find(|g| g["mbid"] == m).unwrap();
        let hi = find(HI_SCORES);
        assert_eq!(hi["owned"], true);
        assert_eq!(hi["wanted"], Value::Null);
        assert_eq!(hi["primary_type"], "EP");
        let mhtrtc = find(MHTRTC);
        assert_eq!(mhtrtc["title"], "Music Has the Right to Children");
        assert_eq!(mhtrtc["first_year"], 1998);
        assert_eq!(mhtrtc["owned"], true);
        assert_eq!(mhtrtc["in_filter"], true);
        let catalog = find(CATALOG_3);
        assert_eq!(catalog["owned"], false);
        assert_eq!(catalog["wanted"]["state"], "wanted");
        assert!(catalog["wanted"]["id"].as_i64().is_some());

        assert_eq!(body["truncated"], false);
        assert_eq!(
            body["total_release_groups"].as_u64().unwrap() as usize,
            groups.len()
        );
        let all = &body["completeness"]["all"];
        let filtered = &body["completeness"]["filtered"];
        assert_eq!(all["total"].as_u64().unwrap() as usize, groups.len());
        assert_eq!(all["wanted"], 1);
        assert_eq!(all["paused"], 0);
        assert!(filtered["total"].as_i64() < all["total"].as_i64());
        assert!(filtered["owned"].as_i64().unwrap() >= 1);
    }

    #[tokio::test]
    async fn artist_page_uses_the_watch_filter() {
        let Some(state) = live_state().await else {
            return;
        };
        let watch = state
            .store
            .upsert_watch(
                WatchKind::Artist,
                BOC,
                "Boards of Canada",
                r#"{"primary":["Album"],"excluded_secondary":[],"official_only":true}"#,
            )
            .await
            .unwrap();
        let (_, body) = call(state, &format!("/api/artists/{BOC}")).await;
        assert_eq!(body["watch"]["id"], watch);
        assert_eq!(body["watch"]["enabled"], true);
        assert_eq!(
            body["watch"]["filters"]["primary"],
            serde_json::json!(["Album"])
        );
        let groups = body["release_groups"].as_array().unwrap();
        let hi = groups.iter().find(|g| g["mbid"] == HI_SCORES).unwrap();
        assert_eq!(
            hi["in_filter"], false,
            "an EP is outside an albums-only watch"
        );
    }

    /// A beets outage is flagged, not passed off as "owns nothing".
    #[tokio::test]
    async fn beets_down_is_flagged_on_search_and_page() {
        let Some(state) = live_state().await else {
            return;
        };
        let mut inner = std::sync::Arc::into_inner(state).unwrap();
        inner.hydrator = inner.hydrator.with_beets_down().await;
        let state = std::sync::Arc::new(inner);

        let (status, body) = call(
            state.clone(),
            "/api/artists/search?q=Boards%20of%20Canada&limit=1",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["library_available"], false);
        assert_eq!(body["artists"][0]["mbid"], BOC);
        assert_eq!(body["artists"][0]["in_library"], 0);

        let (status, body) = call(state, &format!("/api/artists/{BOC}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["library_available"], false);
        assert_eq!(body["completeness"]["all"]["owned"], 0);
    }

    #[tokio::test]
    async fn unknown_artist_is_404() {
        let Some(state) = live_state().await else {
            return;
        };
        let (status, _) = call(state, &format!("/api/artists/{}", Uuid::nil())).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    fn rg(owned: bool, wanted: Option<&str>, in_filter: bool) -> ArtistReleaseGroupOut {
        ArtistReleaseGroupOut {
            mbid: String::new(),
            title: String::new(),
            primary_type: None,
            secondary_types: vec![],
            first_year: None,
            owned,
            wanted: wanted.map(|state| WantedRef {
                id: 1,
                state: state.into(),
            }),
            in_filter,
        }
    }

    fn pair(g: &ArtistReleaseGroupOut) -> (bool, Option<&WantedRef>) {
        (g.owned, g.wanted.as_ref())
    }

    #[test]
    fn owned_wins_over_wanted_in_counts() {
        let groups = [
            rg(true, Some("wanted"), true),
            rg(false, Some("wanted"), true),
            rg(false, None, false),
        ];
        assert_eq!(
            completeness(groups.iter().map(pair)),
            Completeness {
                total: 3,
                owned: 1,
                wanted: 1,
                paused: 0,
            }
        );
        assert_eq!(
            completeness(groups.iter().filter(|g| g.in_filter).map(pair)),
            Completeness {
                total: 2,
                owned: 1,
                wanted: 1,
                paused: 0,
            }
        );
    }

    /// Only active states count as wanted; paused is its own count, and
    /// done or given-up rows are in neither.
    #[test]
    fn wanted_counts_active_states_and_paused_separately() {
        let groups: Vec<_> = [
            "wanted",
            "searching",
            "candidates",
            "grabbing",
            "paused",
            "paused",
            "unavailable",
            "handed_off",
            "owned",
        ]
        .into_iter()
        .map(|s| rg(false, Some(s), true))
        .collect();
        assert_eq!(
            completeness(groups.iter().map(pair)),
            Completeness {
                total: 9,
                owned: 0,
                wanted: 4,
                paused: 2,
            }
        );
    }
}
