//! The importer section of the settings page (ADR 0008).  Acquisition and
//! connection status reuse their own endpoints.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::Shared;
use crate::error::{ApiError, ApiResult};
use crate::importer::Check;
use crate::importer_settings::{
    API_KEY_KEY, Active, KIND_KEY, Merged, OPERATION_KEY, PAGE_KINDS, PATH_MAP_KEY, Saved, Source,
    URL_KEY, env_kind, merge,
};

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new()
        .routes(routes!(get_importer, put_importer))
        .routes(routes!(test_importer))
}

/// One setting: the value in force, where it came from, and what `.env`
/// would give if the saved value were removed.
#[derive(Serialize, utoipa::ToSchema)]
struct FieldOut {
    value: Option<String>,
    source: Source,
    env: Option<String>,
}

/// The key itself is never sent back.
#[derive(Serialize, utoipa::ToSchema)]
struct ApiKeyOut {
    set: bool,
    source: Source,
    /// Whether `.env` has a key to fall back to.
    env_set: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ImporterSettingsOut {
    kind: FieldOut,
    url: FieldOut,
    api_key: ApiKeyOut,
    path_map: FieldOut,
    /// wrtag only: copy, move or reflink.
    operation: FieldOut,
    /// `CODA_IMPORTER_COMMAND`; the page shows it but cannot set it.
    command: Option<String>,
    /// The kinds the page may choose; `command` is `.env` only.
    kinds: Vec<String>,
    /// The importer the monitor is handing folders to now.
    active: String,
    /// Why the settings in force could not be built; hand-off is off.
    error: Option<String>,
}

/// The whole importer form.  `null` for a field means "use .env"; an empty
/// string saves a blank over it.
#[derive(Deserialize, utoipa::ToSchema)]
struct ImporterSettingsIn {
    kind: Option<String>,
    url: Option<String>,
    path_map: Option<String>,
    operation: Option<String>,
    /// A new key.  Absent or `null` keeps the one in force.
    #[serde(default)]
    api_key: Option<String>,
    /// Drop the saved key and fall back to `.env`.
    #[serde(default)]
    clear_api_key: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
enum CheckStatus {
    Ok,
    Failed,
    Unchecked,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ImporterCheckOut {
    status: CheckStatus,
    message: String,
}

fn out(state: &crate::AppState, saved: &Saved) -> ImporterSettingsOut {
    let env = &state.importer_env;
    let m = merge(env, saved);
    let field = |value: Option<String>, source, env: &Option<String>| FieldOut {
        value,
        source,
        env: env.clone(),
    };
    let env_kind = env_kind(env);
    let active = state.importer.get();
    ImporterSettingsOut {
        kind: field(Some(m.cfg.kind.clone()), m.kind_source, &env_kind),
        url: field(m.cfg.url.clone(), m.url_source, &env.cfg.url),
        api_key: ApiKeyOut {
            set: m.cfg.api_key.is_some(),
            source: m.api_key_source,
            env_set: env.cfg.api_key.is_some(),
        },
        path_map: field(m.path_map.clone(), m.path_map_source, &env.path_map),
        operation: field(
            m.cfg.operation.clone(),
            m.operation_source,
            &env.cfg.operation,
        ),
        command: env.cfg.command.as_ref().map(|p| p.display().to_string()),
        kinds: PAGE_KINDS.iter().map(|k| k.to_string()).collect(),
        active: active.name().into(),
        error: active.error.clone(),
    }
}

/// The saved values the form asks for, before anything is written.
async fn proposed(state: &crate::AppState, body: ImporterSettingsIn) -> ApiResult<Saved> {
    let tidy = |v: Option<String>| v.map(|s| s.trim().to_string());
    let kind = tidy(body.kind);
    match kind.as_deref() {
        None => {}
        Some("command") => {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "the command importer can only be set in .env".into(),
            ));
        }
        Some(k) if PAGE_KINDS.contains(&k) => {}
        Some(k) => {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "importer must be one of {}, got {k:?}",
                    PAGE_KINDS.join(", ")
                ),
            ));
        }
    }
    let current = Saved::load(&state.store).await?;
    let api_key = match (body.clear_api_key, body.api_key) {
        (true, _) => None,
        (false, Some(k)) if !k.trim().is_empty() => Some(SecretString::from(k.trim().to_string())),
        (false, _) => current.api_key,
    };
    Ok(Saved {
        kind,
        url: tidy(body.url),
        api_key,
        path_map: tidy(body.path_map),
        operation: tidy(body.operation),
    })
}

