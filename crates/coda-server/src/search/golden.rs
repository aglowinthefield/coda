//! M3 acceptance (issue #17): precision@1 on the golden 50.
//!
//! `capture_golden_live` (ignored; run by hand) drives the real [`Searcher`]
//! for each album in `coda-slskd/tests/fixtures/live/golden50.tsv` against
//! live slskd, through the real governor, with a recording proxy between
//! the two.  Every exchange that carries data (search starts, responses,
//! folder listings) is written to `<rg_mbid>.json` with the MB subject, so
//! `golden_live_precision_at_1` can replay the whole pipeline offline.
//!
//! The golden albums are owned, which is the point: beets is the ground
//! truth.  The live catalog therefore answers "not owned", or the pipeline
//! would stop at the ownership check before searching.
//!
//! ```sh
//! CODA_GOLDEN_DB=/tmp/golden.db cargo test -p coda-server --release \
//!   capture_golden_live -- --ignored --nocapture
//! ```

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use coda_core::WantedSource;
use coda_mb::MbReplica;
use coda_slskd::SlskdSearchResponse;
use coda_slskd::grouper::group_candidates;
use serde_json::Value;

use super::tests::{MockSlskd, StubCatalog, serve};
use super::*;

/// The precision@1 measured on the live capture of 2026-10-26 (47/50: two
/// albums had no results, one top-1 was wrong and below the floor; see
/// docs/acceptance/m3.md); a drop below it fails the replay.
const MEASURED_HITS: usize = 47;

fn live_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../coda-slskd/tests/fixtures/live")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Exchange {
    method: String,
    path: String,
    request: Value,
    status: u16,
    response: Value,
}

#[derive(Debug, Serialize, Deserialize)]
struct LiveFixture {
    rg_mbid: String,
    artist: String,
    album: String,
    stratum: String,
    subject: Option<MatchSubject>,
    /// Every request the pipeline sent, as "METHOD path", in order.
    wire: Vec<String>,
    /// Requests whose bodies matter for replay: search starts, responses,
    /// folder listings.  State polls are only in `wire`.
    exchanges: Vec<Exchange>,
}

/// `judgements.json`: the folders judged to be the right release group,
/// per rg_mbid, as `[username, folder]` pairs.
#[derive(Debug, Default, Deserialize)]
struct Judgement {
    #[serde(default)]
    correct: Vec<(String, String)>,
}

struct Album {
    rg_mbid: String,
    artist: String,
    album: String,
    stratum: String,
}

fn golden_list() -> Vec<Album> {
    let text = std::fs::read_to_string(live_dir().join("golden50.tsv")).unwrap();
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            Album {
                rg_mbid: f[0].into(),
                artist: f[1].into(),
                album: f[2].into(),
                stratum: f[3].into(),
            }
        })
        .collect()
}

// ------------------------------------------------------------ live capture

/// A pass-through to slskd that logs every request and keeps the bodies of
/// the ones replay needs.  Search starts past `budget` get a 503 without
/// reaching slskd, so a bug cannot spend more than the agreed searches.
struct Recorder {
    upstream: String,
    client: reqwest::Client,
    wire: Mutex<Vec<String>>,
    exchanges: Mutex<Vec<Exchange>>,
    searches: AtomicUsize,
    budget: usize,
}

async fn record(
    State(r): State<Arc<Recorder>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().to_string();
    r.wire.lock().unwrap().push(format!("{method} {path}"));
    if method == Method::POST
        && path == "/api/v0/searches"
        && r.searches.fetch_add(1, Ordering::SeqCst) >= r.budget
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "golden search budget spent",
        )
            .into_response();
    }
    let target = format!(
        "{}{}",
        r.upstream,
        uri.path_and_query().map_or(path.as_str(), |p| p.as_str())
    );
    let mut req = r.client.request(method.clone(), target).body(body.to_vec());
    for name in ["x-api-key", "content-type"] {
        if let Some(v) = headers.get(name) {
            req = req.header(name, v.clone());
        }
    }
    let resp = match req.send().await {
        Ok(resp) => resp,
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };
    let status = resp.status();
    let bytes = resp.bytes().await.unwrap_or_default();
    if method == Method::POST || path.ends_with("/responses") {
        r.exchanges.lock().unwrap().push(Exchange {
            method: method.to_string(),
            path,
            request: serde_json::from_slice(&body).unwrap_or(Value::Null),
            status: status.as_u16(),
            response: serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into())),
        });
    }
    (
        StatusCode::from_u16(status.as_u16()).unwrap(),
        [("content-type", "application/json")],
        bytes,
    )
        .into_response()
}

#[derive(Clone)]
struct LiveCatalog {
    mb: MbReplica,
}

