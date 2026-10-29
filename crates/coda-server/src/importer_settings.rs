//! Which importer is live, and where each of its settings came from
//! (ADR 0008).
//!
//! `.env` supplies the defaults; a value saved from the settings page
//! overrides one field.  The merged result is built into an importer and
//! swapped into [`ImporterSlot`], which the monitor reads on every pass, so
//! a save takes effect without a restart.
//!
//! Two rules from ADR 0008 live here.  The API key is write-only: it is
//! stored in `coda.db` but only ever reported as set or not set.  And the
//! `command` importer cannot be chosen from the page: coda often runs with
//! `--no-auth`, and a page that sets a program to run would hand anyone on
//! the network a shell.

use std::sync::{Arc, RwLock};

use anyhow::bail;
use secrecy::SecretString;

use crate::importer::{self, Importer, ImporterConfig, PathMap};

/// The `setting` table keys.  An absent row means "use .env".
pub(crate) const KIND_KEY: &str = "importer.kind";
pub(crate) const URL_KEY: &str = "importer.url";
pub(crate) const API_KEY_KEY: &str = "importer.api_key";
pub(crate) const PATH_MAP_KEY: &str = "importer.path_map";
pub(crate) const OPERATION_KEY: &str = "importer.operation";

/// The kinds the page may choose.  `command` is `.env` only.
pub(crate) const PAGE_KINDS: [&str; 4] = ["none", "betanin", "wrtag", "webhook"];

/// The importer settings from `CODA_IMPORTER*`, as coda started with them.
#[derive(Clone, Default)]
pub(crate) struct EnvImporter {
    pub cfg: ImporterConfig,
    pub path_map: Option<String>,
}

/// Values saved from the settings page.  `None` is "use .env"; `Some("")`
/// is a saved blank, e.g. no path map even though `.env` has one.
#[derive(Clone, Default)]
pub(crate) struct Saved {
    pub kind: Option<String>,
    pub url: Option<String>,
    pub api_key: Option<SecretString>,
    pub path_map: Option<String>,
    pub operation: Option<String>,
}

impl Saved {
    pub(crate) async fn load(store: &coda_core::Store) -> anyhow::Result<Self> {
        Ok(Self {
            kind: store.get_setting(KIND_KEY).await?,
            url: store.get_setting(URL_KEY).await?,
            api_key: store
                .get_setting(API_KEY_KEY)
                .await?
                .map(SecretString::from),
            path_map: store.get_setting(PATH_MAP_KEY).await?,
            operation: store.get_setting(OPERATION_KEY).await?,
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.kind.is_none()
            && self.url.is_none()
            && self.api_key.is_none()
            && self.path_map.is_none()
            && self.operation.is_none()
    }
}

/// Where a merged value came from.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    /// Saved from the settings page.
    Saved,
    /// From `.env` (or coda's command line).
    Env,
    /// Set nowhere.
    Unset,
}

fn pick(saved: &Option<String>, env: &Option<String>) -> (Option<String>, Source) {
    match (saved, env) {
        (Some(s), _) => ((!s.is_empty()).then(|| s.clone()), Source::Saved),
        (None, Some(e)) => (Some(e.clone()), Source::Env),
        (None, None) => (None, Source::Unset),
    }
}

/// `.env` and the saved values, merged field by field.
pub(crate) struct Merged {
    pub cfg: ImporterConfig,
    pub path_map: Option<String>,
    pub kind_source: Source,
    pub url_source: Source,
    pub api_key_source: Source,
    pub path_map_source: Source,
    pub operation_source: Source,
}

/// `CODA_IMPORTER`, unless it is clap's default `none`: that is no choice.
pub(crate) fn env_kind(env: &EnvImporter) -> Option<String> {
    let k = env.cfg.kind.as_str();
    (!k.is_empty() && k != "none").then(|| k.to_string())
}

pub(crate) fn merge(env: &EnvImporter, saved: &Saved) -> Merged {
    let env_kind = env_kind(env);
    let (kind, kind_source) = pick(&saved.kind, &env_kind);
    let (url, url_source) = pick(&saved.url, &env.cfg.url);
    let (path_map, path_map_source) = pick(&saved.path_map, &env.path_map);
    let (operation, operation_source) = pick(&saved.operation, &env.cfg.operation);
    let (api_key, api_key_source) = match (&saved.api_key, &env.cfg.api_key) {
        (Some(k), _) => (Some(k.clone()), Source::Saved),
        (None, Some(k)) => (Some(k.clone()), Source::Env),
        (None, None) => (None, Source::Unset),
    };
    Merged {
        cfg: ImporterConfig {
            kind: kind.unwrap_or_else(|| "none".into()),
            url,
            api_key,
            // Only ever from .env: see the module comment.
            command: env.cfg.command.clone(),
            operation,
            timeout: env.cfg.timeout,
        },
        path_map,
        kind_source,
        url_source,
        api_key_source,
        path_map_source,
        operation_source,
    }
}

/// What the monitor hands folders to.
#[derive(Clone, Default)]
pub(crate) struct Active {
    /// None: hand-off is off and finished grabs wait as `downloaded`.
    pub importer: Option<Arc<dyn Importer>>,
    pub path_map: Option<PathMap>,
    /// Why the configured importer could not be built; hand-off is off.
    pub error: Option<String>,
}

impl Active {
    /// Build the merged settings into an importer.
    pub(crate) fn build(m: &Merged) -> anyhow::Result<Self> {
        if m.cfg.kind == "command" && m.kind_source == Source::Saved {
            bail!("the command importer can only be set in .env");
        }
        let importer = importer::build(&m.cfg)?.map(Arc::from);
        let path_map = m.path_map.as_deref().map(PathMap::parse).transpose()?;
        Ok(Self {
            importer,
            path_map,
            error: None,
        })
    }

