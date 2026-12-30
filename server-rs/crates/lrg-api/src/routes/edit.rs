//! `/v1/edit/recipe` and `/v1/edit/recipe/base64` — port of `routes/edit.py`: single-photo
//! LLM-backed Lightroom edit-recipe generation across all four providers,
//! few-shot injection from the user's own training examples (best-effort,
//! brute-force cosine search over the small `edit_training` table — same
//! pattern as `faces.rs`'s face-similarity query), per-control filtering,
//! and persistence into the photo's existing metadata record.
//!
//! Note: mirrors the real Python behavior, not the aspirational one —
//! `_extract_options` never populates `location_data` for this endpoint
//! (only the `/v1/index/photos` batch path wires EXIF location through), so the
//! edit prompt's "Photo taken in: ..." context is deliberately never
//! filled here either, matching production.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Multipart, State};
use axum::response::{IntoResponse, Json, Response};
use base64::Engine;
use chrono::Utc;
use serde_json::{json, Map, Value};

use lrg_providers::provider::{build_provider, ProviderSelection};
use lrg_providers::types::{EditGenerationRequest, EditGenerationResponse, ReasoningEffort};
use lrg_store::{meta, Store, StoreRecord, IMAGE_TABLE, TRAINING_TABLE};

use crate::routes::route_util::{
    parse_multipart, reasoning_effort_field, reasoning_effort_json, SinglePhotoForm,
};
use crate::state::AppState;

pub fn router() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route("/edit/recipe", axum::routing::post(edit_multipart))
        .route("/edit/recipe/base64", axum::routing::post(edit_base64))
}

pub(crate) struct EditOptions {
    provider: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    language: String,
    temperature: f64,
    /// An invalid value is answered with a 400 by the handlers, before parsing.
    reasoning_effort: ReasoningEffort,
    max_tokens: Option<u32>,
    prompt: Option<String>,
    submit_keywords: bool,
    submit_folder_names: bool,
    /// Whether the names on the photo's faces may be sent — see
    /// [`lrg_providers::types::MetadataGenerationRequest::submit_face_tags`].
    /// Defaults to true for the same wire-compatibility reason.
    submit_face_tags: bool,
    existing_keywords: Option<Vec<String>>,
    /// Face tags, kept apart from `existing_keywords` — see
    /// [`lrg_providers::types::MetadataGenerationRequest::existing_face_tags`].
    existing_face_tags: Option<Vec<String>>,
    folder_names: Option<String>,
    user_context: Option<String>,
    date_time: Option<String>,
    edit_intent: Option<String>,
    style_strength: f64,
    include_masks: bool,
    adjust_white_balance: bool,
    adjust_basic_tone: bool,
    adjust_presence: bool,
    adjust_color_mix: bool,
    do_color_grading: bool,
    use_tone_curve: bool,
    use_point_curve: bool,
    adjust_detail: bool,
    adjust_effects: bool,
    adjust_lens_corrections: bool,
    allow_auto_crop: bool,
    composition_mode: String,
    ollama_base_url: Option<String>,
    lmstudio_base_url: Option<String>,
    /// The "Other AI server" address, for provider `openai_compatible`.
    server_url: Option<String>,
    /// Engine tuning from the plugin's advanced fields; see `ParsedOptions`.
    engine: crate::llm_engine::EngineOverrides,
    catalog_id: Option<String>,
    use_training_style: bool,
    /// Whether the photo this edit is for is a raw file.
    ///
    /// Two consumers: the edit guardrails, to decide whether blown highlights
    /// have anything behind them, and the `temperature` scale — Lightroom
    /// exposes Kelvin for raw and a relative -100..100 for everything else.
    /// It cannot be recovered from the bytes the backend receives — those have
    /// already been normalised to JPEG — so the plugin sends it, and the
    /// filename is the fallback.
    pub(crate) is_raw: Option<bool>,
}

impl Default for EditOptions {
    fn default() -> Self {
        EditOptions {
            provider: None,
            model: None,
            api_key: None,
            language: "German".to_string(),
            temperature: 0.1,
            reasoning_effort: ReasoningEffort::default(),
            max_tokens: None,
            prompt: None,
            submit_keywords: false,
            submit_folder_names: false,
            submit_face_tags: true,
            existing_keywords: None,
            existing_face_tags: None,
            folder_names: None,
            user_context: None,
            date_time: None,
            edit_intent: None,
            style_strength: 0.5,
            include_masks: true,
            adjust_white_balance: true,
            adjust_basic_tone: true,
            adjust_presence: true,
            adjust_color_mix: true,
            do_color_grading: true,
            use_tone_curve: true,
            use_point_curve: true,
            adjust_detail: true,
            adjust_effects: true,
            adjust_lens_corrections: true,
            allow_auto_crop: true,
            composition_mode: "subtle".to_string(),
            ollama_base_url: None,
            lmstudio_base_url: None,
            server_url: None,
            catalog_id: None,
            use_training_style: true,
            is_raw: None,
            engine: crate::llm_engine::EngineOverrides::default(),
        }
    }
}

fn bool_field(fields: &HashMap<String, String>, key: &str, default: bool) -> bool {
    fields
        .get(key)
        .map(|v| v.to_lowercase() == "true")
        .unwrap_or(default)
}

