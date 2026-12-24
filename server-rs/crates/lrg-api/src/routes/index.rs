//! Index blueprint (M2 subset) — port of `routes/index.py`: /get,
//! /v1/photos/ids, /v1/photos/remove, /v1/photos/metadata/remove. The upload/indexing endpoints
//! arrive with the ML pipeline in M4-M6.

use std::sync::Arc;

use axum::{
    extract::{Multipart, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Map, Value};

use lrg_providers::custom_fields::parse_fields;
use lrg_store::{cleanup, meta, StoreRecord, FACE_TABLE, IMAGE_TABLE};

use crate::custom_answers;
use crate::state::AppState;
use crate::text_fields::TextFields;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/photos/lookup", post(get_photo_data))
        .route("/photos/thumbnail", get(get_thumbnail).post(put_thumbnail))
        .route("/photos/thumbnails/missing", post(missing_thumbnails))
        .route("/photos/ids", get(get_ids))
        .route("/photos/remove", post(remove_image))
        .route("/photos/metadata/remove", post(remove_metadata))
        .route("/photos/catalogs/claim", post(sync_claim))
        .route("/photos/catalogs/cleanup", post(sync_cleanup))
        .route("/index/unprocessed", post(check_unprocessed))
}

/// Port of `get_photo_ids_needing_processing` + the option subset that
/// matters for the delta check (tasks, regenerate_metadata, catalog_id).
///
/// With `text_fields` (the text the run would generate), the answer also has
/// `text_gaps`: the photos that have some text but not all of those fields, and
/// which ones they lack. They are reported apart from `photo_ids` because
/// filling them is the user's call: each costs a model request, for a photo an
/// ordinary run leaves alone. `no_text` lists the photos with no text at all;
/// the plugin needs it to foresee which of them will have some once it imports
/// Lightroom's metadata, which it does before the run when asked to.
async fn check_unprocessed(
    State(state): State<Arc<AppState>>,
    body: Option<Json<Value>>,
) -> Response {
    let data = body.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    let photo_ids: Vec<String> = data
        .get("photo_ids")
        .or_else(|| data.get("uuids"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .filter_map(|s| meta::normalize_photo_id(Some(s), None))
                .collect()
        })
        .unwrap_or_default();
    if photo_ids.is_empty() {
        return Json(json!({"photo_ids": [], "uuids": [], "text_gaps": {}, "no_text": []}))
            .into_response();
    }

    // tasks: JSON array, comma string, or list; default ["embeddings"].
    let tasks: Vec<String> = match data.get("tasks") {
        Some(Value::String(s)) if !s.is_empty() => {
            if s.starts_with('[') {
                serde_json::from_str::<Vec<String>>(s)
                    .unwrap_or_else(|_| s.split(',').map(|t| t.trim().to_string()).collect())
            } else {
                s.split(',').map(|t| t.trim().to_string()).collect()
            }
        }
        Some(Value::Array(list)) if !list.is_empty() => list
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => vec!["embeddings".to_string()],
    };
    let has_task = |t: &str| tasks.iter().any(|x| x == t);
    let compute_embeddings = has_task("embeddings");
    let compute_metadata = has_task("metadata");
    let compute_faces = has_task("faces");
    let compute_species = has_task("species");
    // The fast cull ingest. Deliberately does not set `compute_faces`: that
    // pass writes no FACE_TABLE rows (it has no identity embedding), so keying
    // off stored faces would report every cull-processed photo as outstanding
    // forever. It has its own completion flag below.
    let compute_cull = has_task("cull");
    // Scoring a photo's aesthetic rides along with both indexing tasks that
    // read the pixels (see `index_upload::parse_options`), and can be asked for
    // alone.
    let compute_aesthetic = has_task("aesthetic") || compute_embeddings || compute_cull;
    let any_task =
        compute_embeddings || compute_metadata || compute_faces || compute_cull || compute_species;

    let regenerate_metadata = data
        .get("regenerate_metadata")
        .or_else(|| data.get("regenerateMetadata"))
        .map(|v| match v {
            Value::String(s) => s.to_lowercase() == "true",
            Value::Bool(b) => *b,
            other => other.to_string().to_lowercase() == "true",
        })
        .unwrap_or(true);
    let catalog_id = data
        .get("catalog_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let wanted_text = data
        .get("text_fields")
        .and_then(Value::as_array)
        .filter(|_| compute_metadata && !regenerate_metadata)
        .map(|names| TextFields::from_names(names.iter().filter_map(Value::as_str)))
        .unwrap_or_default();

    let custom_fields = match data.get("custom_fields") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(s)) => parse_fields(s),
        Some(other) => parse_fields(&other.to_string()),
    };
    let custom_fields = match custom_fields {
        Ok(fields) => fields,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response(),
    };
    // A run with custom fields only (`text_fields` is there and empty) must
    // not wait for text it never writes.
    let wants_text = custom_fields.is_empty()
        || data
            .get("text_fields")
            .and_then(Value::as_array)
            .is_none_or(|names| !names.is_empty());

    // Which taxonomy head is on disk right now. `None` until BioCLIP has
    // loaded once this process, in which case there is nothing to compare
    // against and stored results are taken at face value — the alternative
    // would re-queue the whole catalog on every server restart.
    let current_species_model = state.bioclip.model_id();
    // Which embedding function this build writes. A compile-time constant, like
    // the detector/recognizer pair below and unlike the BioCLIP head above.
    let current_embedding_model = state.siglip.model_id();
    // Which scoring function this build writes, and whether it can write one at
    // all: a photo cannot be brought up to date by a model that is not on disk,
    // so without it nothing is re-queued for the score — the plug-in tells the
    // user the model is missing rather than offering the same run forever.
    let current_aesthetic_model = state.aesthetic.model_id();
    let aesthetic_available = state.aesthetic.is_cached();
    // The genre is made from the stored embedding with prompts the search model
    // embeds, so there is nothing to bring up to date without that model.
    let genre_available = state.siglip.is_cached();
    // Eye state, smile and gaze: only worth asking for when their model is on
    // disk, like the aesthetic score.
    let face_state_available = state.face_state.is_cached();
    // The subject and focus on it, likewise only once its model is on disk.
    let subject_available = state.subject.is_cached();
    // Which detector/recognizer pair this build writes. A compile-time
    // constant rather than something read off disk, unlike the BioCLIP head
    // above — see `lrg_ml::faces::MODEL_ID`.
    let current_face_model = state.face.model_id();
    // A missing search-page preview (`crate::thumbnails`) deliberately does
    // not make a photo outstanding: the cull pre-flight and the agent's
    // indexing command ask this route too, and would then offer to prepare
    // photos that lack nothing they need. Any run that sends the photo writes
    // its preview; the search page tells the user which run that is.

    let Some(store) = state.store() else {
        // No store bound: everything needs processing (matches empty existing).
        let no_text: &[String] = if wanted_text.is_empty() {
            &[]
        } else {
            &photo_ids
        };
        return Json(json!({
            "photo_ids": photo_ids, "uuids": photo_ids, "text_gaps": {}, "no_text": no_text,
        }))
        .into_response();
    };

    let result: Result<_, String> = async {
        // Single batch query replaces N individual gets (get_images_batch).
        let mut existing: Map<String, Value> = Map::new();
        let mut text_gaps: Map<String, Value> = Map::new();
        let mut with_text: std::collections::HashSet<String> = Default::default();
        for (id, m) in store
            .get_meta(IMAGE_TABLE, &photo_ids)
            .await
            .map_err(|e| e.to_string())?
        {
            // Before the catalog filter: the indexing routes look at the row
            // whichever catalogs it is in, so a photo this catalog does not
            // have yet is filled, not generated from scratch.
            let stored_text = TextFields::stored_in(&m);
            let missing = wanted_text.without(stored_text);
            if !stored_text.is_empty() {
                with_text.insert(id.clone());
                if !missing.is_empty() {
                    text_gaps.insert(id.clone(), json!(missing.names()));
                }
            }
            if let Some(cat) = catalog_id {
                if !meta::parse_catalog_ids(&m).contains(cat) {
                    continue;
                }
            }
            existing.insert(id, Value::Object(m));
        }

        let mut faces_checked: std::collections::HashSet<String> = Default::default();
        if compute_faces && !regenerate_metadata {
            let wanted: std::collections::HashSet<&str> =
                photo_ids.iter().map(String::as_str).collect();
            // Photos with stored faces: face ids are always `{photo_id}_{n}`,
            // so an id-only scan (no metadata decode, no base64 thumbnails)
            // is enough to know which wanted photos have one.
            for id in store
                .scan_ids(FACE_TABLE)
                .await
                .map_err(|e| e.to_string())?
            {
                if let Some((pid, _)) = id.rsplit_once('_') {
                    if wanted.contains(pid) {
                        faces_checked.insert(pid.to_string());
                    }
                }
            }
            // ...plus photos flagged faces_checked (no faces found).
            for (id, obj) in &existing {
                if obj
                    .get("faces_checked")
                    .is_some_and(|v| v.as_bool().unwrap_or(false) || v == "true")
                {
                    faces_checked.insert(id.clone());
                }
            }
            // A photo is done for `faces` only if it was checked *by the models
            // this build runs*. Swapping the detector/recognizer pair — as the
            // move off InsightFace's buffalo_l did — leaves 512-d embeddings
            // that are the right shape and the wrong space, and no shape check
            // downstream can tell. Dropping those photos back out of
            // `faces_checked` is what re-derives them; the rows themselves stay
            // put until detection replaces them, per the store's no-delete rule.
            faces_checked.retain(|id| {
                existing
                    .get(id)
                    .and_then(Value::as_object)
                    .and_then(|m| m.get("face_model"))
                    .and_then(Value::as_str)
                    == Some(current_face_model)
            });
        }

        let needing: Vec<String> = photo_ids
            .iter()
            .filter(|pid| {
                let m = existing
                    .get(*pid)
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let has_flag = |k: &str| {
                    m.get(k).is_some_and(|v| match v {
                        Value::String(s) => !s.is_empty(),
                        Value::Bool(b) => *b,
                        Value::Null => false,
                        _ => true,
                    })
                };
                // A stored embedding only compares against the function that
                // produced it, so an identity that is present and different
                // re-queues the photo. An identity that is *absent* is taken as
                // current: a row that predates the field cannot be checked
                // either way, and re-embedding a whole catalog on the first run
                // after an upgrade is not something to do on a maybe.
                let embedding_model_current = match m.get("embedding_model").and_then(Value::as_str)
                {
                    Some(stored) => stored == current_embedding_model,
                    None => true,
                };
                let needs_embedding = compute_embeddings
                    && (regenerate_metadata
                        || !has_flag("has_embedding")
                        || !embedding_model_current);
                let aesthetic_current = has_flag(meta::AESTHETIC_SCORE_FIELD)
                    && m.get(meta::AESTHETIC_MODEL_FIELD).and_then(Value::as_str)
                        == Some(current_aesthetic_model);
                let needs_aesthetic = compute_aesthetic
                    && aesthetic_available
                    && (regenerate_metadata || !aesthetic_current);
                // A genre from another version of the genre list (or none yet)
                // is brought up to date from the stored embedding. A photo with
                // no embedding is already queued by `needs_embedding`.
                let genre_current = has_flag(meta::GENRE_FIELD)
                    && m.get(meta::GENRE_VERSION_FIELD).and_then(Value::as_str)
                        == Some(lrg_ml::genre::VERSION);
                let needs_genre = (compute_embeddings || compute_aesthetic)
                    && genre_available
                    && has_flag("has_embedding")
                    && embedding_model_current
                    && !genre_current;
                let needs_metadata = compute_metadata
                    && (regenerate_metadata
                        || (wants_text && TextFields::stored_in(&m).is_empty())
                        || !custom_answers::unanswered(&custom_fields, Some(&m), false).is_empty());
                // A photo with faces whose readings are missing or from an older
                // analysis goes through the face pass again once the model is on
                // disk. Person assignments carry over, and this is how a catalog
                // indexed earlier gets what People's filters ask about.
                let needs_face_state = face_state_available
                    && super::index_upload::faces_detected(&m) > 0
                    && (!lrg_analysis::grouping::face_state_is_current(&m)
                        || has_flag("face_rows_behind"));
                let needs_faces = compute_faces
                    && (regenerate_metadata || !faces_checked.contains(*pid) || needs_face_state);
                let needs_cull_phash = any_task && (regenerate_metadata || !has_flag("cull_phash"));
                // `cull_faces_present` is legitimately `false` for a photo with
                // no faces, so completion is "the key exists", not "it is
                // truthy" — otherwise every faceless photo would be reported as
                // outstanding on every run.
                let needs_cull_faces =
                    compute_cull && (regenerate_metadata || !m.contains_key("cull_faces_present"));
                // A photo prepared for culling before the fast path sent a
                // capture time has signals but no date, and groups wrongly.
                // Re-preparing fills it in from the plugin or the file's EXIF;
                // `capture_time_unknown` marks the ones where neither had it,
                // so they are not asked for again on every run.
                let needs_cull_time = compute_cull
                    && !m.contains_key("capture_time")
                    && !has_flag("capture_time_unknown");
                // A photo with faces prepared before eye and face focus were
                // measured is measured once more; one that went through the
                // pass carries the version marker even when its faces were
                // too small to measure, so it is not asked for again.
                let needs_cull_focus = compute_cull
                    && m.get("cull_face_count")
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
                        > 0
                    && !m.contains_key(lrg_analysis::grouping::FOCUS_VERSION_KEY);
                // Likewise the face state, once its model is downloaded.
                let needs_cull_face_state = compute_cull
                    && face_state_available
                    && m.get("cull_face_count")
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
                        > 0
                    && !lrg_analysis::grouping::face_state_is_current(&m);
                // A photo prepared before the subject pass existed, or by
                // another version of it, has its subject found and measured
                // once the model is on disk. One with no subject carries the
                // version too, so it is not asked for again.
                // Its faces too, once the subject is known: they were counted
                // before the subject told them from the bystanders.
                let needs_cull_subject = compute_cull
                    && subject_available
                    && (!lrg_analysis::grouping::subject_is_current(&m)
                        || m.get("cull_subject_model").and_then(Value::as_str)
                            != Some(lrg_ml::subject::MODEL_ID)
                        || (super::index_upload::faces_detected(&m) > 0
                            && m.get(super::index_upload::FACE_SUBJECT_KEY)
                                != m.get(lrg_analysis::grouping::SUBJECT_VERSION_KEY)));
                // A photo measured before a culling metric existed (grain at
                // full working size, version 2) is prepared once more; one
                // that had nothing flat to measure carries the version and is
                // not asked for again.
                let needs_cull_noise = compute_cull
                    && m.get("cull_metrics_version")
                        .and_then(Value::as_i64)
                        .unwrap_or(1)
                        < lrg_imaging::metrics::METRICS_VERSION;
                // A photo is done for `species` only if it was checked *and*
                // checked by the head currently on disk. Widening the taxa
                // whitelist changes what BioCLIP can answer, so results from an
                // older head have to be re-derived rather than trusted.
                let species_head_current = match current_species_model.as_deref() {
                    Some(current) => {
                        m.get("species_model").and_then(Value::as_str) == Some(current)
                    }
                    None => true,
                };
                let needs_species = compute_species
                    && (regenerate_metadata
                        || !has_flag("species_checked")
                        || !species_head_current);
                needs_embedding
                    || needs_aesthetic
                    || needs_genre
                    || needs_metadata
                    || needs_faces
                    || needs_cull_phash
                    || needs_cull_faces
                    || needs_cull_time
                    || needs_cull_focus
                    || needs_cull_face_state
                    || needs_cull_subject
                    || needs_cull_noise
                    || needs_species
            })
            .cloned()
            .collect();
        let no_text: Vec<String> = photo_ids
            .iter()
            .filter(|id| !wanted_text.is_empty() && !with_text.contains(*id))
            .cloned()
            .collect();
        Ok((needing, text_gaps, no_text))
    }
    .await;

    match result {
        Ok((needing, text_gaps, no_text)) => {
            log::info!(
                "check-unprocessed: {} of {} photos need processing, {} lack some text",
                needing.len(),
                photo_ids.len(),
                text_gaps.len()
            );
            Json(json!({
                "photo_ids": needing, "uuids": needing, "text_gaps": text_gaps, "no_text": no_text,
            }))
            .into_response()
        }
        Err(e) => {
            log::error!("check-unprocessed failed: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e, "results": null, "warning": null})),
            )
                .into_response()
        }
    }
}