fn build(m: &Merged) -> ApiResult<Active> {
    Active::build(m).map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, format!("{e:#}")))
}

/// The importer settings in force and where each came from.
#[utoipa::path(
    get,
    path = "/api/settings/importer",
    responses(
        (status = 200, description = "Importer settings", body = ImporterSettingsOut),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "settings"
)]
async fn get_importer(State(state): State<Shared>) -> ApiResult<Json<ImporterSettingsOut>> {
    let saved = Saved::load(&state.store).await?;
    Ok(Json(out(&state, &saved)))
}

/// Save the importer settings and switch the monitor to them at once.
/// Nothing is saved unless the result builds into a working importer.
#[utoipa::path(
    put,
    path = "/api/settings/importer",
    request_body = ImporterSettingsIn,
    responses(
        (status = 200, description = "Saved and in force", body = ImporterSettingsOut),
        (status = 401, description = "Not signed in"),
        (status = 422, description = "Settings would not build an importer")
    ),
    security(("cookieAuth" = [])),
    tag = "settings"
)]
async fn put_importer(
    State(state): State<Shared>,
    Json(body): Json<ImporterSettingsIn>,
) -> ApiResult<Json<ImporterSettingsOut>> {
    let saved = proposed(&state, body).await?;
    let active = build(&merge(&state.importer_env, &saved))?;
    let store = &state.store;
    for (key, value) in [
        (KIND_KEY, &saved.kind),
        (URL_KEY, &saved.url),
        (PATH_MAP_KEY, &saved.path_map),
        (OPERATION_KEY, &saved.operation),
    ] {
        match value {
            Some(v) => store.set_setting(key, v).await?,
            None => store.delete_setting(key).await?,
        }
    }
    match &saved.api_key {
        Some(k) => {
            use secrecy::ExposeSecret;
            store.set_setting(API_KEY_KEY, k.expose_secret()).await?
        }
        None => store.delete_setting(API_KEY_KEY).await?,
    }
    tracing::info!(importer = active.name(), "importer settings saved");
    state.importer.set(active);
    Ok(Json(out(&state, &saved)))
}

