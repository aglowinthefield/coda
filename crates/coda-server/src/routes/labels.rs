//! Label browsing: the watched labels, label search, and a label page with
//! every release group the label issued and what beets holds of it.
//!
//! Watching a label is a label watch, created and removed through
//! `/api/watches`; these routes only read.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use coda_core::WatchKind;
use coda_mb::LabelInfo;
use serde::{Deserialize, Serialize};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::artists::{Completeness, EffectiveFilter, WantedRef, completeness, effective_filter};
use crate::Shared;
use crate::discovery::type_filter_from_json;
use crate::error::{ApiError, ApiResult};

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new()
        .routes(routes!(list_labels))
        .routes(routes!(search_labels))
        .routes(routes!(get_label))
}

/// Who a label is, from MusicBrainz.
#[derive(Serialize, utoipa::ToSchema)]
struct LabelHeader {
    mbid: String,
    name: String,
    disambiguation: Option<String>,
    /// `Original Production`, `Imprint`, ...
    #[serde(rename = "type")]
    label_type: Option<String>,
    area: Option<String>,
    begin_year: Option<i32>,
    end_year: Option<i32>,
    /// Releases on the label, in MusicBrainz.
    release_count: i64,
}

impl From<LabelInfo> for LabelHeader {
    fn from(l: LabelInfo) -> Self {
        Self {
            mbid: l.mbid.to_string(),
            name: l.name,
            disambiguation: l.disambiguation,
            label_type: l.label_type,
            area: l.area,
            begin_year: l.begin_year,
            end_year: l.end_year,
            release_count: l.release_count,
        }
    }
}

/// The label watch behind the page's watch toggle.
#[derive(Serialize, utoipa::ToSchema)]
struct LabelWatchOut {
    id: i64,
    enabled: bool,
    filters: serde_json::Value,
    last_run_at: Option<String>,
    /// Discovery is running or due now: albums are still being added, so
    /// the page polls until this is false.
    discovering: bool,
}

impl LabelWatchOut {
    fn new(w: coda_core::Watch, discovering: bool) -> Self {
        Self {
            id: w.id,
            enabled: w.enabled,
            filters: serde_json::from_str(&w.filters).unwrap_or(serde_json::Value::Null),
            last_run_at: w.last_run_at,
            discovering,
        }
    }
}

/// One watched label with its counts.
#[derive(Serialize, utoipa::ToSchema)]
struct WatchedLabelOut {
    mbid: String,
    /// The name stored with the watch, refreshed from MusicBrainz on save.
    name: String,
    watch: LabelWatchOut,
    /// Every release group on the label, in MusicBrainz.
    total_release_groups: i64,
    /// Counts over the groups the watch's filter accepts.
    filtered: Completeness,
}

/// The watched labels.
#[derive(Serialize, utoipa::ToSchema)]
struct WatchedLabelsOut {
    /// False when beets could not be read: every owned count is then 0
    /// because nothing is known, not because nothing is held.
    library_available: bool,
    /// By name.
    labels: Vec<WatchedLabelOut>,
}

/// Every watched label, with how much of what its watch wants is owned or
/// wanted.
///
/// One MusicBrainz query for all labels' groups and one beets query.
#[utoipa::path(
    get,
    path = "/api/labels",
    responses(
        (status = 200, description = "Watched labels", body = WatchedLabelsOut),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "labels"
)]
async fn list_labels(State(state): State<Shared>) -> ApiResult<Json<WatchedLabelsOut>> {
    let mut watches: Vec<_> = state
        .store
        .list_watches()
        .await?
        .into_iter()
        .filter(|w| w.kind == WatchKind::Label.as_str())
        .collect();
    watches.sort_by_key(|w| w.name.to_lowercase());
    let ids: Vec<Uuid> = watches
        .iter()
        .filter_map(|w| Uuid::parse_str(&w.mbid).ok())
        .collect();
    let found = state.hydrator.labels_groups(&ids).await?;
    let rg_ids: Vec<String> = found
        .groups
        .values()
        .flatten()
        .map(|g| g.group.mbid.to_string())
        .collect();
    let wanted = state.store.wanted_by_rg_mbids(&rg_ids).await?;
    let discovering = crate::discovery::discovering_watch_ids(&state.store).await?;

    let labels = watches
        .into_iter()
        .map(|w| {
            let filter = type_filter_from_json(&w.filters);
            let groups = Uuid::parse_str(&w.mbid)
                .ok()
                .and_then(|id| found.groups.get(&id))
                .map(Vec::as_slice)
                .unwrap_or_default();
            let refs: Vec<(bool, Option<WantedRef>)> = groups
                .iter()
                .filter(|g| filter.accepts_label(g))
                .map(|g| {
                    let w = wanted.get(&g.group.mbid.to_string()).map(|w| WantedRef {
                        id: w.id,
                        state: w.state.clone(),
                    });
                    (found.owned.contains(&g.group.mbid), w)
                })
                .collect();
            WatchedLabelOut {
                mbid: w.mbid.clone(),
                name: w.name.clone(),
                total_release_groups: groups.len() as i64,
                filtered: completeness(refs.iter().map(|(o, w)| (*o, w.as_ref()))),
                watch: LabelWatchOut::new(w.clone(), discovering.contains(&w.id)),
            }
        })
        .collect();

    Ok(Json(WatchedLabelsOut {
        library_available: found.library_available,
        labels,
    }))
}

