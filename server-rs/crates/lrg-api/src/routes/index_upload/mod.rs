//! `/v1/index/photos` — port of `routes/index.py::index_images_batch` +
//! `services/index.py::process_image_task`'s core loop: embeddings
//! (SigLIP2), pHash + culling metrics (always computed), faces (when
//! requested), catalog association, existing-record merge for
//! `regenerate_metadata=false`, and LLM metadata generation across all
//! providers.

mod faces;
mod images;
mod metadata;
mod options;
mod species;
mod subject;

pub(crate) use faces::{faces_detected, write_face_aggregate, FACE_SUBJECT_KEY};
pub(crate) use images::ImageSource;
pub(crate) use options::{location_from_fields, parse_options, ParsedOptions, PhotoOverrides};
pub(crate) use species::SPECIES_TASK_FIELDS;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{Multipart, State};
use axum::response::{IntoResponse, Json, Response};
use futures_util::StreamExt;
use serde_json::{json, Map, Value};

use lrg_imaging::cull_config::{FaceMetricsConfig, ImageMetricsConfig};
use lrg_imaging::location::LocationTags;
use lrg_imaging::metrics::{culling_metrics, fine_noise, perceptual_hash, RgbImage};
use lrg_ml::faces::FacePass;
use lrg_store::{meta, StoreRecord, FACE_TABLE, IMAGE_TABLE, SPECIES_TABLE};

use crate::custom_answers;
use crate::routes::route_util::{parse_multipart, reasoning_effort_field};
use crate::state::AppState;
use crate::text_fields::{to_generate, TextFields};
use faces::{
    apply_face_aggregate, carry_over_person_ids, carry_over_person_ids_by_box, insert_face_state,
    measure_faces, merge_face_state_into_rows, FACE_ROWS_BEHIND_KEY,
};
use images::{decode_concurrency, load_and_normalize, FullSource, NormalizedImage, UploadedImage};
use metadata::{build_metadata_request, provider_for_batch, replace_sharp_s};
use options::{custom_fields_field, original_filename_field};
use species::{apply_species_metadata, run_species, species_for_prompt};
use subject::{apply_subject, measure_subject, SUBJECT_MODEL_FIELD};

pub fn router() -> axum::Router<Arc<AppState>> {
    axum::Router::new().route("/index/photos", axum::routing::post(index_batch))
}

/// One photo after normalisation, on its way into phase 1.
struct NormalizedPhoto {
    /// The normalised JPEG every later stage reads.
    bytes: Arc<[u8]>,
    photo_id: String,
    filename: String,
    overrides: PhotoOverrides,
    /// What the original file said about where it was taken, read before
    /// normalisation dropped its metadata. See [`load_and_normalize`].
    file_location: Option<LocationTags>,
    full_source: Option<FullSource>,
}

async fn index_batch(State(state): State<Arc<AppState>>, mut multipart: Multipart) -> Response {
    let form = match parse_multipart(&mut multipart).await {
        Ok(form) => form,
        Err(e) => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(json!({"error": e})),
            )
                .into_response()
        }
    };
    let photo_ids = form.photo_ids_or_uuids();
    let fields = form.fields;
    // `"photo"` is this route's own default for an unnamed part; the parser
    // keeps `filename` optional precisely so it does not impose one.
    let images: Vec<UploadedImage> = form
        .images
        .into_iter()
        .map(|img| UploadedImage {
            bytes: img.bytes,
            filename: img.filename.unwrap_or_else(|| "photo".to_string()),
        })
        .collect();

    // Multipart uploads carry no per-image context, so every photo falls back
    // to the batch-level options exactly as before.
    process_batch(
        state,
        fields,
        ImageSource::Loaded(images),
        photo_ids,
        Vec::new(),
        Vec::new(),
        true,
    )
    .await
}

