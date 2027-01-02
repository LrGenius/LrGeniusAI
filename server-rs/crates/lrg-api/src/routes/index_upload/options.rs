//! What a request asks for: the form fields of `/v1/index/photos`, read into
//! [`ParsedOptions`].

use std::collections::HashMap;

use chrono::Utc;
use serde_json::Value;

use lrg_imaging::location::LocationTags;
use lrg_ml::faces::FacePass;
use lrg_providers::custom_fields::{parse_fields, CustomField};
use lrg_providers::types::{KeywordCategories, KeywordTree, ReasoningEffort};

use crate::routes::route_util::reasoning_effort_field;
use crate::text_fields::TextFields;

pub(crate) struct ParsedOptions {
    pub(super) compute_embeddings: bool,
    /// Score the photo with AestheticSigLIP and name its genre. Set by the
    /// `aesthetic` task and by both tasks that read the pixels, `embeddings` and
    /// `cull`, so a photo indexed either way carries a score without anyone
    /// asking for it separately.
    pub(super) compute_aesthetic: bool,
    pub(super) compute_faces: bool,
    /// Find the photo's subject (RF-DETR-Seg) and measure focus on it and on
    /// the background. Set by the `cull` task and by `subject` alone.
    pub(super) compute_subject: bool,
    /// How much of the face pipeline to run. The `cull` task only reads the
    /// quality proxies, so it skips FaceNet and the thumbnail encode.
    pub(super) face_pass: FacePass,
    pub(super) compute_metadata: bool,
    /// Run BioCLIP 2 and write a taxonomic identification.
    pub(super) compute_species: bool,
    /// Only run BioCLIP on photos the organism prompt gate lets through.
    ///
    /// On by default because BioCLIP is a ViT-L/14 — a few hundred ms per
    /// photo on CPU — and most of a general photo library has no organism in
    /// it. The gate itself is free: it scores the SigLIP2 embedding indexing
    /// already computed. Users who know their selection is all wildlife can
    /// turn it off and skip the (small) chance of a false negative.
    pub(super) species_prefilter: bool,
    /// Gate threshold in `0..1`. Deliberately low: a false positive costs one
    /// wasted BioCLIP pass whose result the rank floor then discards, a false
    /// negative silently loses a species the user wanted.
    /// [`DEFAULT_SPECIES_PREFILTER_THRESHOLD`] is the default.
    pub(super) species_prefilter_threshold: f64,
    pub(super) species_classify: lrg_ml::bioclip::ClassifyConfig,
    pub(super) regenerate_metadata: bool,
    /// Without `regenerate_metadata`: generate the requested text fields that
    /// are still empty on a photo that has some text already. Off unless the
    /// caller asks, because it means a model request for photos an ordinary
    /// run skips (see [`crate::text_fields::to_generate`]).
    pub(super) fill_missing_fields: bool,
    /// Names the caller's run, so that two requests of one run for the same
    /// row are told from two runs.
    pub(super) run_id: Option<String>,
    /// Text fields this photo has in Lightroom, from the single-photo
    /// multipart path; by-path requests carry them per photo in
    /// [`PhotoOverrides::filled_fields`].
    pub(super) filled_fields: Option<Vec<String>>,
    pub(super) replace_ss: bool,
    pub(super) catalog_id: Option<String>,
    pub(super) provider: Option<String>,
    pub(super) model: Option<String>,
    pub(super) api_key: Option<String>,
    pub(super) capture_time: Option<f64>,
    /// Batch-level exposure compensation, from the single-photo multipart
    /// path. `/v1/index/photos/by-path` carries it per photo instead — see
    /// [`PhotoOverrides::exposure_bias`].
    pub(super) exposure_bias: Option<f64>,
    /// Whether the original is a raw file, from the multipart path. Stored
    /// with the photo rather than used during indexing: style training has to
    /// keep raw and rendered originals apart, because Lightroom's white balance
    /// is Kelvin (`Temperature`) for one and a relative -100..100 offset
    /// (`IncrementalTemperature`) for the other. Absent when the
    /// plugin could not read the format.
    pub(super) is_raw: Option<bool>,
    /// How many photos to hand the provider per LLM call. `None` means "ask
    /// the provider", which is what callers should normally do — the useful
    /// width is a property of the loaded engine, not of the request.
    pub(super) llm_batch_size: Option<usize>,
    /// Engine tuning from the plugin's advanced fields. Changing any of these
    /// makes the next request reload the engine, so they are user settings
    /// rather than per-photo options.
    pub(super) engine: crate::llm_engine::EngineOverrides,
    pub(super) metadata_request: MetadataOptions,
}