/// Port of `chroma_service.sync_claim`: add catalog_id to each photo's
/// catalog_ids (claim existing backend photos for this catalog).
async fn sync_claim(State(state): State<Arc<AppState>>, body: Option<Json<Value>>) -> Response {
    let data = body.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    let catalog_id = data
        .get("catalog_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(catalog_id) = catalog_id else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "catalog_id is required"})),
        )
            .into_response();
    };
    let Some(photo_ids) = data.get("photo_ids").and_then(Value::as_array) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "photo_ids must be a list"})),
        )
            .into_response();
    };
    log::info!(
        "sync/claim request: catalog_id={catalog_id}, photo_ids count={}",
        photo_ids.len()
    );

    // Deduplicate (virtual copies share a file-based id), preserve order.
    let mut seen = std::collections::HashSet::new();
    let unique: Vec<String> = photo_ids
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && seen.insert(s.to_string()))
        .map(str::to_string)
        .collect();

    let Some(store) = state.store() else {
        return Json(json!({"status": "ok", "claimed": 0, "errors": 0})).into_response();
    };

    let mut claimed = 0usize;
    let mut errors = 0usize;
    for chunk in unique.chunks(200) {
        let result: Result<usize, String> = async {
            let mut records = store
                .get(IMAGE_TABLE, chunk)
                .await
                .map_err(|e| e.to_string())?;
            for record in &mut records {
                let mut ids_set = meta::parse_catalog_ids(&record.metadata);
                ids_set.insert(catalog_id.to_string());
                record.metadata.insert(
                    meta::CATALOG_IDS_FIELD.into(),
                    Value::String(meta::serialize_catalog_ids(&ids_set)),
                );
                let id = record.id.clone();
                meta::ensure_photo_metadata(&id, &mut record.metadata);
            }
            let n = records.len();
            store
                .upsert(IMAGE_TABLE, &records)
                .await
                .map_err(|e| e.to_string())?;
            Ok(n)
        }
        .await;
        match result {
            Ok(n) => claimed += n,
            Err(e) => {
                log::warn!("sync_claim batch failed: {e}");
                errors += chunk.len();
            }
        }
    }
    Json(json!({"status": "ok", "claimed": claimed, "errors": errors})).into_response()
}