/// Shared by `/v1/index/photos` (multipart) and `/v1/index/photos/by-path` (JSON + on-disk
/// paths) once each has gathered its images/photo_ids/option-fields in its
/// own way — everything past that point (db_path auto-bind, validation,
/// per-photo processing, response shape) is identical.
///
/// `pre_failures` are errors the caller already knows about before this
/// point (e.g. `/v1/index/photos/by-path`'s file-not-found reads) — folded in
/// exactly like an image-normalization failure so failure_count/
/// error_messages account for them the same way Python's
/// `read_failures + processing_failures` does.
///
/// `reject_empty_batch` matches Python's per-endpoint difference on a
/// genuinely empty batch: `/v1/index/photos` 400s ("no images provided"), while
/// `/v1/index/photos/by-path` treats an all-paths-invalid batch as a normal
/// zero-success response (or a 500 quoting the read errors, if there
/// were any) rather than a client-error mismatch.
pub(crate) async fn process_batch(
    state: Arc<AppState>,
    fields: HashMap<String, String>,
    images: ImageSource,
    photo_ids: Vec<String>,
    overrides: Vec<PhotoOverrides>,
    pre_failures: Vec<String>,
    reject_empty_batch: bool,
) -> Response {
    // Held to the end of the batch; the computer stays awake for a while
    // after that too, so the gap to the next photo's request is covered.
    let _awake = state.keep_awake.hold();
    let t_batch = Instant::now();
    let options = parse_options(&fields);
    let original_filename = original_filename_field(&fields, photo_ids.len());
    let checked = reasoning_effort_field(fields.get("reasoning_effort").map(String::as_str))
        .and(custom_fields_field(&fields).map(|_| ()));
    if let Err(e) = checked {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({"error": e})),
        )
            .into_response();
    }

    // The generic auto-bind middleware only peeks JSON bodies and query
    // strings (a multipart body can't be cheaply peeked and replayed), so
    // multipart endpoints bind explicitly from their own parsed fields —
    // the plugin sends db_path as a form field here, same as every other
    // indexing option.
    if let Some(refused) = crate::middleware::bind_from_fields(&state, &fields).await {
        return refused;
    }

    if images.len() != photo_ids.len() {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({"error": "Mismatch between number of images and photo IDs, or no images provided"})),
        )
            .into_response();
    }
    if images.is_empty() {
        if reject_empty_batch {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(json!({"error": "Mismatch between number of images and photo IDs, or no images provided"})),
            )
                .into_response();
        }
        if !pre_failures.is_empty() {
            let joined = pre_failures
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(" | ");
            return (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": joined})),
            )
                .into_response();
        }
        return Json(json!({"status": "processed", "success_count": 0, "failure_count": 0}))
            .into_response();
    }

    let max_edge = lrg_imaging::convert::default_max_long_edge();
    let quality = lrg_imaging::convert::default_jpeg_quality();

    // Short or absent override lists mean "no per-photo context", which is
    // the single-photo case and every multipart upload.
    let mut overrides = overrides;
    overrides.resize(images.len(), PhotoOverrides::default());

    // Per-photo outcomes, keyed by photo_id. A grouped request needs these:
    // aggregate counts tell the plugin that something in the group failed but
    // not which photo, and it has to know in order to run its per-photo export
    // fallback and fire `onPhotoAnalyzed` only for the ones that landed. Any
    // photo missing from this list did not get far enough to be judged; the
    // reason is in `error_messages`.
    let mut results: Vec<Value> = Vec::new();

    // `Arc<[u8]>` rather than `Vec<u8>`: the normalised JPEG for every photo in
    // the batch is handed to the parallel cull pass, kept in `PreparedPhoto`
    // for phase 2, and read again by face detection. Each of those used to be
    // a full copy, so a 200-photo batch held the batch three times over.
    let mut normalized_photos: Vec<NormalizedPhoto> = Vec::new();
    let mut conversion_errors: Vec<String> = pre_failures;
    // A bounded number of photos in flight: read, normalise, drop the original.
    // With `ImageSource::Paths` that is what keeps a group of raw files from
    // all being resident at once. `buffered` preserves order, so a failure is
    // still recorded against its own photo_id — which is what the caller needs
    // in order to retry that photo alone.
    let concurrency = decode_concurrency();
    let t_decode = Instant::now();
    // Only when the user asked for location context; reading it means a second
    // pass over every original's bytes plus a sidecar stat per photo.
    let read_location = options.compute_metadata && options.metadata_request.submit_gps;
    let normalized: Vec<Result<NormalizedImage, String>> = futures_util::stream::iter(
        images
            .into_pending()
            .into_iter()
            .zip(photo_ids.iter().cloned()),
    )
    .map(|(pending, photo_id)| {
        load_and_normalize(
            pending,
            photo_id,
            max_edge,
            quality,
            read_location,
            options.compute_faces,
        )
    })
    .buffered(concurrency)
    .collect()
    .await;
    log::debug!(
        "Read and normalised {} photo(s) at concurrency {concurrency} in {:?}",
        normalized.len(),
        t_decode.elapsed()
    );

    for ((photo_id, photo_overrides), result) in
        photo_ids.into_iter().zip(overrides).zip(normalized)
    {
        match result {
            Ok((bytes, filename, file_location, full_source)) => {
                normalized_photos.push(NormalizedPhoto {
                    bytes: Arc::from(bytes),
                    photo_id,
                    filename: original_filename.clone().unwrap_or(filename),
                    overrides: photo_overrides,
                    file_location,
                    full_source,
                })
            }
            Err(msg) => {
                log::warn!("Skipping {photo_id}: {msg}");
                results.push(json!({
                    "photo_id": photo_id, "success": false, "error": msg.clone(),
                }));
                conversion_errors.push(msg);
            }
        }
    }

    if normalized_photos.is_empty() {
        // Every photo failed to read or decode. Those are the photos' own
        // failures, answered like any batch where none succeeded (see the end
        // of this function): with each photo's result, which a grouped caller
        // needs to send exactly those photos through its export fallback.
        let mut body = json!({
            "status": "processed",
            "success_count": 0,
            "failure_count": conversion_errors.len(),
            "error_messages": &conversion_errors,
            "warnings": [],
            "results": results,
        });
        if !conversion_errors.is_empty() {
            body["error"] = json!(all_failed_summary(&conversion_errors));
        }
        return Json(body).into_response();
    }

    // Matches process_image_task's early, whole-batch failure: metadata
    // generation with no model configured can't succeed for any photo.
    if options.compute_metadata && options.model.as_deref().unwrap_or("").is_empty() {
        let msg = "AI metadata generation requires an LLM model to be configured. \
                    Disable 'AI metadata' in the indexing dialog or select a model. ";
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": msg})),
        )
            .into_response();
    }

    let mut success_count = 0usize;
    let mut failure_count = conversion_errors.len();
    let mut error_messages = conversion_errors;
    let mut warnings: Vec<String> = Vec::new();

    let store = state.store();

    // Aesthetic scores need the photo quality model. Said once for the run: a
    // degraded success (the photos are otherwise indexed), never one line per
    // photo.
    // Eye state, smile and gaze need their own model; without it culling falls
    // back to the rough eye estimate. Only said when face detection itself can
    // run, which otherwise reports its own, more fundamental problem.
    if options.compute_faces && state.face.is_cached() && !state.face_state.is_cached() {
        warnings.push(
            "Photos were analysed without eye state, smile and gaze: the eye and expression \
             model is not downloaded yet, so a rough eye estimate was used. Run \"Download AI \
             models\" in Plug-in Manager and prepare them again."
                .to_string(),
        );
    }
    // Without the subject finder culling judges sharpness on the whole frame,
    // which cannot tell focus on the background from a shallow depth of field.
    if options.compute_subject && !state.subject.is_cached() {
        warnings.push(
            "Photos were prepared without subject detection: the subject model is not \
             downloaded yet, so culling judges sharpness on the whole frame and can mistake \
             focus on the background for a sharp photo. Run \"Download AI models\" in \
             Plug-in Manager and prepare them again."
                .to_string(),
        );
    }
    if options.compute_aesthetic && !state.aesthetic.is_cached() {
        warnings.push(
            "Photos were indexed without an aesthetic score: the photo quality model is not \
             downloaded yet. Run \"Download AI models\" in Plug-in Manager and index them again."
                .to_string(),
        );
    }

    // Phase 0 — decode, culling metrics and pHash for the whole batch, in
    // parallel. Pure CPU work with no model behind it, so unlike phase 1 there
    // is nothing here that wants the whole machine to itself.
    let t_cull = Instant::now();
    let image_blobs: Vec<Arc<[u8]>> = normalized_photos
        .iter()
        .map(|p| Arc::clone(&p.bytes))
        .collect();
    let mut cull_signals =
        tokio::task::spawn_blocking(move || precompute_cull_signals(&image_blobs))
            .await
            .unwrap_or_else(|e| vec![Err(format!("cull metric pass panicked: {e}"))]);
    if !normalized_photos.is_empty() {
        log::debug!(
            "Cull signals for {} photo(s) took {:?}",
            normalized_photos.len(),
            t_cull.elapsed()
        );
    }
    // A join failure yields a single error; widen it so the zip below still
    // lines up one entry per photo.
    if cull_signals.len() != normalized_photos.len() {
        let msg = cull_signals
            .first()
            .and_then(|r| r.as_ref().err().cloned())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "cull metric pass produced no result".to_string());
        cull_signals = normalized_photos.iter().map(|_| Err(msg.clone())).collect();
    }

    // The organism gate in front of BioCLIP scores against fixed prompts.
    // Made ready here, once for the batch and before any photo, so the gate
    // is a lookup rather than a text-tower load in the middle of the run —
    // and after the first run ever, a read from the database. Not when
    // BioCLIP is missing: every photo's species step fails before the gate,
    // so the prompts would be made for nothing.
    if options.compute_species && options.species_prefilter && state.bioclip.is_cached() {
        let wanted = crate::prompt_embeddings::texts_of(&[lrg_ml::clip_iqa::PromptSet::Organism]);
        let prompts = crate::prompt_embeddings::prepare(&state, &wanted).await;
        if let Some(problem) = prompts.problem() {
            // Not reported to the user: without the gate every photo goes to
            // BioCLIP, which is slower and identifies just as well, so nothing
            // they asked for comes out worse.
            log::warn!(
                "Organism gate unavailable for this batch, running BioCLIP on every photo: {problem}"
            );
        }
    }

    // The genre prompts, made ready once for the batch like the organism gate's:
    // a lookup per photo afterwards, and a read from the database after the
    // first run ever.
    //
    // Not for an aesthetic-only or cull run on a machine without the search
    // model: such a run produces no embedding to classify, and the missing
    // model is not something it was asked to care about.
    if options.compute_embeddings || (options.compute_aesthetic && state.siglip.is_cached()) {
        let wanted = crate::prompt_embeddings::genre_texts();
        let prompts = crate::prompt_embeddings::prepare(&state, &wanted).await;
        if let Some(problem) = prompts.problem() {
            warnings.push(format!("Photos were indexed without a genre: {problem}"));
        }
    }

    // Phase 1 — everything that does not need the LLM, still strictly
    // sequential (SigLIP2 and the face detector each want the whole machine).
    let mut prepared: Vec<PreparedPhoto> = Vec::with_capacity(normalized_photos.len());
    for (photo, cull) in normalized_photos.into_iter().zip(cull_signals) {
        let NormalizedPhoto {
            bytes: image_bytes,
            photo_id,
            filename,
            overrides: photo_overrides,
            file_location,
            full_source,
        } = photo;
        let Some(store_ref) = store.as_ref() else {
            failure_count += 1;
            let msg = "database not initialized (no db_path bound)";
            results.push(json!({
                "photo_id": photo_id, "success": false, "error": msg,
            }));
            error_messages.push(format!("{filename}: {msg}"));
            continue;
        };
        let cull = match cull {
            Ok(c) => c,
            Err(e) => {
                failure_count += 1;
                log::warn!("Measuring {filename} for culling failed: {e}");
                results.push(json!({
                    "photo_id": photo_id, "success": false, "error": e,
                }));
                error_messages.push(format!("{filename}: {e}"));
                continue;
            }
        };
        match prepare_one(
            &state,
            store_ref,
            &options,
            &photo_overrides,
            &image_bytes,
            &photo_id,
            &filename,
            file_location.as_ref(),
            cull,
        )
        .await
        {
            Ok(mut photo) => {
                photo.full_source = full_source;
                prepared.push(photo)
            }
            Err(e) => {
                failure_count += 1;
                log::warn!("Preparing {filename} failed: {e}");
                results.push(json!({
                    "photo_id": photo_id, "success": false, "error": e,
                }));
                error_messages.push(format!("{filename}: {e}"));
            }
        }
    }

    // Phase 2 — the LLM, in groups. One provider for the whole batch instead
    // of one per photo. `preferred_batch_size` is 1 for every HTTP provider,
    // so they still issue exactly one request per photo; only the in-process
    // backend asks for wider groups, where the group is what shares the
    // pinned prefix and decodes in parallel sequences.
    let mut llm_responses: Vec<Option<lrg_providers::types::MetadataGenerationResponse>> =
        (0..prepared.len()).map(|_| None).collect();
    let llm_indices: Vec<usize> = prepared
        .iter()
        .enumerate()
        .filter(|(_, p)| p.llm_request.is_some())
        .map(|(i, _)| i)
        .collect();

    // What the model did, for the batch's line in the log.
    let mut llm_summary = String::new();
    if !llm_indices.is_empty() {
        // Token accounting for the run. The per-photo lines are `debug` — a
        // few thousand photos would drown the log — but the aggregate goes
        // into the batch's `info` line, because it is the number to compare across changes to
        // the prompt or the response schema. Output tokens are the expensive
        // ones: each costs a full pass over the model weights, so the
        // out-tokens-per-second figure is what says whether decode dominates.
        let mut llm_photos: u64 = 0;
        // Failed answers count in the totals too (a looping model spends
        // thousands of tokens on a photo it then fails); this says how many.
        let mut llm_failed: u64 = 0;
        let mut total_in: u64 = 0;
        let mut total_out: u64 = 0;
        let mut total_llm_secs: f64 = 0.0;
        let mut llm_provider = String::new();

        match provider_for_batch(&state, &options).await {
            Ok(provider) => {
                llm_provider = provider.name().to_string();
                let batch_size = options
                    .llm_batch_size
                    .unwrap_or_else(|| provider.preferred_batch_size())
                    .max(1);
                for group in llm_indices.chunks(batch_size) {
                    let requests: Vec<_> = group
                        .iter()
                        .filter_map(|&i| prepared[i].llm_request.clone())
                        .collect();
                    let t0 = Instant::now();
                    let responses = provider.generate_metadata_batch(&requests).await;
                    let elapsed = t0.elapsed();
                    total_llm_secs += elapsed.as_secs_f64();
                    log::debug!(
                        "LLM batch of {} photo(s) via {} took {:?}",
                        group.len(),
                        provider.name(),
                        elapsed
                    );
                    for (&i, response) in group.iter().zip(responses) {
                        log::debug!(
                            "Photo {}: LLM tokens in={} out={}{}",
                            prepared[i].photo_id,
                            response.input_tokens,
                            response.output_tokens,
                            if response.success { "" } else { " (failed)" }
                        );
                        llm_photos += 1;
                        if !response.success {
                            llm_failed += 1;
                        }
                        total_in += u64::from(response.input_tokens);
                        total_out += u64::from(response.output_tokens);
                        llm_responses[i] = Some(response);
                    }
                }
            }
            Err(e) => {
                // Resolving the provider is a whole-run problem, but it can
                // only sink the photos that actually wanted one.
                for &i in &llm_indices {
                    llm_responses[i] = Some(lrg_providers::types::MetadataGenerationResponse {
                        uuid: prepared[i].photo_id.clone(),
                        success: false,
                        error: Some(e.clone()),
                        ..Default::default()
                    });
                }
            }
        }

        if llm_photos > 0 {
            llm_summary = format!(
                "; text by {llm_provider}: {llm_photos} photo(s), {llm_failed} failed, \
                 {total_llm_secs:.1} s, tokens in={total_in} out={total_out} \
                 ({:.1} output tok/s)",
                if total_llm_secs > 0.0 {
                    total_out as f64 / total_llm_secs
                } else {
                    0.0
                }
            );
        }
    }

    // Phase 3 — merge, faces, and the coalesced write. `prepared` is only
    // non-empty when the store bound, so the `if let` never skips work.
    if let Some(store_ref) = store.as_ref() {
        for (photo, llm_response) in prepared.into_iter().zip(llm_responses) {
            let filename = photo.filename.clone();
            let photo_id = photo.photo_id.clone();
            match finish_one(&state, store_ref, &options, photo, llm_response).await {
                Ok(warn) => {
                    success_count += 1;
                    // The photo's own warnings ride on its result too, not just
                    // in the request-level list: a grouped caller reads
                    // `results` per photo, and a degradation nobody can pin to
                    // a photo is one nobody acts on.
                    results.push(json!({
                        "photo_id": photo_id,
                        "success": true,
                        "error": Value::Null,
                        "warnings": &warn,
                    }));
                    warnings.extend(warn);
                }
                Err(e) => {
                    failure_count += 1;
                    // Logged, not just returned: the count on the line below is
                    // all the log used to carry, so a run where every photo
                    // failed for one fixable reason looked identical to one
                    // where they each failed differently.
                    log::warn!("Indexing failed for {filename}: {e}");
                    results.push(json!({
                        "photo_id": photo_id, "success": false, "error": e,
                    }));
                    error_messages.push(format!("{filename}: {e}"));
                }
            }
        }
    }

    log::info!(
        "Indexed {success_count} photo(s) in {:.1} s, {failure_count} failed, {} warning(s){llm_summary}",
        t_batch.elapsed().as_secs_f64(),
        warnings.len()
    );

    // A batch in which no photo succeeded is still a processed batch, not a
    // server error: every failure here belongs to a photo (a model's unusable
    // answer, a file that would not decode) and is reported against it in
    // `results`. It used to be a 500, which the plugin's JSON transport turns
    // into a bare string — so a grouped request lost every photo's own result
    // and sent each photo again on its own, repeating the same failure, and
    // the dialog read "API request failed. HTTP status: 500" for a photo the
    // model could not describe (issue #490). `error` is set only here, where
    // the single-photo callers read it.
    let mut body = json!({
        "status": "processed",
        "success_count": success_count,
        "failure_count": failure_count,
        "error_messages": error_messages,
        "warnings": warnings,
        "results": results,
    });
    if success_count == 0 {
        body["error"] = json!(all_failed_summary(&error_messages));
    }
    Json(body).into_response()
}

