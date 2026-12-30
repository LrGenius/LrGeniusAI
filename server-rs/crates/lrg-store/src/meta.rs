//! Metadata helpers ported from `services/chroma.py`: catalog_ids
//! (JSON-list-string) handling and the photo_id/uuid identity fields.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

pub const CATALOG_IDS_FIELD: &str = "catalog_ids";
pub const PHOTO_ID_FIELD: &str = "photo_id";
pub const LEGACY_UUID_FIELD: &str = "uuid";
pub const HAS_EMBEDDING_FIELD: &str = "has_embedding";
/// Which embedding function produced the stored vector, so a row written by a
/// different one can be told apart from a current row. Sits beside
/// [`HAS_EMBEDDING_FIELD`] for the same reason: "has an embedding" and "has an
/// embedding this build can compare against" are different questions.
pub const EMBEDDING_MODEL_FIELD: &str = "embedding_model";
/// The AestheticSigLIP score, `1..9`, and which export produced it. As with the
/// embedding, a score from another export is stale rather than wrong-shaped.
pub const AESTHETIC_SCORE_FIELD: &str = "aesthetic_score";
pub const AESTHETIC_MODEL_FIELD: &str = "aesthetic_model";
/// The zero-shot genre id (`lrg_ml::genre`), the winner's softmax share, and the
/// version of the genre list and thresholds that produced it.
pub const GENRE_FIELD: &str = "genre";
pub const GENRE_CONFIDENCE_FIELD: &str = "genre_confidence";
pub const GENRE_VERSION_FIELD: &str = "genre_version";
/// When the row lost its last catalog (Unix seconds), set by the index
/// cleanup — see [`crate::cleanup`]. Only read while `catalog_ids` is empty: a
/// row that is indexed again in some catalog may keep a stale value, which the
/// next cleanup that empties it overwrites.
pub const ORPHANED_AT_FIELD: &str = "orphaned_at";
/// The text fields (`title`, `caption`, `alt_text`, `keywords`) the last run
/// with the `metadata` task generated, as a list; empty when it left the
/// photo's text alone.
pub const GENERATED_FIELDS_FIELD: &str = "generated_fields";
/// The run that wrote [`GENERATED_FIELDS_FIELD`] (the caller's `run_id`).
pub const GENERATED_RUN_FIELD: &str = "generated_run";
/// The answers to the user's custom fields, as a JSON string: an object by
/// field id (see `lrg-api`'s `custom_answers`).
pub const CUSTOM_FIELDS_FIELD: &str = "custom_fields";