impl Catalog for LiveCatalog {
    /// Always "not owned": every golden album is owned, see the module doc.
    async fn owned(&self, _: Uuid) -> anyhow::Result<Option<OwnedBy>> {
        Ok(None)
    }
    async fn match_subject(&self, rg: Uuid) -> anyhow::Result<Option<MatchSubject>> {
        Ok(self.mb.match_subject(rg).await?)
    }
}

fn env(key: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| panic!("{key} must be set (see .env)"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "live: searches Soulseek through slskd at the governor's pace (~40 min)"]
async fn capture_golden_live() {
    dotenvy::dotenv().ok();
    let dir = live_dir();
    let budget: usize = std::env::var("CODA_GOLDEN_BUDGET").map_or(150, |b| b.parse().unwrap());
    let db = std::env::var("CODA_GOLDEN_DB").map_or_else(
        |_| std::env::temp_dir().join(format!("coda-golden-{}.db", Uuid::new_v4())),
        PathBuf::from,
    );
    let mb = MbReplica::connect_within(&env("CODA_MB_URL"), Duration::from_secs(5))
        .await
        .unwrap();
    let store = Store::open(&db).await.unwrap();

    // Resumable: albums with a fixture are done, and their searches count
    // against the budget.
    let albums = golden_list();
    let spent: usize = albums
        .iter()
        .filter_map(|a| std::fs::read(dir.join(format!("{}.json", a.rg_mbid))).ok())
        .map(|b| {
            let f: LiveFixture = serde_json::from_slice(&b).unwrap();
            f.wire
                .iter()
                .filter(|w| *w == "POST /api/v0/searches")
                .count()
        })
        .sum();
    let recorder = Arc::new(Recorder {
        upstream: env("CODA_SLSKD_URL").trim_end_matches('/').to_string(),
        client: reqwest::Client::new(),
        wire: Mutex::default(),
        exchanges: Mutex::default(),
        searches: AtomicUsize::new(spent),
        budget,
    });
    let app = axum::Router::new()
        .fallback(record)
        .with_state(recorder.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let searcher = Searcher {
        governor: SearchGovernor::new(store.clone()),
        events: coda_core::job::JobQueue::new(store.clone()).event_sender(),
        store: store.clone(),
        slskd: SlskdClient::new(proxy, env("CODA_SLSKD_API_KEY")),
        catalog: LiveCatalog { mb: mb.clone() },
        grabber: None,
    };
    eprintln!("golden capture: db {} spent {spent}/{budget}", db.display());

    for (i, a) in albums.iter().enumerate() {
        let out = dir.join(format!("{}.json", a.rg_mbid));
        if out.exists() {
            continue;
        }
        let started = std::time::Instant::now();
        let rg: Uuid = a.rg_mbid.parse().unwrap();
        let subject = mb.match_subject(rg).await.unwrap();
        store
            .add_wanted(&a.rg_mbid, WantedSource::Manual, None)
            .await
            .unwrap();
        let id = store
            .wanted_by_rg_mbid(&a.rg_mbid)
            .await
            .unwrap()
            .unwrap()
            .id;
        searcher
            .run(i as i64 + 1, id, Priority::Background)
            .await
            .unwrap();

        let fixture = LiveFixture {
            rg_mbid: a.rg_mbid.clone(),
            artist: a.artist.clone(),
            album: a.album.clone(),
            stratum: a.stratum.clone(),
            subject,
            wire: std::mem::take(&mut *recorder.wire.lock().unwrap()),
            exchanges: std::mem::take(&mut *recorder.exchanges.lock().unwrap()),
        };
        std::fs::write(&out, serde_json::to_vec(&fixture).unwrap()).unwrap();
        let attempt = &store.latest_attempts(id, 1).await.unwrap()[0];
        eprintln!(
            "[{:>2}/{}] {} - {}: {} ({} queries, {} searches spent, {:.0?})",
            i + 1,
            albums.len(),
            a.artist,
            a.album,
            attempt.reason.as_deref().unwrap_or("?"),
            attempt.queries.len(),
            recorder.searches.load(Ordering::SeqCst),
            started.elapsed(),
        );
    }
}

// ------------------------------------------------------------ offline replay

fn load_fixtures() -> Vec<LiveFixture> {
    golden_list()
        .iter()
        .filter_map(|a| std::fs::read(live_dir().join(format!("{}.json", a.rg_mbid))).ok())
        .map(|b| serde_json::from_slice(&b).unwrap())
        .collect()
}

/// The scripted slskd for one fixture: search text → responses, folder →
/// listing.  A listing that failed live is absent, which the mock answers
/// with 404, so the candidate falls back to its search files as it did.
fn mock_for(f: &LiveFixture) -> MockSlskd {
    let mut texts: HashMap<String, String> = HashMap::new();
    let mut responses = HashMap::new();
    let mut listings = HashMap::new();
    for x in &f.exchanges {
        if x.method == "POST" && x.path == "/api/v0/searches" {
            texts.insert(
                x.request["id"].as_str().unwrap().into(),
                x.request["searchText"].as_str().unwrap().into(),
            );
        } else if let Some(id) = x
            .path
            .strip_prefix("/api/v0/searches/")
            .and_then(|p| p.strip_suffix("/responses"))
        {
            let r: Vec<SlskdSearchResponse> = serde_json::from_value(x.response.clone()).unwrap();
            responses.insert(texts[id].clone(), r);
        } else if x.path.ends_with("/directory") && x.status == 200 {
            listings.insert(
                x.request["directory"].as_str().unwrap().to_string(),
                x.response.clone(),
            );
        }
    }
    MockSlskd {
        responses,
        listings,
        ..Default::default()
    }
}

/// Every golden album replayed through the real pipeline: the top-ranked
/// stored candidate must be one judged correct for at least
/// [`MEASURED_HITS`] albums, and every grouped folder must be stored.
#[tokio::test]
async fn golden_live_precision_at_1() {
    let fixtures = load_fixtures();
    assert_eq!(
        fixtures.len(),
        50,
        "golden fixtures missing; run the capture"
    );
    let judgements: HashMap<String, Judgement> =
        serde_json::from_slice(&std::fs::read(live_dir().join("judgements.json")).unwrap())
            .unwrap();

    let mut hits = 0;
    let mut report = Vec::new();
    for f in &fixtures {
        let mock = mock_for(f);
        // The folders the pipeline must store: those of the last query that
        // returned any, since escalation stops there.
        let grouped: Vec<(String, String)> = mock
            .responses
            .values()
            .map(|r| group_candidates(r))
            .filter(|g| !g.is_empty())
            .flat_map(|g| g.into_iter().map(|c| (c.username, c.folder)))
            .collect();
        let catalog = StubCatalog {
            owned: false,
            subject: f.subject.clone(),
            pause_in: None,
            owned_delay: std::time::Duration::ZERO,
        };
        let (s, id) = replay_searcher(mock, catalog, &f.rg_mbid).await;
        s.run(1, id, Priority::Background).await.unwrap();
        let attempt = &s.store.latest_attempts(id, 1).await.unwrap()[0];
        let stored = s
            .store
            .candidates_for_attempts(&[attempt.id])
            .await
            .unwrap();
        let mut stored_keys: Vec<_> = stored
            .iter()
            .map(|c| {
                (
                    c.candidate.username.clone(),
                    c.candidate.remote_folder.clone(),
                )
            })
            .collect();
        let mut want = grouped.clone();
        stored_keys.sort();
        want.sort();
        assert_eq!(
            stored_keys, want,
            "{} - {}: stored candidates differ from grouped folders",
            f.artist, f.album
        );

        let correct = judgements
            .get(&f.rg_mbid)
            .map(|j| j.correct.clone())
            .unwrap_or_default();
        let top = stored.first().map(|c| {
            (
                c.candidate.username.clone(),
                c.candidate.remote_folder.clone(),
            )
        });
        let hit = top.as_ref().is_some_and(|t| correct.contains(t));
        hits += usize::from(hit);
        report.push(format!(
            "{} {} - {}: {} -> {:?}",
            if hit { "HIT " } else { "miss" },
            f.artist,
            f.album,
            attempt.outcome.as_deref().unwrap_or("?"),
            top
        ));
    }
    println!("{}", report.join("\n"));
    println!(
        "golden precision@1: {hits}/{} (floor {MEASURED_HITS})",
        fixtures.len()
    );
    assert!(
        hits >= MEASURED_HITS,
        "precision@1 fell to {hits}/50, below the measured {MEASURED_HITS}/50"
    );
}

/// A searcher on a fresh store whose governor never makes replay wait.
async fn replay_searcher(
    mock: MockSlskd,
    catalog: StubCatalog,
    rg: &str,
) -> (Searcher<StubCatalog>, i64) {
    let dir = std::env::temp_dir().join(format!("coda-golden-replay-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(dir.join("coda.db")).await.unwrap();
    store
        .set_setting(coda_core::governor::SEARCH_BURST_KEY, "100")
        .await
        .unwrap();
    // The ranking puts auto_grab ahead of below_floor, so precision@1 depends
    // on the floor. 47/50 was measured at the scorer's 0.80; the production
    // default (unreachable, manual grabs only) would rank on score alone.
    store
        .set_setting(coda_core::AUTO_GRAB_FLOOR_KEY, "0.8")
        .await
        .unwrap();
    store
        .add_wanted(rg, WantedSource::Manual, None)
        .await
        .unwrap();
    let id = store.wanted_by_rg_mbid(rg).await.unwrap().unwrap().id;
    let (url, _) = serve(mock).await;
    let searcher = Searcher {
        governor: SearchGovernor::new(store.clone()),
        events: coda_core::job::JobQueue::new(store.clone()).event_sender(),
        store,
        slskd: SlskdClient::new(url, "replay"),
        catalog,
        grabber: None,
    };
    (searcher, id)
}