/// Per-photo values that must not be shared across a grouped request.
///
/// `/v1/index/photos/by-path` can carry several photos in one call, but the option
/// fields arrive flat, one set for the whole request. These are exactly the
/// ones `prompts.rs` classifies as volatile — reusing one photo's capture
/// time, keywords or folders for the whole group would feed the model context
/// belonging to a different photo. Absent entries fall back to the
/// batch-level options, which is what every single-photo request does.
#[derive(Default, Clone)]
pub(crate) struct PhotoOverrides {
    pub capture_time: Option<f64>,
    pub date_time: Option<String>,
    pub existing_keywords: Option<Vec<String>>,
    /// Face tags for this photo, separate from `existing_keywords` — see
    /// [`lrg_providers::types::MetadataGenerationRequest::existing_face_tags`].
    pub existing_face_tags: Option<Vec<String>>,
    pub folder_names: Option<String>,
    /// Exposure compensation in EV (`exposureBias` in the Lightroom SDK).
    ///
    /// Not prompt context like the others — it is the decisive evidence for
    /// bracket detection during culling, which has no other way to tell an AEB
    /// sequence from a burst, and there is no batch-level fallback because a
    /// per-photo EV shared across a group would be actively misleading.
    pub exposure_bias: Option<f64>,
    /// Per-photo raw flag, for `/v1/index/photos/by-path`. Falls back to the
    /// batch-level [`ParsedOptions::is_raw`] when absent.
    pub is_raw: Option<bool>,
    /// Where the catalog says this photo was taken.
    ///
    /// The plugin reads Lightroom's own location fields and sends them, which
    /// is the only source that survives everything: normalising a raw original
    /// re-encodes it to a metadata-free JPEG, and the catalog also holds
    /// corrections the file was never rewritten with.
    pub location: Option<LocationTags>,
    /// The text fields (`title`, `caption`, `alt_text`) this photo has text in
    /// in Lightroom. A run that fills gaps leaves them alone even when the
    /// index does not know the text.
    pub filled_fields: Option<Vec<String>>,
    /// What the user wrote about this photo. Empty means "nothing", and does
    /// not fall back to the batch's.
    pub user_context: Option<String>,
}

/// The metadata-generation-specific subset of `_extract_options`, kept
/// separate since it's only consulted when `compute_metadata` is set.
pub(super) struct MetadataOptions {
    pub(super) language: String,
    /// Only the local providers use it; the cloud ones take `reasoning_effort`.
    pub(super) temperature: f64,
    pub(super) reasoning_effort: ReasoningEffort,
    pub(super) max_tokens: Option<u32>,
    pub(super) generate_keywords: bool,
    pub(super) generate_caption: bool,
    pub(super) generate_title: bool,
    pub(super) generate_alt_text: bool,
    pub(super) submit_keywords: bool,
    pub(super) submit_folder_names: bool,
    /// Whether the names on the photo's faces may be sent to the model.
    ///
    /// Defaults to true, which is not the plugin's default but the right one
    /// for the wire: a plugin old enough not to send the field only ever sends
    /// `existing_face_tags` when its own keyword switch is on, so trusting
    /// what arrived keeps that client's behaviour exactly as it was. A new
    /// plugin sends the field and decides for itself.
    pub(super) submit_face_tags: bool,
    /// Whether the photo's own GPS may be turned into place names and sent to
    /// the model along with the image.
    ///
    /// The plugin has always sent this field and the backend has always
    /// ignored it, reading location from the EXIF regardless — so the switch
    /// existed on the wire but not in behaviour. Defaults to true so existing
    /// installs keep the context they have been getting.
    pub(super) submit_gps: bool,
    /// Batch-level location, for the single-photo transports. Per-photo
    /// [`PhotoOverrides::location`] wins when both are present.
    pub(super) location: Option<LocationTags>,
    pub(super) existing_keywords: Option<Vec<String>>,
    pub(super) existing_face_tags: Option<Vec<String>>,
    pub(super) folder_names: Option<String>,
    pub(super) user_context: Option<String>,
    /// Custom system prompt from the plugin's "Instructions / Prompt" field
    /// (multipart/JSON field `prompt`). `None` falls back to
    /// `DEFAULT_SYSTEM_PROMPT`.
    pub(super) system_prompt: Option<String>,
    pub(super) date_time: Option<String>,
    pub(super) keyword_categories: Option<KeywordCategories>,
    pub(super) bilingual_keywords: bool,
    pub(super) keyword_secondary_language: Option<String>,
    pub(super) generate_aliases: bool,
    pub(super) catalog_keywords: Option<Vec<String>>,
    /// The user's own questions for this run.
    pub(super) custom_fields: Vec<CustomField>,
    pub(super) ollama_base_url: Option<String>,
    pub(super) lmstudio_base_url: Option<String>,
    /// The "Other AI server" address, for provider `openai_compatible`.
    pub(super) server_url: Option<String>,
}

