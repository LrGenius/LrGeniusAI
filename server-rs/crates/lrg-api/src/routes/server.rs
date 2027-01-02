//! Server blueprint — port of `routes/server.py`. `/update/apply` lives
//! in `routes/update.rs` (M9's self-update rewrite).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{Path as UrlPath, State},
    http::{header::CONTENT_TYPE, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use serde_json::{json, Value};

use lrg_common::{lifecycle, logging, version};
use lrg_providers::openai_compatible::OpenAiCompatibleProvider;
use lrg_providers::provider::{build_provider, ProviderSelection};

use crate::state::AppState;

/// The versioned slice of this module. `/ping`, `/shutdown`, `/version` and
/// `/version/check` are registered by [`super::bootstrap`] instead, off the
/// root; `initialize` and `list_models` are registered by [`super::db`] and
/// [`super::llm`], whose domains they belong to.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/server/unload", post(unload))
        .route("/server/restart", post(restart))
        .route("/server/health", get(health))
        .route("/server/logs", get(get_logs))
        .route("/server/log-level", put(set_log_level))
        .route("/server/logs/{log_type}/raw", get(get_raw_log))
}

/// Port of `list_models` / `AnalysisService.get_available_models`. Every
/// provider is probed concurrently — an offline Ollama or LM Studio must not
/// block the others.
///
/// The response keys are what the plugin builds its model dropdown from
/// (`AiProviders.lua`), so a provider absent here is unreachable from the UI.
///
/// Body fields, all optional: `openai_apikey`, `gemini_apikey`,
/// `anthropic_apikey`, `ollama_base_url`, `lmstudio_base_url` (probed at their
/// defaults when absent), and `server_url` + `server_apikey` for the user's own
/// OpenAI-compatible server. POST only, so no key ever lands in a URL.
///
/// A provider that is only probed and not there is simply left empty. The
/// user's own server is different: they entered it, so a failure to list it
/// comes back in `warnings` with the reason, and the plugin shows it. So does
/// an Anthropic key that is set but does not work.
pub(super) async fn list_models(
    State(state): State<Arc<AppState>>,
    body: Option<Json<Value>>,
) -> Json<Value> {
    let data = body.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    Json(available_models(&state, &ProviderConnections::from_json(&data)).await)
}

/// The keys and addresses a model listing probes with, under the names the
/// `/models` body gives them. No `Debug`: it holds API keys.
#[derive(Clone, Default)]
pub struct ProviderConnections {
    pub openai_key: Option<String>,
    pub gemini_key: Option<String>,
    pub anthropic_key: Option<String>,
    pub ollama_base_url: Option<String>,
    pub lmstudio_base_url: Option<String>,
    pub server_url: Option<String>,
    pub server_key: Option<String>,
}