/// The index cleanup (see `lrg_store::cleanup`): `photo_ids` is every photo
/// in the catalog, and the catalog lets go of the photos it no longer has.
/// Photos left in no catalog are deleted for good after the grace period;
/// photos that came back get their data back.
///
/// Letting go of more than half of what the catalog has indexed is refused
/// with a 409 that changes nothing, unless `confirm_large_removal` is set —
/// see `CleanupPlan::is_large_removal`.
async fn sync_cleanup(State(state): State<Arc<AppState>>, body: Option<Json<Value>>) -> Response {
    let data = body.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    let catalog_id = data
        .get("catalog_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(catalog_id) = catalog_id else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "catalog_id is required"})),
        )
            .into_response();
    };
    let photo_ids = data.get("photo_ids");
    if photo_ids.is_some_and(|v| !v.is_null() && !v.is_array()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "photo_ids must be a list or omit for empty"})),
        )
            .into_response();
    }
    let inventory: std::collections::HashSet<String> = photo_ids
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let confirmed = data
        .get("confirm_large_removal")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let Some(store) = state.store() else {
        return Json(json!({
            "status": "ok", "checked": 0, "disassociated": 0, "orphaned": 0,
            "readopted": 0, "purged": 0, "waiting": 0, "next_purge_at": null,
            "grace_days": cleanup::ORPHAN_GRACE_DAYS, "warnings": [],
        }))
        .into_response();
    };

    let now = chrono::Utc::now().timestamp();
    let rows = match store.scan_meta(IMAGE_TABLE).await {
        Ok(rows) => rows,
        Err(e) => {
            log::error!("Index cleanup failed: {e}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    let plan = cleanup::plan(rows, catalog_id, &inventory, now);

    if plan.is_large_removal() && !confirmed {
        log::warn!(
            "Index cleanup for {catalog_id} held back: {} of {} indexed photos are not in the \
             catalog's inventory of {}",
            plan.release.len(),
            plan.indexed,
            inventory.len()
        );
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": format!(
                    "{} of the {} photos indexed for this catalog are no longer in it. \
                     Nothing was removed: confirm the cleanup to remove them from the index.",
                    plan.release.len(),
                    plan.indexed
                ),
                "needs_confirmation": true,
                "would_disassociate": plan.release.len(),
                "checked": plan.indexed,
            })),
        )
            .into_response();
    }

    match cleanup::apply(&store, catalog_id, &plan, now).await {
        Ok(outcome) => {
            // The purged photos' previews go with them. Only those whose row
            // is really gone: a purge candidate that some catalog re-adopted
            // between the scan and the purge is kept, and so is its preview.
            if outcome.purged > 0 {
                if let Some(root) = state.lance_root() {
                    let still_there: std::collections::HashSet<String> = store
                        .get_meta(IMAGE_TABLE, &plan.purge)
                        .await
                        .map(|rows| rows.into_iter().map(|(id, _)| id).collect())
                        .unwrap_or_else(|_| plan.purge.iter().cloned().collect());
                    let gone: Vec<String> = plan
                        .purge
                        .iter()
                        .filter(|id| !still_there.contains(*id))
                        .cloned()
                        .collect();
                    for (id, e) in crate::thumbnails::delete(&root, &gone) {
                        // Not reported: a stray preview costs ~13 KB of disk
                        // and nothing the user can see.
                        log::warn!("Could not delete the preview of purged photo {id}: {e}");
                    }
                }
            }
            let waiting = plan.waiting + outcome.orphaned;
            // The next purge is due one grace period after the oldest stamp
            // still waiting; rows stamped by this run are the newest there are.
            let oldest = match (plan.oldest_waiting, outcome.orphaned > 0) {
                (Some(at), _) => Some(at),
                (None, true) => Some(now),
                (None, false) => None,
            };
            let next_purge_at = oldest.map(|at| at + cleanup::ORPHAN_GRACE_SECS);
            log::info!(
                "Index cleanup for {catalog_id}: {} of {} indexed photos released ({} now in no \
                 catalog), {} re-adopted, {} purged, {waiting} waiting",
                outcome.released,
                plan.indexed,
                outcome.orphaned,
                outcome.readopted,
                outcome.purged
            );
            Json(json!({
                "status": "ok",
                "checked": plan.indexed,
                "disassociated": outcome.released,
                "orphaned": outcome.orphaned,
                "readopted": outcome.readopted,
                "purged": outcome.purged,
                "waiting": waiting,
                "next_purge_at": next_purge_at,
                "grace_days": cleanup::ORPHAN_GRACE_DAYS,
                "warnings": outcome.warnings,
            }))
            .into_response()
        }
        Err(e) => {
            log::error!("Index cleanup failed: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response()
        }
    }
}