impl MetadataOptions {
    /// The text fields this run was asked for.
    pub(super) fn requested_fields(&self) -> TextFields {
        TextFields {
            title: self.generate_title,
            caption: self.generate_caption,
            alt_text: self.generate_alt_text,
            keywords: self.generate_keywords,
        }
    }
}

/// Reads the catalog's location fields out of a request.
///
/// Shared by every transport: the multipart form sends them flat, the by-path
/// route sends them per image, and both arrive here as string lookups. Empty
/// strings are dropped rather than stored, so a photo Lightroom knows no city
/// for does not arrive with an empty one that would suppress reverse geocoding.
pub(crate) fn location_from_fields(get: &dyn Fn(&str) -> Option<String>) -> Option<LocationTags> {
    let text = |key: &str| {
        get(key)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let coordinate = |key: &str| text(key).and_then(|v| v.parse::<f64>().ok());

    let tags = LocationTags {
        location: text("location_sublocation"),
        city: text("location_city"),
        state: text("location_state"),
        country: text("location_country"),
        country_code: text("location_country_code"),
        gps_latitude: coordinate("gps_latitude"),
        gps_longitude: coordinate("gps_longitude"),
        gps_place_distance_km: None,
    };
    // Latitude without longitude is not a position; keep the place names and
    // drop the half-pair rather than reverse-geocoding a guess.
    let tags = if tags.gps_latitude.is_none() || tags.gps_longitude.is_none() {
        LocationTags {
            gps_latitude: None,
            gps_longitude: None,
            ..tags
        }
    } else {
        tags
    };
    (!tags.is_empty()).then_some(tags)
}

/// Parses the `keyword_categories` multipart field (JSON, sent by the plugin
/// as either a flat array of category names or a nested object mapping
/// category -> subcategories) into `KeywordCategories`. Absent, unparsable,
/// or empty input yields `None` (matching "no hierarchy configured").
fn parse_keyword_categories(raw: &str) -> Option<KeywordCategories> {
    let value: Value = serde_json::from_str(raw).ok()?;
    value_to_keyword_categories(&value)
}

fn value_to_keyword_categories(value: &Value) -> Option<KeywordCategories> {
    match value {
        Value::Array(items) => {
            let list: Vec<String> = items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            if list.is_empty() {
                None
            } else {
                Some(KeywordCategories::Flat(list))
            }
        }
        Value::Object(map) => {
            if map.is_empty() {
                None
            } else {
                Some(KeywordCategories::Nested(value_to_keyword_tree(value)))
            }
        }
        _ => None,
    }
}

fn value_to_keyword_tree(value: &Value) -> KeywordTree {
    match value {
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| (k.clone(), value_to_keyword_tree(v)))
            .collect(),
        _ => KeywordTree::default(),
    }
}

fn parse_string_list(raw: &str) -> Option<Vec<String>> {
    serde_json::from_str::<Vec<String>>(raw).ok().or_else(|| {
        let list: Vec<String> = raw
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if list.is_empty() {
            None
        } else {
            Some(list)
        }
    })
}

fn bool_field(fields: &HashMap<String, String>, key: &str, default: bool) -> bool {
    fields
        .get(key)
        .map(|v| v.to_lowercase() == "true")
        .unwrap_or(default)
}

/// The run's custom field definitions (`custom_fields`, a JSON list).
pub(super) fn custom_fields_field(
    fields: &HashMap<String, String>,
) -> Result<Vec<CustomField>, String> {
    parse_fields(fields.get("custom_fields").map_or("", String::as_str))
}