/// Parse catalog_ids from metadata (JSON list string or plain list).
pub fn parse_catalog_ids(metadata: &Map<String, Value>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(raw) = metadata.get(CATALOG_IDS_FIELD) else {
        return out;
    };
    let items: Vec<Value> = match raw {
        Value::Array(list) => list.clone(),
        Value::String(s) => serde_json::from_str::<Value>(s)
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    for item in items {
        if let Some(s) = item.as_str() {
            if !s.is_empty() {
                out.insert(s.to_string());
            }
        }
    }
    out
}

/// Serialize to the sorted JSON-list-string format Chroma metadata used.
pub fn serialize_catalog_ids(ids: &BTreeSet<String>) -> String {
    serde_json::to_string(&ids.iter().collect::<Vec<_>>()).unwrap_or_else(|_| "[]".to_string())
}

/// Port of `_ensure_photo_metadata`: stamp photo_id and keep the legacy
/// uuid field for older clients/filters.
pub fn ensure_photo_metadata(photo_id: &str, metadata: &mut Map<String, Value>) {
    metadata.insert(PHOTO_ID_FIELD.into(), Value::String(photo_id.to_string()));
    if !metadata.contains_key(LEGACY_UUID_FIELD) {
        metadata.insert(
            LEGACY_UUID_FIELD.into(),
            Value::String(photo_id.to_string()),
        );
    }
}

/// Port of `_normalize_photo_id`.
pub fn normalize_photo_id(photo_id: Option<&str>, legacy_uuid: Option<&str>) -> Option<String> {
    let pid = photo_id.or(legacy_uuid)?.trim();
    if pid.is_empty() {
        None
    } else {
        Some(pid.to_string())
    }
}

/// `has_embedding` defaults to true when absent (matches
/// `get_all_image_ids`'s `metadata.get("has_embedding", True)`).
pub fn has_embedding(metadata: &Map<String, Value>) -> bool {
    metadata
        .get(HAS_EMBEDDING_FIELD)
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Whether a row's embedding came from another model than `current`. Vectors of
/// two models cannot be compared: their distance is a number without meaning.
/// A row that names no model counts as current.
pub fn embedding_is_outdated(metadata: &Map<String, Value>, current: &str) -> bool {
    has_embedding(metadata)
        && metadata
            .get(EMBEDDING_MODEL_FIELD)
            .and_then(Value::as_str)
            .is_some_and(|stored| stored != current)
}

/// Keys holding AI-generated metadata, cleared by /v1/photos/metadata/remove while
/// the photo stays indexed (port of AI_METADATA_KEYS).
///
/// `species_checked` is in here on purpose: clearing AI metadata has to mean
/// "recompute", and leaving the done-marker behind would make
/// `/v1/index/unprocessed` report the photo as finished forever.
pub const AI_METADATA_KEYS: [&str; 25] = [
    "title",
    "caption",
    "keywords",
    "alt_text",
    "model",
    "run_date",
    "tokens_used",
    "flattened_keywords",
    GENERATED_FIELDS_FIELD,
    GENERATED_RUN_FIELD,
    CUSTOM_FIELDS_FIELD,
    "edit_recipe",
    "edit_summary",
    "edit_warnings",
    "edit_model",
    "edit_provider",
    "edit_run_date",
    "species_taxonomy",
    "species_rank",
    "species_scientific_name",
    "species_common_name",
    "species_confidence",
    "species_alternatives",
    "species_checked",
    "species_model",
];

/// Puts the changes a run made to a photo's metadata onto the row as it is now.
///
/// `base` is the metadata the run started from and `ours` what it made of it.
/// Only the fields that differ between the two are written to `current`, so
/// whatever another request stored while the run was busy (an AI Edit recipe, a
/// keyword merge, another catalog's claim) stays.
pub fn apply_changes(
    base: &Map<String, Value>,
    ours: &Map<String, Value>,
    current: &mut Map<String, Value>,
) {
    for (key, value) in ours {
        if base.get(key) != Some(value) {
            current.insert(key.clone(), value.clone());
        }
    }
    for key in base.keys() {
        if !ours.contains_key(key) {
            current.remove(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn catalog_ids_roundtrip() {
        let mut m = Map::new();
        m.insert("catalog_ids".into(), json!("[\"b\", \"a\"]"));
        let ids = parse_catalog_ids(&m);
        assert_eq!(ids.len(), 2);
        assert_eq!(serialize_catalog_ids(&ids), "[\"a\",\"b\"]");

        // Plain-list form and garbage are tolerated.
        m.insert("catalog_ids".into(), json!(["x", ""]));
        assert_eq!(parse_catalog_ids(&m).len(), 1);
        m.insert("catalog_ids".into(), json!("not json"));
        assert!(parse_catalog_ids(&m).is_empty());
    }

    #[test]
    fn ensure_photo_metadata_stamps_identity() {
        let mut m = Map::new();
        ensure_photo_metadata("p1", &mut m);
        assert_eq!(m["photo_id"], json!("p1"));
        assert_eq!(m["uuid"], json!("p1"));

        // Existing legacy uuid is preserved.
        let mut m2 = Map::new();
        m2.insert("uuid".into(), json!("old-uuid"));
        ensure_photo_metadata("p1", &mut m2);
        assert_eq!(m2["uuid"], json!("old-uuid"));
    }

    #[test]
    fn has_embedding_defaults_true() {
        assert!(has_embedding(&Map::new()));
        let mut m = Map::new();
        m.insert("has_embedding".into(), json!(false));
        assert!(!has_embedding(&m));
    }

    #[test]
    fn normalize_photo_id_trims_and_falls_back() {
        assert_eq!(normalize_photo_id(Some(" a "), None), Some("a".into()));
        assert_eq!(normalize_photo_id(None, Some("u")), Some("u".into()));
        assert_eq!(normalize_photo_id(Some("  "), None), None);
        assert_eq!(normalize_photo_id(None, None), None);
    }

    #[test]
    fn only_a_runs_own_changes_reach_the_current_row() {
        let map = |v: serde_json::Value| v.as_object().unwrap().clone();
        let base = map(serde_json::json!({"title": "old", "species": "x", "kept": 1}));
        let ours = map(serde_json::json!({"title": "new", "kept": 1, "added": 2}));
        let mut current =
            map(serde_json::json!({"title": "old", "species": "x", "kept": 9, "recipe": "r"}));
        apply_changes(&base, &ours, &mut current);
        assert_eq!(
            current,
            map(serde_json::json!({"title": "new", "kept": 9, "added": 2, "recipe": "r"}))
        );
    }
}
