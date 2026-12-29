//! The post-download hand-off: who takes a finished album folder (ADR 0007).
//!
//! coda's job ends when it hands a folder to the configured importer; the
//! importer (betanin, wrtag, a command) owns tagging and the library.  coda
//! never writes the library itself.
//!
//! Everything around the call is importer-neutral and lives in `monitor.rs`:
//! the handoff row is inserted first (its UNIQUE local_dir is the lock), the
//! folder is `localDirectoryName` verbatim, a multi-disc batch waits until
//! every transfer is terminal, and rows without an answer are retried.
//! An importer only answers "did you take this folder?".

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, bail};
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use tokio::io::AsyncReadExt;

/// What an importer is told about one finished album.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ImportRequest {
    /// The folder as the importer sees it: slskd's `localDirectoryName`
    /// with the configured path mapping applied, otherwise byte for byte.
    pub path: String,
    /// The folder as slskd reported it, before mapping.
    pub slskd_path: String,
    pub wanted_id: i64,
    pub rg_mbid: String,
    /// The release the scorer matched, when it matched one.
    pub release_mbid: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub batch_id: String,
    /// keep | remove: a person's answer to a same-named album the library
    /// already holds, in place of skipping this one (ADR 0012).  Only the
    /// command and webhook importers pass it on.
    pub duplicate_action: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ImportOutcome {
    /// The importer took the folder.
    Accepted {
        detail: String,
        external_id: Option<String>,
    },
    /// The importer refused it; retrying the same call will not help.
    Failed { reason: String },
    /// Could not reach the importer, or it failed transiently: the row stays
    /// unanswered and the reconciler tries again.
    Retry { reason: String },
}

pub(crate) type ImportFuture<'a> = Pin<Box<dyn Future<Output = ImportOutcome> + Send + 'a>>;

/// What the settings page's Test button found.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Check {
    /// The importer answered and accepted the credentials.
    Ok(String),
    /// Unreachable, or it refused the credentials.
    Failed(String),
    /// No way to check without handing it an album.
    Unchecked(String),
}

pub(crate) type CheckFuture<'a> = Pin<Box<dyn Future<Output = Check> + Send + 'a>>;

/// One call: hand off a completed album folder.
pub(crate) trait Importer: Send + Sync {
    /// Stored on the handoff row, e.g. "betanin".
    fn name(&self) -> &'static str;
    fn import<'a>(&'a self, req: &'a ImportRequest) -> ImportFuture<'a>;
    /// Reach the importer without giving it anything to import.
    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async { Check::Unchecked("this importer cannot be checked".into()) })
    }
}

/// A read-only GET that proves the importer is up and takes the key.
async fn http_check(sent: reqwest::Result<reqwest::Response>, what: &str, url: &str) -> Check {
    match sent {
        Err(e) => Check::Failed(format!("could not reach {what} at {url}: {e}")),
        Ok(r) if r.status().is_success() => {
            Check::Ok(format!("{what} answered and accepted the API key"))
        }
        // betanin answers a bad X-API-Key with 422, not 401.
        Ok(r) if matches!(r.status().as_u16(), 401 | 403 | 422) => Check::Failed(format!(
            "{what} refused the API key (HTTP {})",
            r.status().as_u16()
        )),
        Ok(r) => Check::Failed(format!("{what} answered HTTP {}", r.status().as_u16())),
    }
}

// ------------------------------------------------------------------ config

/// `CODA_IMPORTER_PATH_MAP=from:to`: slskd's download dir, and the same
/// directory as the importer sees it.  Only a whole-component prefix maps.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PathMap {
    pub from: String,
    pub to: String,
}

impl PathMap {
    pub(crate) fn parse(s: &str) -> anyhow::Result<Self> {
        let Some((from, to)) = s.split_once(':') else {
            bail!("CODA_IMPORTER_PATH_MAP must be from:to, got {s:?}");
        };
        if !from.starts_with('/') || !to.starts_with('/') {
            bail!("CODA_IMPORTER_PATH_MAP paths must be absolute, got {s:?}");
        }
        Ok(Self {
            from: from.trim_end_matches('/').to_string(),
            to: to.trim_end_matches('/').to_string(),
        })
    }

