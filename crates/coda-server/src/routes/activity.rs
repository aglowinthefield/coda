//! The Activity page: downloads in motion, downloads waiting on a person,
//! and recently finished ones.

use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::grabs::{GrabOut, grab_out};
use crate::Shared;
use crate::error::ApiResult;

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new().routes(routes!(get_activity))
}

/// One grab with the album it is for and where it comes from.
#[derive(Serialize, utoipa::ToSchema)]
struct ActivityItemOut {
    wanted_id: i64,
    rg_mbid: String,
    /// From MusicBrainz; null when the replica no longer has the group.
    artist: Option<String>,
    title: Option<String>,
    /// The Soulseek user the folder comes from.
    peer: String,
    /// Raw, backslash-separated, as the peer shares it.
    remote_folder: String,
    file_count: i64,
    /// A newer grab for the same album replaced this one.
    superseded: bool,
    grab: GrabOut,
}

/// Grabs grouped by what they need.
#[derive(Serialize, utoipa::ToSchema)]
struct ActivityOut {
    /// Acquisition is paused: nothing is enqueued or handed off.
    paused: bool,
    /// Why some automatic downloads are waiting for disk space; null when all
    /// of them fit.
    waiting_for_space: Option<String>,
    /// pending, enqueued or downloading, newest first.
    downloading: Vec<ActivityItemOut>,
    /// Downloaded but not taken by an importer. Newest first.
    attention: Vec<ActivityItemOut>,
    /// Handed off, cancelled, stalled or failed, most recently finished
    /// first.
    recent: Vec<ActivityItemOut>,
}

#[derive(Deserialize, utoipa::IntoParams)]
struct ActivityQuery {
    /// How many finished grabs to include (default 25, at most 200).
    #[serde(default = "default_recent")]
    recent: i64,
}

fn default_recent() -> i64 {
    25
}

/// What coda is downloading, what is waiting on you, and what finished.
///
/// One coda.db query for the grabs, one MusicBrainz query for the titles.
#[utoipa::path(
    get,
    path = "/api/activity",
    params(ActivityQuery),
    responses(
        (status = 200, description = "Grabs by section", body = ActivityOut),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "grabs"
)]
async fn get_activity(
    State(state): State<Shared>,
    Query(q): Query<ActivityQuery>,
) -> ApiResult<Json<ActivityOut>> {
    let grabs = state.store.activity_grabs(q.recent.clamp(0, 200)).await?;
    let ids: Vec<Uuid> = grabs
        .iter()
        .filter_map(|g| Uuid::parse_str(&g.rg_mbid).ok())
        .collect();
    let meta = state.hydrator.hydrate_page(&ids).await;

    let mut out = ActivityOut {
        paused: state.store.is_acquisition_paused().await?,
        waiting_for_space: waiting_for_space(&state).await?,
        downloading: Vec::new(),
        attention: Vec::new(),
        recent: Vec::new(),
    };
    for g in grabs {
        let section = match g.grab.state.as_str() {
            "pending" | "enqueued" | "downloading" => &mut out.downloading,
            "downloaded" => &mut out.attention,
            _ => &mut out.recent,
        };
        let m = Uuid::parse_str(&g.rg_mbid)
            .ok()
            .and_then(|u| meta.get(&u))
            .and_then(|h| h.meta.as_ref());
        section.push(ActivityItemOut {
            wanted_id: g.grab.wanted_id,
            artist: m.map(|m| m.artist.clone()),
            title: m.map(|m| m.title.clone()),
            rg_mbid: g.rg_mbid,
            peer: g.peer,
            remote_folder: g.remote_folder,
            file_count: g.file_count,
            superseded: g.superseded,
            grab: grab_out(&state.store, g.grab).await?,
        });
    }
    // The query orders by id; finished grabs read better by when they ended.
    out.recent.sort_by(|a, b| {
        let at = |i: &ActivityItemOut| {
            i.grab
                .finished_at
                .clone()
                .unwrap_or_else(|| i.grab.last_progress_at.clone())
        };
        at(b).cmp(&at(a))
    });
    Ok(Json(out))
}