/// What a batch in which no photo succeeded says in `error`: its distinct
/// per-photo messages (`"<file>: <reason>"`), a handful of them, and how many
/// more there were.
fn all_failed_summary(error_messages: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut unique: Vec<&str> = Vec::new();
    for message in error_messages {
        if !unique.contains(&message.as_str()) {
            unique.push(message);
        }
    }
    if unique.is_empty() {
        return "No images were successfully processed.".to_string();
    }
    let mut summary = unique
        .iter()
        .take(SHOWN)
        .copied()
        .collect::<Vec<_>>()
        .join(" | ");
    if unique.len() > SHOWN {
        summary.push_str(&format!(" | and {} more", unique.len() - SHOWN));
    }
    summary
}

/// One photo's state in flight between the two phases of [`process_batch`].
///
/// Indexing used to run a photo end to end before touching the next one, which
/// meant every photo paid a full prompt prefill. Splitting at the LLM call lets
/// the whole group's requests be handed to the provider at once — the only
/// point at which a pinned prefix and parallel decode sequences can be shared.
struct PreparedPhoto {
    photo_id: String,
    filename: String,
    image_bytes: Arc<[u8]>,
    // Deliberately no decoded pixels. Phase 1 needs full RGB for the culling
    // metrics, pHash and the SigLIP2 embedding, but it is done with them by the
    // time it returns, and carrying them would scale the largest allocation in
    // the request with the number of photos in flight — roughly 8 MB per photo
    // against a few hundred KB for the normalised JPEG. Face detection, the one
    // thing in phase 2 that wants pixels, decodes `image_bytes` again.
    main_metadata: Map<String, Value>,
    /// The stored metadata `main_metadata` started from, empty for a new
    /// photo: what tells this run's changes from the ones another request
    /// makes to the row while the run is busy.
    base_metadata: Map<String, Value>,
    /// The stored embedding, kept so phase 2 can fall back to it when this
    /// pass did not compute a new one.
    existing_vector: Option<Vec<f32>>,
    existing_has_embedding: bool,
    new_embedding: Option<Vec<f32>>,
    /// BioCLIP 2's embedding, when species identification ran and the organism
    /// gate let the photo through. Phase 3 writes it to `SPECIES_TABLE`; the
    /// identification itself is already folded into `main_metadata`.
    species_vector: Option<Vec<f32>>,
    /// Degradations phase 1 has to report — currently only species
    /// identification, which produces one here instead of failing the photo.
    warnings: Vec<String>,
    /// `Some` when this photo still needs an LLM call. `None` covers both
    /// "metadata generation is off" and "it already has metadata".
    llm_request: Option<lrg_providers::types::MetadataGenerationRequest>,
    /// The search page's preview, written once the photo's row is stored.
    thumbnail: Result<Vec<u8>, String>,
    /// The full-size original, for re-measuring focus on the faces phase 2
    /// finds. Set by the caller after [`prepare_one`], which has no use for it.
    full_source: Option<FullSource>,
}

/// Phase 1: everything that does not need the LLM.
///
/// Deliberately stops short of the `IMAGE_TABLE` write, so a photo whose LLM
/// call later fails is never persisted — same as when this was one function.
/// The per-photo culling signals, computed once per batch off the hot path.
pub(crate) struct CullSignals {
    metrics: lrg_imaging::metrics::CullingMetrics,
    /// Grain at the working copy's resolution (`cull_noise_fine`), which the
    /// 512 px metrics average away.
    noise_fine: Option<f64>,
    phash: String,
    /// The photo's preview for the browser search page, made from the same
    /// decode (see `crate::thumbnails`). An encoding failure is carried, not
    /// dropped: the photo still indexes, and the run says it has no preview.
    thumbnail: Result<Vec<u8>, String>,
}

/// Decodes each image and computes its culling metrics and pHash, in parallel
/// across the batch.
///
/// This used to happen inline in `prepare_one`, inside a loop the surrounding
/// comment describes as "strictly sequential (SigLIP2 and the face detector
/// each want the whole machine)". That reasoning holds for the two ONNX models
/// — both sit behind a `Mutex`, so concurrency there buys nothing — but it does
/// not hold for decode, resampling and the metric passes, which are pure CPU
/// and embarrassingly parallel. At ~51ms/photo measured on a 2048px frame
/// (39ms metrics + 12ms pHash) that was invisible next to a ~400ms embedding
/// and is the dominant cost once `tasks=cull` removes the embedding.
///
/// Decoded pixels are dropped immediately rather than carried forward: a
/// 2048px RGB8 frame is ~8MB, and holding a whole batch of them across the LLM
/// phase is exactly the memory blowup the phase split exists to avoid.
///
/// The config is deliberately the *default*, never a preset's: indexing happens
/// long before the user picks a culling preset, and these values are stored
/// once and read by every later cull run. Storing preset-flavoured numbers
/// would silently bind a catalog to whichever preset happened to be active
/// during import. Presets instead re-derive `cull_technical_score` and
/// `cull_aesthetic` from the stored sub-scores at rank time (see
/// `lrg_analysis::grouping::rank_group_records`), which is where their weights
/// belong. The threshold-shaped fields (denominators, exposure target, clip
/// thresholds) genuinely need pixels, so changing those still requires a
/// re-index.
fn precompute_cull_signals(images: &[Arc<[u8]>]) -> Vec<Result<CullSignals, String>> {
    use rayon::prelude::*;
    let cfg = ImageMetricsConfig::default();
    images
        .par_iter()
        .map(|bytes| {
            let decoded = image::load_from_memory(bytes.as_ref())
                .map_err(|e| format!("could not decode image: {e}"))?
                .to_rgb8();
            let (width, height) = (decoded.width() as usize, decoded.height() as usize);
            let pixels = decoded.into_raw();
            let rgb = RgbImage {
                pixels: &pixels,
                width,
                height,
            };
            Ok(CullSignals {
                metrics: culling_metrics(&rgb, &cfg),
                noise_fine: fine_noise(&rgb, &cfg),
                phash: perceptual_hash(&rgb),
                thumbnail: lrg_imaging::convert::thumbnail_jpeg(
                    &pixels,
                    width as u32,
                    height as u32,
                    lrg_imaging::convert::THUMBNAIL_LONG_EDGE,
                    lrg_imaging::convert::THUMBNAIL_JPEG_QUALITY,
                )
                .map_err(|e| e.to_string()),
            })
        })
        .collect()
}