/// Query parameters for label search.
#[derive(Deserialize, utoipa::IntoParams)]
struct LabelSearchQuery {
    q: String,
    #[serde(default = "default_limit")]
    limit: i64,
}

fn default_limit() -> i64 {
    25
}

/// One label search result.
#[derive(Serialize, utoipa::ToSchema)]
struct LabelSearchHit {
    #[serde(flatten)]
    label: LabelHeader,
    /// The label watch, if this label is watched.
    watch_id: Option<i64>,
}

/// Search MusicBrainz labels by name.
///
/// Exact matches first, then prefix, then substring; within each, the label
/// on more releases first, which tells the UK Warp from the Australian one.
#[utoipa::path(
    get,
    path = "/api/labels/search",
    params(LabelSearchQuery),
    responses(
        (status = 200, description = "Matching labels, best first", body = Vec<LabelSearchHit>),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "labels"
)]
async fn search_labels(
    State(state): State<Shared>,
    Query(q): Query<LabelSearchQuery>,
) -> ApiResult<Json<Vec<LabelSearchHit>>> {
    let limit = q.limit.clamp(1, 100);
    let hits = state.hydrator.search_labels(&q.q, limit).await?;
    let ids: Vec<String> = hits.iter().map(|l| l.mbid.to_string()).collect();
    let watches = state.store.watches_by_mbids(WatchKind::Label, &ids).await?;
    Ok(Json(
        hits.into_iter()
            .map(|l| LabelSearchHit {
                watch_id: watches.get(&l.mbid.to_string()).map(|w| w.id),
                label: l.into(),
            })
            .collect(),
    ))
}

fn pairs(g: &LabelReleaseGroupOut) -> (bool, Option<&WantedRef>) {
    (g.owned, g.wanted.as_ref())
}

/// One release group on the label.
#[derive(Serialize, utoipa::ToSchema)]
struct LabelReleaseGroupOut {
    mbid: String,
    title: String,
    /// The artist credit as MusicBrainz prints it.
    artist: String,
    /// The first credited artist, for linking.
    artist_mbid: Option<String>,
    primary_type: Option<String>,
    secondary_types: Vec<String>,
    first_year: Option<i32>,
    /// beets holds it, matched by release group or by one of its releases.
    owned: bool,
    /// The wanted item for this group, in any state, or null.
    wanted: Option<WantedRef>,
    /// Whether the effective filter accepts this group, i.e. whether the
    /// label watch would queue it.
    in_filter: bool,
}

/// Completeness over every listed group and over those passing the filter.
#[derive(Serialize, utoipa::ToSchema)]
struct LabelCompleteness {
    all: Completeness,
    filtered: Completeness,
}

/// A label page.
#[derive(Serialize, utoipa::ToSchema)]
struct LabelPageOut {
    label: LabelHeader,
    /// False when beets could not be read: every `owned` is then false.
    library_available: bool,
    watch: Option<LabelWatchOut>,
    filter: EffectiveFilter,
    completeness: LabelCompleteness,
    /// How many release groups the label has in all.
    total_release_groups: i64,
    /// True when `release_groups` holds only the newest of
    /// `total_release_groups` (the cap is 2000); `completeness` then covers
    /// the listed groups only.
    truncated: bool,
    /// Newest first. Unfiltered: the UI filters.
    release_groups: Vec<LabelReleaseGroupOut>,
}