#[derive(serde::Deserialize)]
struct ThumbnailQuery {
    photo_id: Option<String>,
}

/// The photo's stored preview (`crate::thumbnails`) as `image/jpeg`.
///
/// A 404 with `error_code: "no_thumbnail"` for a photo that has none — indexed
/// before previews were stored, or not indexed at all. The search page shows a
/// placeholder for those and counts them, so it is an answer, not a failure.
async fn get_thumbnail(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ThumbnailQuery>,
) -> Response {
    let Some(photo_id) = meta::normalize_photo_id(query.photo_id.as_deref(), None) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "photo_id is required"})),
        )
            .into_response();
    };
    let jpeg = state
        .lance_root()
        .and_then(|root| crate::thumbnails::read(&root, &photo_id));
    match jpeg {
        Some(bytes) => (
            [
                (axum::http::header::CONTENT_TYPE, "image/jpeg"),
                // Private: it is a picture from the user's catalog. Short:
                // a re-index replaces it.
                (axum::http::header::CACHE_CONTROL, "private, max-age=300"),
            ],
            bytes,
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "No preview is stored for this photo. Run Help > Add Missing Search Previews in Lightroom to add one.",
                "error_code": "no_thumbnail",
            })),
        )
            .into_response(),
    }
}

/// Which indexed photos have no search-page preview (`crate::thumbnails`).
///
/// Photos indexed before previews were stored have every signal but no
/// picture, and nothing in `/v1/index/unprocessed` asks for one (see the note
/// there). This is the question the plug-in's "Add Missing Search Previews"
/// asks instead, before it renders anything: `photo_ids` narrows it to those
/// photos (the selection), its absence means every photo of `catalog_id` (or
/// of the database). Photos that are not indexed are never listed — a preview
/// belongs to an index row, and `POST /v1/photos/thumbnail` refuses one
/// without it.
async fn missing_thumbnails(
    State(state): State<Arc<AppState>>,
    body: Option<Json<Value>>,
) -> Response {
    let data = body.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    let catalog_id = data
        .get("catalog_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let wanted: Option<Vec<String>> = match data.get("photo_ids") {
        None | Some(Value::Null) => None,
        Some(Value::Array(list)) => Some(
            list.iter()
                .filter_map(Value::as_str)
                .filter_map(|s| meta::normalize_photo_id(Some(s), None))
                .collect(),
        ),
        Some(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "photo_ids must be a list, or left out for every photo"})),
            )
                .into_response()
        }
    };

    let (Some(store), Some(root)) = (state.store(), state.lance_root()) else {
        return Json(json!({"photo_ids": [], "indexed": 0, "missing": 0})).into_response();
    };
    let rows = match &wanted {
        Some(ids) if ids.is_empty() => Ok(Vec::new()),
        Some(ids) => store.get_meta(IMAGE_TABLE, ids).await,
        None => store.scan_meta(IMAGE_TABLE).await,
    };
    let rows = match rows {
        Ok(rows) => rows,
        Err(e) => {
            log::error!("Listing photos without a preview failed: {e}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };

    let indexed: Vec<String> = rows
        .into_iter()
        .filter(|(_, m)| catalog_id.is_none_or(|cat| meta::parse_catalog_ids(m).contains(cat)))
        .map(|(id, _)| id)
        .collect();
    // A stat per photo: about a second per 100,000 on a local disk, which is
    // what one press of the button costs — not something the page polls.
    let missing: Vec<String> = indexed
        .iter()
        .filter(|id| !crate::thumbnails::exists(&root, id))
        .cloned()
        .collect();
    log::info!(
        "Search previews: {} of {} indexed photo(s) have none",
        missing.len(),
        indexed.len()
    );
    Json(json!({
        "photo_ids": missing,
        "indexed": indexed.len(),
        "missing": missing.len(),
    }))
    .into_response()
}

/// Stores the search-page preview of an already indexed photo from an image
/// the plug-in rendered (multipart: `photo_id` and `image`).
///
/// The image is scaled down to the same size indexing stores
/// (`lrg_imaging::convert::THUMBNAIL_LONG_EDGE`), so the plug-in can send
/// whatever Lightroom hands it — a cached preview or a small export — without
/// knowing that size. Nothing else about the photo is touched: this is how
/// photos indexed before previews existed get one without being indexed again.
///
/// A photo with no index row is refused (`error_code: "not_indexed"`): the
/// preview would have no photo to belong to, and nothing would ever delete it.
async fn put_thumbnail(State(state): State<Arc<AppState>>, mut multipart: Multipart) -> Response {
    let bad_request =
        |msg: String| (StatusCode::BAD_REQUEST, Json(json!({"error": msg}))).into_response();
    let form = match crate::routes::route_util::parse_multipart(&mut multipart).await {
        Ok(form) => form.into_single_photo(),
        Err(e) => return bad_request(e),
    };
    let Some(photo_id) = form
        .photo_ids
        .first()
        .and_then(|id| meta::normalize_photo_id(Some(id), None))
    else {
        return bad_request("photo_id is required".to_string());
    };
    let Some(image_bytes) = form.image_bytes.filter(|b| !b.is_empty()) else {
        return bad_request("an image part is required".to_string());
    };
    let (Some(store), Some(root)) = (state.store(), state.lance_root()) else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "No database is open. Restart the backend from Plug-in Manager and try again."})),
        )
            .into_response();
    };

    match store
        .get_meta(IMAGE_TABLE, std::slice::from_ref(&photo_id))
        .await
    {
        Ok(rows) if rows.is_empty() => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "error": "This photo is not indexed, so it gets its preview when Analyze & Index Photos runs on it.",
                    "error_code": "not_indexed",
                })),
            )
                .into_response();
        }
        Ok(_) => {}
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response()
        }
    }

    let encoded = tokio::task::spawn_blocking(move || {
        let decoded = image::load_from_memory(&image_bytes)
            .map_err(|e| format!("could not decode the image: {e}"))?
            .to_rgb8();
        let (width, height) = (decoded.width(), decoded.height());
        lrg_imaging::convert::thumbnail_jpeg(
            decoded.as_raw(),
            width,
            height,
            lrg_imaging::convert::THUMBNAIL_LONG_EDGE,
            lrg_imaging::convert::THUMBNAIL_JPEG_QUALITY,
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("preview task failed: {e}"))
    .and_then(|r| r);
    let jpeg = match encoded {
        Ok(jpeg) => jpeg,
        Err(e) => return bad_request(e),
    };
    if let Err(e) = crate::thumbnails::write(&root, &photo_id, &jpeg) {
        log::error!("Photo {photo_id}: could not save its preview: {e}");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("The preview could not be saved: {e}")})),
        )
            .into_response();
    }
    log::debug!("Photo {photo_id}: preview stored ({} bytes)", jpeg.len());
    Json(json!({"status": "success", "photo_id": photo_id})).into_response()
}