pub(crate) fn parse_edit_options_form(fields: &HashMap<String, String>) -> EditOptions {
    let defaults = EditOptions::default();
    let parse_terms = |key: &str| {
        fields.get(key).map(|raw| {
            serde_json::from_str::<Vec<String>>(raw).unwrap_or_else(|_| {
                raw.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
        })
    };
    let existing_keywords = parse_terms("existing_keywords");
    let existing_face_tags = parse_terms("existing_face_tags");
    let composition_mode = fields
        .get("composition_mode")
        .map(|s| s.to_lowercase())
        .filter(|s| matches!(s.as_str(), "none" | "subtle" | "aggressive"))
        .unwrap_or(defaults.composition_mode);
    let style_strength = fields
        .get("style_strength")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(defaults.style_strength)
        .clamp(0.0, 1.0);

    EditOptions {
        provider: fields.get("provider").cloned(),
        model: fields.get("model").cloned(),
        api_key: fields.get("api_key").cloned(),
        language: fields.get("language").cloned().unwrap_or(defaults.language),
        temperature: fields
            .get("temperature")
            .and_then(|s| s.parse().ok())
            .unwrap_or(defaults.temperature),
        reasoning_effort: reasoning_effort_field(
            fields.get("reasoning_effort").map(String::as_str),
        )
        .unwrap_or_default(),
        max_tokens: fields.get("max_tokens").and_then(|s| s.parse().ok()),
        // Trimmed and dropped when blank, matching `/v1/index/photos`: a
        // prompt field the user emptied means "no persona of my own", and the
        // answer to that is DEFAULT_EDIT_SYSTEM_PROMPT, not a system prompt
        // with nothing in it.
        prompt: fields
            .get("prompt")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        submit_keywords: bool_field(fields, "submit_keywords", false),
        submit_folder_names: bool_field(fields, "submit_folder_names", false),
        submit_face_tags: bool_field(fields, "submit_face_tags", true),
        existing_keywords,
        existing_face_tags,
        folder_names: fields.get("folder_names").cloned(),
        user_context: fields.get("user_context").cloned(),
        date_time: fields.get("date_time").cloned(),
        edit_intent: fields.get("edit_intent").cloned(),
        style_strength,
        include_masks: bool_field(fields, "include_masks", true),
        adjust_white_balance: bool_field(fields, "adjust_white_balance", true),
        adjust_basic_tone: bool_field(fields, "adjust_basic_tone", true),
        adjust_presence: bool_field(fields, "adjust_presence", true),
        adjust_color_mix: bool_field(fields, "adjust_color_mix", true),
        do_color_grading: bool_field(fields, "do_color_grading", true),
        use_tone_curve: bool_field(fields, "use_tone_curve", true),
        use_point_curve: bool_field(fields, "use_point_curve", true),
        adjust_detail: bool_field(fields, "adjust_detail", true),
        adjust_effects: bool_field(fields, "adjust_effects", true),
        adjust_lens_corrections: bool_field(fields, "adjust_lens_corrections", true),
        allow_auto_crop: bool_field(fields, "allow_auto_crop", true),
        composition_mode,
        ollama_base_url: fields.get("ollama_base_url").cloned(),
        lmstudio_base_url: fields.get("lmstudio_base_url").cloned(),
        server_url: fields.get("server_url").cloned(),
        engine: crate::routes::llm::engine_overrides_from_fields(fields),
        catalog_id: fields
            .get("catalog_id")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        use_training_style: bool_field(fields, "use_training_style", true),
        // Absent means "unknown", which is not the same as false: the plugin
        // may predate this field, and guessing raw for it would hand a JPEG
        // highlight headroom it does not have.
        is_raw: fields.get("is_raw").map(|v| v.to_lowercase() == "true"),
    }
}

fn parse_edit_options_json(data: &Value) -> EditOptions {
    let defaults = EditOptions::default();
    let get_str = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_string);
    let get_bool =
        |key: &str, default: bool| data.get(key).and_then(Value::as_bool).unwrap_or(default);

    let json_terms = |key: &str| {
        data.get(key).and_then(|v| match v {
            Value::Array(arr) => Some(
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect(),
            ),
            Value::String(s) => Some(
                s.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
            ),
            _ => None,
        })
    };
    let existing_keywords = json_terms("existing_keywords");
    let existing_face_tags = json_terms("existing_face_tags");
    let composition_mode = get_str("composition_mode")
        .map(|s| s.to_lowercase())
        .filter(|s| matches!(s.as_str(), "none" | "subtle" | "aggressive"))
        .unwrap_or(defaults.composition_mode);
    let style_strength = data
        .get("style_strength")
        .and_then(Value::as_f64)
        .unwrap_or(defaults.style_strength)
        .clamp(0.0, 1.0);

    EditOptions {
        engine: crate::routes::llm::engine_overrides_from_json(data),
        provider: get_str("provider"),
        model: get_str("model"),
        api_key: get_str("api_key"),
        language: get_str("language").unwrap_or(defaults.language),
        temperature: data
            .get("temperature")
            .and_then(Value::as_f64)
            .unwrap_or(defaults.temperature),
        reasoning_effort: reasoning_effort_json(data).unwrap_or_default(),
        max_tokens: data
            .get("max_tokens")
            .and_then(Value::as_u64)
            .map(|v| v as u32),
        prompt: get_str("prompt"),
        submit_keywords: get_bool("submit_keywords", false),
        submit_folder_names: get_bool("submit_folder_names", false),
        submit_face_tags: get_bool("submit_face_tags", true),
        existing_keywords,
        existing_face_tags,
        folder_names: get_str("folder_names"),
        user_context: get_str("user_context"),
        date_time: get_str("date_time"),
        edit_intent: get_str("edit_intent"),
        style_strength,
        include_masks: get_bool("include_masks", true),
        adjust_white_balance: get_bool("adjust_white_balance", true),
        adjust_basic_tone: get_bool("adjust_basic_tone", true),
        adjust_presence: get_bool("adjust_presence", true),
        adjust_color_mix: get_bool("adjust_color_mix", true),
        do_color_grading: get_bool("do_color_grading", true),
        use_tone_curve: get_bool("use_tone_curve", true),
        use_point_curve: get_bool("use_point_curve", true),
        adjust_detail: get_bool("adjust_detail", true),
        adjust_effects: get_bool("adjust_effects", true),
        adjust_lens_corrections: get_bool("adjust_lens_corrections", true),
        allow_auto_crop: get_bool("allow_auto_crop", true),
        composition_mode,
        ollama_base_url: get_str("ollama_base_url"),
        lmstudio_base_url: get_str("lmstudio_base_url"),
        server_url: get_str("server_url"),
        catalog_id: get_str("catalog_id")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        use_training_style: get_bool("use_training_style", true),
        is_raw: data.get("is_raw").and_then(Value::as_bool),
    }
}

fn controls_map(options: &EditOptions) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("include_masks".into(), json!(options.include_masks));
    m.insert(
        "adjust_white_balance".into(),
        json!(options.adjust_white_balance),
    );
    m.insert("adjust_basic_tone".into(), json!(options.adjust_basic_tone));
    m.insert("adjust_presence".into(), json!(options.adjust_presence));
    m.insert("adjust_color_mix".into(), json!(options.adjust_color_mix));
    m.insert("do_color_grading".into(), json!(options.do_color_grading));
    m.insert("use_tone_curve".into(), json!(options.use_tone_curve));
    m.insert("use_point_curve".into(), json!(options.use_point_curve));
    m.insert("adjust_detail".into(), json!(options.adjust_detail));
    m.insert("adjust_effects".into(), json!(options.adjust_effects));
    m.insert(
        "adjust_lens_corrections".into(),
        json!(options.adjust_lens_corrections),
    );
    m.insert("allow_auto_crop".into(), json!(options.allow_auto_crop));
    m.insert("composition_mode".into(), json!(options.composition_mode));
    m
}