    /// Swap the prefix, leaving the rest of the string's bytes untouched.
    pub(crate) fn apply(&self, path: &str) -> Option<String> {
        let rest = path.strip_prefix(&self.from)?;
        (rest.is_empty() || rest.starts_with('/')).then(|| format!("{}{rest}", self.to))
    }
}

/// Map `path`, or pass it through when no mapping is configured.  A path
/// outside a configured mapping is an error rather than a guess.
pub(crate) fn map_path(map: Option<&PathMap>, path: &str) -> Result<String, String> {
    match map {
        None => Ok(path.to_string()),
        Some(m) => m
            .apply(path)
            .ok_or_else(|| format!("{path:?} is not under CODA_IMPORTER_PATH_MAP {:?}", m.from)),
    }
}

/// The importer settings, from `CODA_IMPORTER*`.
#[derive(Clone, Default)]
pub(crate) struct ImporterConfig {
    /// none | betanin | wrtag | command | webhook
    pub kind: String,
    pub url: Option<String>,
    pub api_key: Option<SecretString>,
    pub command: Option<PathBuf>,
    /// wrtag operation: copy | move | reflink.
    pub operation: Option<String>,
    pub timeout: Option<Duration>,
}

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Build the configured importer.  `Ok(None)` for `none`: hand-off is off,
/// and finished grabs wait as `downloaded` until one is configured.
pub(crate) fn build(cfg: &ImporterConfig) -> anyhow::Result<Option<Box<dyn Importer>>> {
    let need_url = || {
        cfg.url
            .clone()
            .map(|u| u.trim_end_matches('/').to_string())
            .with_context(|| format!("CODA_IMPORTER={} needs CODA_IMPORTER_URL", cfg.kind))
    };
    let http = || {
        reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .build()
            .context("importer HTTP client")
    };
    Ok(match cfg.kind.as_str() {
        "" | "none" => None,
        "betanin" => Some(Box::new(Betanin {
            http: http()?,
            url: need_url()?,
            api_key: cfg
                .api_key
                .clone()
                .context("CODA_IMPORTER=betanin needs CODA_IMPORTER_API_KEY")?,
        })),
        "wrtag" => {
            let operation = cfg.operation.clone().unwrap_or_else(|| "copy".into());
            if !matches!(operation.as_str(), "copy" | "move" | "reflink") {
                bail!("CODA_IMPORTER_OPERATION must be copy, move or reflink, got {operation:?}");
            }
            Some(Box::new(Wrtag {
                http: http()?,
                url: need_url()?,
                api_key: cfg
                    .api_key
                    .clone()
                    .context("CODA_IMPORTER=wrtag needs CODA_IMPORTER_API_KEY")?,
                operation,
            }))
        }
        "command" => Some(Box::new(Command {
            program: cfg
                .command
                .clone()
                .context("CODA_IMPORTER=command needs CODA_IMPORTER_COMMAND")?,
            timeout: cfg.timeout.unwrap_or(DEFAULT_TIMEOUT),
        })),
        "webhook" => Some(Box::new(Webhook {
            http: http()?,
            url: need_url()?,
            api_key: cfg.api_key.clone(),
        })),
        other => {
            bail!("CODA_IMPORTER must be none, betanin, wrtag, command or webhook, got {other:?}")
        }
    })
}

// ------------------------------------------------------------------ http

/// 2xx took it; 5xx and transport errors are worth another try; any other
/// status is the importer saying no.
async fn http_outcome(
    sent: reqwest::Result<reqwest::Response>,
    what: &str,
    external_id: impl FnOnce(&str) -> Option<String>,
) -> ImportOutcome {
    let resp = match sent {
        Ok(r) => r,
        Err(e) => {
            return ImportOutcome::Retry {
                reason: format!("{what}: {e}"),
            };
        }
    };
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let detail = format!("HTTP {}: {}", status.as_u16(), body.trim());
    if status.is_success() {
        ImportOutcome::Accepted {
            external_id: external_id(&body),
            detail,
        }
    } else if status.is_server_error() {
        ImportOutcome::Retry {
            reason: format!("{what} {detail}"),
        }
    } else {
        ImportOutcome::Failed {
            reason: format!("{what} {detail}"),
        }
    }
}

/// Split `/a/b/Album` into (`/a/b`, `Album`) on the last `/`.
fn split_parent(path: &str) -> Option<(&str, &str)> {
    let path = path.trim_end_matches('/');
    let i = path.rfind('/')?;
    let (parent, name) = (&path[..i], &path[i + 1..]);
    (!name.is_empty()).then_some((if parent.is_empty() { "/" } else { parent }, name))
}