/// A label and every release group it issued, with owned/wanted status.
#[utoipa::path(
    get,
    path = "/api/labels/{mbid}",
    params(("mbid" = Uuid, Path, description = "MusicBrainz label id")),
    responses(
        (status = 200, description = "Label page", body = LabelPageOut),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "Label not in the replica")
    ),
    security(("cookieAuth" = [])),
    tag = "labels"
)]
async fn get_label(
    State(state): State<Shared>,
    Path(mbid): Path<Uuid>,
) -> ApiResult<Json<LabelPageOut>> {
    let Some(page) = state.hydrator.label_page(mbid).await? else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("label {mbid} not found in the MusicBrainz replica"),
        ));
    };

    let watch = state
        .store
        .watches_by_mbids(WatchKind::Label, &[mbid.to_string()])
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
        .map(|g| g.group.mbid.to_string())
        .collect();
    let mut wanted = state.store.wanted_by_rg_mbids(&rg_ids).await?;

    // Discovery's own parse and `accepts_label`, the twin of LABEL_SQL, so a
    // row's `in_filter` is what discovery would queue.
    let filter = watch
        .as_ref()
        .map(|w| type_filter_from_json(&w.filters))
        .unwrap_or_default();

    let total_release_groups = page.total_release_groups;
    let truncated = (page.release_groups.len() as i64) < total_release_groups;
    let release_groups: Vec<LabelReleaseGroupOut> = page
        .release_groups
        .into_iter()
        .map(|g| LabelReleaseGroupOut {
            in_filter: filter.accepts_label(&g),
            owned: page.owned.contains(&g.group.mbid),
            wanted: wanted.remove(&g.group.mbid.to_string()).map(|w| WantedRef {
                id: w.id,
                state: w.state,
            }),
            artist: g.artist,
            artist_mbid: g.artist_mbid.map(|a| a.to_string()),
            mbid: g.group.mbid.to_string(),
            title: g.group.title,
            primary_type: g.group.primary_type,
            secondary_types: g.group.secondary_types,
            first_year: g.group.first_year,
        })
        .collect();

    Ok(Json(LabelPageOut {
        label: page.label.into(),
        library_available: page.library_available,
        completeness: LabelCompleteness {
            all: completeness(release_groups.iter().map(pairs)),
            filtered: completeness(release_groups.iter().filter(|g| g.in_filter).map(pairs)),
        },
        filter: effective_filter(&filter),
        watch: watch.map(|w| LabelWatchOut::new(w, discovering)),
        total_release_groups,
        truncated,
        release_groups,
    }))
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::Request;
    use coda_core::WantedSource;
    use serde_json::Value;
    use tower::ServiceExt;

    use super::*;
    use crate::hydrator::live_state;
    use crate::routes::build_app;

    const WARP: &str = "46f0f4cd-8aab-4b33-b698-f459faf64190";
    const MUSIC_FROM_MEMORY: &str = "ad86a666-43d7-41b8-8328-8b2b3497a781";
    const BOC: &str = "69158f97-4c07-4c4e-baf8-4e4ab1ed666e";
    /// On Warp; held by beets.
    const MHTRTC: &str = "17d74d52-c92b-3b8d-9f87-218ab2d1c4a0";

    async fn call(state: Shared, uri: &str) -> (StatusCode, Value) {
        let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let resp = build_app(state, false).oneshot(req).await.unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    fn in_filter(body: &Value) -> Vec<String> {
        let mut v: Vec<String> = body["release_groups"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|g| g["in_filter"] == true)
            .map(|g| g["mbid"].as_str().unwrap().to_string())
            .collect();
        v.sort();
        v
    }

    /// The page's `in_filter` rows are exactly what discovery queues, under
    /// the default filter and under the watch's own.
    #[tokio::test]
    async fn label_page_in_filter_is_what_discovery_queues() {
        let Some(state) = live_state().await else {
            return;
        };
        let (mb, _) = state.hydrator.sources();
        let mfm = Uuid::parse_str(MUSIC_FROM_MEMORY).unwrap();
        let discovery = |f: coda_mb::TypeFilter| async move {
            let mut v: Vec<String> = mb
                .label_release_groups(mfm, &f)
                .await
                .unwrap()
                .into_iter()
                .map(|g| g.mbid.to_string())
                .collect();
            v.sort();
            v
        };

        let (status, body) = call(state.clone(), &format!("/api/labels/{MUSIC_FROM_MEMORY}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["label"]["name"], "Music From Memory");
        assert_eq!(body["watch"], Value::Null);
        assert_eq!(body["filter"]["exclude_various_artists"], true);
        // Counts are floors from mb_20261024; the live mirror only adds.
        let default = in_filter(&body);
        assert!(default.len() >= 53, "{}", default.len());
        assert_eq!(default, discovery(coda_mb::TypeFilter::default()).await);
        assert_eq!(body["completeness"]["filtered"]["total"], default.len());

        // MFM's own watch keeps compilations: 68 groups in mb_20261024.
        let filters = r#"{"primary":["Album","EP"],"excluded_secondary":["Live","DJ-mix"],"official_only":true,"exclude_various_artists":true}"#;
        let id = state
            .store
            .upsert_watch(
                WatchKind::Label,
                MUSIC_FROM_MEMORY,
                "Music From Memory",
                filters,
            )
            .await
            .unwrap();
        let (_, body) = call(state.clone(), &format!("/api/labels/{MUSIC_FROM_MEMORY}")).await;
        assert_eq!(body["watch"]["id"], id);
        assert_eq!(body["watch"]["discovering"], false);
        let own = in_filter(&body);
        assert!(own.len() >= 68, "{}", own.len());
        assert_eq!(own, discovery(type_filter_from_json(filters)).await,);
    }

    #[tokio::test]
    async fn label_page_marks_owned_wanted_and_credits() {
        let Some(state) = live_state().await else {
            return;
        };
        let (status, body) = call(state.clone(), &format!("/api/labels/{WARP}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["label"]["disambiguation"], "UK independent label");
        assert_eq!(body["library_available"], true);
        assert_eq!(body["truncated"], false);
        let groups = body["release_groups"].as_array().unwrap();
        assert_eq!(
            body["total_release_groups"].as_u64().unwrap() as usize,
            groups.len()
        );
        let mhtrtc = groups.iter().find(|g| g["mbid"] == MHTRTC).unwrap();
        assert_eq!(mhtrtc["owned"], true);
        assert_eq!(mhtrtc["in_filter"], true);
        assert_eq!(mhtrtc["artist"], "Boards of Canada");
        assert_eq!(mhtrtc["artist_mbid"], BOC);
        assert_eq!(mhtrtc["first_year"], 1998);
        let years: Vec<i64> = groups
            .iter()
            .filter_map(|g| g["first_year"].as_i64())
            .collect();
        assert!(years.windows(2).all(|w| w[0] >= w[1]), "newest first");

        // Want a missing in-filter group; the page reports its state.
        let missing = groups
            .iter()
            .find(|g| g["owned"] == false && g["in_filter"] == true && g["wanted"].is_null())
            .unwrap()["mbid"]
            .as_str()
            .unwrap()
            .to_string();
        state
            .store
            .add_wanted(&missing, WantedSource::Manual, None)
            .await
            .unwrap();
        let (_, after) = call(state, &format!("/api/labels/{WARP}")).await;
        let g = after["release_groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["mbid"] == missing.as_str())
            .unwrap();
        assert_eq!(g["wanted"]["state"], "wanted");
        assert_eq!(
            after["completeness"]["filtered"]["wanted"]
                .as_i64()
                .unwrap(),
            body["completeness"]["filtered"]["wanted"].as_i64().unwrap() + 1
        );
    }

    /// The list's per-label counts agree with each label's own page.
    #[tokio::test]
    async fn watched_labels_list_matches_the_pages() {
        let Some(state) = live_state().await else {
            return;
        };
        for (mbid, name) in [(WARP, "Warp"), (MUSIC_FROM_MEMORY, "Music From Memory")] {
            state
                .store
                .upsert_watch(WatchKind::Label, mbid, name, "{}")
                .await
                .unwrap();
        }
        let (status, list) = call(state.clone(), "/api/labels").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["library_available"], true);
        let labels = list["labels"].as_array().unwrap();
        let names: Vec<&str> = labels.iter().map(|l| l["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Music From Memory", "Warp"]);
        for l in labels {
            let (_, page) = call(
                state.clone(),
                &format!("/api/labels/{}", l["mbid"].as_str().unwrap()),
            )
            .await;
            assert_eq!(l["total_release_groups"], page["total_release_groups"]);
            assert_eq!(
                l["filtered"], page["completeness"]["filtered"],
                "{}",
                l["name"]
            );
            assert_eq!(l["watch"]["id"], page["watch"]["id"]);
        }
        let warp = &labels[1];
        assert!(
            warp["filtered"]["owned"].as_i64().unwrap() >= 1,
            "MHTRTC is owned"
        );
    }

    #[tokio::test]
    async fn search_finds_warp_with_its_watch() {
        let Some(state) = live_state().await else {
            return;
        };
        let id = state
            .store
            .upsert_watch(WatchKind::Label, WARP, "Warp", "{}")
            .await
            .unwrap();
        let (status, body) = call(state, "/api/labels/search?q=warp&limit=5").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body[0]["mbid"], WARP);
        assert_eq!(body[0]["area"], "United Kingdom");
        assert_eq!(body[0]["watch_id"], id);
        assert_eq!(body[1]["name"], "Warp");
        assert_eq!(body[1]["watch_id"], Value::Null);
    }

    #[tokio::test]
    async fn unknown_label_is_404() {
        let Some(state) = live_state().await else {
            return;
        };
        let (status, _) = call(state, &format!("/api/labels/{}", Uuid::nil())).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