/// The name of the photo's original file, when the uploader sends it.
///
/// The plugin often uploads a JPEG rendition, which the multipart part names
/// `018A0344.jpg` for a file that is `018A0344.CR3` in the catalog. The part's
/// name still decides how the bytes are decoded, so this only replaces the
/// `filename` that is stored and shown. It applies to a single-photo upload
/// only: one name cannot stand for a batch.
pub(super) fn original_filename_field(
    fields: &HashMap<String, String>,
    photo_count: usize,
) -> Option<String> {
    if photo_count != 1 {
        return None;
    }
    fields
        .get("original_filename")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Default organism-gate threshold, **calibrated per SigLIP2 model**: the score
/// is a softmax over cosines scaled by a fixed `LOGIT_SCALE`, so how far apart
/// the prompt pairs land depends on the model.
///
/// Measured over a 197-photo catalog with 49 BioCLIP identifications
/// (`examples/siglip_thresholds.rs`): the 384 center-crop model separated them
/// cleanly at 0.35 (no identified photo below it, every other photo below it),
/// yet still skipped three of that catalog's nine cats. On the NaFlex model the
/// same 0.35 would have skipped 22 of the 49. At 0.10 none of the 49 is skipped
/// (the lowest identified score is 0.114) and 136 of the 148 photos without an
/// organism still are.
///
/// The NaFlex scores separate worse than the old ones did: the cats that the
/// 0.35 gate lost sit at 0.12-0.22, among photos that are *not* organisms (a
/// birthday cake at 0.31, cupcakes at 0.28). So a lower gate buys back animals
/// and also lets a few non-organisms through to BioCLIP, which then answers at a
/// coarse rank ("Fungi" for cupcakes, 0.52). Going lower than 0.10 only adds
/// more of those; going higher loses the cats again. Re-measure and move it
/// whenever `lrg_ml::siglip::MODEL_ID` changes.
pub(crate) const DEFAULT_SPECIES_PREFILTER_THRESHOLD: f64 = 0.10;

pub(crate) fn parse_options(fields: &HashMap<String, String>) -> ParsedOptions {
    let tasks: Vec<String> = match fields.get("tasks") {
        Some(s) if !s.is_empty() => {
            if s.starts_with('[') {
                serde_json::from_str::<Vec<String>>(s)
                    .unwrap_or_else(|_| s.split(',').map(|t| t.trim().to_string()).collect())
            } else {
                s.split(',').map(|t| t.trim().to_string()).collect()
            }
        }
        _ => vec!["embeddings".to_string()],
    };
    let has_task = |t: &str| tasks.iter().any(|x| x == t);

    // `cull` is the fast ingest path: everything culling actually reads
    // (pHash, image metrics, face quality) and nothing it does not. It
    // deliberately does *not* imply `embeddings` or `metadata` — the SigLIP2
    // embedding is ~316-480ms/photo and the LLM is seconds, while culling uses
    // the embedding only as a secondary near-duplicate signal that pHash plus
    // capture time already covers for bursts. A later full Tag & Describe run
    // backfills embeddings without redoing any of this.
    let cull_pass = has_task("cull");

    let default_classify = lrg_ml::bioclip::ClassifyConfig::default();

    let reg_val = fields
        .get("regenerate_metadata")
        .or_else(|| fields.get("regenerateMetadata"));
    let regenerate_metadata = reg_val.map(|v| v.to_lowercase() == "true").unwrap_or(true);

    let catalog_id = fields
        .get("catalog_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // Absent, unparseable or zero all mean "let the provider decide", so a
    // stray `llm_batch_size=0` cannot stall a run.
    let llm_batch_size = fields
        .get("llm_batch_size")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|n| *n > 0);

    let capture_time = fields
        .get("date_time_unix")
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| {
            fields.get("date_time").and_then(|s| {
                let normalized = if let Some(stripped) = s.strip_suffix('Z') {
                    format!("{stripped}+00:00")
                } else {
                    s.clone()
                };
                chrono::DateTime::parse_from_rfc3339(&normalized)
                    .ok()
                    .map(|dt| dt.with_timezone(&Utc).timestamp() as f64)
            })
        });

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

    ParsedOptions {
        compute_embeddings: has_task("embeddings"),
        compute_aesthetic: has_task("aesthetic") || has_task("embeddings") || cull_pass,
        compute_faces: has_task("faces") || cull_pass,
        compute_subject: has_task("subject") || cull_pass,
        face_pass: if has_task("faces") {
            FacePass::Full
        } else {
            FacePass::QualityOnly
        },
        compute_metadata: has_task("metadata"),
        compute_species: has_task("species"),
        species_prefilter: bool_field(fields, "species_prefilter", true),
        species_prefilter_threshold: fields
            .get("species_prefilter_threshold")
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| (0.0..=1.0).contains(v))
            .unwrap_or(DEFAULT_SPECIES_PREFILTER_THRESHOLD),
        species_classify: lrg_ml::bioclip::ClassifyConfig {
            min_confidence: fields
                .get("species_min_confidence")
                .and_then(|s| s.trim().parse::<f32>().ok())
                .filter(|v| (0.0..=1.0).contains(v))
                .unwrap_or(default_classify.min_confidence),
            top_k: fields
                .get("species_top_k")
                .and_then(|s| s.trim().parse::<usize>().ok())
                .filter(|n| *n > 0)
                .unwrap_or(default_classify.top_k),
        },
        regenerate_metadata,
        fill_missing_fields: bool_field(fields, "fill_missing_fields", false),
        filled_fields: parse_terms("filled_fields"),
        run_id: fields
            .get("run_id")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        replace_ss: bool_field(fields, "replace_ss", false),
        catalog_id,
        provider: fields.get("provider").cloned(),
        model: fields.get("model").cloned(),
        api_key: fields.get("api_key").cloned(),
        capture_time,
        exposure_bias: fields
            .get("exposure_bias")
            .and_then(|s| s.trim().parse::<f64>().ok()),
        is_raw: fields
            .get("is_raw")
            .map(|s| s.trim().eq_ignore_ascii_case("true")),
        llm_batch_size,
        engine: crate::routes::llm::engine_overrides_from_fields(fields),
        metadata_request: MetadataOptions {
            language: fields
                .get("language")
                .cloned()
                .unwrap_or_else(|| "German".to_string()),
            temperature: fields
                .get("temperature")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0.1),
            // An invalid value is answered with a 400 in `process_batch`.
            reasoning_effort: reasoning_effort_field(
                fields.get("reasoning_effort").map(String::as_str),
            )
            .unwrap_or_default(),
            max_tokens: fields.get("max_tokens").and_then(|s| s.parse().ok()),
            generate_keywords: bool_field(fields, "generate_keywords", true),
            generate_caption: bool_field(fields, "generate_caption", true),
            generate_title: bool_field(fields, "generate_title", true),
            generate_alt_text: bool_field(fields, "generate_alt_text", true),
            submit_keywords: bool_field(fields, "submit_keywords", false),
            submit_folder_names: bool_field(fields, "submit_folder_names", false),
            submit_face_tags: bool_field(fields, "submit_face_tags", true),
            submit_gps: bool_field(fields, "submit_gps", true),
            location: location_from_fields(&|key| fields.get(key).cloned()),
            existing_keywords,
            existing_face_tags,
            folder_names: fields.get("folder_names").cloned(),
            user_context: fields.get("user_context").cloned(),
            system_prompt: fields
                .get("prompt")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            date_time: fields
                .get("date_time")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            keyword_categories: fields
                .get("keyword_categories")
                .and_then(|raw| parse_keyword_categories(raw)),
            bilingual_keywords: bool_field(fields, "bilingual_keywords", false),
            keyword_secondary_language: fields
                .get("keyword_secondary_language")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            generate_aliases: bool_field(fields, "generate_aliases", false),
            catalog_keywords: fields
                .get("catalog_keywords")
                .and_then(|s| parse_string_list(s)),
            // Invalid definitions are answered with a 400 in `process_batch`.
            custom_fields: custom_fields_field(fields).unwrap_or_default(),
            ollama_base_url: fields.get("ollama_base_url").cloned(),
            lmstudio_base_url: fields.get("lmstudio_base_url").cloned(),
            server_url: fields.get("server_url").cloned(),
        },
    }
}