/// soulport's contract, unchanged: `POST {url}/api/torrents/` with
/// `X-API-Key` and form `path=<parent dir>`, `name=<album dir>`; betanin
/// imports `path/name`.
struct Betanin {
    http: reqwest::Client,
    url: String,
    api_key: SecretString,
}

impl Importer for Betanin {
    fn name(&self) -> &'static str {
        "betanin"
    }

    fn import<'a>(&'a self, req: &'a ImportRequest) -> ImportFuture<'a> {
        Box::pin(async move {
            let Some((parent, name)) = split_parent(&req.path) else {
                return ImportOutcome::Failed {
                    reason: format!("{:?} has no parent directory", req.path),
                };
            };
            let sent = self
                .http
                .post(format!("{}/api/torrents/", self.url))
                .header("X-API-Key", self.api_key.expose_secret())
                .form(&[("path", parent), ("name", name)])
                .send()
                .await;
            http_outcome(sent, "betanin", |body| {
                serde_json::from_str::<serde_json::Value>(body)
                    .ok()
                    .and_then(|v| v.get("id").map(|id| id.to_string()))
            })
            .await
        })
    }

    /// The first page of betanin's import list: needs the key, changes nothing.
    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async move {
            let sent = self
                .http
                .get(format!("{}/api/torrents/", self.url))
                .query(&[("page", "1"), ("per_page", "1")])
                .header("X-API-Key", self.api_key.expose_secret())
                .send()
                .await;
            http_check(sent, "betanin", &self.url).await
        })
    }
}

/// wrtagweb's external API: `POST {url}/op/{copy|move|reflink}` with form
/// `path=<absolute dir>` and, when known, `mbid=<release id>`; HTTP basic
/// auth with the API key as password and no user.  coda never sends
/// `confirm`: a weak match waits in wrtag's UI for a person.
struct Wrtag {
    http: reqwest::Client,
    url: String,
    api_key: SecretString,
    operation: String,
}

impl Importer for Wrtag {
    fn name(&self) -> &'static str {
        "wrtag"
    }

    fn import<'a>(&'a self, req: &'a ImportRequest) -> ImportFuture<'a> {
        Box::pin(async move {
            let mut form = vec![("path", req.path.as_str())];
            if let Some(mbid) = &req.release_mbid {
                form.push(("mbid", mbid.as_str()));
            }
            let sent = self
                .http
                .post(format!("{}/op/{}", self.url, self.operation))
                .basic_auth("", Some(self.api_key.expose_secret()))
                .form(&form)
                .send()
                .await;
            http_outcome(sent, "wrtag", |_| None).await
        })
    }

    /// wrtagweb's index sits behind the same basic auth as its API.
    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async move {
            let sent = self
                .http
                .get(format!("{}/", self.url))
                .basic_auth("", Some(self.api_key.expose_secret()))
                .send()
                .await;
            http_check(sent, "wrtag", &self.url).await
        })
    }
}

/// A generic JSON POST of the whole request, for anything with an HTTP hook.
struct Webhook {
    http: reqwest::Client,
    url: String,
    api_key: Option<SecretString>,
}

impl Importer for Webhook {
    fn name(&self) -> &'static str {
        "webhook"
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async {
            Check::Unchecked("a webhook cannot be tested without sending it an album".into())
        })
    }

    fn import<'a>(&'a self, req: &'a ImportRequest) -> ImportFuture<'a> {
        Box::pin(async move {
            let mut call = self.http.post(&self.url).json(req);
            if let Some(key) = &self.api_key {
                call = call.header("X-API-Key", key.expose_secret());
            }
            http_outcome(call.send().await, "webhook", |body| {
                serde_json::from_str::<serde_json::Value>(body)
                    .ok()
                    .and_then(|v| v.get("id").map(|id| id.to_string()))
            })
            .await
        })
    }
}

/// The command's exit code for "not now": sysexits' EX_TEMPFAIL.
const EXIT_TRY_LATER: i32 = 75;

