//! The library as beets holds it, browsed by artist.

use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use coda_beets::LibrarySort;

use crate::Shared;
use crate::error::ApiResult;

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new().routes(routes!(list_library_artists))
}

/// Query parameters for the library artist list.
#[derive(Deserialize, utoipa::IntoParams)]
struct LibraryArtistsQuery {
    /// Case-insensitive substring of the artist name.
    q: Option<String>,
    #[serde(default)]
    #[param(inline)]
    sort: LibrarySortKey,
    /// Defaults to ascending for `name` and descending for the rest, so a
    /// first click on a column shows the biggest or newest first.
    #[param(inline)]
    order: Option<SortOrder>,
    #[serde(default = "default_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
}

/// The column the library is ordered by. Artists without a value for it
/// (no dated album, say) sort last in either direction.
#[derive(Deserialize, Default, Clone, Copy, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
enum LibrarySortKey {
    #[default]
    Name,
    AlbumCount,
    LatestRelease,
    LastAdded,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
enum SortOrder {
    Asc,
    Desc,
}

impl LibraryArtistsQuery {
    fn sort(&self) -> LibrarySort {
        use coda_beets::LibrarySortKey as K;
        let key = match self.sort {
            LibrarySortKey::Name => K::Name,
            LibrarySortKey::AlbumCount => K::AlbumCount,
            LibrarySortKey::LatestRelease => K::LatestRelease,
            LibrarySortKey::LastAdded => K::LastAdded,
        };
        let descending = match self.order {
            Some(o) => o == SortOrder::Desc,
            None => key != K::Name,
        };
        LibrarySort { key, descending }
    }
}

fn default_limit() -> i64 {
    100
}

/// One artist in the beets library.
#[derive(Serialize, utoipa::ToSchema)]
struct LibraryArtistOut {
    /// beets `mb_albumartistid`; null for albums tagged without one, which
    /// are grouped by name.
    mbid: Option<String>,
    /// beets `albumartist`.
    name: String,
    sort_name: Option<String>,
    album_count: i64,
    /// Newest original release date among the albums held: `YYYY`,
    /// `YYYY-MM` or `YYYY-MM-DD`, as precise as beets has it.
    latest_release: Option<String>,
    /// When beets last imported one of this artist's albums, RFC 3339 UTC.
    last_added: Option<String>,
    /// The first-listed genre most of this artist's albums carry.
    top_genre: Option<String>,
    /// The artist watch, if this artist is monitored.
    watch_id: Option<i64>,
}

/// A page of library artists.
#[derive(Serialize, utoipa::ToSchema)]
struct LibraryArtistsOut {
    /// Artists matching `q`, across all pages.
    total: i64,
    artists: Vec<LibraryArtistOut>,
}

/// Artists in the beets library, sorted by `sort` (sort name by default).
#[utoipa::path(
    get,
    path = "/api/library/artists",
    params(LibraryArtistsQuery),
    responses(
        (status = 200, description = "One page of library artists", body = LibraryArtistsOut),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "library"
)]
async fn list_library_artists(
    State(state): State<Shared>,
    Query(q): Query<LibraryArtistsQuery>,
) -> ApiResult<Json<LibraryArtistsOut>> {
    let limit = q.limit.clamp(1, 500);
    let offset = q.offset.max(0);
    let page = state
        .hydrator
        .library_artists(q.q.as_deref(), q.sort(), limit, offset)
        .await?;

    let ids: Vec<String> = page.artists.iter().filter_map(|a| a.mbid.clone()).collect();
    let watches = state.store.artist_watches_by_mbids(&ids).await?;

    Ok(Json(LibraryArtistsOut {
        total: page.total,
        artists: page
            .artists
            .into_iter()
            .map(|a| LibraryArtistOut {
                watch_id: a.mbid.as_ref().and_then(|m| watches.get(m)).map(|w| w.id),
                mbid: a.mbid,
                name: a.name,
                sort_name: a.sort_name,
                album_count: a.album_count,
                latest_release: a.latest_release,
                last_added: a.last_added,
                top_genre: a.top_genre,
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use coda_core::WatchKind;
    use serde_json::Value;
    use tower::ServiceExt;

    use crate::hydrator::live_state;
    use crate::routes::build_app;

    const BOC: &str = "69158f97-4c07-4c4e-baf8-4e4ab1ed666e";

    #[tokio::test]
    async fn lists_library_artists_with_watch_ids() {
        let Some(state) = live_state().await else {
            return;
        };
        let watch = state
            .store
            .upsert_watch(WatchKind::Artist, BOC, "Boards of Canada", "{}")
            .await
            .unwrap();
        let req = Request::builder()
            .uri("/api/library/artists?q=BOARDS%20OF&limit=10")
            .body(Body::empty())
            .unwrap();
        let resp = build_app(state, false).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        let boc = body["artists"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["mbid"] == BOC)
            .expect("Boards of Canada listed");
        assert_eq!(boc["name"], "Boards of Canada");
        assert_eq!(boc["watch_id"], watch);
        assert!(boc["album_count"].as_i64().unwrap() >= 10);
        assert!(body["total"].as_i64().unwrap() >= 1);
    }

    async fn get_json(path: &str) -> Option<Value> {
        let state = live_state().await?;
        let req = Request::builder().uri(path).body(Body::empty()).unwrap();
        let resp = build_app(state, false).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        Some(serde_json::from_slice(&bytes).unwrap())
    }

    /// A date sort with no `order` runs newest first; `order=asc` flips it.
    #[tokio::test]
    async fn sorts_by_latest_release_newest_first_by_default() {
        let Some(desc) = get_json("/api/library/artists?sort=latest_release&limit=5").await else {
            return;
        };
        let years = |v: &Value| -> Vec<String> {
            v["artists"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a["latest_release"].as_str().unwrap()[..4].to_string())
                .collect()
        };
        let d = years(&desc);
        assert!(d.windows(2).all(|w| w[0] >= w[1]), "{d:?}");
        assert!(d[0].as_str() >= "2026", "{d:?}");

        let asc = get_json("/api/library/artists?sort=latest_release&order=asc&limit=5")
            .await
            .unwrap();
        let a = years(&asc);
        assert!(a.windows(2).all(|w| w[0] <= w[1]), "{a:?}");
        assert!(a[0] < d[0], "{a:?} vs {d:?}");
    }
}