pub(crate) fn cosine_distance(a: &[f32], b: &[f32]) -> f64 {
    let dot: f64 = a.iter().zip(b).map(|(x, y)| *x as f64 * *y as f64).sum();
    let na: f64 = a
        .iter()
        .map(|x| (*x as f64) * (*x as f64))
        .sum::<f64>()
        .sqrt();
    let nb: f64 = b
        .iter()
        .map(|x| (*x as f64) * (*x as f64))
        .sum::<f64>()
        .sqrt();
    if na <= 0.0 || nb <= 0.0 {
        1.0
    } else {
        1.0 - dot / (na * nb)
    }
}

/// Best-effort port of `query_similar_training_examples`: reuse the
/// photo's own stored CLIP embedding (skip silently if absent — no image
/// re-embedding here, same as Python's best-effort try/except), brute-force
/// cosine-rank the (typically small) `edit_training` table, and shape the
/// top matches as the few-shot JSON `prompts::format_training_example` expects.
/// Why a training-style request came back with nothing, for the user.
///
/// "Learn from my edits" silently doing nothing is worse than it not being
/// offered: the edit still arrives, just without the style the user asked for,
/// and there was no way to tell the two apart.
pub(crate) enum NoTrainingExamples {
    /// The photo has never been indexed, so there is no embedding to match
    /// training examples against.
    PhotoNotIndexed,
    /// The photo is fine; the user has not saved any usable examples yet.
    NoneStored,
    /// Examples are stored, but every one was embedded with an earlier search
    /// model, whose vectors mean nothing next to this photo's.
    Outdated,
}

impl NoTrainingExamples {
    pub(crate) fn message(&self) -> &'static str {
        match self {
            NoTrainingExamples::PhotoNotIndexed => {
                "Style matching was skipped: this photo is not indexed yet, so there is no \
                 embedding to compare your saved edits against. Run Analyze & Index with \
                 \"Enable smart photo search\" on it first."
            }
            NoTrainingExamples::NoneStored => {
                "Style matching was skipped: no usable training examples are stored yet. \
                 Use \"Save Edits as AI Training Examples\" on photos you have edited yourself."
            }
            NoTrainingExamples::Outdated => OUTDATED_TRAINING_EXAMPLES,
        }
    }
}

/// Said when every stored training example predates the current search model.
pub(crate) const OUTDATED_TRAINING_EXAMPLES: &str =
    "Style matching was skipped: your saved training examples were made with the previous AI \
     search model and cannot be compared with this one. Run \"Save Edits as AI Training \
     Examples\" again on those photos to replace them.";

/// Whether a stored training example's vector came from the current search
/// model. Examples saved before the model was recorded carry no identity and
/// count as outdated: they were all embedded with the earlier model.
pub(crate) fn training_example_is_current(metadata: &Map<String, Value>) -> bool {
    metadata
        .get(meta::EMBEDDING_MODEL_FIELD)
        .and_then(Value::as_str)
        == Some(lrg_ml::siglip::MODEL_ID)
}

/// The white-balance keys of a saved develop-settings blob (Lightroom's raw
/// family `Temperature`/`Tint`, the non-raw family
/// `IncrementalTemperature`/`IncrementalTint`, and the `WhiteBalance` mode),
/// plus the recipe schema's spelling, since examples can come from either
/// shape.
const WHITE_BALANCE_KEYS: [&str; 7] = [
    "Temperature",
    "Tint",
    "IncrementalTemperature",
    "IncrementalTint",
    "WhiteBalance",
    "temperature",
    "tint",
];