impl ProviderConnections {
    /// Read from a `/models` body: `openai_apikey`, `gemini_apikey`,
    /// `anthropic_apikey`, `ollama_base_url`, `lmstudio_base_url`,
    /// `server_url`, `server_apikey`. Blank values count as absent.
    #[must_use]
    pub fn from_json(data: &Value) -> Self {
        let field = |key: &str| {
            data.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        ProviderConnections {
            openai_key: field("openai_apikey"),
            gemini_key: field("gemini_apikey"),
            anthropic_key: field("anthropic_apikey"),
            ollama_base_url: field("ollama_base_url"),
            lmstudio_base_url: field("lmstudio_base_url"),
            server_url: field("server_url"),
            server_key: field("server_apikey"),
        }
    }

    /// Put `key` where `provider`'s key belongs; a provider that takes no key
    /// ignores it.
    pub fn set_key(&mut self, provider: &str, key: String) {
        let slot = match provider {
            "chatgpt" | "openai" => &mut self.openai_key,
            "gemini" => &mut self.gemini_key,
            "anthropic" => &mut self.anthropic_key,
            "openai_compatible" => &mut self.server_key,
            _ => return,
        };
        *slot = Some(key);
    }

    /// What it takes to build `provider` with these connections.
    #[must_use]
    pub fn selection(&self, provider: &str) -> ProviderSelection {
        let api_key = match provider {
            "chatgpt" | "openai" => &self.openai_key,
            "gemini" => &self.gemini_key,
            "anthropic" => &self.anthropic_key,
            "openai_compatible" => &self.server_key,
            _ => &None,
        };
        ProviderSelection {
            name: provider.to_string(),
            api_key: api_key.clone(),
            ollama_base_url: self.ollama_base_url.clone(),
            lmstudio_base_url: self.lmstudio_base_url.clone(),
            server_url: self.server_url.clone(),
            local_engine: None,
        }
    }
}

/// The models every provider offers right now, as `/models` answers. See
/// [`list_models`].
pub async fn available_models(state: &AppState, connections: &ProviderConnections) -> Value {
    let ProviderConnections {
        openai_key,
        gemini_key,
        anthropic_key,
        ollama_base_url,
        lmstudio_base_url,
        server_url,
        server_key,
    } = connections.clone();

    // `build_provider` returns Err for a cloud provider whose key is missing,
    // which is exactly the "offer no models" case — hence the empty list
    // rather than surfacing the error.
    let models_for = |selection: ProviderSelection| async move {
        match build_provider(&selection) {
            Ok(provider) if provider.is_available().await => provider.list_available_models().await,
            _ => Vec::new(),
        }
    };

    // The user's own server. Built first so that an LM Studio entered there
    // is not also probed, and listed twice, as the automatic one.
    let custom = server_url.as_deref().map(|url| {
        OpenAiCompatibleProvider::custom(url, server_key.clone())
            .map_err(|e| format!("Other AI server: {e}"))
    });
    let custom_root = custom
        .as_ref()
        .and_then(|c| c.as_ref().ok())
        .map(|c| c.url().root.clone());
    let lmstudio_is_custom = custom_root.is_some_and(|root| {
        OpenAiCompatibleProvider::lm_studio(lmstudio_base_url.clone())
            .is_ok_and(|lm| lm.url().root == root)
    });
    let custom_models = async {
        match &custom {
            None => Ok(Vec::new()),
            Some(Err(e)) => Err(e.clone()),
            Some(Ok(provider)) => provider
                .list_models_checked()
                .await
                .map_err(|e| format!("Other AI server: {e}")),
        }
    };

    // A key that is set is checked, not just probed: a rejected one comes
    // back as a warning. `build_provider` only fails for a missing key.
    let cloud_models = |name: &'static str, api_key: Option<String>| async move {
        match build_provider(&ProviderSelection {
            name: name.to_string(),
            api_key,
            ..Default::default()
        }) {
            Ok(provider) => provider.list_models_checked().await,
            Err(_) => Ok(Vec::new()),
        }
    };

    // Local providers are probed concurrently: an offline Ollama or LM Studio
    // must not delay the others.
    let (
        ollama_models,
        lmstudio_models,
        openai_models,
        gemini_models,
        anthropic_models,
        custom_models,
    ) = tokio::join!(
        models_for(ProviderSelection {
            name: "ollama".to_string(),
            ollama_base_url,
            ..Default::default()
        }),
        async {
            if lmstudio_is_custom {
                Vec::new()
            } else {
                models_for(ProviderSelection {
                    name: "lmstudio".to_string(),
                    lmstudio_base_url,
                    ..Default::default()
                })
                .await
            }
        },
        cloud_models("chatgpt", openai_key),
        cloud_models("gemini", gemini_key),
        cloud_models("anthropic", anthropic_key),
        custom_models,
    );

    let mut warnings: Vec<String> = Vec::new();
    let mut or_warn = |models: Result<Vec<String>, String>| {
        models.unwrap_or_else(|e| {
            warnings.push(e);
            Vec::new()
        })
    };
    let custom_models = or_warn(custom_models);
    let openai_models = or_warn(openai_models);
    let gemini_models = or_warn(gemini_models);
    let anthropic_models = or_warn(anthropic_models);
    let mut servers = serde_json::Map::new();
    if let Some(Ok(provider)) = &custom {
        servers.insert(
            "openai_compatible".to_string(),
            json!({ "label": provider.url().label }),
        );
    }

    // Listing must never trigger a multi-gigabyte load, so this reports what is
    // on disk rather than what is loaded. A build without the `llamacpp`
    // feature offers nothing, which keeps the provider out of the plugin's
    // dropdown entirely rather than letting it fail on first use.
    let llamacpp_models: Vec<String> = if state.llm.is_supported() {
        crate::llm_models::discover_local_models()
            .into_iter()
            .map(|m| m.name)
            .collect()
    } else {
        Vec::new()
    };

    // Same rule for MLX, except that "supported" is a runtime question — Apple
    // silicon plus an installed sidecar — rather than a build-time one.
    // Old names that still resolve, so the plugin can map a saved choice onto
    // the name offered now: MLX models from the Hugging Face cache used to be
    // listed under their snapshot hash.
    let mut mlx_aliases = serde_json::Map::new();
    let mlx_models: Vec<String> = if state.mlx.is_supported() {
        crate::mlx_models::discover_local_models()
            .into_iter()
            .map(|m| {
                if let Some(alias) = m.alias {
                    mlx_aliases.insert(alias, json!(m.name));
                }
                m.name
            })
            .collect()
    } else {
        Vec::new()
    };