/// Metadata keys written by the `metadata` task (the LLM answer).
const METADATA_TASK_FIELDS: &[&str] = &[
    "title",
    "caption",
    "alt_text",
    "keywords",
    "flattened_keywords",
    "provider",
    "model",
    meta::GENERATED_FIELDS_FIELD,
    meta::GENERATED_RUN_FIELD,
];

/// The metadata a photo starts a run with.
///
/// A photo already in the index keeps everything it has. `redo`
/// (`regenerate_metadata`) discards only what the tasks of *this* run are about
/// to write again, so redoing one task never costs the results of another, nor
/// the catalog membership that lives in the same row. A photo not in the index
/// starts from the identity fields alone.
fn starting_metadata(
    stored: Option<&Map<String, Value>>,
    options: &ParsedOptions,
    filename: &str,
    photo_id: &str,
) -> Map<String, Value> {
    let Some(stored) = stored else {
        let mut m = Map::new();
        m.insert("filename".into(), json!(filename));
        m.insert("photo_id".into(), json!(photo_id));
        m.insert("uuid".into(), json!(photo_id));
        if let Some(p) = &options.provider {
            m.insert("provider".into(), json!(p));
        }
        if let Some(mo) = &options.model {
            m.insert("model".into(), json!(mo));
        }
        return m;
    };
    let mut m = stored.clone();
    m.insert("filename".into(), json!(filename));
    m.insert("photo_id".into(), json!(photo_id));
    m.entry("uuid").or_insert_with(|| json!(photo_id));
    if options.regenerate_metadata {
        if options.compute_metadata {
            // Of the text, only what was asked for: new keywords must not cost
            // the photo its title.
            let requested = options.metadata_request.requested_fields();
            for key in METADATA_TASK_FIELDS {
                let kept = match *key {
                    "title" => !requested.title,
                    "caption" => !requested.caption,
                    "alt_text" => !requested.alt_text,
                    "keywords" | "flattened_keywords" => !requested.keywords,
                    _ => false,
                };
                if !kept {
                    m.remove(*key);
                }
            }
        }
        if options.compute_species {
            for key in SPECIES_TASK_FIELDS {
                m.remove(*key);
            }
        }
    }
    m
}