    pub(crate) fn name(&self) -> &'static str {
        self.importer.as_ref().map_or("none", |i| i.name())
    }
}

/// The live importer, swapped whole when the settings page saves.
#[derive(Clone, Default)]
pub(crate) struct ImporterSlot {
    live: Arc<RwLock<Arc<Active>>>,
    /// Held from reading the saved values to swapping the importer, so two
    /// saves cannot interleave into a mix of both.
    saving: Arc<tokio::sync::Mutex<()>>,
}

impl ImporterSlot {
    pub(crate) fn new(active: Active) -> Self {
        Self {
            live: Arc::new(RwLock::new(Arc::new(active))),
            saving: Arc::default(),
        }
    }

    /// A snapshot: a pass that started with one importer finishes with it.
    pub(crate) fn get(&self) -> Arc<Active> {
        self.live.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn set(&self, active: Active) {
        *self.live.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(active);
    }

    pub(crate) async fn lock_for_save(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.saving.lock().await
    }
}

/// The importer coda starts with.  A broken `.env` stops start-up, as it
/// always has; a broken saved value only turns hand-off off, because the
/// page that would fix it is served by this process.
pub(crate) async fn startup(store: &coda_core::Store, env: &EnvImporter) -> anyhow::Result<Active> {
    let from_env = Active::build(&merge(env, &Saved::default()))?;
    let saved = Saved::load(store).await?;
    if saved.is_empty() {
        return Ok(from_env);
    }
    match Active::build(&merge(env, &saved)) {
        Ok(a) => Ok(a),
        Err(e) => {
            tracing::error!("saved importer settings are invalid; hand-off is off: {e:#}");
            Ok(Active {
                error: Some(format!("{e:#}")),
                ..Active::default()
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use secrecy::ExposeSecret;

    use super::*;

    fn env() -> EnvImporter {
        EnvImporter {
            cfg: ImporterConfig {
                kind: "betanin".into(),
                url: Some("http://env:9393".into()),
                api_key: Some(SecretString::from("env-key")),
                command: Some("/usr/bin/true".into()),
                operation: None,
                timeout: None,
            },
            path_map: Some("/downloads:/env".into()),
        }
    }

    #[test]
    fn saved_fields_override_env_one_by_one() {
        let saved = Saved {
            url: Some("http://saved:9394".into()),
            path_map: Some(String::new()),
            ..Saved::default()
        };
        let m = merge(&env(), &saved);
        assert_eq!(m.cfg.kind, "betanin");
        assert_eq!(m.kind_source, Source::Env);
        assert_eq!(m.cfg.url.as_deref(), Some("http://saved:9394"));
        assert_eq!(m.url_source, Source::Saved);
        assert_eq!(m.cfg.api_key.unwrap().expose_secret(), "env-key");
        assert_eq!(m.api_key_source, Source::Env);
        // A saved blank wins over .env.
        assert_eq!(m.path_map, None);
        assert_eq!(m.path_map_source, Source::Saved);
        assert_eq!(m.operation_source, Source::Unset);
    }

    #[test]
    fn nothing_set_anywhere_is_none() {
        let m = merge(&EnvImporter::default(), &Saved::default());
        assert_eq!(m.cfg.kind, "none");
        assert_eq!(m.kind_source, Source::Unset);
        assert!(Active::build(&m).unwrap().importer.is_none());
    }

    #[test]
    fn command_only_from_env() {
        let mut e = env();
        e.cfg.kind = "command".into();
        let from_env = Active::build(&merge(&e, &Saved::default())).unwrap();
        assert_eq!(from_env.name(), "command");

        let saved = Saved {
            kind: Some("command".into()),
            ..Saved::default()
        };
        let err = Active::build(&merge(&env(), &saved)).err().unwrap();
        assert!(err.to_string().contains("only be set in .env"), "{err}");
    }

    #[tokio::test]
    async fn a_bad_env_stops_start_even_when_something_is_saved() {
        let store = crate::test_state().await.store.clone();
        store
            .set_setting(URL_KEY, "http://saved:9394")
            .await
            .unwrap();
        let mut e = env();
        e.path_map = Some("relative:path".into());
        assert!(startup(&store, &e).await.is_err());
    }

    #[tokio::test]
    async fn bad_saved_values_turn_hand_off_off_instead_of_failing_start() {
        let store = crate::test_state().await.store.clone();
        store
            .set_setting(PATH_MAP_KEY, "relative:path")
            .await
            .unwrap();
        let a = startup(&store, &env()).await.unwrap();
        assert!(a.importer.is_none());
        assert!(a.error.unwrap().contains("absolute"));

        // The same mistake in .env still stops start-up.
        store.delete_setting(PATH_MAP_KEY).await.unwrap();
        let mut e = env();
        e.path_map = Some("relative:path".into());
        assert!(startup(&store, &e).await.is_err());
    }

    #[test]
    fn slot_swaps_whole() {
        let slot = ImporterSlot::default();
        let before = slot.get();
        slot.set(Active::build(&merge(&env(), &Saved::default())).unwrap());
        assert_eq!(before.name(), "none");
        assert_eq!(slot.get().name(), "betanin");
        assert_eq!(slot.get().path_map.as_ref().unwrap().to, "/env");
    }
}
