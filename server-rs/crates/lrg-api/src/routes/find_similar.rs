//! `/v1/search/similar` — port of `routes/search.py::find_similar_route` +
//! `services/chroma.py::find_similar_to_photo`/`find_similar_to_photo_by_clip`.

use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Json, Response};
use serde_json::{json, Map, Value};

use lrg_store::{meta, IMAGE_TABLE};

use crate::state::AppState;
use crate::vectors::cosine_distance;

pub fn router() -> axum::Router<Arc<AppState>> {
    axum::Router::new().route("/search/similar", axum::routing::post(find_similar))
}

fn phash_to_int(value: Option<&Value>) -> Option<u64> {
    let s = value?.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    u64::from_str_radix(s, 16).ok()
}

/// What a photo in scope is compared by.
struct Candidate {
    photo_id: String,
    phash: Option<u64>,
    /// `None` when either photo has no embedding, or they are from two models.
    clip_distance: Option<f64>,
    /// It has an embedding, but from another model.
    other_model: bool,
}

async fn find_similar(State(state): State<Arc<AppState>>, body: Option<Json<Value>>) -> Response {
    let data = body.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    let photo_id = data
        .get("photo_id")
        .or_else(|| data.get("uuid"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(photo_id) = photo_id else {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({"error": "Missing or invalid 'photo_id' in request body"})),
        )
            .into_response();
    };

    let scope_photo_ids: Option<HashSet<String>> = data
        .get("scope_photo_ids")
        .or_else(|| data.get("scope_uuids"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });
    let max_results = data
        .get("max_results")
        .and_then(Value::as_i64)
        .unwrap_or(100)
        .clamp(1, 2000) as usize;
    let phash_max_hamming = data
        .get("phash_max_hamming")
        .and_then(Value::as_i64)
        .unwrap_or(10)
        .clamp(0, 64) as u32;
    let use_clip = data
        .get("use_clip")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let similarity_mode = data
        .get("similarity_mode")
        .and_then(Value::as_str)
        .unwrap_or("phash")
        .to_lowercase();
    let catalog_id = data
        .get("catalog_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty());

    log::debug!(
        "find_similar: photo_id={photo_id} similarity_mode={similarity_mode} max_results={max_results} \
         phash_max_hamming={phash_max_hamming} use_clip={use_clip}"
    );

    let Some(store) = state.store() else {
        return Json(json!({"results": []})).into_response();
    };

    let not_indexed = || {
        Json(json!({
            "results": [],
            "warning": "This photo is not in the search index. Run 'Tag & Describe' first.",
        }))
        .into_response()
    };

    let target = match store.get(IMAGE_TABLE, &[photo_id.to_string()]).await {
        Ok(mut v) => v.pop(),
        Err(e) => {
            return (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response()
        }
    };
    let Some(target) = target else {
        return not_indexed();
    };
    if let Some(cid) = &catalog_id {
        if !meta::parse_catalog_ids(&target.metadata).contains(cid.as_str()) {
            return not_indexed();
        }
    }

    // Photos analyzed with another model than this one cannot be compared by
    // embedding.
    let model_of = |metadata: &Map<String, Value>| {
        metadata
            .get(meta::EMBEDDING_MODEL_FIELD)
            .and_then(Value::as_str)
            .unwrap_or(lrg_ml::siglip::MODEL_ID)
            .to_string()
    };
    let target_model = model_of(&target.metadata);
    let phash_of = |m: &Map<String, Value>| phash_to_int(m.get("cull_phash").or(m.get("phash")));

    let by_clip = similarity_mode == "clip";
    let target_emb = target.vector.as_deref().filter(|_| by_clip || use_clip);
    let mut candidates: Vec<Candidate> = Vec::new();
    let scan = store
        .for_each_row(
            IMAGE_TABLE,
            target_emb.is_some(),
            &[
                meta::CATALOG_IDS_FIELD,
                meta::EMBEDDING_MODEL_FIELD,
                "cull_phash",
                "phash",
            ],
            |id, vector, m| {
                let in_scope = match &scope_photo_ids {
                    Some(ids) => ids.contains(id),
                    None => catalog_id
                        .as_ref()
                        .is_none_or(|cid| meta::parse_catalog_ids(&m).contains(cid.as_str())),
                };
                if id == photo_id || !in_scope {
                    return;
                }
                let comparable = model_of(&m) == target_model;
                candidates.push(Candidate {
                    photo_id: id.to_string(),
                    phash: phash_of(&m),
                    clip_distance: target_emb
                        .zip(vector)
                        .filter(|_| comparable)
                        .map(|(a, b)| cosine_distance(a, b)),
                    other_model: vector.is_some() && !comparable,
                });
            },
        )
        .await;
    if let Err(e) = scan {
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response();
    }

    if by_clip {
        if target_emb.is_none() {
            return Json(json!({
                "results": [],
                "warning": "This photo has no image embedding. Run 'Tag & Describe' with embeddings enabled.",
            }))
            .into_response();
        }
        let skipped = candidates.iter().filter(|c| c.other_model).count();
        let mut scored: Vec<(String, f64)> = candidates
            .into_iter()
            .filter_map(|c| Some((c.photo_id, c.clip_distance?)))
            .collect();
        scored.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
        scored.truncate(max_results);
        let results: Vec<Value> = scored
            .into_iter()
            .map(|(pid, d)| json!({"photo_id": pid, "phash_distance": null, "clip_distance": d}))
            .collect();
        log::debug!("find_similar: returning {} results", results.len());
        let mut answer = json!({"results": results});
        if skipped > 0 {
            answer["warning"] = json!(format!(
                "{skipped} photo(s) were left out because they and this photo were analyzed \
                 with different versions of the AI search model. Run 'Tag & Describe Photos' \
                 on the older ones again to compare them."
            ));
        }
        return Json(answer).into_response();
    }

    // Default: pHash mode, optionally re-ranked by CLIP distance.
    let target_phash = phash_of(&target.metadata);
    let Some(target_phash) = target_phash else {
        return Json(json!({
            "results": [],
            "warning": "This photo has no perceptual hash. Run 'Tag & Describe' first.",
        }))
        .into_response();
    };
    let mut results: Vec<(String, u32, Option<f64>)> = candidates
        .into_iter()
        .filter_map(|c| {
            let phash_dist = (target_phash ^ c.phash?).count_ones();
            // Only the order among equal hashes rests on the distance, so a
            // photo that cannot be compared just sorts last there.
            (phash_dist <= phash_max_hamming).then_some((c.photo_id, phash_dist, c.clip_distance))
        })
        .collect();
    results.sort_by(|a, b| {
        a.1.cmp(&b.1).then(
            a.2.unwrap_or(f64::INFINITY)
                .partial_cmp(&b.2.unwrap_or(f64::INFINITY))
                .unwrap(),
        )
    });
    results.truncate(max_results);
    let out: Vec<Value> = results
        .into_iter()
        .map(|(pid, phash_dist, clip_dist)| json!({"photo_id": pid, "phash_distance": phash_dist, "clip_distance": clip_dist}))
        .collect();
    log::debug!("find_similar: returning {} results", out.len());
    Json(json!({"results": out})).into_response()
}