// Six of these are the per-photo inputs the batch loop already carries as a
// tuple; bundling them into a struct here would just move the same list one
// level out without making any call site clearer.
#[allow(clippy::too_many_arguments)]
async fn prepare_one(
    state: &AppState,
    store: &Arc<lrg_store::Store>,
    options: &ParsedOptions,
    overrides: &PhotoOverrides,
    image_bytes: &Arc<[u8]>,
    photo_id: &str,
    filename: &str,
    file_location: Option<&LocationTags>,
    cull: CullSignals,
) -> Result<PreparedPhoto, String> {
    // The cull signals arrive precomputed from the parallel pass, so the only
    // reasons left to decode here are the SigLIP2 embedding and the aesthetic
    // score. A cull-only run
    // therefore never decodes in this function at all.
    let decoded_for_embedding = if options.compute_embeddings
        || options.compute_aesthetic
        || (options.compute_subject && state.subject.is_cached())
    {
        let decoded = image::load_from_memory(image_bytes)
            .map_err(|e| format!("could not decode image: {e}"))?
            .to_rgb8();
        let (width, height) = (decoded.width() as usize, decoded.height() as usize);
        Some((decoded.into_raw(), width, height))
    } else {
        None
    };

    // Always read the stored row, `regenerate_metadata` or not: it holds the
    // embedding and the fields of every task this run is *not* redoing. Redo
    // used to start from nothing, so redoing `cull` (or `species`) alone
    // dropped the stored embedding and made the photo vanish from search. For
    // the same reason a failed read fails the photo: taken for "not indexed
    // yet", it would end in a row holding only what this run computes.
    let existing = store
        .get(IMAGE_TABLE, &[photo_id.to_string()])
        .await
        .map_err(|e| format!("could not read the photo's stored record: {e}"))?
        .pop();

    let mut main_metadata = starting_metadata(
        existing.as_ref().map(|r| &r.metadata),
        options,
        filename,
        photo_id,
    );

    // The plugin's value first; failing that, the file's own EXIF. Burst
    // grouping needs this on every frame: without it the grouper treats the
    // photo as undated and matches it against the whole selection by hash and
    // embedding alone, which on a real ceremony chained 123 frames into one
    // group with one pick. The fast cull-prep path used not to send it at all.
    let capture_time = overrides
        .capture_time
        .or(options.capture_time)
        .or_else(|| lrg_imaging::capture::read_capture_time(image_bytes));
    if let Some(ct) = capture_time {
        main_metadata.insert("capture_time".into(), json!(ct));
        main_metadata.remove("capture_time_unknown");
    } else if !main_metadata.contains_key("capture_time") {
        // Recorded so `/index/unprocessed` does not ask for this photo to be
        // prepared again on every cull: nothing more can be learned about it.
        main_metadata.insert("capture_time_unknown".into(), json!(true));
    }
    // Only written when the plugin sent it. Never defaulted to 0.0: bracket
    // detection requires *every* frame in a group to carry a value, and a
    // fabricated zero would turn "we do not know" into "all frames identical",
    // which is exactly the shape a focus stack is matched on.
    if let Some(ev) = overrides.exposure_bias.or(options.exposure_bias) {
        main_metadata.insert("exposure_bias".into(), json!(ev));
    }
    // Only written when the plugin knew the answer. Never defaulted: a
    // fabricated `false` would tell the training side a raw file's Kelvin
    // white balance is a relative value, which is the mistake the flag exists
    // to prevent.
    if let Some(is_raw) = overrides.is_raw.or(options.is_raw) {
        main_metadata.insert("is_raw".into(), json!(is_raw));
    }

    // Culling metrics + pHash are cheap enough to compute on every pass.
    //
    // Deliberately the *default* config, never a preset's: indexing happens
    // long before the user picks a culling preset, and these values are stored
    // once and read by every later cull run. Storing preset-flavoured numbers
    // would silently bind a catalog to whichever preset happened to be active
    // during import. Presets instead re-derive `cull_technical_score` and
    // `cull_aesthetic` from the stored sub-scores at rank time (see
    // `lrg_analysis::grouping::rank_group_records`), which is where their
    // weights belong. The threshold-shaped fields here (denominators, exposure
    // target, clip thresholds) genuinely need pixels, so changing those still
    // requires a re-index.
    let CullSignals {
        metrics,
        noise_fine,
        phash,
        thumbnail,
    } = cull;
    main_metadata.insert("cull_sharpness".into(), json!(metrics.cull_sharpness));
    main_metadata.insert("cull_exposure".into(), json!(metrics.cull_exposure));
    main_metadata.insert("cull_noise".into(), json!(metrics.cull_noise));
    main_metadata.insert(
        "cull_highlight_clip".into(),
        json!(metrics.cull_highlight_clip),
    );
    main_metadata.insert("cull_shadow_clip".into(), json!(metrics.cull_shadow_clip));
    main_metadata.insert(
        "cull_technical_score".into(),
        json!(metrics.cull_technical_score),
    );
    main_metadata.insert("cull_aesthetic".into(), json!(metrics.cull_aesthetic));
    // Subject-region signals. Older rows predate these; every consumer treats
    // an absent value as "fall back to the frame-wide number", so a catalog
    // indexed before this shipped keeps working and simply does not benefit
    // until it is re-indexed.
    main_metadata.insert(
        "cull_sharpness_peak".into(),
        json!(metrics.cull_sharpness_peak),
    );
    main_metadata.insert(
        "cull_focus_concentration".into(),
        json!(metrics.cull_focus_concentration),
    );
    main_metadata.insert(
        "cull_sharp_region_x".into(),
        json!(metrics.cull_sharp_region_x),
    );
    main_metadata.insert(
        "cull_sharp_region_y".into(),
        json!(metrics.cull_sharp_region_y),
    );
    main_metadata.insert(
        "cull_motion_anisotropy".into(),
        json!(metrics.cull_motion_anisotropy),
    );
    // Noise measured only where the frame is flat. Ranking prefers it to
    // `cull_noise`, whose high-pass residual reads detail as grain; rows
    // without it rank on the frame-wide number until re-indexed.
    main_metadata.insert("cull_noise_flat".into(), json!(metrics.cull_noise_flat));
    // Grain at full working size, which tells a noisy twin from its clean
    // sibling; absent when too little of the frame is flat to measure.
    match noise_fine {
        Some(v) => main_metadata.insert("cull_noise_fine".into(), json!(v)),
        None => main_metadata.remove("cull_noise_fine"),
    };
    main_metadata.insert(
        "cull_metrics_version".into(),
        json!(lrg_imaging::metrics::METRICS_VERSION),
    );
    if !phash.is_empty() {
        main_metadata.insert("cull_phash".into(), json!(phash));
        main_metadata.insert("phash".into(), json!(phash));
    }

    // Python's inline delta-check here defaults `has_embedding` to False
    // when absent — a different default than `meta::has_embedding`
    // (which defaults True, matching the stats/get_all_ids call sites).
    let existing_has_embedding = existing
        .as_ref()
        .and_then(|r| r.metadata.get("has_embedding"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // A stored embedding from a different function is not one this build can
    // compare against, so it is re-derived rather than kept. An *absent*
    // identity counts as current, so a catalog indexed before the field existed
    // is not re-embedded wholesale.
    let existing_embedding_model_current = existing
        .as_ref()
        .and_then(|r| r.metadata.get(meta::EMBEDDING_MODEL_FIELD))
        .and_then(Value::as_str)
        .map(|stored| stored == lrg_ml::siglip::MODEL_ID)
        .unwrap_or(true);
    let need_embedding = options.compute_embeddings
        && (options.regenerate_metadata
            || !existing_has_embedding
            || !existing_embedding_model_current);

    let mut new_embedding: Option<Vec<f32>> = None;
    if need_embedding {
        let t0 = Instant::now();
        let (pixels, width, height) = decoded_for_embedding
            .as_ref()
            .map(|(p, w, h)| (p.as_slice(), *w, *h))
            .ok_or_else(|| "internal: embedding requested without decoded pixels".to_string())?;
        let mut emb = crate::cpu::heavy(|| state.siglip.embed_image(pixels, width, height))
            .map_err(|e| format!("Embedding generation failed: {e}"))?;
        log::debug!("Photo {photo_id}: SigLIP2 embed took {:?}", t0.elapsed());
        lrg_ml::siglip::l2_normalize(&mut emb);
        new_embedding = Some(emb);
    }

    let mut warnings: Vec<String> = Vec::new();

    // Aesthetic score: its own So400m forward pass, at the 256 patches the
    // model was trained with. Skipped when this photo already carries a score
    // from the current export, unless the run redoes everything.
    if options.compute_aesthetic {
        let current = main_metadata
            .get(meta::AESTHETIC_MODEL_FIELD)
            .and_then(Value::as_str)
            == Some(lrg_ml::aesthetic::MODEL_ID)
            && main_metadata.contains_key(meta::AESTHETIC_SCORE_FIELD);
        if options.regenerate_metadata || !current {
            // Not cached: nothing to do per photo. `process_batch` says so once
            // for the whole run, rather than once per photo.
            if state.aesthetic.is_cached() {
                let t0 = Instant::now();
                match decoded_for_embedding.as_ref() {
                    Some((pixels, width, height)) => {
                        match state.aesthetic.score_image(pixels, *width, *height) {
                            Ok(score) => {
                                log::debug!(
                                    "Photo {photo_id}: aesthetic score {score:.2} took {:?}",
                                    t0.elapsed()
                                );
                                main_metadata.insert(
                                    meta::AESTHETIC_SCORE_FIELD.into(),
                                    json!((f64::from(score) * 100.0).round() / 100.0),
                                );
                                main_metadata.insert(
                                    meta::AESTHETIC_MODEL_FIELD.into(),
                                    json!(lrg_ml::aesthetic::MODEL_ID),
                                );
                            }
                            Err(e) => {
                                log::warn!("Aesthetic scoring failed for {photo_id}: {e}");
                                warnings.push(format!("{filename}: no aesthetic score — {e}"));
                            }
                        }
                    }
                    None => warnings.push(format!(
                        "{filename}: no aesthetic score — internal: scoring requested without \
                         decoded pixels"
                    )),
                }
            }
        }
    }

    // The subject, and focus on it and on the background: what tells a frame
    // whose focus missed its subject from a shallow depth of field or a pan.
    // Measured on the working copy, which is plenty for a subject; the
    // full-size original is only decoded for the eyes. Skipped when this
    // photo already carries a reading from this version and model.
    if options.compute_subject && state.subject.is_cached() {
        let current = lrg_analysis::grouping::subject_is_current(&main_metadata)
            && main_metadata
                .get(SUBJECT_MODEL_FIELD)
                .and_then(Value::as_str)
                == Some(lrg_ml::subject::MODEL_ID);
        if options.regenerate_metadata || !current {
            match decoded_for_embedding.as_ref() {
                Some((pixels, width, height)) => {
                    let t0 = Instant::now();
                    match measure_subject(state, pixels, *width, *height) {
                        Ok(reading) => {
                            log::debug!(
                                "Photo {photo_id}: subject {} took {:?}",
                                reading.subject.as_ref().map_or("none", |s| s.kind.as_str()),
                                t0.elapsed()
                            );
                            apply_subject(&mut main_metadata, &reading);
                        }
                        Err(e) => {
                            log::warn!("Subject detection failed for {photo_id}: {e}");
                            warnings.push(format!(
                                "{filename}: focus on the subject could not be measured — {e}"
                            ));
                        }
                    }
                }
                None => warnings.push(format!(
                    "{filename}: focus on the subject could not be measured — internal: \
                     requested without decoded pixels"
                )),
            }
        }
    }

    // Genre: a few dot products on the embedding, from this pass's or the stored
    // one. Recomputed with a new embedding or a new genre list, and otherwise
    // only when there is none yet.
    if options.compute_embeddings || options.compute_aesthetic {
        let current_genre = main_metadata.contains_key(meta::GENRE_FIELD)
            && main_metadata
                .get(meta::GENRE_VERSION_FIELD)
                .and_then(Value::as_str)
                == Some(lrg_ml::genre::VERSION);
        if new_embedding.is_some() || !current_genre {
            let vector = match &new_embedding {
                Some(v) => Some(v.as_slice()),
                None => existing
                    .as_ref()
                    .filter(|_| existing_has_embedding && existing_embedding_model_current)
                    .and_then(|r| r.vector.as_deref()),
            };
            // Not a warning when there is no vector: a run that did not ask for
            // embeddings has none to read, and the plug-in already says so.
            if let Some(vector) = vector {
                match state.prompt_embeddings.current().genre(vector) {
                    Some(genre) => {
                        main_metadata.insert(meta::GENRE_FIELD.into(), json!(genre.id));
                        main_metadata.insert(
                            meta::GENRE_CONFIDENCE_FIELD.into(),
                            json!((genre.confidence * 100.0).round() / 100.0),
                        );
                        main_metadata.insert(
                            meta::GENRE_VERSION_FIELD.into(),
                            json!(lrg_ml::genre::VERSION),
                        );
                    }
                    // The prompts could not be had; `process_batch` has already
                    // said why for the whole batch.
                    None => log::debug!("Photo {photo_id}: no genre (prompts unavailable)"),
                }
            }
        }
    }

    // Species identification, ahead of the LLM call rather than after it.
    // Identifying the organism is the one thing a general vision model is
    // reliably bad at — issue #326 had a photo captioned "Sheep in Green
    // Pasture" while the species field on the same photo read "European
    // Rabbit" — and BioCLIP's answer can only correct the caption if it
    // exists before the prompt is built. Everything it writes still goes into
    // `main_metadata`, which phase 3 persists in its one coalesced upsert.
    let mut species_vector: Option<Vec<f32>> = None;
    if options.compute_species {
        let already_checked = main_metadata
            .get("species_checked")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if options.regenerate_metadata || !already_checked {
            // The organism gate scores the SigLIP embedding, which is this
            // pass's when it computed one and the stored one otherwise —
            // the same fallback phase 3 used to apply to `final_vector`.
            let gate_vector = match &new_embedding {
                Some(v) => Some(v.as_slice()),
                None => existing
                    .as_ref()
                    .filter(|_| existing_has_embedding)
                    .and_then(|r| r.vector.as_deref()),
            };
            match run_species(state, options, photo_id, image_bytes, gate_vector) {
                Ok((prediction, vector)) => {
                    apply_species_metadata(&mut main_metadata, &prediction, &state.bioclip);
                    species_vector = vector;
                }
                Err(e) => {
                    // Same contract as faces: an optional signal must never
                    // sink the photo, and `species_checked` stays unset so a
                    // later run retries rather than treating this as done.
                    log::warn!("Species identification failed for {photo_id}: {e}");
                    warnings.push(format!("{filename} species: {e}"));
                }
            }
        }
    }

    let llm_request = if options.compute_metadata {
        let stored = existing
            .as_ref()
            .map(|r| TextFields::stored_in(&r.metadata))
            .unwrap_or_default();
        let in_catalog = overrides
            .filled_fields
            .as_ref()
            .or(options.filled_fields.as_ref())
            .map(TextFields::from_names)
            .unwrap_or_default();
        let fields = to_generate(
            options.metadata_request.requested_fields(),
            stored,
            in_catalog,
            options.regenerate_metadata,
            options.fill_missing_fields,
        );
        // Read back out of the metadata blob rather than from the prediction
        // above, so a photo whose species was identified by an *earlier* run
        // (and therefore skipped here) still gets to correct this run's
        // prompt.
        let detected_species = species_for_prompt(&main_metadata);
        let custom_fields = custom_answers::unanswered(
            &options.metadata_request.custom_fields,
            existing.as_ref().map(|r| &r.metadata),
            options.regenerate_metadata,
        );
        (!fields.is_empty() || !custom_fields.is_empty()).then(|| {
            let mut request = build_metadata_request(
                options,
                overrides,
                fields,
                image_bytes,
                photo_id,
                file_location,
                detected_species,
            );
            request.custom_fields = custom_fields;
            request
        })
    } else {
        None
    };

    Ok(PreparedPhoto {
        photo_id: photo_id.to_string(),
        filename: filename.to_string(),
        image_bytes: Arc::clone(image_bytes),
        main_metadata,
        base_metadata: existing
            .as_ref()
            .map(|r| r.metadata.clone())
            .unwrap_or_default(),
        existing_vector: existing.as_ref().and_then(|r| r.vector.clone()),
        existing_has_embedding,
        new_embedding,
        species_vector,
        warnings,
        llm_request,
        thumbnail,
        full_source: None,
    })
}

/// Phase 2: fold in the LLM result, detect faces, and write the photo.
///
/// `llm_response` is `Some` exactly when [`prepare_one`] asked for one.
async fn finish_one(
    state: &AppState,
    store: &Arc<lrg_store::Store>,
    options: &ParsedOptions,
    prepared: PreparedPhoto,
    llm_response: Option<lrg_providers::types::MetadataGenerationResponse>,
) -> Result<Vec<String>, String> {
    let PreparedPhoto {
        photo_id,
        filename,
        image_bytes,
        mut main_metadata,
        base_metadata,
        existing_vector,
        existing_has_embedding,
        new_embedding,
        species_vector,
        warnings: warnings_from_phase_1,
        llm_request,
        thumbnail,
        full_source,
    } = prepared;
    let photo_id = photo_id.as_str();
    let filename = filename.as_str();

    // A vec, not one slot: metadata generation, faces and species can each
    // degrade independently, and a single `Option` meant whichever failed
    // second erased the other's report — the user was told about the species
    // model while the missing face model went unmentioned.
    //
    // Seeded from phase 1 rather than started empty: species identification
    // runs there now (its answer has to reach the prompt), and a warning it
    // raised is the user's only sign that a photo indexed without one.
    let mut warnings: Vec<String> = warnings_from_phase_1;

    // What this run wrote into the photo's text. Stored with it, so the plugin
    // can tell generated text from text that was there before and leaves
    // Lightroom's copy of the latter alone.
    let mut generated = TextFields::default();
    if let Some(request) = &llm_request {
        let response =
            llm_response.ok_or_else(|| "metadata generation returned no response".to_string())?;
        if !response.success {
            return Err(response
                .error
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Unknown metadata generation error".to_string()));
        }
        // The provider says `success: true` even when it dropped a field the
        // user asked for; `warning` is where it says so. Reading it here is
        // the whole reason the field exists — it was written as `None` by
        // every provider and read by nobody, so a photo that came back
        // without its caption counted as a clean success.
        if let Some(w) = response.warning.filter(|s| !s.trim().is_empty()) {
            warnings.push(format!("{filename}: {w}"));
        }
        if let Some(title) = response
            .title
            .filter(|s| request.generate_title && !s.is_empty())
        {
            generated.title = true;
            main_metadata.insert("title".into(), json!(title));
        }
        if let Some(caption) = response
            .caption
            .filter(|s| request.generate_caption && !s.is_empty())
        {
            generated.caption = true;
            main_metadata.insert("caption".into(), json!(caption));
        }
        if let Some(alt) = response
            .alt_text
            .filter(|s| request.generate_alt_text && !s.is_empty())
        {
            generated.alt_text = true;
            main_metadata.insert("alt_text".into(), json!(alt));
        }
        if let Some(keywords) = response.keywords.filter(|_| request.generate_keywords) {
            if !matches!(&keywords, Value::Array(a) if a.is_empty())
                && !matches!(&keywords, Value::Object(o) if o.is_empty())
            {
                generated.keywords = true;
                main_metadata.insert("keywords".into(), json!(keywords.to_string()));
                main_metadata.insert(
                    "flattened_keywords".into(),
                    json!(lrg_analysis::keywords::flatten_keywords_to_string(
                        &keywords
                    )),
                );
            }
        }
        custom_answers::store(
            &mut main_metadata,
            &request.custom_fields,
            response.custom_fields,
            options.run_id.as_deref(),
        );
        main_metadata.insert(
            "provider".into(),
            json!(options.provider.clone().unwrap_or_default()),
        );
        main_metadata.insert(
            "model".into(),
            json!(options.model.clone().unwrap_or_default()),
        );
    }
    if options.compute_metadata {
        // A virtual copy shares its master's row, so one run can come by twice.
        // The second time finds the text complete and generates nothing; the
        // list must still say what the run as a whole did.
        let run = options.run_id.as_deref();
        let stored_run = main_metadata
            .get(meta::GENERATED_RUN_FIELD)
            .and_then(Value::as_str);
        let in_this_run = if run.is_some() && run == stored_run {
            generated.and(TextFields::generated_in(&main_metadata))
        } else {
            generated
        };
        main_metadata.insert(
            meta::GENERATED_FIELDS_FIELD.into(),
            json!(in_this_run.names()),
        );
        main_metadata.insert(meta::GENERATED_RUN_FIELD.into(), json!(run));
    }
    main_metadata.insert(
        "run_date".into(),
        json!(chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()),
    );

    // "Replace ß with ss" used to run in `prepare_one`, i.e. *before* the LLM
    // answered — so it only ever saw metadata imported from the catalog and
    // never touched a single generated word, which is the entire point of the
    // option. It also ran over every value in the map, including `filename`,
    // quietly rewriting the stored name of a file called `Straße.jpg`. Hence
    // both changes: after the merge, and only over the fields the option is
    // about — those this run generated, not text the photo already had.
    if options.replace_ss {
        replace_sharp_s(&mut main_metadata, generated);
    }

    let final_vector = match &new_embedding {
        Some(v) => Some(v.clone()),
        None => existing_vector.filter(|_| existing_has_embedding),
    };
    main_metadata.insert("has_embedding".into(), json!(final_vector.is_some()));
    // Which function the stored vector came from, kept in step with
    // `has_embedding`: present exactly when there is a vector to describe, so
    // a photo that lost its embedding cannot keep a stale identity. A vector
    // that was only kept keeps the identity it has: calling an older model's
    // vector current would hide the photo from the re-indexing it needs, and
    // search would rank it by distances that mean nothing.
    if new_embedding.is_some() {
        main_metadata.insert(
            meta::EMBEDDING_MODEL_FIELD.into(),
            json!(lrg_ml::siglip::MODEL_ID),
        );
    } else if final_vector.is_none() {
        main_metadata.remove(meta::EMBEDDING_MODEL_FIELD);
    }
    meta::ensure_photo_metadata(photo_id, &mut main_metadata);

    if let Some(catalog_id) = &options.catalog_id {
        let mut ids_set = meta::parse_catalog_ids(&main_metadata);
        ids_set.insert(catalog_id.clone());
        main_metadata.insert(
            meta::CATALOG_IDS_FIELD.into(),
            json!(meta::serialize_catalog_ids(&ids_set)),
        );
    }

    // Everything below folds into `main_metadata` in place — faces (and
    // catalog_id, above) used to each cost their own IMAGE_TABLE
    // `merge_insert`, which scans the whole table to match the key and
    // mints a new dataset version every time; back-to-back per-photo
    // scans on a growing table is what drove the unbounded memory growth
    // during large indexing runs. One coalesced write at the end fixes
    // that, and also fixes a real bug: the old per-branch writes based
    // themselves on the stale pre-catalog_id `record`, so indexing with
    // both faces and catalog_id set silently dropped the catalog_ids
    // field once face processing's write landed last.
    if options.compute_faces {
        // "Checked" means checked *by the models this build runs*. A photo
        // whose faces were found by the retired SCRFD/ArcFace pair carries
        // embeddings from a different space, so trusting the flag would leave
        // it permanently un-re-detected while its rows quietly poisoned every
        // clustering run. Rows written before `face_model` existed have no
        // marker at all, which is correctly treated as "not this model".
        let already_checked = main_metadata
            .get("faces_checked")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && main_metadata.get("face_model").and_then(Value::as_str)
                == Some(state.face.model_id());
        // The cull pass also runs on a photo whose faces are already checked
        // when it was indexed before eye and face focus were measured — the
        // only way those reach a fully indexed catalog without re-running
        // identity, which the cull pass never writes.
        let focus_missing = options.face_pass == FacePass::QualityOnly
            && !main_metadata.contains_key(lrg_analysis::grouping::FOCUS_VERSION_KEY);
        // The same for the face state, once its model is on disk: a photo
        // prepared before it was downloaded is analysed on the next pass. A full
        // pass only when the photo has faces, since it re-runs identity for them.
        let has_faces = faces_detected(&main_metadata) > 0;
        let rows_behind =
            options.face_pass == FacePass::Full && main_metadata.contains_key(FACE_ROWS_BEHIND_KEY);
        let state_missing = (options.face_pass == FacePass::QualityOnly || has_faces)
            && state.face_state.is_cached()
            && (rows_behind || !lrg_analysis::grouping::face_state_is_current(&main_metadata));
        // And for a subject measured after the faces were: until the faces are
        // aggregated again, a bystander behind the subject still counts.
        let subject_unapplied = has_faces
            && lrg_analysis::grouping::subject_is_current(&main_metadata)
            && main_metadata.get(FACE_SUBJECT_KEY)
                != main_metadata.get(lrg_analysis::grouping::SUBJECT_VERSION_KEY);
        if options.regenerate_metadata
            || !already_checked
            || focus_missing
            || state_missing
            || subject_unapplied
        {
            // Decoded here rather than carried from phase 1: full RGB is by far
            // the largest per-photo allocation, and holding one per photo in
            // flight is how a bigger group would turn into a memory problem.
            // The decode is small next to the detector itself, and this is the
            // only place in phase 2 that needs pixels at all.
            // A decode failure is reported the same way a detector failure is,
            // as a warning: faces are optional and must not sink the photo.
            let t_decode = Instant::now();
            let mut working_dims = (0usize, 0usize);
            let face_state_model = state
                .face_state
                .is_cached()
                .then(|| Arc::clone(&state.face_state));
            let mut working_pixels: Option<Vec<u8>> = None;
            let face_result: Result<(Vec<_>, &str), String> = if !state.face.is_cached() {
                // Checked before decoding: without the model files the detector
                // fails anyway, and the decode would be pure waste.
                //
                // Names the fix, not the state. The overwhelmingly common
                // cause is a run started before the models finished
                // downloading, and "model not loaded" left the user with a
                // symptom and nowhere to go.
                Err(match state.face.recognizer() {
                    lrg_ml::faces::Recognizer::AuraFace
                        if state.face.paths().det_onnx.is_file() =>
                    {
                        "the AuraFace face model is missing — download it again under \
                         Face recognition in Plug-in Manager, or switch back to FaceNet, \
                         and index these photos again"
                            .to_string()
                    }
                    _ => "face model is not downloaded yet — run \"Download AI models\" \
                          in Plug-in Manager and index these photos again"
                        .to_string(),
                })
            } else {
                match image::load_from_memory(&image_bytes).map(|img| img.to_rgb8()) {
                    Ok(decoded) => {
                        let (width, height) = (decoded.width() as usize, decoded.height() as usize);
                        working_dims = (width, height);
                        let pixels = decoded.into_raw();
                        log::debug!(
                            "Photo {photo_id}: re-decode for faces took {:?}",
                            t_decode.elapsed()
                        );
                        let t0 = Instant::now();
                        let result = crate::cpu::heavy(|| {
                            state.face.detect_faces_with_model(
                                &pixels,
                                width,
                                height,
                                &FaceMetricsConfig::defaults(),
                                options.face_pass,
                            )
                        })
                        .map_err(|e| e.to_string());
                        log::debug!("Photo {photo_id}: face detect took {:?}", t0.elapsed());
                        if face_state_model.is_some() {
                            working_pixels = Some(pixels);
                        }
                        result
                    }
                    Err(e) => Err(format!("could not decode image: {e}")),
                }
            };
            // Eye and face focus again on the full-size original, and the face
            // state (eyes, smile, gaze) on the largest copy there is — only now
            // that there are faces, never for a photo without any. A failure
            // here costs the photo accuracy, not its faces, and says so.
            let state_ran = face_state_model.is_some();
            let (face_result, state_ran) = match face_result {
                Ok((faces, model)) if !faces.is_empty() => {
                    let t_full = Instant::now();
                    let measured = measure_faces(
                        faces,
                        working_dims,
                        working_pixels.take(),
                        full_source,
                        face_state_model,
                    )
                    .await;
                    for problem in measured.warnings {
                        log::warn!("Photo {photo_id}: {problem}");
                        warnings.push(format!("{filename}: {problem}"));
                    }
                    log::debug!(
                        "Photo {photo_id}: focus and face state took {:?}",
                        t_full.elapsed()
                    );
                    (Ok((measured.faces, model)), measured.state_ran)
                }
                other => (other, state_ran),
            };
            match face_result {
                // The quality-only pass has no identity embedding and no
                // thumbnail, so it must not touch FACE_TABLE at all: writing
                // empty vectors would corrupt person clustering, and clearing
                // the photo's existing rows would destroy identities a previous
                // full run had established. It also deliberately leaves
                // `faces_checked` unset, so `/v1/index/unprocessed` still
                // reports the photo as needing a real face pass later.
                Ok((faces, _)) if options.face_pass == FacePass::QualityOnly => {
                    // Before the readings are stamped as current: a photo whose rows
                    // could not be saved must be asked for again, or People could
                    // never read it.
                    let mut stamped = state_ran;
                    if state_ran {
                        match merge_face_state_into_rows(store, photo_id, &faces).await {
                            Ok(0) => {
                                main_metadata.remove(FACE_ROWS_BEHIND_KEY);
                            }
                            // Nothing to tell the user yet: People says so when
                            // asked, and names the full pass this queues.
                            Ok(unmatched) => {
                                log::debug!(
                                    "Photo {photo_id}: {unmatched} face row(s) match no face."
                                );
                                main_metadata.insert(FACE_ROWS_BEHIND_KEY.into(), json!(true));
                            }
                            Err(e) => {
                                log::warn!("Photo {photo_id}: face rows not updated: {e}");
                                stamped = false;
                                warnings.push(format!(
                                    "{filename}: eyes, smile and gaze could not be saved ({e}). \
                                     Choose 'Prepare now' in 'Cull Similar Photos' to try again."
                                ));
                            }
                        }
                    }
                    apply_face_aggregate(&mut main_metadata, &faces, working_dims, stamped);
                    log::debug!(
                        "Photo {photo_id}: cull pass scored {} face(s), no identity written.",
                        faces.len()
                    );
                }
                Ok((faces, face_model)) => {
                    let prefix = format!("{photo_id}_");
                    // Read before deleting: detection replaces this photo's rows
                    // wholesale, and a fresh row starts with an empty
                    // `person_id`, so without this every re-index wipes the
                    // identities the user established. Face ids are
                    // `{photo_id}_{n}`, so the prefix reaches this photo's rows
                    // without a scan of the whole table.
                    //
                    // Rows, and so People, only for faces with an identity:
                    // the tile pass's small faces count for culling alone.
                    let identity = &faces[..faces.iter().take_while(|f| !f.from_tiles).count()];
                    let replaced = store.replace_by_id_prefix(FACE_TABLE, &prefix, |previous| {
                        let embeddings: Vec<&[f32]> =
                            identity.iter().map(|f| f.embedding.as_slice()).collect();
                        // Only rows from the current models can be matched by
                        // embedding distance. A cosine distance between an
                        // ArcFace vector and a FaceNet one is a number, not a
                        // measurement, and `FACE_CARRY_OVER_MAX_DISTANCE` is
                        // tight enough that it would mostly refuse to carry
                        // anything over — but "mostly" is how one person's name
                        // ends up on another person's face.
                        let (previous, other_model): (Vec<StoreRecord>, Vec<StoreRecord>) =
                            previous.into_iter().partition(|r| {
                                r.metadata.get("face_model").and_then(Value::as_str)
                                    == Some(face_model)
                            });
                        let mut carried = carry_over_person_ids(&previous, &embeddings);
                        // Rows from the other recognizer (the user switched
                        // between FaceNet and AuraFace) are matched by where the
                        // face is instead: both use the same detector, so a
                        // re-detected face lands on its old box, and the names
                        // the user gave survive the switch.
                        let boxes: Vec<[i64; 4]> = identity.iter().map(|f| f.bbox).collect();
                        for (slot, by_box) in carried
                            .iter_mut()
                            .zip(carry_over_person_ids_by_box(&other_model, &boxes))
                        {
                            if slot.0.is_empty() && !slot.1 {
                                *slot = by_box;
                            }
                        }
                        let carried_count = carried
                            .iter()
                            .filter(|(p, manual)| !p.is_empty() || *manual)
                            .count();
                        if carried_count > 0 {
                            log::debug!(
                                "Photo {photo_id}: carried {carried_count} person assignment(s) \
                                 across re-detection."
                            );
                        }

                        identity
                            .iter()
                            .enumerate()
                            .map(|(i, f)| {
                                let mut m = Map::new();
                                m.insert("photo_id".into(), json!(photo_id));
                                m.insert("photo_uuid".into(), json!(photo_id));
                                m.insert("thumbnail".into(), json!(f.thumbnail_base64));
                                let (person_id, person_manual) =
                                    carried.get(i).cloned().unwrap_or_default();
                                m.insert("person_id".into(), json!(person_id));
                                m.insert("person_manual".into(), json!(person_manual));
                                m.insert(
                                    "bbox".into(),
                                    json!(serde_json::to_string(&f.bbox).unwrap()),
                                );
                                m.insert("face_area_ratio".into(), json!(f.area_ratio));
                                m.insert("face_sharpness".into(), json!(f.sharpness));
                                m.insert("face_det_score".into(), json!(f.det_score));
                                m.insert("face_center_proximity".into(), json!(f.center_proximity));
                                m.insert("face_eye_openness".into(), json!(f.eye_openness));
                                m.insert("face_blink_penalty".into(), json!(f.blink_penalty));
                                m.insert("face_occlusion".into(), json!(f.occlusion));
                                // Null when the face was too small to measure.
                                m.insert("face_eye_focus".into(), json!(f.eye_focus));
                                m.insert("face_focus".into(), json!(f.face_focus));
                                m.insert("face_eye_px".into(), json!(f.eye_px));
                                m.insert("face_focus_scale".into(), json!(f.focus_scale));
                                insert_face_state(&mut m, f.state.as_ref());
                                m.insert("face_model".into(), json!(face_model));
                                StoreRecord {
                                    id: format!("{photo_id}_{i}"),
                                    vector: Some(f.embedding.clone()),
                                    metadata: m,
                                }
                            })
                            .collect()
                    });
                    let replaced = replaced.await;
                    apply_face_aggregate(&mut main_metadata, &faces, working_dims, state_ran);
                    // Set for *both* outcomes. Flagging only the faceless branch
                    // meant a photo that has faces never counted as checked, so
                    // every later pass re-ran detection on it — and that path
                    // replaces the photo's rows, which is how person assignments
                    // used to disappear on a plain re-index.
                    match replaced {
                        Ok(()) => {
                            log::debug!("Photo {photo_id}: indexed {} face(s).", faces.len());
                            main_metadata.insert("faces_checked".into(), json!(true));
                            main_metadata.insert("face_model".into(), json!(face_model));
                            main_metadata.remove(FACE_ROWS_BEHIND_KEY);
                        }
                        // The photo's earlier faces and the people on them are
                        // still there. Marked as behind, so the next full pass
                        // detects the faces again.
                        Err(e) => {
                            log::error!("Photo {photo_id}: faces not stored: {e}");
                            main_metadata.insert(FACE_ROWS_BEHIND_KEY.into(), json!(true));
                            warnings.push(format!(
                                "{filename}: the faces could not be saved for People ({e}). \
                                 Run 'Tag & Describe Photos' on it again."
                            ));
                        }
                    }
                }
                Err(e) => {
                    log::warn!("Face detection/indexing failed for {photo_id}: {e}");
                    warnings.push(format!("{filename} faces: {e}"));
                }
            }
        }
    }

    // Only this run's changes go onto the row as it is now: the model's answer
    // can take minutes, and another request may have written to the photo since
    // it was read.
    let has_new_embedding = new_embedding.is_some();
    store
        .modify(IMAGE_TABLE, &[photo_id.to_string()], |id, current| {
            let Some(mut record) = current else {
                return Some(StoreRecord {
                    id: id.to_string(),
                    vector: final_vector.clone(),
                    metadata: main_metadata.clone(),
                });
            };
            let mut catalogs = meta::parse_catalog_ids(&record.metadata);
            catalogs.extend(options.catalog_id.clone());
            meta::apply_changes(&base_metadata, &main_metadata, &mut record.metadata);
            record.metadata.insert(
                meta::CATALOG_IDS_FIELD.into(),
                json!(meta::serialize_catalog_ids(&catalogs)),
            );
            if has_new_embedding {
                record.vector = final_vector.clone();
            }
            Some(record)
        })
        .await
        .map_err(|e| format!("Database update failed: {e}"))?;

    // After the row, so a photo that failed to store leaves no preview behind.
    // A preview that could not be made or written costs the photo nothing but
    // its picture on the search page, which then says it has none — but the
    // run says so too, since the user asked for this photo to be indexed.
    let preview = thumbnail.and_then(|jpeg| match state.lance_root() {
        Some(root) => crate::thumbnails::write(&root, photo_id, &jpeg)
            .map_err(|e| format!("could not be saved ({e})")),
        None => Err("no database is bound".to_string()),
    });
    if let Err(e) = preview {
        log::warn!("Photo {photo_id}: no preview for the search page: {e}");
        warnings.push(format!(
            "{filename}: no preview for the browser search page — {e}"
        ));
    }

    if let Some(vector) = species_vector {
        let mut species_meta = Map::new();
        species_meta.insert("photo_id".into(), json!(photo_id));
        species_meta.insert("uuid".into(), json!(photo_id));
        let species_record = StoreRecord {
            id: photo_id.to_string(),
            vector: Some(vector),
            metadata: species_meta,
        };
        if let Err(e) = store
            .upsert(SPECIES_TABLE, std::slice::from_ref(&species_record))
            .await
        {
            // Logged, not fatal: the identification itself is already stored
            // in IMAGE_TABLE. Losing the vector only costs a re-inference if
            // the taxonomy head is ever swapped.
            log::error!("Species embedding upsert failed for {photo_id}: {e}");
        }
    }

    Ok(warnings)
}

#[cfg(test)]
mod all_failed_tests {
    use super::all_failed_summary;

    #[test]
    fn a_single_failure_is_reported_as_it_stands() {
        let messages = vec!["a.jpg: the local model started repeating itself".to_string()];
        assert_eq!(all_failed_summary(&messages), messages[0]);
    }

    #[test]
    fn repeated_causes_are_named_once_and_the_rest_counted() {
        let mut messages: Vec<String> = (0..8).map(|i| format!("{i}.jpg: bad")).collect();
        messages.push("0.jpg: bad".to_string());
        let summary = all_failed_summary(&messages);
        assert!(summary.starts_with("0.jpg: bad | 1.jpg: bad"), "{summary}");
        assert!(summary.ends_with("| and 3 more"), "{summary}");
    }

    #[test]
    fn nothing_to_report_still_says_something() {
        assert!(!all_failed_summary(&[]).is_empty());
    }
}

#[cfg(test)]
mod starting_metadata_tests {
    use super::*;

    fn options(tasks: &str, regenerate: &str) -> ParsedOptions {
        let fields: HashMap<String, String> = [
            ("tasks".to_string(), tasks.to_string()),
            ("regenerate_metadata".to_string(), regenerate.to_string()),
        ]
        .into_iter()
        .collect();
        parse_options(&fields)
    }

    fn stored() -> Map<String, Value> {
        let mut m = Map::new();
        for (k, v) in [
            ("title", json!("A boy")),
            ("keywords", json!("[\"boy\"]")),
            ("provider", json!("openai")),
            ("species_rank", json!("class")),
            ("species_scientific_name", json!("Insecta")),
            ("species_checked", json!(true)),
            ("catalog_ids", json!("cat_a,cat_b")),
            ("has_embedding", json!(true)),
        ] {
            m.insert(k.to_string(), v);
        }
        m
    }

    /// The bug: redoing `cull` alone started from an empty row, so the stored
    /// embedding flag, the species and the catalog membership all vanished and
    /// the photo dropped out of search.
    #[test]
    fn redoing_one_task_keeps_what_the_other_tasks_wrote() {
        let m = starting_metadata(Some(&stored()), &options("cull", "true"), "a.jpg", "p1");
        assert_eq!(m["has_embedding"], json!(true));
        assert_eq!(m["catalog_ids"], json!("cat_a,cat_b"));
        assert_eq!(m["species_scientific_name"], json!("Insecta"));
        assert_eq!(m["title"], json!("A boy"));
    }

    #[test]
    fn redoing_species_drops_only_the_species_fields() {
        let m = starting_metadata(Some(&stored()), &options("species", "true"), "a.jpg", "p1");
        for key in SPECIES_TASK_FIELDS {
            assert!(!m.contains_key(*key), "{key} should be recomputed");
        }
        assert_eq!(m["title"], json!("A boy"));
        assert_eq!(m["has_embedding"], json!(true));
    }

    #[test]
    fn redoing_metadata_drops_only_the_llm_fields() {
        let m = starting_metadata(Some(&stored()), &options("metadata", "true"), "a.jpg", "p1");
        for key in METADATA_TASK_FIELDS {
            assert!(!m.contains_key(*key), "{key} should be recomputed");
        }
        assert_eq!(m["species_rank"], json!("class"));
        assert_eq!(m["catalog_ids"], json!("cat_a,cat_b"));
    }

    /// Without `redo` nothing is discarded, whatever the task.
    #[test]
    fn without_redo_the_stored_row_is_kept_whole() {
        let m = starting_metadata(
            Some(&stored()),
            &options("metadata,species", "false"),
            "a.jpg",
            "p1",
        );
        assert_eq!(m["title"], json!("A boy"));
        assert_eq!(m["species_rank"], json!("class"));
    }

    #[test]
    fn the_original_filename_applies_to_a_single_photo_only() {
        let fields: HashMap<String, String> = [("original_filename".to_string(), " a.CR3 ".into())]
            .into_iter()
            .collect();
        assert_eq!(
            original_filename_field(&fields, 1).as_deref(),
            Some("a.CR3")
        );
        assert_eq!(original_filename_field(&fields, 2), None);
        assert_eq!(original_filename_field(&HashMap::new(), 1), None);
        let blank: HashMap<String, String> = [("original_filename".to_string(), "  ".into())]
            .into_iter()
            .collect();
        assert_eq!(original_filename_field(&blank, 1), None);
    }

    #[test]
    fn a_photo_not_in_the_index_starts_from_its_identity() {
        let m = starting_metadata(None, &options("embeddings", "true"), "a.jpg", "p1");
        assert_eq!(m["filename"], json!("a.jpg"));
        assert_eq!(m["photo_id"], json!("p1"));
        assert_eq!(m["uuid"], json!("p1"));
        assert_eq!(m.len(), 3);
    }
}
