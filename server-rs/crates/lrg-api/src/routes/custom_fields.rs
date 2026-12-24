//! `/v1/custom-fields`: the user's custom fields, in named sets ("Travel",
//! "Football"), one of which the user picks for an Analyze & Index run.
//!
//! The browser page (`/v1/ui/custom-fields`) edits them and the plugin reads
//! them. They are read and written as one document: a set is only a few
//! kilobytes, and saving it whole means what was checked is what is stored.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use lrg_providers::custom_fields::{check_fields, CustomField, MAX_NAME_CHARS};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::state::AppState;

/// Most sets a user can keep.
const MAX_SETS: usize = 50;

pub fn router() -> axum::Router<Arc<AppState>> {
    axum::Router::new().route("/custom-fields", axum::routing::get(get_sets).put(put_sets))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct FieldSet {
    id: String,
    name: String,
    #[serde(default)]
    fields: Vec<CustomField>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Document {
    /// Raised by every save. A page that was open while another one saved
    /// would otherwise put the old sets back.
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    sets: Vec<FieldSet>,
}

/// Next to the database, like People's names, so a backup of the folder has
/// the definitions the stored answers belong to.
fn document_path(state: &AppState) -> Option<PathBuf> {
    state.lance_root().map(|r| r.join("custom_fields.json"))
}

fn load(path: &Path) -> Result<Document, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Document::default()),
        Err(e) => return Err(format!("{} could not be read: {e}", path.display())),
    };
    // Not taken for "no sets": the next save would overwrite the user's work.
    serde_json::from_str(&text).map_err(|e| {
        format!(
            "{} is damaged ({e}). Rename or delete it to start over.",
            path.display()
        )
    })
}

/// Written beside the file and moved over it, so a crash cannot leave half.
fn save(path: &Path, document: &Document) -> Result<(), String> {
    let text = serde_json::to_string_pretty(document).map_err(|e| e.to_string())?;
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, text)
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|e| format!("The custom fields could not be saved: {e}"))
}

fn check(sets: &mut [FieldSet]) -> Result<(), String> {
    if sets.len() > MAX_SETS {
        return Err(format!("At most {MAX_SETS} sets are possible."));
    }
    let mut set_ids = HashSet::new();
    let mut names = HashSet::new();
    // Answers are stored by field id, so an id must mean one field only.
    let mut field_ids = HashSet::new();
    for set in sets {
        set.name = set.name.trim().to_string();
        if set.name.is_empty() || set.id.trim().is_empty() {
            return Err("Every set needs a name.".to_string());
        }
        if set.name.chars().count() > MAX_NAME_CHARS {
            return Err(format!("The set name \"{}\" is too long.", set.name));
        }
        if !set_ids.insert(set.id.clone()) || !names.insert(set.name.to_lowercase()) {
            return Err(format!("There are two sets called \"{}\".", set.name));
        }
        check_fields(&mut set.fields).map_err(|e| format!("Set \"{}\": {e}", set.name))?;
        for field in &set.fields {
            if !field_ids.insert(field.id.clone()) {
                return Err(format!(
                    "The field \"{}\" in the set \"{}\" has the id of a field in another set.",
                    field.name, set.name
                ));
            }
        }
    }
    Ok(())
}

fn error(status: StatusCode, message: String) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

fn no_database() -> Response {
    error(
        StatusCode::BAD_REQUEST,
        "No catalog is open in the backend yet. Open Lightroom and try again.".to_string(),
    )
}

async fn get_sets(State(state): State<Arc<AppState>>) -> Response {
    let Some(path) = document_path(&state) else {
        return no_database();
    };
    match load(&path) {
        Ok(document) => Json(json!(document)).into_response(),
        Err(e) => {
            log::error!("Custom fields: {e}");
            error(StatusCode::INTERNAL_SERVER_ERROR, e)
        }
    }
}

async fn put_sets(State(state): State<Arc<AppState>>, body: Option<Json<Value>>) -> Response {
    let Some(path) = document_path(&state) else {
        return no_database();
    };
    let Some(Json(body)) = body else {
        return error(StatusCode::BAD_REQUEST, "Request must be JSON".to_string());
    };
    let mut document: Document = match serde_json::from_value(body) {
        Ok(document) => document,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("Invalid sets: {e}")),
    };
    if let Err(e) = check(&mut document.sets) {
        return error(StatusCode::BAD_REQUEST, e);
    }
    // No await between reading the revision and writing: held so that two
    // saves at once cannot both pass the check.
    static SAVING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _saving = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    let stored = match load(&path) {
        Ok(stored) => stored,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    if stored.revision != document.revision {
        return error(
            StatusCode::CONFLICT,
            "The custom fields were changed in another window. Reload this page to see them; your \
             changes here are not saved."
                .to_string(),
        );
    }
    document.revision += 1;
    if let Err(e) = save(&path, &document) {
        log::error!("{e}");
        return error(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    log::info!("Saved {} custom field set(s)", document.sets.len());
    Json(json!(document)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(id: &str, name: &str, field_id: &str) -> FieldSet {
        serde_json::from_value(json!({
            "id": id, "name": name,
            "fields": [{"id": field_id, "name": "Number", "kind": "text"}],
        }))
        .unwrap()
    }

    #[test]
    fn sets_must_be_told_apart() {
        assert_eq!(check(&mut [set("a", "A", "1"), set("b", "B", "2")]), Ok(()));
        for mut sets in [
            [set("a", "A", "1"), set("a", "B", "2")],
            [set("a", "Same", "1"), set("b", "same ", "2")],
            [set("a", "A", "1"), set("b", "B", "1")],
            [set("a", "A", "1"), set("b", " ", "2")],
        ] {
            assert!(check(&mut sets).is_err(), "{sets:?}");
        }
    }

    #[test]
    fn a_damaged_file_is_an_error_and_not_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("custom_fields.json");
        assert_eq!(load(&path), Ok(Document::default()));
        let document = Document {
            revision: 3,
            sets: vec![set("a", "A", "1")],
        };
        save(&path, &document).unwrap();
        assert_eq!(load(&path), Ok(document));
        std::fs::write(&path, "{\"sets\": [").unwrap();
        assert!(load(&path).unwrap_err().contains("damaged"));
    }
}
