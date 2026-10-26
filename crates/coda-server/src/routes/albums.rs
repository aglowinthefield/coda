//! The album page: one release group, wanted or not, with its releases, a
//! tracklist, what beets holds and what coda has decided about it.
//!
//! Everything but the wanted row is asked of MusicBrainz and beets at request
//! time: three MB queries (header, releases, tracklist) and one beets query.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::Shared;
use crate::error::{ApiError, ApiResult};
use crate::routes::search::{AttemptOut, HistoryOut, attempts_out, history_out};
use crate::routes::wanted::WantedRowOut;

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new().routes(routes!(album_detail))
}

#[derive(Deserialize, utoipa::IntoParams)]
struct AlbumQuery {
    /// Show this release's tracklist instead of the representative one. Must
    /// belong to the group.
    release: Option<Uuid>,
    /// How many recent search attempts to include, 1 to 50.
    #[serde(default = "default_attempts")]
    attempts: i64,
}

fn default_attempts() -> i64 {
    3
}

/// One release group as the album page shows it.
#[derive(Serialize, utoipa::ToSchema)]
struct AlbumOut {
    rg_mbid: String,
    title: String,
    /// Display string with MusicBrainz join phrases, e.g. "Artist A & Artist B".
    artist_credit: String,
    artists: Vec<CreditedArtistOut>,
    primary_type: Option<String>,
    secondary_types: Vec<String>,
    first_year: Option<i32>,
    /// Every release in the group, earliest first; undated last.
    releases: Vec<AlbumReleaseOut>,
    tracklist: TracklistOut,
    /// True when beets holds any release of the group. Asked now, not cached.
    owned: bool,
    /// False when beets could not be read: `owned` is then false and
    /// `library` empty because nothing is known, not because nothing is held.
    library_available: bool,
    /// The beets albums that matched, by group id or by release id.
    library: Vec<LibraryAlbumOut>,
    /// coda's wanted row; null when the group is not monitored.
    wanted: Option<WantedRowOut>,
    /// The wanted row's state transitions, newest first. Empty when unwanted.
    history: Vec<HistoryOut>,
    /// The newest search attempts with scored candidates, newest first.
    /// Empty when unwanted or never searched.
    attempts: Vec<AttemptOut>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct CreditedArtistOut {
    mbid: String,
    /// The artist's canonical name.
    name: String,
    /// The name as printed on this credit.
    credited_as: String,
    /// Text after this artist in the credit, e.g. " & ".
    join_phrase: String,
}

#[derive(Serialize, utoipa::ToSchema)]
struct AlbumReleaseOut {
    mbid: String,
    title: String,
    status: Option<String>,
    country: Option<String>,
    /// "YYYY", "YYYY-MM" or "YYYY-MM-DD", as precise as MusicBrainz knows.
    date: Option<String>,
    /// Medium formats summarised, e.g. "2×CD" or "CD + DVD".
    format: Option<String>,
    /// One entry per medium, in medium order.
    formats: Vec<String>,
    track_count: Option<i32>,
    labels: Vec<ReleaseLabelOut>,
    /// True when beets has this exact release.
    in_library: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ReleaseLabelOut {
    mbid: Option<String>,
    name: Option<String>,
    catalog_number: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct TracklistOut {
    /// Null only when the group has no releases.
    release_mbid: Option<String>,
    /// "requested" when chosen by `?release=`; otherwise "representative":
    /// the earliest Official release (else the earliest of any status), the
    /// same release the matcher lists first.
    chosen_by: String,
    tracks: Vec<TrackOut>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct TrackOut {
    medium: i32,
    medium_format: String,
    medium_title: String,
    position: i32,
    /// Printed track number, e.g. "A1" on vinyl.
    number: String,
    title: String,
    length_ms: Option<u32>,
    artist_credit: String,
}

#[derive(Serialize, utoipa::ToSchema)]
struct LibraryAlbumOut {
    /// beets' album id.
    beets_id: i64,
    /// The MB release beets tagged it as.
    release_mbid: Option<String>,
    albumartist: String,
    album: String,
    /// Directory of the album's tracks as beets stores it.
    path: Option<String>,
    track_count: i64,
    /// Distinct track formats, e.g. ["FLAC"].
    formats: Vec<String>,
    /// Track bitrate range in bits per second.
    min_bitrate: Option<i64>,
    max_bitrate: Option<i64>,
    max_samplerate: Option<i64>,
    max_bitdepth: Option<i64>,
}

/// One release group with its releases, a tracklist, beets ownership and
/// coda's wanted state.
///
/// Works for any group in the replica, wanted or not; `wanted` is null for
/// one coda does not track. Monitor with `POST /api/wanted`, unmonitor with
/// `PATCH /api/wanted/{id}`.
#[utoipa::path(
    get,
    path = "/api/albums/{rg_mbid}",
    params(
        ("rg_mbid" = Uuid, Path, description = "MusicBrainz release group id"),
        AlbumQuery
    ),
    responses(
        (status = 200, description = "Album page", body = AlbumOut),
        (status = 400, description = "`release` is not in this group"),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "Release group not in the replica"),
        (status = 503, description = "MusicBrainz replica unavailable")
    ),
    security(("cookieAuth" = [])),
    tag = "albums"
)]
async fn album_detail(
    State(state): State<Shared>,
    Path(rg): Path<Uuid>,
    Query(q): Query<AlbumQuery>,
) -> ApiResult<Json<AlbumOut>> {
    // Unlike list views, this page has nothing to show without MB, so an
    // outage is an error rather than a degraded page.
    let album = state.hydrator.album(rg).await.map_err(|e| {
        tracing::warn!(error = %e, "MB replica unavailable for album page");
        ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "MusicBrainz replica unavailable".into(),
        )
    })?;
    let Some(album) = album else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "no such release group in the MusicBrainz replica".into(),
        ));
    };

    let (chosen, chosen_by) = match q.release {
        Some(r) if album.releases.iter().any(|x| x.mbid == r) => (Some(r), "requested"),
        Some(_) => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "that release is not in this release group".into(),
            ));
        }
        None => (
            album.representative_release().map(|r| r.mbid),
            "representative",
        ),
    };

    let rg_str = rg.to_string();
    let release_ids: Vec<String> = album.releases.iter().map(|r| r.mbid.to_string()).collect();
    let tracks_fut = async {
        match chosen {
            Some(r) => state.hydrator.release_tracks(r).await,
            None => Ok(vec![]),
        }
    };
    let (tracks, library, wanted) = tokio::join!(
        tracks_fut,
        state.hydrator.beets_albums(&rg_str, &release_ids),
        state.store.wanted_by_rg_mbid(&rg_str),
    );
    let tracks = tracks.map_err(|e| {
        tracing::warn!(error = %e, "MB replica unavailable for tracklist");
        ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "MusicBrainz replica unavailable".into(),
        )
    })?;
    // A beets outage degrades the page rather than failing it, and says so
    // in `library_available` so "not owned" is not read as a fact.
    let (library, library_available) = match library {
        Ok(l) => (l, true),
        Err(e) => {
            tracing::warn!(error = %e, "beets library unavailable; ownership unknown");
            (vec![], false)
        }
    };
    let wanted = wanted?;

    let (history, attempts) = match &wanted {
        Some(w) => (
            history_out(&state.store, w.id).await?,
            attempts_out(&state.store, w.id, q.attempts).await?,
        ),
        None => (vec![], vec![]),
    };

    let in_library = |mbid: &Uuid| {
        let s = mbid.to_string();
        library
            .iter()
            .any(|b| b.mb_albumid.as_deref() == Some(s.as_str()))
    };
    let releases = album
        .releases
        .iter()
        .map(|r| AlbumReleaseOut {
            mbid: r.mbid.to_string(),
            title: r.title.clone(),
            status: r.status.clone(),
            country: r.country.clone(),
            date: r.date.clone(),
            format: r.format_summary(),
            formats: r.formats.clone(),
            track_count: r.track_count,
            labels: r
                .labels
                .iter()
                .map(|l| ReleaseLabelOut {
                    mbid: l.mbid.map(|m| m.to_string()),
                    name: l.name.clone(),
                    catalog_number: l.catalog_number.clone(),
                })
                .collect(),
            in_library: in_library(&r.mbid),
        })
        .collect();

    Ok(Json(AlbumOut {
        rg_mbid: rg_str,
        title: album.title,
        artist_credit: album.artist_credit,
        artists: album
            .artists
            .into_iter()
            .map(|a| CreditedArtistOut {
                mbid: a.mbid.to_string(),
                name: a.name,
                credited_as: a.credited_as,
                join_phrase: a.join_phrase,
            })
            .collect(),
        primary_type: album.primary_type,
        secondary_types: album.secondary_types,
        first_year: album.first_year,
        releases,
        tracklist: TracklistOut {
            release_mbid: chosen.map(|r| r.to_string()),
            chosen_by: chosen_by.into(),
            tracks: tracks
                .into_iter()
                .map(|t| TrackOut {
                    medium: t.medium,
                    medium_format: t.medium_format,
                    medium_title: t.medium_title,
                    position: t.position,
                    number: t.number,
                    title: t.title,
                    length_ms: t.length_ms,
                    artist_credit: t.artist_credit,
                })
                .collect(),
        },
        owned: !library.is_empty(),
        library_available,
        library: library
            .into_iter()
            .map(|b| LibraryAlbumOut {
                beets_id: b.id,
                release_mbid: b.mb_albumid.filter(|s| !s.is_empty()),
                albumartist: b.albumartist,
                album: b.album,
                path: b.path,
                track_count: b.track_count,
                formats: b.formats,
                min_bitrate: b.min_bitrate,
                max_bitrate: b.max_bitrate,
                max_samplerate: b.max_samplerate,
                max_bitdepth: b.max_bitdepth,
            })
            .collect(),
        wanted: wanted.map(Into::into),
        history,
        attempts,
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use coda_core::{WantedSource, WantedState};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::hydrator::MbHydrator;
    use crate::routes::build_app;
    use crate::test_state;

    /// Boards of Canada - Music Has the Right to Children. beets holds it as
    /// album 3124, the US Matador CD.
    const MHTRTC: &str = "17d74d52-c92b-3b8d-9f87-218ab2d1c4a0";
    const WARPCD55: &str = "c77121b6-4552-3127-9f19-685a7f8f090f";
    const MATADOR_CD: &str = "6360f948-17d1-4135-a580-34dc200930d8";
    /// Boards of Canada - Catalog 3: in the replica, not in beets.
    const CATALOG_3: &str = "72541e70-52ce-41a6-aa79-8bd84526ce5c";

    pub(super) async fn call(
        state: crate::Shared,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let req = Request::builder().method(method).uri(uri);
        let req = match body {
            Some(b) => req
                .header("content-type", "application/json")
                .body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let resp = build_app(state, false).oneshot(req).await.unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    /// A test state wired to the live replica and beets library, found the
    /// same way the crate live tests find them. Fails when either is
    /// unreachable; None only under CODA_SKIP_LIVE=1.
    pub(super) async fn live_state() -> Option<crate::Shared> {
        dotenvy::dotenv().ok();
        let url = std::env::var("CODA_MB_URL").unwrap_or_else(|_| {
            let pass = std::env::var("CODA_DBPASS").unwrap_or_default();
            format!("postgres://coda:{pass}@localhost:5433/coda_mb")
        });
        let beets = std::env::var("CODA_BEETS_DB").unwrap_or_else(|_| {
            format!(
                "{}/.config/beets/library.db",
                std::env::var("HOME").unwrap_or_default()
            )
        });
        let skip = std::env::var("CODA_SKIP_LIVE").is_ok_and(|v| v == "1");
        let mb = match coda_mb::MbReplica::connect(&url).await {
            Ok(mb) => mb,
            Err(e) if skip => {
                eprintln!("skipping (CODA_SKIP_LIVE): replica unreachable: {e}");
                return None;
            }
            Err(e) => panic!("MusicBrainz replica unreachable: {e}"),
        };
        let beets = match coda_beets::BeetsLibrary::open(std::path::Path::new(&beets)).await {
            Ok(b) => b,
            Err(e) if skip => {
                eprintln!("skipping (CODA_SKIP_LIVE): beets unreachable: {e}");
                return None;
            }
            Err(e) => panic!("cannot open beets library at {beets}: {e}"),
        };
        let mut inner = Arc::into_inner(test_state().await).unwrap();
        inner.hydrator = MbHydrator::new(mb, beets);
        Some(Arc::new(inner))
    }

    #[tokio::test]
    async fn replica_down_is_503() {
        let (status, body) = call(
            test_state().await,
            "GET",
            &format!("/api/albums/{MHTRTC}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["error"], "MusicBrainz replica unavailable");
    }

    #[tokio::test]
    async fn malformed_mbid_is_400() {
        let (status, _) = call(test_state().await, "GET", "/api/albums/not-a-uuid", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn owned_unwanted_album() {
        let Some(state) = live_state().await else {
            return;
        };
        let (status, a) = call(state, "GET", &format!("/api/albums/{MHTRTC}"), None).await;
        assert_eq!(status, StatusCode::OK, "{a}");

        assert_eq!(a["title"], "Music Has the Right to Children");
        assert_eq!(a["artist_credit"], "Boards of Canada");
        assert_eq!(
            a["artists"],
            json!([{"mbid": "69158f97-4c07-4c4e-baf8-4e4ab1ed666e", "name": "Boards of Canada",
                    "credited_as": "Boards of Canada", "join_phrase": ""}])
        );
        assert_eq!(a["primary_type"], "Album");
        assert_eq!(a["secondary_types"], json!([]));
        assert_eq!(a["first_year"], 1998);

        let first = &a["releases"][0];
        assert_eq!(first["mbid"], WARPCD55);
        assert_eq!(first["date"], "1998-04-20");
        assert_eq!(first["country"], "GB");
        assert_eq!(first["format"], "CD");
        assert_eq!(first["track_count"], 17);
        assert_eq!(first["labels"][0]["name"], "Warp");
        assert_eq!(first["labels"][0]["catalog_number"], "WARPCD55");
        assert_eq!(first["in_library"], false);
        let matador = a["releases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["mbid"] == MATADOR_CD)
            .unwrap();
        assert_eq!(matador["in_library"], true);

        assert_eq!(a["tracklist"]["release_mbid"], WARPCD55);
        assert_eq!(a["tracklist"]["chosen_by"], "representative");
        assert_eq!(a["tracklist"]["tracks"][0]["title"], "Wildlife Analysis");
        assert_eq!(a["tracklist"]["tracks"][0]["length_ms"], 77_426);
        assert_eq!(a["tracklist"]["tracks"][0]["medium"], 1);
        assert_eq!(a["tracklist"]["tracks"][0]["position"], 1);

        assert_eq!(a["owned"], true);
        assert_eq!(a["library_available"], true);
        let lib = &a["library"][0];
        assert_eq!(lib["beets_id"], 3124);
        assert_eq!(lib["release_mbid"], MATADOR_CD);
        assert_eq!(
            lib["path"],
            "Boards of Canada/[1998] Music Has the Right to Children"
        );
        assert_eq!(lib["track_count"], 18);
        assert_eq!(lib["formats"], json!(["FLAC"]));

        assert_eq!(a["wanted"], Value::Null);
        assert_eq!(a["history"], json!([]));
        assert_eq!(a["attempts"], json!([]));
    }

    #[tokio::test]
    async fn wanted_album_with_requested_release() {
        let Some(state) = live_state().await else {
            return;
        };
        let store = &state.store;
        store
            .add_wanted(MHTRTC, WantedSource::Manual, None)
            .await
            .unwrap();
        let id = store.wanted_by_rg_mbid(MHTRTC).await.unwrap().unwrap().id;
        store
            .set_wanted_state(id, WantedState::Paused, "unmonitored", "user")
            .await
            .unwrap();
        let attempt = store.add_attempt(id, "2026-01-01T00:00:00Z").await.unwrap();

        let (status, a) = call(
            state,
            "GET",
            &format!("/api/albums/{MHTRTC}?release={MATADOR_CD}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{a}");
        assert_eq!(a["tracklist"]["release_mbid"], MATADOR_CD);
        assert_eq!(a["tracklist"]["chosen_by"], "requested");
        assert_eq!(a["tracklist"]["tracks"][17]["title"], "Happy Cycling");
        assert_eq!(a["tracklist"]["tracks"][17]["length_ms"], 474_520);

        assert_eq!(a["wanted"]["id"], id);
        assert_eq!(a["wanted"]["state"], "paused");
        assert_eq!(a["wanted"]["source"], "manual");
        assert_eq!(a["wanted"]["source_watch_id"], Value::Null);
        assert_eq!(a["wanted"]["search_attempts"], 0);
        assert_eq!(a["history"][0]["to_state"], "paused");
        assert_eq!(a["history"][0]["actor"], "user");
        assert_eq!(a["attempts"][0]["id"], attempt);
        assert_eq!(a["attempts"][0]["candidates"], json!([]));
    }

    #[tokio::test]
    async fn unknown_group_404_and_foreign_release_400() {
        let Some(state) = live_state().await else {
            return;
        };
        let (status, body) = call(
            state.clone(),
            "GET",
            "/api/albums/00000000-0000-0000-0000-000000000000",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            body["error"],
            "no such release group in the MusicBrainz replica"
        );

        // A Catalog 3 page asked for a MHTRTC release.
        let (status, body) = call(
            state,
            "GET",
            &format!("/api/albums/{CATALOG_3}?release={WARPCD55}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "that release is not in this release group");
    }

    /// POST /api/wanted is the UI's "monitor" button: repeating it returns
    /// the same row and leaves a paused row paused.
    #[tokio::test]
    async fn monitor_is_idempotent_and_returns_the_row_id() {
        let Some(state) = live_state().await else {
            return;
        };
        let add = || {
            call(
                state.clone(),
                "POST",
                "/api/wanted",
                Some(json!({"rg_mbid": CATALOG_3})),
            )
        };
        let (status, first) = add().await;
        assert_eq!(status, StatusCode::CREATED, "{first}");
        assert_eq!(first["added"], true);
        assert_eq!(first["reason"], "queued");
        assert_eq!(first["title"], "Catalog 3");
        let id = first["id"].as_i64().unwrap();

        let (status, again) = add().await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(again["id"], id);
        assert_eq!(again["added"], false);
        assert_eq!(again["reason"], "already tracked");

        let (status, row) = call(
            state.clone(),
            "PATCH",
            &format!("/api/wanted/{id}"),
            Some(json!({"state": "paused"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{row}");
        assert_eq!(row["state"], "paused");
        let (_, again) = add().await;
        assert_eq!(again["id"], id);
        let (_, page) = call(state, "GET", &format!("/api/albums/{CATALOG_3}"), None).await;
        assert_eq!(page["wanted"]["state"], "paused");
        assert_eq!(page["owned"], false);
    }

    /// Owned and untracked: nothing to point at, so no id. Owned and tracked
    /// (e.g. queued before beets imported it): the existing row's id.
    #[tokio::test]
    async fn monitor_owned_album() {
        let Some(state) = live_state().await else {
            return;
        };
        let body = Some(json!({"rg_mbid": MHTRTC}));
        let (status, out) = call(state.clone(), "POST", "/api/wanted", body.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(out["reason"], "already owned");
        assert_eq!(out["id"], Value::Null);
        assert!(
            state
                .store
                .wanted_by_rg_mbid(MHTRTC)
                .await
                .unwrap()
                .is_none()
        );

        state
            .store
            .add_wanted(MHTRTC, WantedSource::Watch, None)
            .await
            .unwrap();
        let id = state
            .store
            .wanted_by_rg_mbid(MHTRTC)
            .await
            .unwrap()
            .unwrap()
            .id;
        let (status, out) = call(state, "POST", "/api/wanted", body).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(out["reason"], "already tracked");
        assert_eq!(out["id"], id);
    }

    /// Structures (Abercrombie, Gomez, Jackson): beets album 7265 is tagged
    /// with a release of this group under an older group id, so only the
    /// release-id fallback sees it as owned.
    const STRUCTURES: &str = "517a2d09-c200-3729-9ab0-aff57a1f04fe";

    /// Monitoring a group owned only by release id is refused like any owned
    /// group: the album page shows it owned, so it must not be queued.
    #[tokio::test]
    async fn monitor_owned_by_release_id_only() {
        let Some(state) = live_state().await else {
            return;
        };
        let (_, page) = call(
            state.clone(),
            "GET",
            &format!("/api/albums/{STRUCTURES}"),
            None,
        )
        .await;
        assert_eq!(page["owned"], true, "{page}");
        assert_eq!(page["library"][0]["beets_id"], 7265);

        let (status, out) = call(
            state.clone(),
            "POST",
            "/api/wanted",
            Some(json!({"rg_mbid": STRUCTURES})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(out["reason"], "already owned");
        assert_eq!(out["added"], false);
        assert!(
            state
                .store
                .wanted_by_rg_mbid(STRUCTURES)
                .await
                .unwrap()
                .is_none()
        );
    }

    /// With beets unreachable ownership is unknown, so nothing is queued.
    #[tokio::test]
    async fn monitor_with_beets_down_is_503() {
        let Some(state) = live_state().await else {
            return;
        };
        let mut inner = Arc::into_inner(state).unwrap();
        inner.hydrator = inner.hydrator.with_beets_down().await;
        let state = Arc::new(inner);
        let (status, out) = call(
            state.clone(),
            "POST",
            "/api/wanted",
            Some(json!({"rg_mbid": CATALOG_3})),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{out}");
        assert_eq!(
            out["error"],
            "cannot check whether beets already holds this album; try again when the library is reachable"
        );
        assert!(
            state
                .store
                .wanted_by_rg_mbid(CATALOG_3)
                .await
                .unwrap()
                .is_none()
        );

        // The page still renders from MB, flagged.
        let (status, page) = call(state, "GET", &format!("/api/albums/{MHTRTC}"), None).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["title"], "Music Has the Right to Children");
        assert_eq!(page["library_available"], false);
        assert_eq!(page["owned"], false);
        assert_eq!(page["library"], json!([]));
    }
}