    json!({
        "models": {
            "llamacpp": llamacpp_models,
            "mlx": mlx_models,
            "ollama": ollama_models,
            "lmstudio": lmstudio_models,
            "openai_compatible": custom_models,
            "chatgpt": openai_models,
            "gemini": gemini_models,
            "anthropic": anthropic_models,
        },
        "servers": servers,
        "aliases": { "mlx": mlx_aliases },
        "warnings": warnings,
    })
}

pub(super) async fn ping() -> &'static str {
    "pong"
}

/// Give the response time to flush, then trigger graceful shutdown —
/// equivalent of the Python `request_shutdown` (sleep 1s + SIGINT to self).
fn schedule_shutdown(state: Arc<AppState>) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        state.shutdown.notify_one();
    });
}

pub(super) async fn shutdown(State(state): State<Arc<AppState>>) -> Json<Value> {
    log::info!("Shutdown request received");
    schedule_shutdown(state);
    Json(json!({"status": "Server is shutting down..."}))
}

async fn restart(State(state): State<Arc<AppState>>) -> Json<Value> {
    log::info!("Restart request received via API");
    // Without this the backend only stops: nothing on Windows starts it again.
    match std::env::current_exe() {
        Ok(exe) => *state.relaunch_after_shutdown.lock().unwrap() = Some(exe),
        Err(e) => log::error!("The backend will stop but not start again: {e}"),
    }
    schedule_shutdown(state);
    Json(json!({"status": "Restarting..."}))
}

async fn unload(State(state): State<Arc<AppState>>) -> Json<Value> {
    log::info!("Unload request received via API");
    state.siglip.unload();
    state.aesthetic.unload();
    state.face.unload();
    state.face_state.unload();
    state.subject.unload();
    state.bioclip.unload();
    state.llm.unload_if_unused();
    state.mlx.unload_if_unused();
    // Store handles stay open (LanceDB keeps its own lazy IO, nothing to
    // proactively drop).
    Json(json!({"status": "Resources unloaded successfully."}))
}

pub(super) async fn initialize(
    State(state): State<Arc<AppState>>,
    body: Option<Json<Value>>,
) -> Response {
    let db_path = body
        .as_ref()
        .and_then(|Json(v)| v.get("db_path"))
        .and_then(Value::as_str)
        .unwrap_or("");

    if db_path.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "db_path is required"})),
        )
            .into_response();
    }

    let switched = match state.ensure_db_path(db_path).await {
        Ok(switched) => switched,
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response();
        }
    };
    // Also when the database was open already: a request that came first may
    // have opened it, and that writes no files.
    let path = PathBuf::from(db_path);
    if let Err(e) = lifecycle::write_ok_file(&path).and_then(|_| lifecycle::write_pid_file(&path)) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response();
    }
    let status = if switched {
        "success"
    } else {
        "already_initialized"
    };
    Json(json!({"status": status, "db_path": db_path})).into_response()
}

pub(super) async fn get_version() -> Json<Value> {
    Json(serde_json::to_value(version::get_backend_version_info()).unwrap())
}

pub(super) async fn version_check(body: Option<Json<Value>>) -> Json<Value> {
    let data = body.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    let plugin_version = data.get("plugin_version").and_then(Value::as_str);
    let plugin_release_tag = data.get("plugin_release_tag").and_then(Value::as_str);
    let plugin_build = data.get("plugin_build").and_then(Value::as_i64);

    Json(version::check_plugin_backend_version(
        plugin_version,
        plugin_build,
        plugin_release_tag,
    ))
}