fn body_photo_id(body: &Option<Json<Value>>) -> Option<String> {
    let data = body.as_ref()?.0.as_object()?;
    meta::normalize_photo_id(
        data.get("photo_id").and_then(Value::as_str),
        data.get("uuid").and_then(Value::as_str),
    )
}

async fn remove_image(State(state): State<Arc<AppState>>, body: Option<Json<Value>>) -> Response {
    log::info!("Remove request received");
    let Some(photo_id) = body_photo_id(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "No photo_id provided"})),
        )
            .into_response();
    };

    let Some(store) = state.store() else {
        // Python: collection is None -> delete is a silent no-op -> success.
        return Json(json!({"status": "removed", "photo_id": photo_id, "uuid": photo_id}))
            .into_response();
    };

    let result: Result<(), String> = async {
        let ids = [photo_id.clone()];
        store
            .delete(IMAGE_TABLE, &ids)
            .await
            .map_err(|e| e.to_string())?;
        // delete_faces_by_photo_uuid: face ids are always `{photo_id}_{n}`
        // (index_upload.rs stamps both photo_id and photo_uuid to the same
        // value), so a prefix delete finds them without a full-table
        // scan_meta — see Store::delete_by_id_prefix for why that scan
        // (decoding every face's metadata, including its base64 thumbnail,
        // on every call) was a real memory-growth hazard.
        let _ = store
            .delete_by_id_prefix(FACE_TABLE, &format!("{photo_id}_"))
            .await;
        if let Some(root) = state.lance_root() {
            for (id, e) in crate::thumbnails::delete(&root, std::slice::from_ref(&photo_id)) {
                log::warn!("Could not delete the preview of {id}: {e}");
            }
        }
        Ok(())
    }
    .await;

    match result {
        Ok(()) => {
            log::info!("Image ID {photo_id} removed (including face embeddings).");
            Json(json!({"status": "removed", "photo_id": photo_id, "uuid": photo_id}))
                .into_response()
        }
        Err(e) => {
            log::error!("Error removing image {photo_id}: {e}");
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "photo_id not found or error during removal"})),
            )
                .into_response()
        }
    }
}