/// Check the form's settings against the importer without saving them or
/// giving it anything to import.
#[utoipa::path(
    post,
    path = "/api/settings/importer/test",
    request_body = ImporterSettingsIn,
    responses(
        (status = 200, description = "What the importer said", body = ImporterCheckOut),
        (status = 401, description = "Not signed in"),
        (status = 422, description = "Settings would not build an importer")
    ),
    security(("cookieAuth" = [])),
    tag = "settings"
)]
async fn test_importer(
    State(state): State<Shared>,
    Json(body): Json<ImporterSettingsIn>,
) -> ApiResult<Json<ImporterCheckOut>> {
    let saved = proposed(&state, body).await?;
    let active = build(&merge(&state.importer_env, &saved))?;
    let (status, message) = match &active.importer {
        None => (CheckStatus::Unchecked, "no importer selected".to_string()),
        Some(i) => match i.check().await {
            Check::Ok(m) => (CheckStatus::Ok, m),
            Check::Failed(m) => (CheckStatus::Failed, m),
            Check::Unchecked(m) => (CheckStatus::Unchecked, m),
        },
    };
    Ok(Json(ImporterCheckOut { status, message }))
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::Request;
    use secrecy::SecretString;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::importer::ImporterConfig;
    use crate::importer_settings::{API_KEY_KEY, EnvImporter};
    use crate::routes::build_app;

    async fn call(state: crate::Shared, method: &str, uri: &str, body: Value) -> (u16, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = build_app(state, false).oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// A state whose `.env` names a betanin and a path map.
    async fn state_with_env() -> crate::Shared {
        let base = crate::test_state().await;
        let mut s = std::sync::Arc::into_inner(base).unwrap();
        s.importer_env = EnvImporter {
            cfg: ImporterConfig {
                kind: "betanin".into(),
                url: Some("http://localhost:9393".into()),
                api_key: Some(SecretString::from("env-secret")),
                ..ImporterConfig::default()
            },
            path_map: Some("/downloads:/slsk-downloads".into()),
        };
        std::sync::Arc::new(s)
    }

    #[tokio::test]
    async fn get_reports_env_values_and_never_the_key() {
        let state = state_with_env().await;
        let (code, body) = call(state, "GET", "/api/settings/importer", Value::Null).await;
        assert_eq!(code, 200);
        assert_eq!(
            body["kind"],
            json!({"value": "betanin", "source": "env", "env": "betanin"})
        );
        assert_eq!(body["url"]["value"], "http://localhost:9393");
        assert_eq!(
            body["api_key"],
            json!({"set": true, "source": "env", "env_set": true})
        );
        assert_eq!(body["operation"]["source"], "unset");
        assert_eq!(
            body["kinds"],
            json!(["none", "betanin", "wrtag", "webhook"])
        );
        assert!(!body.to_string().contains("env-secret"));
    }

    #[tokio::test]
    async fn put_saves_overrides_swaps_the_importer_and_keeps_the_key_write_only() {
        let state = state_with_env().await;
        assert_eq!(state.importer.get().name(), "none");
        let (code, body) = call(
            state.clone(),
            "PUT",
            "/api/settings/importer",
            json!({"kind": "betanin", "url": "http://localhost:9394/", "path_map": null,
                   "operation": null, "api_key": "page-secret"}),
        )
        .await;
        assert_eq!(code, 200, "{body}");
        assert_eq!(
            body["url"],
            json!({"value": "http://localhost:9394/", "source": "saved", "env": "http://localhost:9393"})
        );
        assert_eq!(body["path_map"]["source"], "env");
        assert_eq!(body["api_key"]["source"], "saved");
        assert_eq!(body["active"], "betanin");
        assert!(!body.to_string().contains("page-secret"));
        assert_eq!(
            state.importer.get().path_map.as_ref().unwrap().to,
            "/slsk-downloads"
        );
        assert_eq!(
            state
                .store
                .get_setting(API_KEY_KEY)
                .await
                .unwrap()
                .as_deref(),
            Some("page-secret")
        );

        // Saving again without a key keeps the saved one; clearing falls back to .env.
        let (_, body) = call(
            state.clone(),
            "PUT",
            "/api/settings/importer",
            json!({"kind": null, "url": null, "path_map": null, "operation": null}),
        )
        .await;
        assert_eq!(body["api_key"]["source"], "saved");
        assert_eq!(body["url"]["source"], "env");
        let (_, body) = call(
            state.clone(),
            "PUT",
            "/api/settings/importer",
            json!({"kind": null, "url": null, "path_map": null, "operation": null, "clear_api_key": true}),
        )
        .await;
        assert_eq!(body["api_key"]["source"], "env");
        assert_eq!(state.store.get_setting(API_KEY_KEY).await.unwrap(), None);
    }

    #[tokio::test]
    async fn put_refuses_command_and_anything_that_would_not_build() {
        let state = state_with_env().await;
        for (body, needle) in [
            (json!({"kind": "command"}), "only be set in .env"),
            (json!({"kind": "ftp"}), "must be one of"),
            (json!({"path_map": "downloads:/x"}), "absolute"),
            (
                json!({"kind": "wrtag", "operation": "delete"}),
                "copy, move or reflink",
            ),
            (json!({"url": ""}), "needs CODA_IMPORTER_URL"),
        ] {
            let (code, out) =
                call(state.clone(), "PUT", "/api/settings/importer", body.clone()).await;
            assert_eq!(code, 422, "{body}");
            assert!(
                out["error"].as_str().unwrap().contains(needle),
                "{body}: {out}"
            );
        }
        // Nothing was written by any of them.
        for key in [
            super::KIND_KEY,
            super::URL_KEY,
            super::PATH_MAP_KEY,
            super::OPERATION_KEY,
        ] {
            assert_eq!(state.store.get_setting(key).await.unwrap(), None, "{key}");
        }
    }

    #[tokio::test]
    async fn test_reports_an_unreachable_importer_without_saving() {
        let state = state_with_env().await;
        let (code, body) = call(
            state.clone(),
            "POST",
            "/api/settings/importer/test",
            json!({"url": "http://127.0.0.1:9"}),
        )
        .await;
        assert_eq!(code, 200);
        assert_eq!(body["status"], "failed");
        assert!(
            body["message"]
                .as_str()
                .unwrap()
                .contains("could not reach"),
            "{body}"
        );
        assert_eq!(state.store.get_setting(super::URL_KEY).await.unwrap(), None);

        let (_, body) = call(
            state,
            "POST",
            "/api/settings/importer/test",
            json!({"kind": "none"}),
        )
        .await;
        assert_eq!(body["status"], "unchecked");
    }
}