async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    let (clip_status, clip_error) = state.siglip.status();
    let (clip_image_status, clip_image_error) = state.siglip.image_status();
    let (clip_text_status, clip_text_error) = state.siglip.text_status();
    let (aesthetic_status, aesthetic_error) = state.aesthetic.status();
    let (face_status, face_error) = state.face.status();
    let (face_state_status, face_state_error) = state.face_state.status();
    let (subject_status, subject_error) = state.subject.status();
    let (species_status, species_error) = state.bioclip.status();
    // Deliberately no LLM provider status here: this GET carries no API keys
    // or base URLs to probe (unlike POST /models, which accepts them), so
    // there is nothing to report. The plugin checks provider availability
    // itself from stored prefs plus a direct ping (SearchIndexAPI.getDetailedHealth
    // in APIServer.lua) rather than through this endpoint.
    //
    // `clip_model` stays the pair, as it has always been: the two SigLIP2
    // towers load independently now, so a client that reads only this field
    // (every plug-in older than this one) still learns that *something* failed
    // rather than missing a failure on whichever tower it does not ask about.
    // The per-tower fields are additive, so a newer plug-in can name the tower
    // that broke while an older server that lacks them still answers.
    Json(json!({
        "clip_model": clip_status,
        "clip_error": clip_error,
        "clip_image_model": clip_image_status,
        "clip_image_error": clip_image_error,
        "clip_text_model": clip_text_status,
        "clip_text_error": clip_text_error,
        "aesthetic_model": aesthetic_status,
        "aesthetic_error": aesthetic_error,
        "face_model": face_status,
        "face_error": face_error,
        "face_recognizer": state.face.recognizer().as_str(),
        "face_state_model": face_state_status,
        "face_state_error": face_state_error,
        "subject_model": subject_status,
        "subject_error": subject_error,
        "species_model": species_status,
        "species_error": species_error,
    }))
}

fn read_tail(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let size = f.metadata()?.len();
    f.seek(SeekFrom::Start(size.saturating_sub(max_bytes)))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn expand_env_vars(path: &str) -> String {
    let mut out = path.to_string();
    if let Some(home) = std::env::var_os("HOME") {
        if let Some(rest) = out.strip_prefix("~/") {
            out = format!("{}/{}", home.to_string_lossy(), rest);
        }
    }
    for var in ["USERNAME", "APPDATA", "LOCALAPPDATA", "USERPROFILE"] {
        if let Ok(val) = std::env::var(var) {
            out = out.replace(&format!("%{var}%"), &val);
        }
    }
    out
}

fn ollama_log_path() -> Option<PathBuf> {
    [
        "~/.ollama/logs/server.log",
        "/root/.ollama/logs/server.log",
        r"C:\Users\%USERNAME%\AppData\Local\ollama\server.log",
    ]
    .iter()
    .map(|p| PathBuf::from(expand_env_vars(p)))
    .find(|p| p.is_file())
}

fn lmstudio_log_path() -> Option<PathBuf> {
    [
        "~/Library/Logs/LM Studio/main.log",
        r"%APPDATA%\LM Studio\logs\main.log",
    ]
    .iter()
    .map(|p| PathBuf::from(expand_env_vars(p)))
    .find(|p| p.is_file())
}

async fn get_logs() -> Json<Value> {
    let mut logs = serde_json::Map::new();

    let backend_log = logging::current_log_path();
    if backend_log.is_file() {
        match read_tail(&backend_log, 1024 * 1024) {
            Ok(content) => {
                logs.insert("backend".into(), json!(content));
            }
            Err(e) => {
                log::error!("Failed to read backend logs: {e}");
                logs.insert("backend_error".into(), json!(e.to_string()));
            }
        }
    }

    if let Some(p) = ollama_log_path() {
        if let Ok(content) = read_tail(&p, 512 * 1024) {
            logs.insert("ollama".into(), json!(content));
        }
    }
    if let Some(p) = lmstudio_log_path() {
        if let Ok(content) = read_tail(&p, 512 * 1024) {
            logs.insert("lmstudio".into(), json!(content));
        }
    }

    Json(Value::Object(logs))
}

/// The plug-in's "Detailed log" switch. Not kept over a restart; the plug-in
/// sends it again when it connects.
async fn set_log_level(body: Option<Json<Value>>) -> Response {
    let Some(debug) = body
        .as_ref()
        .and_then(|Json(v)| v.get("debug"))
        .and_then(Value::as_bool)
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "debug is required: true or false"})),
        )
            .into_response();
    };
    let active = logging::set_debug(debug);
    log::info!("Debug log {}", if active { "on" } else { "off" });
    Json(json!({"status": "ok", "debug": active})).into_response()
}

async fn get_raw_log(UrlPath(log_type): UrlPath<String>) -> Response {
    let path = match log_type.as_str() {
        "backend" => Some(logging::current_log_path()),
        "ollama" => ollama_log_path(),
        "lmstudio" => lmstudio_log_path(),
        _ => None,
    };

    if let Some(path) = path.filter(|p| p.is_file()) {
        if let Ok(content) = tokio::fs::read(&path).await {
            return ([(CONTENT_TYPE, "text/plain; charset=utf-8")], content).into_response();
        }
    }

    (
        StatusCode::NOT_FOUND,
        Json(json!({"error": format!("Log file for {log_type} not found")})),
    )
        .into_response()
}