/// The stored keys behind the `fields` of `/v1/photos/metadata/remove`.
fn keys_of_fields(fields: &Value) -> Result<Vec<&'static str>, String> {
    const ALLOWED: &str = "title, caption, alt_text, keywords, species, custom_fields";
    let names = fields
        .as_array()
        .ok_or_else(|| format!("fields must be a list of: {ALLOWED}"))?;
    let mut keys = Vec::new();
    for name in names {
        match name.as_str() {
            Some("title") => keys.push("title"),
            Some("caption") => keys.push("caption"),
            Some("alt_text") => keys.push("alt_text"),
            Some("keywords") => keys.extend(["keywords", "flattened_keywords"]),
            // Not removed as a whole: see `custom_answers::discard_last_run`.
            Some("custom_fields") => {}
            Some("species") => keys.extend(super::index_upload::SPECIES_TASK_FIELDS),
            _ => return Err(format!("unknown field {name}; use: {ALLOWED}")),
        }
    }
    Ok(keys)
}

async fn remove_metadata(
    State(state): State<Arc<AppState>>,
    body: Option<Json<Value>>,
) -> Response {
    log::info!("Remove metadata request received");
    let Some(photo_id) = body_photo_id(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "No photo_id provided"})),
        )
            .into_response();
    };

    let not_found = || {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "photo_id not found"})),
        )
            .into_response()
    };
    let Some(store) = state.store() else {
        return not_found();
    };

    // `fields` narrows the removal to what the user turned down, so text the
    // photo had before this run survives a discard.
    let keys = match body.as_ref().and_then(|Json(v)| v.get("fields")) {
        None | Some(Value::Null) => meta::AI_METADATA_KEYS.to_vec(),
        Some(fields) => match keys_of_fields(fields) {
            Ok(keys) => keys,
            Err(e) => {
                return (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response();
            }
        },
    };

    let discard_answers = body
        .as_ref()
        .and_then(|Json(v)| v.get("fields"))
        .and_then(Value::as_array)
        .is_some_and(|names| names.iter().any(|n| n == "custom_fields"));

    let clear_table = |record: StoreRecord| {
        let mut metadata = record.metadata;
        let generated = TextFields::generated_in(&metadata);
        if discard_answers {
            custom_answers::discard_last_run(&mut metadata);
        }
        for key in &keys {
            metadata.remove(*key);
        }
        // Narrowed, not dropped: another photo on the same row (a virtual
        // copy) may still be waiting for its review.
        if metadata.contains_key(meta::GENERATED_FIELDS_FIELD) {
            let left = generated.without(TextFields::from_names(&keys));
            metadata.insert(meta::GENERATED_FIELDS_FIELD.into(), json!(left.names()));
        }
        meta::ensure_photo_metadata(&record.id, &mut metadata);
        StoreRecord {
            id: record.id,
            vector: record.vector,
            metadata,
        }
    };

    let ids = [photo_id.clone()];
    match store.get(IMAGE_TABLE, &ids).await {
        Ok(records) => {
            let Some(record) = records.into_iter().next() else {
                return not_found();
            };
            if let Err(e) = store.upsert(IMAGE_TABLE, &[clear_table(record)]).await {
                log::error!("Error clearing metadata for {photo_id}: {e}");
                return not_found();
            }
            log::info!("Metadata cleared for photo_id {photo_id} (embeddings kept).");
            Json(json!({"status": "ok", "photo_id": photo_id, "uuid": photo_id})).into_response()
        }
        Err(e) => {
            log::error!("Error clearing metadata for {photo_id}: {e}");
            not_found()
        }
    }
}