#[cfg(test)]
mod keyword_option_tests {
    use super::super::metadata::build_metadata_request;
    use super::super::species::species_for_prompt;
    use super::*;
    use serde_json::{json, Map};

    fn fields(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// Without this, a grouped request would hand every photo the first
    /// photo's capture time, keywords and folders.
    #[test]
    fn per_image_context_wins_over_the_batch_wide_fields() {
        let opts = parse_options(&fields(&[
            ("date_time", "2026-01-01 00:00:00"),
            ("existing_keywords", r#"["batch"]"#),
            ("folder_names", "BatchFolder"),
        ]));
        let overrides = PhotoOverrides {
            user_context: None,
            capture_time: Some(1234.0),
            date_time: Some("2026-08-07 12:00:00".to_string()),
            existing_keywords: Some(vec!["mine".to_string()]),
            existing_face_tags: Some(vec!["Ivo".to_string()]),
            folder_names: Some("MyFolder".to_string()),
            exposure_bias: None,
            is_raw: None,
            location: None,
            filled_fields: None,
        };
        let req = build_metadata_request(
            &opts,
            &overrides,
            opts.metadata_request.requested_fields(),
            &[],
            "p1",
            None,
            None,
        );
        assert_eq!(req.date_time.as_deref(), Some("2026-08-07 12:00:00"));
        assert_eq!(req.existing_keywords, Some(vec!["mine".to_string()]));
        assert_eq!(req.existing_face_tags, Some(vec!["Ivo".to_string()]));
        assert_eq!(req.folder_names.as_deref(), Some("MyFolder"));
    }

    /// Analysis depth reaches the provider request; an absent one is the
    /// `low` every request asked for before the setting existed.
    #[test]
    fn analysis_depth_reaches_the_request() {
        let opts = parse_options(&fields(&[("reasoning_effort", "high")]));
        let req = build_metadata_request(
            &opts,
            &PhotoOverrides::default(),
            opts.metadata_request.requested_fields(),
            &[],
            "p1",
            None,
            None,
        );
        assert_eq!(req.reasoning_effort, ReasoningEffort::High);

        let opts = parse_options(&fields(&[]));
        let req = build_metadata_request(
            &opts,
            &PhotoOverrides::default(),
            opts.metadata_request.requested_fields(),
            &[],
            "p1",
            None,
            None,
        );
        assert_eq!(req.reasoning_effort, ReasoningEffort::Low);
        // The plug-in's own default, not a second one of the backend's.
        assert_eq!(req.temperature, 0.1);
    }

    /// The single-photo path sends no per-image context, so it must keep
    /// reading the flat fields exactly as it always has.
    #[test]
    fn absent_per_image_context_falls_back_to_the_batch_fields() {
        let opts = parse_options(&fields(&[
            ("date_time", "2026-01-01 00:00:00"),
            ("existing_keywords", r#"["batch"]"#),
            ("folder_names", "BatchFolder"),
        ]));
        let req = build_metadata_request(
            &opts,
            &PhotoOverrides::default(),
            opts.metadata_request.requested_fields(),
            &[],
            "p1",
            None,
            None,
        );
        assert_eq!(req.date_time.as_deref(), Some("2026-01-01 00:00:00"));
        assert_eq!(req.existing_keywords, Some(vec!["batch".to_string()]));
        assert_eq!(req.folder_names.as_deref(), Some("BatchFolder"));
    }

    /// Face tags arrive in their own field and stay out of the keyword list:
    /// merged back together they would read as scenery again (issue #315).
    #[test]
    fn face_tags_parse_separately_from_keywords() {
        let opts = parse_options(&fields(&[
            ("existing_keywords", r#"["beach","sunset"]"#),
            ("existing_face_tags", r#"["Ivo"]"#),
        ]));
        let req = build_metadata_request(
            &opts,
            &PhotoOverrides::default(),
            opts.metadata_request.requested_fields(),
            &[],
            "p1",
            None,
            None,
        );
        assert_eq!(
            req.existing_keywords,
            Some(vec!["beach".to_string(), "sunset".to_string()])
        );
        assert_eq!(req.existing_face_tags, Some(vec!["Ivo".to_string()]));
    }

    /// The catalog is the source that survives everything: a raw original is
    /// re-encoded before anything reads it, so what Lightroom knows has to
    /// travel as fields (issue #321).
    #[test]
    fn the_catalog_location_reaches_the_prompt() {
        let opts = parse_options(&fields(&[
            ("location_city", "Ribadeo"),
            ("location_state", "Galicia"),
            ("location_country", "Spain"),
            ("location_country_code", "ES"),
            ("gps_latitude", "43.537"),
            ("gps_longitude", "-7.0409"),
        ]));
        let req = build_metadata_request(
            &opts,
            &PhotoOverrides::default(),
            opts.metadata_request.requested_fields(),
            &[],
            "p1",
            None,
            None,
        );
        let location = req.location_data.expect("a location");
        assert_eq!(location.city.as_deref(), Some("Ribadeo"));
        assert_eq!(location.country.as_deref(), Some("Spain"));
        assert_eq!(location.gps_latitude, Some(43.537));
        // Named by the catalog, so nothing was looked up.
        assert_eq!(location.gps_place_distance_km, None);
    }

    /// Coordinates and nothing else is the case the reporter hit: Lightroom's
    /// address suggestions were never confirmed, so no city exists anywhere.
    /// A pair of decimals in the prompt is useless to a model — the place name
    /// has to be looked up.
    #[test]
    fn coordinates_alone_are_turned_into_a_place_name() {
        let opts = parse_options(&fields(&[
            ("gps_latitude", "43.537"),
            ("gps_longitude", "-7.0409"),
        ]));
        let req = build_metadata_request(
            &opts,
            &PhotoOverrides::default(),
            opts.metadata_request.requested_fields(),
            &[],
            "p1",
            None,
            None,
        );
        let location = req.location_data.expect("a location");
        assert_eq!(location.city.as_deref(), Some("Ribadeo"));
        assert_eq!(location.country.as_deref(), Some("Spain"));
        assert!(location.gps_place_distance_km.is_some());
    }

    /// The user's own place names outrank both the file and the geocoder, and
    /// per-photo outranks the batch — a grouped request must not hand every
    /// photo the first one's city.
    #[test]
    fn per_photo_location_wins_over_batch_and_file() {
        let opts = parse_options(&fields(&[("location_city", "BatchCity")]));
        let overrides = PhotoOverrides {
            location: Some(LocationTags {
                city: Some("Ribadeo".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        // The file agrees on the city, so what it knows on top of that is the
        // same place's country and fills in.
        let file = LocationTags {
            city: Some("Ribadeo".to_string()),
            country: Some("Spain".to_string()),
            gps_latitude: Some(48.1372),
            gps_longitude: Some(11.5755),
            ..Default::default()
        };
        let req = build_metadata_request(
            &opts,
            &overrides,
            opts.metadata_request.requested_fields(),
            &[],
            "p1",
            Some(&file),
            None,
        );
        let location = req.location_data.expect("a location");
        assert_eq!(location.city.as_deref(), Some("Ribadeo"));
        assert_eq!(location.country.as_deref(), Some("Spain"));
        // A name was already known, so Munich's coordinates changed nothing.
        assert_eq!(location.gps_place_distance_km, None);
    }

    /// The same request with a file that names a *different* city: its country
    /// is that other place's country, and pairing it with the catalog's city
    /// would describe somewhere neither source meant.
    #[test]
    fn a_file_naming_another_place_contributes_no_names() {
        let opts = parse_options(&fields(&[]));
        let overrides = PhotoOverrides {
            location: Some(LocationTags {
                city: Some("Sankt Peter-Ording".to_string()),
                country: Some("Germany".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let file = LocationTags {
            city: Some("Ribadeo".to_string()),
            state: Some("Galicia".to_string()),
            country: Some("Spain".to_string()),
            ..Default::default()
        };
        let req = build_metadata_request(
            &opts,
            &overrides,
            opts.metadata_request.requested_fields(),
            &[],
            "p1",
            Some(&file),
            None,
        );
        let location = req.location_data.expect("a location");
        assert_eq!(location.city.as_deref(), Some("Sankt Peter-Ording"));
        assert_eq!(location.country.as_deref(), Some("Germany"));
        assert_eq!(location.state, None);
    }

    /// The people switch reaches the request on its own, and an older plugin
    /// that never heard of it keeps sending names exactly as before: it only
    /// puts `existing_face_tags` on the wire when its keyword switch is on, so
    /// the absent field has to mean "use what arrived", not "drop it".
    #[test]
    fn people_switch_is_read_and_defaults_to_what_the_client_sent() {
        let sent = parse_options(&fields(&[("submit_face_tags", "false")]));
        let req = build_metadata_request(
            &sent,
            &PhotoOverrides::default(),
            sent.metadata_request.requested_fields(),
            &[],
            "p1",
            None,
            None,
        );
        assert!(!req.submit_face_tags);

        let older_client = parse_options(&fields(&[("submit_keywords", "true")]));
        let req = build_metadata_request(
            &older_client,
            &PhotoOverrides::default(),
            older_client.metadata_request.requested_fields(),
            &[],
            "p1",
            None,
            None,
        );
        assert!(req.submit_face_tags);
    }

    /// The switch has to keep meaning what it says: with location context off,
    /// nothing about where the photo was taken may reach the model.
    #[test]
    fn submit_gps_false_suppresses_every_source() {
        let opts = parse_options(&fields(&[
            ("submit_gps", "false"),
            ("location_city", "Ribadeo"),
            ("gps_latitude", "43.537"),
            ("gps_longitude", "-7.0409"),
        ]));
        let file = LocationTags {
            city: Some("FileCity".to_string()),
            ..Default::default()
        };
        let req = build_metadata_request(
            &opts,
            &PhotoOverrides::default(),
            opts.metadata_request.requested_fields(),
            &[],
            "p1",
            Some(&file),
            None,
        );
        assert!(req.location_data.is_none());
    }

    /// Half a coordinate pair is not a position, and reverse geocoding one
    /// would invent a place from a longitude alone.
    #[test]
    fn a_half_coordinate_pair_is_dropped() {
        let parsed = location_from_fields(&|key| match key {
            "gps_latitude" => Some("43.537".to_string()),
            _ => None,
        });
        assert!(parsed.is_none());
    }

    #[test]
    fn blank_location_fields_are_not_a_known_place() {
        let parsed = location_from_fields(&|key| match key {
            "location_city" => Some("   ".to_string()),
            _ => None,
        });
        assert!(parsed.is_none());
    }

    /// Issue #326: the classifier's answer only helps if it reaches the
    /// prompt, and it reaches it through the photo's stored metadata.
    #[test]
    fn a_stored_identification_becomes_prompt_context() {
        let mut m = Map::new();
        m.insert("species_rank".into(), json!("species"));
        m.insert(
            "species_taxonomy".into(),
            json!("Animalia > Chordata > Mammalia"),
        );
        m.insert(
            "species_scientific_name".into(),
            json!("Oryctolagus cuniculus"),
        );
        m.insert("species_common_name".into(), json!("European Rabbit"));
        let species = species_for_prompt(&m).expect("an identification");
        assert_eq!(species.rank, "species");
        assert_eq!(species.common_name, "European Rabbit");
        assert_eq!(species.scientific_name, "Oryctolagus cuniculus");
    }

    /// The two shapes a photo without an organism produces: never checked, and
    /// checked with nothing found. Neither may put a line in the prompt.
    #[test]
    fn no_identification_produces_no_prompt_context() {
        assert!(species_for_prompt(&Map::new()).is_none());
        let mut m = Map::new();
        m.insert("species_rank".into(), json!("none"));
        m.insert("species_checked".into(), json!(true));
        assert!(species_for_prompt(&m).is_none());
    }

    /// A rank with neither name behind it says nothing a model could use.
    #[test]
    fn a_nameless_rank_produces_no_prompt_context() {
        let mut m = Map::new();
        m.insert("species_rank".into(), json!("genus"));
        assert!(species_for_prompt(&m).is_none());
    }

    /// A plugin build that predates the split sends only `existing_keywords`;
    /// it must keep working, with no face-tag line in the prompt.
    #[test]
    fn absent_face_tags_leave_the_request_unchanged() {
        let opts = parse_options(&fields(&[("existing_keywords", r#"["beach"]"#)]));
        let req = build_metadata_request(
            &opts,
            &PhotoOverrides::default(),
            opts.metadata_request.requested_fields(),
            &[],
            "p1",
            None,
            None,
        );
        assert_eq!(req.existing_keywords, Some(vec!["beach".to_string()]));
        assert_eq!(req.existing_face_tags, None);
    }

    #[test]
    fn llm_batch_size_defaults_to_asking_the_provider() {
        assert_eq!(parse_options(&fields(&[])).llm_batch_size, None);
    }

    #[test]
    fn llm_batch_size_parses_an_explicit_override() {
        assert_eq!(
            parse_options(&fields(&[("llm_batch_size", " 4 ")])).llm_batch_size,
            Some(4)
        );
    }

    #[test]
    fn llm_batch_size_rejects_zero_and_garbage() {
        // Both fall back to the provider's own width; a batch of zero photos
        // would otherwise loop forever producing nothing.
        assert_eq!(
            parse_options(&fields(&[("llm_batch_size", "0")])).llm_batch_size,
            None
        );
        assert_eq!(
            parse_options(&fields(&[("llm_batch_size", "lots")])).llm_batch_size,
            None
        );
    }

    #[test]
    fn flat_keyword_categories_json_array_parses() {
        let opts = parse_options(&fields(&[(
            "keyword_categories",
            r#"["People","Places","Nature"]"#,
        )]));
        match opts.metadata_request.keyword_categories {
            Some(KeywordCategories::Flat(list)) => {
                assert_eq!(list, vec!["People", "Places", "Nature"]);
            }
            other => panic!("expected Flat categories, got {other:?}"),
        }
    }

    #[test]
    fn nested_keyword_categories_json_object_parses() {
        let opts = parse_options(&fields(&[(
            "keyword_categories",
            r#"{"Nature":{"Flower":{},"Animal":{}},"Places":{}}"#,
        )]));
        match opts.metadata_request.keyword_categories {
            Some(KeywordCategories::Nested(tree)) => {
                assert_eq!(tree.len(), 2);
                let nature = tree.iter().find(|(name, _)| name == "Nature").unwrap();
                assert_eq!(nature.1.len(), 2);
            }
            other => panic!("expected Nested categories, got {other:?}"),
        }
    }

    #[test]
    fn empty_or_absent_keyword_categories_is_none() {
        assert!(parse_options(&fields(&[("keyword_categories", "{}")]))
            .metadata_request
            .keyword_categories
            .is_none());
        assert!(parse_options(&fields(&[("keyword_categories", "[]")]))
            .metadata_request
            .keyword_categories
            .is_none());
        assert!(parse_options(&fields(&[]))
            .metadata_request
            .keyword_categories
            .is_none());
    }

    #[test]
    fn custom_prompt_and_date_time_are_wired() {
        let opts = parse_options(&fields(&[
            ("prompt", "  You are a bird expert.  "),
            ("date_time", "2026-07-28 11:18:22"),
        ]));
        let mo = &opts.metadata_request;
        assert_eq!(mo.system_prompt.as_deref(), Some("You are a bird expert."));
        assert_eq!(mo.date_time.as_deref(), Some("2026-07-28 11:18:22"));
    }

    #[test]
    fn blank_or_absent_prompt_falls_back_to_default() {
        assert!(parse_options(&fields(&[("prompt", "   ")]))
            .metadata_request
            .system_prompt
            .is_none());
        assert!(parse_options(&fields(&[]))
            .metadata_request
            .system_prompt
            .is_none());
    }

    #[test]
    fn bilingual_and_alias_and_language_and_catalog_keywords_are_wired() {
        let opts = parse_options(&fields(&[
            ("bilingual_keywords", "true"),
            ("keyword_secondary_language", "French"),
            ("generate_aliases", "true"),
            ("catalog_keywords", r#"["cat","dog"]"#),
        ]));
        let mo = &opts.metadata_request;
        assert!(mo.bilingual_keywords);
        assert_eq!(mo.keyword_secondary_language.as_deref(), Some("French"));
        assert!(mo.generate_aliases);
        assert_eq!(
            mo.catalog_keywords,
            Some(vec!["cat".to_string(), "dog".to_string()])
        );
    }
}