/// Asked about the largest album auto-grab is ready to take: if that one fits,
/// so does each of the others.
async fn waiting_for_space(state: &Shared) -> ApiResult<Option<String>> {
    let checked = |g: &&crate::grab::Grabber<_>| g.download_dir.is_some();
    let Some(grabber) = state.grabber.as_ref().filter(checked) else {
        return Ok(None);
    };
    let floor = state.store.auto_grab_floor().await?;
    let ready = state.store.wanted_awaiting_auto_grab(floor).await?;
    match ready.iter().map(|&(_, bytes)| bytes).max() {
        Some(bytes) => Ok(grabber.space_shortage(bytes).await?),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use coda_core::{AttemptResult, NewCandidate, WantedSource};
    use serde_json::Value;
    use tower::ServiceExt;

    /// A wanted item with one candidate per user, in the given order.
    async fn wanted(store: &coda_core::Store, rg: &str, users: &[&str]) -> (i64, Vec<i64>) {
        store
            .add_wanted(rg, WantedSource::Manual, None)
            .await
            .unwrap();
        let id = store.wanted_by_rg_mbid(rg).await.unwrap().unwrap().id;
        let attempt = store.add_attempt(id, &store.now_iso()).await.unwrap();
        let cands: Vec<NewCandidate> = users
            .iter()
            .map(|u| NewCandidate {
                username: (*u).into(),
                remote_folder: format!("@@{u}\\Music\\Album"),
                files: r#"[{"filename":"01.flac","size":5,"code":1}]"#.into(),
                score: 0.8,
                score_breakdown: "{}".into(),
                reasons: "[]".into(),
                matched_release_mbid: None,
                verdict: "below_floor".into(),
            })
            .collect();
        let result = AttemptResult {
            outcome: "candidates".into(),
            reason: None,
            queries: vec![],
            slskd_search_ids: vec![],
            response_count: 0,
            file_count: 0,
        };
        store
            .finish_attempt(attempt, &store.now_iso(), &result, &cands)
            .await
            .unwrap();
        let (rows, _) = store.untried_candidates(id).await.unwrap();
        let ids = users
            .iter()
            .map(|u| rows.iter().find(|r| r.candidate.username == *u).unwrap().id)
            .collect();
        (id, ids)
    }

    #[tokio::test]
    async fn grabs_land_in_the_section_that_says_what_they_need() {
        let state = crate::test_state().await;
        let s = &state.store;
        let (wa, ca) = wanted(s, "0d1b9a5e-0000-4000-8000-00000000000a", &["alice", "bob"]).await;
        let (wb, cb) = wanted(s, "0d1b9a5e-0000-4000-8000-00000000000b", &["carol"]).await;
        let (wc, cc) = wanted(s, "0d1b9a5e-0000-4000-8000-00000000000c", &["dave", "erin"]).await;
        // A: alice stalled, then bob's copy downloaded with no importer.
        let a1 = s.insert_grab(wa, ca[0], "a1", "coda/a1").await.unwrap();
        s.set_grab_state_if(a1, "enqueued", "stalled", Some("no bytes for 30 min"))
            .await
            .unwrap();
        let a2 = s.insert_grab(wa, ca[1], "a2", "coda/a2").await.unwrap();
        s.set_grab_state_if(a2, "enqueued", "downloaded", None)
            .await
            .unwrap();
        // B: carol's queue never moved, nothing replaced it.
        let b1 = s.insert_grab(wb, cb[0], "b1", "coda/b1").await.unwrap();
        s.set_grab_state_if(b1, "enqueued", "stalled", Some("stuck at place 40"))
            .await
            .unwrap();
        // C: dave failed, erin's copy is still coming in.
        let c1 = s.insert_grab(wc, cc[0], "c1", "coda/c1").await.unwrap();
        s.set_grab_state_if(c1, "enqueued", "failed", Some("peer refused"))
            .await
            .unwrap();
        let c2 = s.insert_grab(wc, cc[1], "c2", "coda/c2").await.unwrap();
        s.set_grab_state_if(c2, "enqueued", "downloading", None)
            .await
            .unwrap();

        let app = crate::routes::build_app(state.clone(), false);
        let call = |method: &str, uri: String| {
            let app = app.clone();
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap();
            async move {
                let res = app.oneshot(req).await.unwrap();
                let status = res.status();
                let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
                    .await
                    .unwrap();
                (
                    status,
                    serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
                )
            }
        };
        let (status, body) = call("GET", "/api/activity".into()).await;
        assert_eq!(status, StatusCode::OK);
        let ids = |body: &Value, section: &str| -> Vec<i64> {
            body[section]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["grab"]["id"].as_i64().unwrap())
                .collect()
        };
        assert_eq!(ids(&body, "downloading"), vec![c2]);
        assert_eq!(ids(&body, "attention"), vec![a2], "only what is on disk");
        let mut recent = ids(&body, "recent");
        recent.sort();
        assert_eq!(
            recent,
            vec![b1, c1],
            "failures are history; a1 is gone because a2 downloaded A"
        );
        assert!(!ids(&body, "recent").contains(&a1));
        assert_eq!(body["paused"], false);

        let stalled = body["recent"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["grab"]["id"] == b1)
            .unwrap();
        assert_eq!(stalled["peer"], "carol");
        assert_eq!(stalled["remote_folder"], "@@carol\\Music\\Album");
        assert_eq!(stalled["grab"]["state"], "stalled");
        assert_eq!(stalled["grab"]["reason"], "stuck at place 40");
        assert_eq!(stalled["wanted_id"], wb);
        let replaced = body["recent"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["grab"]["id"] == c1)
            .unwrap();
        assert_eq!(replaced["superseded"], true);

        // Dismiss hides the stall; a download waiting for import refuses.
        let (status, _) = call("POST", format!("/api/grabs/{b1}/dismiss")).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = call("POST", format!("/api/grabs/{a2}/dismiss")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (_, body) = call("GET", "/api/activity".into()).await;
        assert_eq!(ids(&body, "attention"), vec![a2]);
        assert!(!ids(&body, "recent").contains(&b1));
    }

    /// The shortage is computed on each read, in the response of a refused
    /// manual grab and on Activity, and Settings can tell an unchecked disk.
    #[tokio::test]
    async fn disk_shortage_and_unchecked_disk_are_reported() {
        let mut state = crate::test_state().await;
        let store = state.store.clone();
        let (_, cands) = wanted(&store, "0d1b9a5e-0000-4000-8000-00000000000a", &["alice"]).await;
        sqlx::query("UPDATE wanted SET state = 'candidates'")
            .execute(store.pool())
            .await
            .unwrap();
        store
            .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.5")
            .await
            .unwrap();
        // Nothing listens there: a grab that got past the check would fail.
        let slskd = coda_slskd::SlskdClient::new("http://127.0.0.1:1", "test-key");
        let dir = Some(std::env::temp_dir());
        let grabber = crate::grab::Grabber {
            store: store.clone(),
            gate: coda_slskd::WriteGate::new(store.pool().clone(), slskd.clone()),
            slskd,
            catalog: state.hydrator.clone(),
            jobs: None,
            events: state.event_tx.clone(),
            in_flight: Default::default(),
            download_dir: dir.clone(),
            starting: Default::default(),
        };
        let call = async |state: &crate::Shared, method: &str, uri: &str| {
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap();
            let app = crate::routes::build_app(state.clone(), false);
            let res = app.oneshot(req).await.unwrap();
            let status = res.status();
            let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await;
            let body: Value = serde_json::from_slice(&bytes.unwrap()).unwrap();
            (status, body)
        };
        let acquisition = "/api/acquisition";
        let (_, body) = call(&state, "GET", acquisition).await;
        assert_eq!(body["disk_space_checked"], false);
        {
            let s = std::sync::Arc::get_mut(&mut state).unwrap();
            s.grabber = Some(grabber);
            s.download_dir = dir;
        }
        let (_, body) = call(&state, "GET", acquisition).await;
        assert_eq!(body["disk_space_checked"], true);

        let floor = coda_core::disk_space::DISK_FLOOR_KEY;
        store
            .set_setting(floor, &(1u64 << 62).to_string())
            .await
            .unwrap();
        let (_, body) = call(&state, "GET", "/api/activity").await;
        let short = body["waiting_for_space"].as_str().unwrap();
        assert!(short.starts_with("not enough disk space for "), "{short}");
        let uri = format!("/api/candidates/{}/grab", cands[0]);
        let (status, body) = call(&state, "POST", &uri).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let error = body["error"].as_str().unwrap();
        assert!(error.starts_with("not enough disk space for "), "{error}");

        store.set_setting(floor, "0").await.unwrap();
        let (_, body) = call(&state, "GET", "/api/activity").await;
        assert_eq!(body["waiting_for_space"], Value::Null);
    }
}