async fn get_photo_data(State(state): State<Arc<AppState>>, body: Option<Json<Value>>) -> Response {
    log::info!("Get photo data request received");
    let Some(photo_id) = body_photo_id(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"status": "error", "error": "No photo_id provided"})),
        )
            .into_response();
    };
    let catalog_id = body
        .as_ref()
        .and_then(|Json(v)| v.get("catalog_id"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let not_found = || {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"status": "error", "error": "Photo not found"})),
        )
            .into_response()
    };
    let Some(store) = state.store() else {
        return not_found();
    };

    let records = match store
        .get(IMAGE_TABLE, std::slice::from_ref(&photo_id))
        .await
    {
        Ok(r) => r,
        Err(e) => {
            log::error!("Error retrieving photo data for {photo_id}: {e}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"status": "error", "error": e.to_string()})),
            )
                .into_response();
        }
    };
    let Some(record) = records.into_iter().next() else {
        log::warn!("Photo with photo_id {photo_id} not found in database");
        return not_found();
    };

    // Catalog scoping (get_image with catalog_id).
    if let Some(catalog_id) = &catalog_id {
        if !meta::parse_catalog_ids(&record.metadata).contains(catalog_id.trim()) {
            return not_found();
        }
    }

    let metadata_dict = record.metadata;
    let mut metadata_fields = Map::new();
    let mut edit_recipe = Value::Null;
    let mut edit_warnings = Value::Array(Vec::new());

    for (key, value) in &metadata_dict {
        match key.as_str() {
            "title" | "caption" | "alt_text" => {
                metadata_fields.insert(key.clone(), value.clone());
            }
            "keywords" => match value.as_str() {
                Some(s) if !s.is_empty() => match serde_json::from_str::<Value>(s) {
                    Ok(parsed) => {
                        metadata_fields.insert(key.clone(), parsed);
                    }
                    Err(e) => {
                        // Python lets json.loads raise -> 500 with the error.
                        log::error!("Error retrieving photo data for {photo_id}: {e}");
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"status": "error", "error": e.to_string()})),
                        )
                            .into_response();
                    }
                },
                _ => {
                    metadata_fields.insert(key.clone(), value.clone());
                }
            },
            "edit_recipe" => {
                if let Some(s) = value.as_str() {
                    if !s.is_empty() {
                        match serde_json::from_str::<Value>(s) {
                            Ok(parsed) => edit_recipe = parsed,
                            Err(_) => {
                                log::warn!("Error decoding edit_recipe JSON for {photo_id}")
                            }
                        }
                    }
                }
            }
            "edit_warnings" => {
                if let Some(s) = value.as_str() {
                    if !s.is_empty() {
                        if let Ok(Value::Array(list)) = serde_json::from_str::<Value>(s) {
                            edit_warnings = Value::Array(list);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Species goes in its own top-level block rather than into `metadata`.
    // That object is LLM output: the plugin runs it through the review dialog
    // and lets the user edit every field. A taxonomic identification is not
    // something to hand-edit in that dialog, and it is applied on a different
    // path (`MetadataManager.applySpecies`).
    //
    // `null` rather than an empty object when the photo has never been through
    // BioCLIP, so the plugin can tell "not identified" from "not checked".
    let species = if metadata_dict.contains_key("species_checked") {
        json!({
            "rank": metadata_dict.get("species_rank").cloned().unwrap_or(Value::Null),
            "taxonomy": metadata_dict.get("species_taxonomy").cloned().unwrap_or(Value::Null),
            "scientific_name": metadata_dict
                .get("species_scientific_name")
                .cloned()
                .unwrap_or(Value::Null),
            "common_name": metadata_dict
                .get("species_common_name")
                .cloned()
                .unwrap_or(Value::Null),
            "confidence": metadata_dict.get("species_confidence").cloned().unwrap_or(Value::Null),
            "alternatives": metadata_dict
                .get("species_alternatives")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new())),
            "model": metadata_dict.get("species_model").cloned().unwrap_or(Value::Null),
        })
    } else {
        Value::Null
    };

    // The aesthetic score and genre, in their own block for the same reason as
    // species: they are model output the plug-in writes to its own catalog
    // fields, not text for the review dialog. `null` when the photo has neither,
    // so "not scored" is not mistaken for a score of zero.
    //
    // `outdated` is true for a score from another export than this build's: the
    // number is still the model's honest answer for that export, but it is not
    // comparable with scores from this one.
    let aesthetic_score = metadata_dict
        .get(meta::AESTHETIC_SCORE_FIELD)
        .filter(|v| v.is_number())
        .cloned();
    let genre_id = metadata_dict
        .get(meta::GENRE_FIELD)
        .and_then(Value::as_str)
        .filter(|g| !g.is_empty());
    let aesthetic = if aesthetic_score.is_some() || genre_id.is_some() {
        json!({
            "score": aesthetic_score.unwrap_or(Value::Null),
            "model": metadata_dict.get(meta::AESTHETIC_MODEL_FIELD).cloned().unwrap_or(Value::Null),
            "outdated": metadata_dict
                .get(meta::AESTHETIC_MODEL_FIELD)
                .and_then(Value::as_str)
                .is_some_and(|m| m != lrg_ml::aesthetic::MODEL_ID),
            "genre": genre_id,
            "genre_label": genre_id.and_then(lrg_ml::genre::label_for),
            "genre_confidence": metadata_dict
                .get(meta::GENRE_CONFIDENCE_FIELD)
                .cloned()
                .unwrap_or(Value::Null),
        })
    } else {
        Value::Null
    };

    log::info!(
        "Retrieved data for photo {photo_id}: {} metadata fields",
        metadata_fields.len()
    );
    Json(json!({
        "status": "success",
        "photo_id": photo_id,
        "uuid": photo_id,
        "metadata": metadata_fields,
        "generated_fields": metadata_dict
            .get(meta::GENERATED_FIELDS_FIELD)
            .cloned()
            .unwrap_or(Value::Null),
        "custom_fields": custom_answers::stored_in(&metadata_dict),
        "species": species,
        "aesthetic": aesthetic,
        "edit": edit_recipe,
        "edit_summary": metadata_dict.get("edit_summary").cloned().unwrap_or(Value::Null),
        "edit_warnings": edit_warnings,
        "edit_model": metadata_dict.get("edit_model").cloned().unwrap_or(Value::Null),
        "edit_rundate": metadata_dict.get("edit_run_date").cloned().unwrap_or(Value::Null),
        "ai_model": metadata_dict.get("model").cloned().unwrap_or(Value::Null),
        "ai_rundate": metadata_dict.get("run_date").cloned().unwrap_or(Value::Null),
    }))
    .into_response()
}

#[derive(serde::Deserialize)]
struct GetIdsQuery {
    has_embedding: Option<String>,
    catalog_id: Option<String>,
    #[allow(dead_code)]
    db_path: Option<String>,
}

async fn get_ids(State(state): State<Arc<AppState>>, Query(query): Query<GetIdsQuery>) -> Response {
    log::info!("Get IDs request received");
    let Some(store) = state.store() else {
        return Json(json!([])).into_response();
    };

    let has_embedding = query
        .has_embedding
        .as_deref()
        .map(|v| v.eq_ignore_ascii_case("true"));
    let catalog_id = query
        .catalog_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let rows = match store.scan_meta(IMAGE_TABLE).await {
        Ok(rows) => rows,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response()
        }
    };

    let ids: Vec<String> = rows
        .into_iter()
        .filter(|(_, m)| {
            if let Some(want) = has_embedding {
                if meta::has_embedding(m) != want {
                    return false;
                }
            }
            if let Some(cat) = catalog_id {
                if !meta::parse_catalog_ids(m).contains(cat) {
                    return false;
                }
            }
            true
        })
        .map(|(id, _)| id)
        .collect();

    log::info!("Returning {} image IDs", ids.len());
    Json(json!(ids)).into_response()
}