/// Run an executable with the folder as its one argument and the context as
/// `CODA_*` variables: `wrtag move`, a beets import script, anything.  Exit
/// 0 is accepted.  `EXIT_TRY_LATER` is retried: nothing judged the album.
/// Anything else, or the timeout, is a failure with stderr as the reason, and
/// not retried: a script that failed once will likely fail the same way, and
/// it may have half-run.  That includes a spawn error, which tokio can also
/// return after the program has started.
struct Command {
    program: PathBuf,
    timeout: Duration,
}

const OUTPUT_TAIL: usize = 2000;

fn tail(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let s = s.trim();
    let start = s.len().saturating_sub(OUTPUT_TAIL);
    let start = (start..=s.len())
        .find(|&i| s.is_char_boundary(i))
        .unwrap_or(s.len());
    // A cut inside a colour code would leave its end behind as text ("34m/slsk").
    let start = s[..start]
        .rfind('\x1b')
        .and_then(|esc| {
            let end = s[esc..].find(|c: char| c.is_ascii_alphabetic())?;
            Some(start.max(esc + end + 1))
        })
        .unwrap_or(start);
    s[start..].to_string()
}

impl Importer for Command {
    fn name(&self) -> &'static str {
        "command"
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async move {
            use std::os::unix::fs::PermissionsExt;
            // Async, so health's time limit still works on a stalled filesystem.
            match tokio::fs::metadata(&self.program).await {
                Ok(m) if m.is_file() && m.permissions().mode() & 0o111 != 0 => Check::Ok(format!(
                    "{} exists and is executable",
                    self.program.display()
                )),
                Ok(_) => Check::Failed(format!(
                    "{} is not an executable file",
                    self.program.display()
                )),
                Err(e) => Check::Failed(format!("{}: {e}", self.program.display())),
            }
        })
    }

    fn import<'a>(&'a self, req: &'a ImportRequest) -> ImportFuture<'a> {
        Box::pin(async move {
            let mut cmd = tokio::process::Command::new(&self.program);
            cmd.arg(&req.path)
                .env("CODA_PATH", &req.path)
                .env("CODA_SLSKD_PATH", &req.slskd_path)
                .env("CODA_WANTED_ID", req.wanted_id.to_string())
                .env("CODA_RG_MBID", &req.rg_mbid)
                .env(
                    "CODA_RELEASE_MBID",
                    req.release_mbid.as_deref().unwrap_or(""),
                )
                .env("CODA_ARTIST", req.artist.as_deref().unwrap_or(""))
                .env("CODA_ALBUM", req.album.as_deref().unwrap_or(""))
                .env("CODA_BATCH_ID", &req.batch_id)
                .env(
                    "CODA_DUPLICATE_ACTION",
                    req.duplicate_action.as_deref().unwrap_or(""),
                )
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    return ImportOutcome::Failed {
                        reason: format!("could not run {}: {e}", self.program.display()),
                    };
                }
            };
            let mut stdout = child.stdout.take().expect("piped");
            let mut stderr = child.stderr.take().expect("piped");
            let run = async {
                let (mut out, mut err) = (Vec::new(), Vec::new());
                let (_, _, status) = tokio::join!(
                    stdout.read_to_end(&mut out),
                    stderr.read_to_end(&mut err),
                    child.wait()
                );
                (status, out, err)
            };
            match tokio::time::timeout(self.timeout, run).await {
                Err(_) => ImportOutcome::Failed {
                    reason: format!(
                        "{} did not finish within {}s; killed",
                        self.program.display(),
                        self.timeout.as_secs()
                    ),
                },
                Ok((Err(e), _, _)) => ImportOutcome::Failed {
                    reason: format!("waiting for {}: {e}", self.program.display()),
                },
                Ok((Ok(status), out, _)) if status.success() => ImportOutcome::Accepted {
                    detail: tail(&out),
                    external_id: None,
                },
                Ok((Ok(status), _, err)) if status.code() == Some(EXIT_TRY_LATER) => {
                    ImportOutcome::Retry {
                        reason: format!("{status}: {}", tail(&err)),
                    }
                }
                Ok((Ok(status), _, err)) => ImportOutcome::Failed {
                    reason: format!("{status}: {}", tail(&err)),
                },
            }
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::extract::{Form, Path, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};

    use super::*;

    #[test]
    fn tail_never_starts_inside_a_colour_code() {
        let code = "\x1b[34m";
        // Move the cut across every byte of the code, and just past it.
        for kept in 0..=code.len() {
            let text = "x".repeat(OUTPUT_TAIL - kept);
            let expected = if kept == code.len() {
                format!("{code}{text}")
            } else {
                text.clone()
            };
            assert_eq!(tail(format!("before{code}{text}").as_bytes()), expected);
        }
    }

    pub(crate) fn request(path: &str) -> ImportRequest {
        ImportRequest {
            path: path.into(),
            slskd_path: path.into(),
            wanted_id: 7,
            rg_mbid: "0d1b9a5e-0000-4000-8000-000000000001".into(),
            release_mbid: Some("11111111-0000-4000-8000-000000000001".into()),
            artist: Some("Pepo Galán".into()),
            album: Some("Álbum".into()),
            batch_id: "b-1".into(),
            duplicate_action: Some("remove".into()),
        }
    }

    /// One request the mock saw: path, form fields, auth header.
    type Call = (String, Vec<(String, String)>, Option<String>);

    #[derive(Default)]
    struct Seen {
        calls: Mutex<Vec<Call>>,
        status: Mutex<u16>,
    }

    async fn record(
        State(s): State<Arc<Seen>>,
        path: Option<Path<String>>,
        headers: HeaderMap,
        Form(form): Form<Vec<(String, String)>>,
    ) -> StatusCode {
        let auth = headers
            .get("x-api-key")
            .or(headers.get("authorization"))
            .map(|v| v.to_str().unwrap().to_string());
        s.calls
            .lock()
            .unwrap()
            .push((path.map(|p| p.0).unwrap_or_default(), form, auth));
        StatusCode::from_u16(*s.status.lock().unwrap()).unwrap()
    }

    async fn mock(status: u16) -> (String, Arc<Seen>) {
        let seen = Arc::new(Seen::default());
        *seen.status.lock().unwrap() = status;
        let app = Router::new()
            .route("/api/torrents/", post(record).get(record))
            .route("/op/{op}", post(record))
            .route("/", get(record))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, seen)
    }

    fn cfg(kind: &str, url: &str) -> ImporterConfig {
        ImporterConfig {
            kind: kind.into(),
            url: Some(url.into()),
            api_key: Some(SecretString::from("k3y")),
            ..Default::default()
        }
    }

    #[test]
    fn path_map_swaps_whole_components_only() {
        let m = PathMap::parse("/downloads:/slsk-downloads/").unwrap();
        assert_eq!(
            m.apply("/downloads/coda/7-ab/Pepo Galán").as_deref(),
            Some("/slsk-downloads/coda/7-ab/Pepo Galán")
        );
        assert_eq!(m.apply("/downloadsX/a"), None);
        assert!(map_path(Some(&m), "/elsewhere").is_err());
        assert_eq!(map_path(None, "/x/y").unwrap(), "/x/y");
        assert!(PathMap::parse("relative:/x").is_err());
        assert!(PathMap::parse("/nocolon").is_err());
    }

    #[test]
    fn none_means_hand_off_off_and_bad_config_is_an_error() {
        assert!(build(&ImporterConfig::default()).unwrap().is_none());
        assert!(
            build(&ImporterConfig {
                kind: "none".into(),
                ..Default::default()
            })
            .unwrap()
            .is_none()
        );
        assert!(build(&cfg("betanin", "http://x")).unwrap().is_some());
        assert!(
            build(&ImporterConfig {
                kind: "betanin".into(),
                ..Default::default()
            })
            .is_err()
        );
        assert!(build(&cfg("lidarr", "http://x")).is_err());
        let mut w = cfg("wrtag", "http://x");
        w.operation = Some("delete".into());
        assert!(build(&w).is_err());
    }

    #[tokio::test]
    async fn betanin_posts_soulports_form() {
        let (url, seen) = mock(201).await;
        let imp = build(&cfg("betanin", &url)).unwrap().unwrap();
        let out = imp
            .import(&request("/slsk-downloads/coda/7-ab/Pepo Galán"))
            .await;
        assert!(matches!(out, ImportOutcome::Accepted { .. }), "{out:?}");
        let calls = seen.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].1,
            vec![
                ("path".to_string(), "/slsk-downloads/coda/7-ab".to_string()),
                ("name".to_string(), "Pepo Galán".to_string()),
            ]
        );
        assert_eq!(calls[0].2.as_deref(), Some("k3y"));
    }

    #[tokio::test]
    async fn check_reads_without_importing_and_names_a_refused_key() {
        let (url, seen) = mock(200).await;
        let b = build(&cfg("betanin", &url)).unwrap().unwrap();
        assert!(matches!(b.check().await, Check::Ok(_)));
        let calls = seen.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].2.as_deref(), Some("k3y"));
        // A GET with query parameters only: no path was offered for import.
        assert!(
            calls[0]
                .1
                .iter()
                .all(|(k, _)| k == "page" || k == "per_page")
        );

        // betanin answers a wrong X-API-Key with 422.
        *seen.status.lock().unwrap() = 422;
        let Check::Failed(m) = b.check().await else {
            panic!()
        };
        assert!(m.contains("refused the API key"), "{m}");

        let w = build(&cfg("wrtag", &url)).unwrap().unwrap();
        *seen.status.lock().unwrap() = 200;
        assert!(matches!(w.check().await, Check::Ok(_)));

        let gone = build(&cfg("betanin", "http://127.0.0.1:9"))
            .unwrap()
            .unwrap();
        let Check::Failed(m) = gone.check().await else {
            panic!()
        };
        assert!(m.contains("could not reach"), "{m}");

        let hook = build(&cfg("webhook", &url)).unwrap().unwrap();
        assert!(matches!(hook.check().await, Check::Unchecked(_)));
    }

    #[tokio::test]
    async fn http_status_classes_map_to_outcomes() {
        for (status, want) in [(500, "retry"), (400, "failed"), (200, "accepted")] {
            let (url, _) = mock(status).await;
            let imp = build(&cfg("betanin", &url)).unwrap().unwrap();
            let got = match imp.import(&request("/d/a/b")).await {
                ImportOutcome::Accepted { .. } => "accepted",
                ImportOutcome::Failed { .. } => "failed",
                ImportOutcome::Retry { .. } => "retry",
            };
            assert_eq!(got, want, "HTTP {status}");
        }
        // Nothing listening: retry, not failure.
        let imp = build(&cfg("betanin", "http://127.0.0.1:9"))
            .unwrap()
            .unwrap();
        assert!(matches!(
            imp.import(&request("/d/a/b")).await,
            ImportOutcome::Retry { .. }
        ));
    }

    #[tokio::test]
    async fn wrtag_posts_op_with_path_mbid_and_basic_auth() {
        let (url, seen) = mock(200).await;
        let mut c = cfg("wrtag", &url);
        c.operation = Some("move".into());
        let imp = build(&c).unwrap().unwrap();
        let out = imp.import(&request("/music/in/Álbum")).await;
        assert!(matches!(out, ImportOutcome::Accepted { .. }), "{out:?}");
        let calls = seen.calls.lock().unwrap();
        assert_eq!(calls[0].0, "move");
        assert_eq!(
            calls[0].1,
            vec![
                ("path".to_string(), "/music/in/Álbum".to_string()),
                (
                    "mbid".to_string(),
                    "11111111-0000-4000-8000-000000000001".to_string()
                ),
            ]
        );
        // base64(":k3y")
        assert_eq!(calls[0].2.as_deref(), Some("Basic OmszeQ=="));
    }

    #[tokio::test]
    async fn webhook_posts_the_request_as_json() {
        let got = Arc::new(Mutex::new(None::<serde_json::Value>));
        let g = got.clone();
        let app = Router::new().route(
            "/hook",
            post(move |axum::Json(v): axum::Json<serde_json::Value>| {
                let g = g.clone();
                async move {
                    *g.lock().unwrap() = Some(v);
                    axum::Json(serde_json::json!({"id": 42}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let imp = build(&ImporterConfig {
            kind: "webhook".into(),
            url: Some(url),
            ..Default::default()
        })
        .unwrap()
        .unwrap();
        let out = imp.import(&request("/d/x/Álbum")).await;
        assert_eq!(
            out,
            ImportOutcome::Accepted {
                detail: r#"HTTP 200: {"id":42}"#.into(),
                external_id: Some("42".into())
            }
        );
        let v = got.lock().unwrap().clone().unwrap();
        assert_eq!(v["path"], "/d/x/Álbum");
        assert_eq!(v["wanted_id"], 7);
        assert_eq!(v["release_mbid"], "11111111-0000-4000-8000-000000000001");
    }

    fn script(body: &str) -> (tempdir::Dir, PathBuf) {
        let dir = tempdir::Dir::new();
        let path = dir.0.join("import.sh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, path)
    }

    /// A temp dir removed on drop, without a dev-dependency.
    mod tempdir {
        pub(crate) struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub(crate) fn new() -> Self {
                let p = std::env::temp_dir().join(format!("coda-imp-{}", uuid::Uuid::new_v4()));
                std::fs::create_dir_all(&p).unwrap();
                Self(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn command(program: PathBuf, timeout: Duration) -> Box<dyn Importer> {
        build(&ImporterConfig {
            kind: "command".into(),
            command: Some(program),
            timeout: Some(timeout),
            ..Default::default()
        })
        .unwrap()
        .unwrap()
    }

    #[tokio::test]
    async fn command_gets_path_argument_and_context_env() {
        let (dir, path) = script(
            r#"printf '%s|%s|%s|%s|%s' "$1" "$CODA_WANTED_ID" "$CODA_RELEASE_MBID" "$CODA_ARTIST" "$CODA_DUPLICATE_ACTION" > "$(dirname "$0")/out""#,
        );
        let imp = command(path, Duration::from_secs(10));
        let out = imp.import(&request("/d/x/Pepo Galán")).await;
        assert!(matches!(out, ImportOutcome::Accepted { .. }), "{out:?}");
        assert_eq!(
            std::fs::read_to_string(dir.0.join("out")).unwrap(),
            "/d/x/Pepo Galán|7|11111111-0000-4000-8000-000000000001|Pepo Galán|remove"
        );
    }

    #[tokio::test]
    async fn command_nonzero_exit_fails_with_stderr() {
        let (_dir, path) = script("echo 'no match found' >&2; exit 3");
        let out = command(path, Duration::from_secs(10))
            .import(&request("/d/x/y"))
            .await;
        match out {
            ImportOutcome::Failed { reason } => {
                assert!(reason.contains("no match found"), "{reason}");
                assert!(reason.contains('3'), "{reason}");
            }
            other => panic!("{other:?}"),
        }
    }

    /// The shipped script against a stand-in `docker`: an outage is retried,
    /// and only an answer from beets is final.  `RUN` runs the script's inner
    /// shell here, with a stand-in `beet`.
    #[tokio::test]
    async fn beets_script_retries_outages_and_keeps_refusals() {
        const RUN: &str = r#"shift 2; exec "$@""#;
        let real = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/beets-import.sh");
        for (docker, beet, want) in [
            ("echo 'no space left on device'; exit 128", "", "retry"),
            ("echo 'container is not running' >&2; exit 1", "", "retry"),
            (
                RUN,
                "echo 'MusicBrainz not reachable in release lookup'; exit 1",
                "retry",
            ),
            // A container without beets: PATH there has only the shell's tools.
            (
                r#"shift 2; mkdir -p "$(dirname "$0")/bin"; for t in mktemp rm; do ln -sf "$(command -v $t)" "$(dirname "$0")/bin/$t"; done; sh=$(command -v "$1"); shift; PATH="$(dirname "$0")/bin" exec "$sh" "$@""#,
                "echo unused",
                "retry",
            ),
            (RUN, "echo Skipping.; exit 1", "failed"),
            (RUN, "echo imported", "accepted"),
        ] {
            let (dir, path) = script(&format!(
                r#"PATH="$(dirname "$0"):$PATH" exec sh '{real}' "$@""#
            ));
            for (name, body) in [("docker", docker), ("beet", beet)] {
                let p = dir.0.join(name);
                std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let out = command(path, Duration::from_secs(10))
                .import(&request("/d/x/y"))
                .await;
            let got = match &out {
                ImportOutcome::Accepted { .. } => "accepted",
                ImportOutcome::Failed { .. } => "failed",
                ImportOutcome::Retry { .. } => "retry",
            };
            assert_eq!(got, want, "docker {docker:?}, beet {beet:?}: {out:?}");
        }
    }

    #[tokio::test]
    async fn command_timeout_is_a_failure() {
        let (_dir, path) = script("sleep 5");
        let out = command(path, Duration::from_millis(200))
            .import(&request("/d/x/y"))
            .await;
        assert!(
            matches!(&out, ImportOutcome::Failed { reason } if reason.contains("did not finish")),
            "{out:?}"
        );
    }
}