/// Strip the white balance from an example saved from a file whose
/// white-balance scale differs from the photo being edited.
///
/// The few-shot block exists to give the model the user's own numbers to anchor
/// on. A Kelvin `Temperature` offered as a reference for a JPEG — or an
/// `IncrementalTemperature` offset for a raw file — anchors it on a number that
/// is meaningless for the target, while the schema it must answer in declares
/// the other range entirely. Tint changes meaning with it (absolute on raw, an
/// offset otherwise), so the whole family goes; every other develop setting
/// means the same thing on both kinds of file.
///
/// An unknown raw status on either side means no conflict can be established,
/// so nothing is removed.
fn drop_incompatible_white_balance(
    settings: &mut Value,
    example_is_raw: Option<bool>,
    target_is_raw: Option<bool>,
) -> bool {
    let (Some(example), Some(target)) = (example_is_raw, target_is_raw) else {
        return false;
    };
    if example == target {
        return false;
    }
    let Some(map) = settings.as_object_mut() else {
        return false;
    };
    let mut removed = false;
    for key in WHITE_BALANCE_KEYS {
        removed |= map.remove(key).is_some();
    }
    removed
}

pub(crate) async fn fetch_training_examples(
    store: &Store,
    photo_id: &str,
    n_results: usize,
    target_is_raw: Option<bool>,
) -> Result<Vec<Value>, NoTrainingExamples> {
    let Ok(mut existing) = store.get(IMAGE_TABLE, &[photo_id.to_string()]).await else {
        return Err(NoTrainingExamples::PhotoNotIndexed);
    };
    let Some(query_embedding) = existing.pop().and_then(|r| r.vector) else {
        return Err(NoTrainingExamples::PhotoNotIndexed);
    };

    let Ok(records) = store.scan_all(TRAINING_TABLE).await else {
        return Err(NoTrainingExamples::NoneStored);
    };
    let with_vector = records.iter().filter(|r| r.vector.is_some()).count();
    let mut scored: Vec<(f64, StoreRecord)> = records
        .into_iter()
        .filter(|r| training_example_is_current(&r.metadata))
        .filter_map(|r| {
            let v = r.vector.clone()?;
            Some((cosine_distance(&query_embedding, &v), r))
        })
        .collect();
    scored.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    scored.truncate(n_results);
    if scored.is_empty() {
        return Err(if with_vector > 0 {
            NoTrainingExamples::Outdated
        } else {
            NoTrainingExamples::NoneStored
        });
    }

    let mut dropped_temperature = 0usize;
    let examples: Vec<Value> = scored
        .into_iter()
        .map(|(_, r)| {
            let mut develop_settings = r
                .metadata
                .get("develop_settings")
                .and_then(Value::as_str)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .unwrap_or_else(|| json!({}));
            let example_is_raw = r.metadata.get("is_raw").and_then(Value::as_bool);
            if drop_incompatible_white_balance(&mut develop_settings, example_is_raw, target_is_raw)
            {
                dropped_temperature += 1;
            }
            json!({
                "label": r.metadata.get("label").cloned().unwrap_or(json!("")),
                "filename": r.metadata.get("filename").cloned().unwrap_or(json!("")),
                "summary": r.metadata.get("summary").cloned().unwrap_or(json!("")),
                "develop_settings": develop_settings,
            })
        })
        .collect();
    if dropped_temperature > 0 {
        log::debug!(
            "Photo {photo_id}: dropped the white balance from {dropped_temperature} few-shot example(s) saved from files on the other temperature scale."
        );
    }
    Ok(examples)
}

