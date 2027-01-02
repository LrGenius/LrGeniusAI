//! `/v1/search/history`: the last search terms, shared by the Search Photos
//! dialog and the browser search page, together with their embeddings.
//!
//! The terms are a file next to the database, like the custom fields. Their
//! embeddings are rows of the `text_embeddings` table, so repeating an old
//! search does not load the text tower, not even after a restart.
//!
//! An embedding is only ever kept when a search made it: remembering a term
//! never loads the model by itself. Both halves look at the other's result
//! after publishing their own — [`remember`] writes the term and then asks the
//! in-memory cache for a vector, [`query_vector`] caches the vector and then
//! asks the history for the term — so whichever comes second stores it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use serde_json::{json, Value};

use lrg_ml::siglip::{query_key, SiglipError, EMBED_DIM, MODEL_ID};
use lrg_store::{Store, TextEmbedding};

use crate::state::AppState;

/// How many terms are kept.
const MAX_TERMS: usize = 50;

/// A longer text is not a search term.
const MAX_TERM_CHARS: usize = 500;

pub fn router() -> axum::Router<Arc<AppState>> {
    axum::Router::new().route("/search/history", axum::routing::get(list).post(remember))
}

/// What the search terms' rows in `text_embeddings` carry as their model: apart
/// from the fixed prompts', because these are deleted again.
fn query_model_id() -> String {
    format!("{MODEL_ID}#query")
}

fn history_path(state: &AppState) -> Option<PathBuf> {
    state.lance_root().map(|r| r.join("search_history.json"))
}

/// The stored terms, newest first. A file that cannot be read counts as empty
/// and is replaced by the next search: a list of suggestions is not worth an
/// error the user would have to deal with.
fn load(path: &Path) -> Vec<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
            log::warn!("The search history is damaged and starts over: {e}");
            Vec::new()
        }),
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("The search history could not be read: {e}");
            }
            Vec::new()
        }
    }
}

/// Written beside the file and moved over it, so a crash cannot leave half.
fn save(path: &Path, terms: &[String]) -> Result<(), String> {
    let text = serde_json::to_string_pretty(terms).map_err(|e| e.to_string())?;
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, text)
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|e| format!("The search history could not be saved: {e}"))
}

/// `terms` without blanks and repeats (the first spelling of a term wins), at
/// most [`MAX_TERMS`].
fn tidy(terms: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    terms
        .into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty() && t.chars().count() <= MAX_TERM_CHARS)
        .filter(|t| seen.insert(t.to_lowercase()))
        .take(MAX_TERMS)
        .collect()
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

fn no_database() -> Response {
    error(
        StatusCode::BAD_REQUEST,
        "No catalog is open in the backend yet. Open Lightroom and try again.",
    )
}

async fn list(State(state): State<Arc<AppState>>) -> Response {
    match history_path(&state) {
        Some(path) => Json(json!({"terms": load(&path)})).into_response(),
        None => no_database(),
    }
}

/// `term` was just searched for and goes to the front. `terms` is a list from
/// before the backend kept one, newest first, and goes behind what is there.
async fn remember(State(state): State<Arc<AppState>>, body: Option<Json<Value>>) -> Response {
    let (Some(path), Some(store)) = (history_path(&state), state.store()) else {
        return no_database();
    };
    let body = body.map(|Json(v)| v).unwrap_or_default();
    let term = body.get("term").and_then(Value::as_str).map(str::to_string);
    let older: Vec<String> = body
        .get("terms")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str().map(str::to_string))
        .collect();
    if term.is_none() && older.is_empty() {
        return error(StatusCode::BAD_REQUEST, "term or terms is required");
    }

    let (before, terms) = {
        // No await between reading and writing: two terms at once are both kept.
        static SAVING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _saving = SAVING.lock().unwrap_or_else(|e| e.into_inner());
        let before = load(&path);
        let terms = tidy(term.iter().chain(&before).chain(&older).cloned());
        if terms != before {
            if let Err(e) = save(&path, &terms) {
                log::error!("{e}");
                return error(StatusCode::INTERNAL_SERVER_ERROR, &e);
            }
        }
        (before, terms)
    };

    if let Some(vector) = term.as_ref().and_then(|t| state.siglip.cached_query(t)) {
        store_vector(
            &store,
            query_key(term.as_deref().unwrap_or_default()),
            vector,
        )
        .await;
    }
    let keys: Vec<String> = terms.iter().map(|t| query_key(t)).collect();
    if before.iter().any(|t| !keys.contains(&query_key(t))) {
        // Nothing the user asked for is any worse for it: leftover rows cost a
        // few kilobytes and go with the next term that drops out.
        if let Err(e) = store.retain_text_embeddings(&query_model_id(), &keys).await {
            log::warn!("Could not delete the embeddings of old search terms: {e}");
        }
    }
    Json(json!({"terms": terms})).into_response()
}

async fn store_vector(store: &Store, text: String, vector: Vec<f32>) {
    let row = TextEmbedding {
        model_id: query_model_id(),
        text,
        vector,
    };
    // Not reported: the search itself has its result, only a later one for the
    // same words has to load the model again.
    if let Err(e) = store.put_text_embeddings(&[row]).await {
        log::warn!("Could not store a search term's embedding: {e}");
    }
}

/// The embedding of a search term: from memory, from the history, or else from
/// the text tower, which is then loaded.
pub(super) async fn query_vector(
    state: &AppState,
    store: &Arc<Store>,
    term: &str,
) -> Result<Vec<f32>, SiglipError> {
    if let Some(vector) = state.siglip.cached_query(term) {
        return Ok(vector);
    }
    let key = query_key(term);
    match store
        .get_text_embeddings(&query_model_id(), std::slice::from_ref(&key))
        .await
    {
        Ok(rows) => {
            if let Some(row) = rows.into_iter().find(|r| r.vector.len() == EMBED_DIM) {
                state.siglip.cache_query(term, row.vector.clone());
                return Ok(row.vector);
            }
        }
        // The text tower can still make it.
        Err(e) => log::warn!("Could not read a stored search term's embedding: {e}"),
    }
    let vector = crate::cpu::heavy(|| state.siglip.embed_query(term))?;
    let remembered =
        history_path(state).is_some_and(|path| load(&path).iter().any(|t| query_key(t) == key));
    if remembered {
        // In a task of its own: the search does not wait for the write.
        let (store, vector) = (Arc::clone(store), vector.clone());
        tokio::spawn(async move { store_vector(&store, key, vector).await });
    }
    Ok(vector)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tidy_keeps_the_newest_spelling_once() {
        let terms = ["  Red Fox ", "owl", "", "red fox", "heron"].map(String::from);
        assert_eq!(tidy(terms), ["Red Fox", "owl", "heron"]);
        let many = (0..MAX_TERMS + 5).map(|i| format!("t{i}"));
        assert_eq!(tidy(many).len(), MAX_TERMS);
    }
}