pub(crate) async fn generate_edit_recipe_for_photo(
    state: &AppState,
    store: Option<&Store>,
    options: &EditOptions,
    image_bytes: &[u8],
    photo_id: &str,
    filename: Option<&str>,
) -> EditGenerationResponse {
    let provider = options
        .provider
        .as_deref()
        .unwrap_or("ollama")
        .to_lowercase();
    let model = options.model.clone().unwrap_or_default();

    let mut request = EditGenerationRequest::new(
        image_bytes.to_vec(),
        photo_id.to_string(),
        provider.clone(),
        model,
    );
    request.api_key = options.api_key.clone();
    request.language = options.language.clone();
    request.temperature = options.temperature;
    request.reasoning_effort = options.reasoning_effort;
    request.max_tokens = options.max_tokens;
    request.system_prompt = options.prompt.clone();
    request.submit_keywords = options.submit_keywords;
    request.submit_folder_names = options.submit_folder_names;
    request.submit_face_tags = options.submit_face_tags;
    request.existing_keywords = options.existing_keywords.clone();
    request.existing_face_tags = options.existing_face_tags.clone();
    request.folder_names = options.folder_names.clone();
    request.user_context = options.user_context.clone();
    request.date_time = options.date_time.clone();
    request.edit_intent = options.edit_intent.clone();
    request.style_strength = options.style_strength;
    request.include_masks = options.include_masks;
    request.adjust_white_balance = options.adjust_white_balance;
    request.adjust_basic_tone = options.adjust_basic_tone;
    request.adjust_presence = options.adjust_presence;
    request.adjust_color_mix = options.adjust_color_mix;
    request.do_color_grading = options.do_color_grading;
    request.use_tone_curve = options.use_tone_curve;
    request.use_point_curve = options.use_point_curve;
    request.adjust_detail = options.adjust_detail;
    request.adjust_effects = options.adjust_effects;
    request.adjust_lens_corrections = options.adjust_lens_corrections;
    request.allow_auto_crop = options.allow_auto_crop;
    request.composition_mode = options.composition_mode.clone();
    request.ollama_base_url = options.ollama_base_url.clone();
    request.lmstudio_base_url = options.lmstudio_base_url.clone();
    // Decides which `temperature` scale the schema declares and the
    // normalizer clamps to: Kelvin for raw, -100..100 for everything else.
    request.is_raw = options.is_raw;

    // Surfaced rather than swallowed: the plugin already renders `warning`,
    // and "learn from my edits" quietly falling back to the generic prompt is
    // exactly the kind of silent no-op this endpoint should not have.
    let mut training_warning: Option<&'static str> = None;
    if options.use_training_style {
        if let Some(store) = store {
            match fetch_training_examples(store, photo_id, 3, options.is_raw).await {
                Ok(examples) => request.training_examples = examples,
                Err(reason) => training_warning = Some(reason.message()),
            }
        }
    }

    let local_engine = match crate::routes::llm::engine_for_request(
        state,
        &provider,
        &request.model,
        options.engine,
    )
    .await
    {
        Ok(engine) => engine,
        Err(e) => return edit_fail(photo_id, e),
    };
    let mut response = match build_provider(&ProviderSelection {
        local_engine,
        name: provider,
        api_key: options.api_key.clone(),
        ollama_base_url: options.ollama_base_url.clone(),
        lmstudio_base_url: options.lmstudio_base_url.clone(),
        server_url: options.server_url.clone(),
    }) {
        Ok(client) => client.generate_edit_recipe(&request).await,
        Err(e) => edit_fail(photo_id, e),
    };

    if response.success {
        if let Some(mut recipe) = response.recipe.take() {
            // Guardrails before the control filter, not after: a move the user
            // switched off must not first be scaled and then discarded, which
            // would spend budget on a field that never reaches the photo and
            // shrink the ones that do.
            let applied = crate::edit_budget::measure_and_apply(
                &mut recipe,
                image_bytes,
                &capture_conditions(options, filename, image_bytes),
                crate::edit_budget::FaceReaders::when_downloaded(&state.face, &state.face_state),
            );
            response.guardrail_reasons = applied.reasons;
            if let Some(msg) = applied.warning {
                response.warning = Some(match response.warning.take() {
                    Some(existing) => format!("{existing}\n{msg}"),
                    None => msg,
                });
            }
            if !response.guardrail_reasons.is_empty() {
                log::info!(
                    "Photo {photo_id}: edit constrained by the frame ({}).",
                    response.guardrail_reasons.join(", ")
                );
            }
            let controls = controls_map(options);
            response.recipe = Some(lrg_providers::edit_recipe::filter_edit_recipe_by_controls(
                &recipe, &controls,
            ));
        }
    }
    // Appended rather than assigned: a provider-level warning says something
    // about the edit that was produced, and losing it to say the style was
    // skipped would trade one silent failure for another.
    if let Some(msg) = training_warning {
        response.warning = Some(match response.warning.take() {
            Some(existing) => format!("{existing}\n{msg}"),
            None => msg.to_string(),
        });
    }
    response
}

/// What the camera was doing, as far as the guardrails care.
///
/// `is_raw` prefers what the plugin said, because it reads Lightroom's own
/// `fileFormat` and is therefore authoritative. The filename is the fallback
/// for older plugins and for `/v1/edit/recipe/base64` callers that send neither — it is a
/// heuristic, and one whose unknown case reads as *not* raw, so a frame that
/// cannot be placed gets the conservative budget.
pub(crate) fn capture_conditions(
    options: &EditOptions,
    filename: Option<&str>,
    image_bytes: &[u8],
) -> lrg_analysis::edit_guardrails::CaptureConditions {
    lrg_analysis::edit_guardrails::CaptureConditions {
        iso: lrg_imaging::capture::read_iso(image_bytes),
        is_raw: options
            .is_raw
            .unwrap_or_else(|| filename.is_some_and(lrg_imaging::capture::is_raw_filename)),
    }
}

fn edit_fail(uuid: &str, error: String) -> EditGenerationResponse {
    EditGenerationResponse {
        uuid: uuid.to_string(),
        success: false,
        error: Some(error),
        ..Default::default()
    }
}

/// Port of `_persist_edit_recipe`: merge the recipe into the photo's
/// existing metadata record (preserving its embedding untouched), or
/// create a metadata-only record if the photo was never indexed. A record that
/// cannot be read is an error, not a photo that was never indexed.
pub(crate) async fn persist_edit_recipe(
    store: &Store,
    photo_id: &str,
    filename: Option<&str>,
    recipe: &Value,
    options: &EditOptions,
) -> Result<(), String> {
    store
        .modify(IMAGE_TABLE, &[photo_id.to_string()], |id, existing| {
            let mut record = existing.unwrap_or_else(|| StoreRecord {
                id: id.to_string(),
                vector: None,
                metadata: Map::new(),
            });
            write_edit_fields(&mut record.metadata, photo_id, filename, recipe, options);
            Some(record)
        })
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// What the user is told when [`persist_edit_recipe`] failed.
pub(crate) const EDIT_NOT_STORED: &str =
    "The edit is ready, but the backend could not store a copy of it with the photo's record in \
     the index. Nothing on the photo is affected; the backend log has the cause.";

/// The fields an edit leaves on its photo's record.
fn write_edit_fields(
    metadata: &mut Map<String, Value>,
    photo_id: &str,
    filename: Option<&str>,
    recipe: &Value,
    options: &EditOptions,
) {
    if let Some(f) = filename {
        metadata.insert("filename".into(), json!(f));
    }
    metadata.insert("edit_recipe".into(), json!(recipe.to_string()));
    metadata.insert(
        "edit_summary".into(),
        recipe.get("summary").cloned().unwrap_or(json!("")),
    );
    metadata.insert(
        "edit_warnings".into(),
        json!(recipe
            .get("warnings")
            .cloned()
            .unwrap_or(json!([]))
            .to_string()),
    );
    let edit_model = options
        .model
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            metadata
                .get("edit_model")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| {
            metadata
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    if let Some(m) = edit_model {
        metadata.insert("edit_model".into(), json!(m));
    }
    if let Some(p) = &options.provider {
        metadata.insert("edit_provider".into(), json!(p));
    }
    metadata.insert(
        "edit_run_date".into(),
        json!(Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()),
    );
    // `json!(None::<String>)` is JSON `null`, not an absent field, so the
    // unconditional insert stored `"provider": null` on every edit made
    // without an explicit provider — a value every reader then has to special
    // case. Leave the field out instead.
    if let Some(provider) = &options.provider {
        metadata
            .entry("provider")
            .or_insert_with(|| json!(provider));
    }
    if let Some(model) = &options.model {
        metadata.entry("model").or_insert_with(|| json!(model));
    }
    let has_embedding_existing = metadata
        .get("has_embedding")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    metadata
        .entry("has_embedding")
        .or_insert(json!(has_embedding_existing));

    meta::ensure_photo_metadata(photo_id, metadata);

    if let Some(catalog_id) = &options.catalog_id {
        let mut ids_set = meta::parse_catalog_ids(metadata);
        ids_set.insert(catalog_id.clone());
        metadata.insert(
            meta::CATALOG_IDS_FIELD.into(),
            json!(meta::serialize_catalog_ids(&ids_set)),
        );
    }
}

/// The provider's warning slot as one list entry per note.
///
/// `generate_edit_recipe_for_photo` appends the style-training note to
/// whatever the provider already put in `warning`, one note per line. Collected
/// as a single entry, a provider note and a training note would reach the plugin
/// as one combined text, which it counts as its own cause instead of grouping it
/// with the same note on other photos.
pub(crate) fn warning_entries(warning: Option<String>) -> Vec<String> {
    warning
        .iter()
        .flat_map(|w| w.lines())
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

pub(crate) fn success_payload(
    photo_id: &str,
    recipe: &Value,
    options: &EditOptions,
    warnings: &[String],
    guardrail_reasons: &[String],
) -> Value {
    let now = Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let mut payload = json!({
        "status": "success",
        "photo_id": photo_id,
        "uuid": photo_id,
        "edit": recipe,
        "edit_summary": recipe.get("summary").cloned().unwrap_or(json!("")),
        "edit_warnings": recipe.get("warnings").cloned().unwrap_or(json!([])),
        "edit_model": options.model,
        "edit_rundate": now,
        // Separate from `edit_warnings`, which are the model's own remarks
        // about what it could not do. These are the backend's, about what the
        // photograph would not take.
        "guardrail_reasons": guardrail_reasons,
        "guardrail_explanations": guardrail_explanations(guardrail_reasons),
        // The backend's notes about this run (style-match confidence, white
        // balance not transferred, ...), one entry each: a list, because a
        // single slot loses the second report.
        "warnings": warnings,
    });
    // Legacy, for plugins that read only the single `warning` string: the same
    // notes joined. Remove once every supported plugin reads `warnings`.
    if !warnings.is_empty() {
        payload["warning"] = json!(warnings.join("\n"));
    }
    payload
}

/// The user-facing sentence for each reason code.
///
/// Resolved here rather than in the plugin so the wording lives next to the
/// rule that produces it — `GuardrailReason::explanation` is written for a
/// photographer, and a second copy in Lua would drift from the thresholds it
/// describes. Unknown codes are dropped rather than echoed: a plugin talking to
/// a newer backend should show nothing rather than a bare identifier.
pub(crate) fn guardrail_explanations(codes: &[String]) -> Vec<String> {
    use lrg_analysis::edit_guardrails::GuardrailReason::*;
    const ALL: [lrg_analysis::edit_guardrails::GuardrailReason; 9] = [
        HardLightNoAddedContrast,
        NoTonalHeadroom,
        FlatLightContrastAllowed,
        HighlightsUnrecoverable,
        HighIsoShadowsLimited,
        ShadowsAlreadyClipped,
        FaceHardLight,
        FaceBelowSurroundings,
        FaceBlown,
    ];
    codes
        .iter()
        .filter_map(|code| {
            ALL.iter()
                .find(|reason| reason.code() == code)
                .map(|reason| reason.explanation().to_string())
        })
        .collect()
}

async fn edit_multipart(State(state): State<Arc<AppState>>, mut multipart: Multipart) -> Response {
    log::info!("Edit recipe request received");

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
    let SinglePhotoForm {
        photo_ids,
        image_bytes,
        filename,
        fields,
    } = form.into_single_photo();

    if let Some(refused) = crate::middleware::bind_from_fields(&state, &fields).await {
        return refused;
    }

    let Some(image_bytes) = image_bytes else {
        return Json(json!({"error": "Mismatch between number of images and photo IDs, or no images provided"}))
            .into_response();
    };
    if photo_ids.len() != 1 {
        return Json(json!({"error": "Mismatch between number of images and photo IDs, or no images provided"}))
            .into_response();
    }
    let photo_id = &photo_ids[0];

    if let Err(e) = reasoning_effort_field(fields.get("reasoning_effort").map(String::as_str)) {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({"error": e})),
        )
            .into_response();
    }
    let options = parse_edit_options_form(&fields);
    finish_edit(
        &state,
        &options,
        &image_bytes,
        photo_id,
        filename.as_deref(),
    )
    .await
}

async fn edit_base64(State(state): State<Arc<AppState>>, body: Option<Json<Value>>) -> Response {
    log::info!("Edit recipe base64 request received");
    let data = body.map(|Json(v)| v).unwrap_or(Value::Null);

    let image_b64 = data.get("image").and_then(Value::as_str);
    let photo_id = data
        .get("photo_id")
        .and_then(Value::as_str)
        .or_else(|| data.get("uuid").and_then(Value::as_str));
    let filename = data.get("filename").and_then(Value::as_str);

    let (Some(image_b64), Some(photo_id), Some(_filename)) = (image_b64, photo_id, filename) else {
        return Json(json!({"error": "Missing required fields: image, photo_id, filename"}))
            .into_response();
    };
    let Ok(image_bytes) = base64::engine::general_purpose::STANDARD.decode(image_b64) else {
        return Json(json!({"error": "Missing required fields: image, photo_id, filename"}))
            .into_response();
    };

    if let Err(e) = reasoning_effort_json(&data) {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({"error": e})),
        )
            .into_response();
    }
    let options = parse_edit_options_json(&data);
    finish_edit(&state, &options, &image_bytes, photo_id, filename).await
}

async fn finish_edit(
    state: &Arc<AppState>,
    options: &EditOptions,
    image_bytes: &[u8],
    photo_id: &str,
    filename: Option<&str>,
) -> Response {
    let store = state.store();
    let response = generate_edit_recipe_for_photo(
        state,
        store.as_deref(),
        options,
        image_bytes,
        photo_id,
        filename,
    )
    .await;

    let Some(recipe) = response.recipe.filter(|_| response.success) else {
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"status": "error", "error": response.error.unwrap_or_else(|| "Edit generation failed".to_string())})),
        )
            .into_response();
    };

    let mut warnings = warning_entries(response.warning);
    if let Some(store) = &store {
        if let Err(e) = persist_edit_recipe(store, photo_id, filename, &recipe, options).await {
            log::error!("Failed to persist edit recipe for {photo_id}: {e}");
            warnings.push(EDIT_NOT_STORED.to_string());
        }
    }

    let mut payload = success_payload(
        photo_id,
        &recipe,
        options,
        &warnings,
        &response.guardrail_reasons,
    );
    payload["input_tokens"] = json!(response.input_tokens);
    payload["output_tokens"] = json!(response.output_tokens);
    Json(payload).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A training example is only comparable with the model that embedded it;
    /// one saved before the identity was recorded was embedded by the earlier
    /// model and must not pass as current.
    #[test]
    fn training_examples_from_another_model_are_not_current() {
        let with = |model: Option<&str>| {
            let mut m = Map::new();
            if let Some(model) = model {
                m.insert(meta::EMBEDDING_MODEL_FIELD.into(), json!(model));
            }
            m
        };
        assert!(training_example_is_current(&with(Some(
            lrg_ml::siglip::MODEL_ID
        ))));
        assert!(!training_example_is_current(&with(Some(
            lrg_ml::siglip::LEGACY_MODEL_ID
        ))));
        assert!(!training_example_is_current(&with(None)));
    }

    /// Exactly the multipart field names `SearchIndexAPI.generateEditRecipePhoto`
    /// and `SearchIndexAPI.styleEdit` put on the wire. Both plugin functions feed
    /// this same parser (`style_edit.rs` calls it too), so this is the one place
    /// the plugin/backend field-name contract can be pinned.
    fn plugin_fields() -> HashMap<String, String> {
        [
            ("style_strength", "0.8"),
            ("composition_mode", "aggressive"),
            ("adjust_white_balance", "false"),
            ("adjust_basic_tone", "false"),
            ("adjust_presence", "false"),
            ("adjust_color_mix", "false"),
            ("do_color_grading", "false"),
            ("use_tone_curve", "false"),
            ("use_point_curve", "false"),
            ("adjust_detail", "false"),
            ("adjust_effects", "false"),
            ("adjust_lens_corrections", "false"),
            ("allow_auto_crop", "false"),
            ("include_masks", "false"),
            ("is_raw", "true"),
            ("api_key", "sk-test"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    #[test]
    fn blank_prompt_falls_back_to_the_default_edit_persona() {
        // The plugin's prompt field can be emptied. Sending that through as an
        // empty system prompt is not what the user asked for -- it means "no
        // persona of my own" -- and `/v1/index/photos` has always read it that
        // way. This route used to keep the empty string.
        let mut fields = plugin_fields();
        fields.insert("prompt".to_string(), "   ".to_string());
        assert!(parse_edit_options_form(&fields).prompt.is_none());

        fields.insert("prompt".to_string(), String::new());
        assert!(parse_edit_options_form(&fields).prompt.is_none());

        fields.remove("prompt");
        assert!(parse_edit_options_form(&fields).prompt.is_none());
    }

    #[test]
    fn a_real_prompt_is_kept_and_trimmed() {
        let mut fields = plugin_fields();
        fields.insert(
            "prompt".to_string(),
            "  Retouch like a purist.  ".to_string(),
        );
        assert_eq!(
            parse_edit_options_form(&fields).prompt.as_deref(),
            Some("Retouch like a purist.")
        );
    }

    #[test]
    fn creative_controls_from_the_plugin_reach_the_options() {
        // Regression: the plugin assembled all of these and sent only
        // `include_masks`, so every checkbox in the Creative Controls group and the
        // style-strength slider silently did nothing.
        let opts = parse_edit_options_form(&plugin_fields());

        assert!(!opts.adjust_white_balance);
        assert!(!opts.adjust_basic_tone);
        assert!(!opts.adjust_presence);
        assert!(!opts.adjust_color_mix);
        assert!(!opts.do_color_grading);
        assert!(!opts.use_tone_curve);
        assert!(!opts.use_point_curve);
        assert!(!opts.adjust_detail);
        assert!(!opts.adjust_effects);
        assert!(!opts.adjust_lens_corrections);
        assert!(!opts.allow_auto_crop);
        assert!(!opts.include_masks);
        assert_eq!(opts.style_strength, 0.8);
        assert_eq!(opts.composition_mode, "aggressive");
        // Not a creative control, but it travels on the same form: the
        // guardrails need to know whether clipped highlights are recoverable,
        // and the exported JPEG no longer carries that.
        assert_eq!(opts.is_raw, Some(true));
    }

    #[test]
    fn analysis_depth_is_read_from_the_form_and_from_json() {
        let mut fields = plugin_fields();
        fields.insert("reasoning_effort".to_string(), "medium".to_string());
        assert_eq!(
            parse_edit_options_form(&fields).reasoning_effort,
            ReasoningEffort::Medium
        );
        assert_eq!(
            parse_edit_options_form(&HashMap::new()).reasoning_effort,
            ReasoningEffort::Low
        );
        let data = json!({"reasoning_effort": "high"});
        assert_eq!(
            parse_edit_options_json(&data).reasoning_effort,
            ReasoningEffort::High
        );
    }

    #[test]
    fn api_key_survives_the_style_edit_fallback_path() {
        // The style-engine fallback used to omit `api_key`, and there is no
        // environment-variable fallback further down, so the first run of a new
        // user reached the provider with an empty bearer token.
        let opts = parse_edit_options_form(&plugin_fields());
        assert_eq!(opts.api_key.as_deref(), Some("sk-test"));
    }

    #[test]
    fn omitted_toggles_default_to_on() {
        // Why the plugin must send an explicit "false" rather than omitting the
        // field: absent booleans are read as enabled.
        let opts = parse_edit_options_form(&HashMap::new());

        assert!(opts.adjust_white_balance);
        assert!(opts.do_color_grading);
        assert!(opts.allow_auto_crop);
        assert!(opts.include_masks);
        assert_eq!(opts.style_strength, 0.5);
        assert_eq!(opts.composition_mode, "subtle");
        // `is_raw` is the exception: absent means "unknown", not "yes". A
        // guessed raw flag would license highlight recovery the file cannot do.
        assert_eq!(opts.is_raw, None);
    }

    #[test]
    fn style_strength_is_clamped_and_composition_mode_validated() {
        let mut fields = HashMap::new();
        fields.insert("style_strength".to_string(), "9.5".to_string());
        fields.insert("composition_mode".to_string(), "wild".to_string());
        let opts = parse_edit_options_form(&fields);

        assert_eq!(opts.style_strength, 1.0);
        assert_eq!(opts.composition_mode, "subtle", "unknown mode falls back");
    }

    #[test]
    fn a_wrong_scale_white_balance_is_kept_out_of_the_few_shot_block() {
        // A Kelvin number offered to the model as a reference for a JPEG
        // anchors it on a value the target's schema cannot even express.
        let mut settings = json!({
            "WhiteBalance": "Custom",
            "Temperature": 5600,
            "Tint": 12,
            "Exposure2012": 0.3,
        });
        assert!(drop_incompatible_white_balance(
            &mut settings,
            Some(true),
            Some(false)
        ));
        for key in ["WhiteBalance", "Temperature", "Tint"] {
            assert!(settings.get(key).is_none(), "{key} survived");
        }
        assert_eq!(
            settings["Exposure2012"],
            json!(0.3),
            "everything else means the same on both kinds of file"
        );

        let mut non_raw = json!({"IncrementalTemperature": 12, "IncrementalTint": -4});
        assert!(drop_incompatible_white_balance(
            &mut non_raw,
            Some(false),
            Some(true)
        ));
        assert_eq!(non_raw, json!({}));
    }

    #[test]
    fn a_matching_example_keeps_its_white_balance() {
        let mut settings = json!({"WhiteBalance": "Custom", "Temperature": 5600, "Tint": 3});
        assert!(!drop_incompatible_white_balance(
            &mut settings,
            Some(true),
            Some(true)
        ));
        assert_eq!(settings["Temperature"], json!(5600));
        assert_eq!(settings["Tint"], json!(3));
    }

    #[test]
    fn an_unknown_raw_status_removes_nothing() {
        // Examples saved before the flag existed would otherwise lose their
        // white balance on every edit after upgrading.
        for (example, target) in [(None, Some(true)), (Some(true), None), (None, None)] {
            let mut settings = json!({"Temperature": 5600});
            assert!(!drop_incompatible_white_balance(
                &mut settings,
                example,
                target
            ));
            assert_eq!(
                settings["Temperature"],
                json!(5600),
                "{example:?} vs {target:?}"
            );
        }
    }

    #[test]
    fn warning_entries_keeps_a_provider_note_and_a_training_note_apart() {
        assert_eq!(
            warning_entries(Some(
                "Gemini fell back to high.\nStyle training skipped.".into()
            )),
            vec!["Gemini fell back to high.", "Style training skipped."]
        );
        assert_eq!(warning_entries(Some("only one".into())), vec!["only one"]);
        assert!(warning_entries(Some(" \n".into())).is_empty());
        assert!(warning_entries(None).is_empty());
    }

    #[test]
    fn success_payload_lists_warnings_and_keeps_the_legacy_string() {
        let options = parse_edit_options_form(&HashMap::new());
        let recipe = json!({"summary": "s", "global": {}, "masks": [], "warnings": []});
        let warnings = vec!["first".to_string(), "second".to_string()];
        let payload = success_payload("p1", &recipe, &options, &warnings, &[]);
        assert_eq!(payload["warnings"], json!(["first", "second"]));
        assert_eq!(payload["warning"], json!("first\nsecond"));

        let payload = success_payload("p1", &recipe, &options, &[], &[]);
        assert_eq!(payload["warnings"], json!([]));
        assert!(payload.get("warning").is_none());
    }
}
