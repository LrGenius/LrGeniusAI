//! `/v1/index/photos` — port of `routes/index.py::index_images_batch` +
//! `services/index.py::process_image_task`'s core loop: embeddings
//! (SigLIP2), pHash + culling metrics (always computed), faces (when
//! requested), catalog association, existing-record merge for
//! `regenerate_metadata=false`, and LLM metadata generation across all
//! providers.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{Multipart, State};
use axum::response::{IntoResponse, Json, Response};
use chrono::Utc;
use futures_util::StreamExt;
use serde_json::{json, Map, Value};

use lrg_analysis::face_aggregate::{aggregate_face_culling_metrics, FaceMetricsInput};
use lrg_imaging::convert::{normalize_image_bytes, UnsupportedImageError};
use lrg_imaging::cull_config::{FaceMetricsConfig, ImageMetricsConfig};
use lrg_imaging::location::LocationTags;
use lrg_imaging::metrics::{culling_metrics, fine_noise, perceptual_hash, RgbImage};
use lrg_ml::faces::FacePass;
use lrg_providers::custom_fields::{parse_fields, CustomField};
use lrg_providers::provider::{build_provider, ProviderSelection};
use lrg_providers::types::{KeywordCategories, KeywordTree, ReasoningEffort};
use lrg_store::{meta, StoreRecord, FACE_TABLE, IMAGE_TABLE, SPECIES_TABLE};

use crate::custom_answers;
use crate::routes::route_util::{parse_multipart, reasoning_effort_field};
use crate::state::AppState;
use crate::text_fields::{to_generate, TextFields};

pub fn router() -> axum::Router<Arc<AppState>> {
    axum::Router::new().route("/index/photos", axum::routing::post(index_batch))
}

pub(crate) struct ParsedOptions {
    compute_embeddings: bool,
    /// Score the photo with AestheticSigLIP and name its genre. Set by the
    /// `aesthetic` task and by both tasks that read the pixels, `embeddings` and
    /// `cull`, so a photo indexed either way carries a score without anyone
    /// asking for it separately.
    compute_aesthetic: bool,
    compute_faces: bool,
    /// Find the photo's subject (RF-DETR-Seg) and measure focus on it and on
    /// the background. Set by the `cull` task and by `subject` alone.
    compute_subject: bool,
    /// How much of the face pipeline to run. The `cull` task only reads the
    /// quality proxies, so it skips FaceNet and the thumbnail encode.
    face_pass: FacePass,
    compute_metadata: bool,
    /// Run BioCLIP 2 and write a taxonomic identification.
    compute_species: bool,
    /// Only run BioCLIP on photos the organism prompt gate lets through.
    ///
    /// On by default because BioCLIP is a ViT-L/14 — a few hundred ms per
    /// photo on CPU — and most of a general photo library has no organism in
    /// it. The gate itself is free: it scores the SigLIP2 embedding indexing
    /// already computed. Users who know their selection is all wildlife can
    /// turn it off and skip the (small) chance of a false negative.
    species_prefilter: bool,
    /// Gate threshold in `0..1`. Deliberately low: a false positive costs one
    /// wasted BioCLIP pass whose result the rank floor then discards, a false
    /// negative silently loses a species the user wanted.
    /// [`DEFAULT_SPECIES_PREFILTER_THRESHOLD`] is the default.
    species_prefilter_threshold: f64,
    species_classify: lrg_ml::bioclip::ClassifyConfig,
    regenerate_metadata: bool,
    /// Without `regenerate_metadata`: generate the requested text fields that
    /// are still empty on a photo that has some text already. Off unless the
    /// caller asks, because it means a model request for photos an ordinary
    /// run skips (see [`crate::text_fields::to_generate`]).
    fill_missing_fields: bool,
    /// Names the caller's run, so that two requests of one run for the same
    /// row are told from two runs.
    run_id: Option<String>,
    /// Text fields this photo has in Lightroom, from the single-photo
    /// multipart path; by-path requests carry them per photo in
    /// [`PhotoOverrides::filled_fields`].
    filled_fields: Option<Vec<String>>,
    replace_ss: bool,
    catalog_id: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    capture_time: Option<f64>,
    /// Batch-level exposure compensation, from the single-photo multipart
    /// path. `/v1/index/photos/by-path` carries it per photo instead — see
    /// [`PhotoOverrides::exposure_bias`].
    exposure_bias: Option<f64>,
    /// Whether the original is a raw file, from the multipart path. Stored
    /// with the photo rather than used during indexing: style training has to
    /// keep raw and rendered originals apart, because Lightroom's white balance
    /// is Kelvin (`Temperature`) for one and a relative -100..100 offset
    /// (`IncrementalTemperature`) for the other. Absent when the
    /// plugin could not read the format.
    is_raw: Option<bool>,
    /// How many photos to hand the provider per LLM call. `None` means "ask
    /// the provider", which is what callers should normally do — the useful
    /// width is a property of the loaded engine, not of the request.
    llm_batch_size: Option<usize>,
    /// Engine tuning from the plugin's advanced fields. Changing any of these
    /// makes the next request reload the engine, so they are user settings
    /// rather than per-photo options.
    engine: crate::llm_engine::EngineOverrides,
    metadata_request: MetadataOptions,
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
struct MetadataOptions {
    language: String,
    /// Only the local providers use it; the cloud ones take `reasoning_effort`.
    temperature: f64,
    reasoning_effort: ReasoningEffort,
    max_tokens: Option<u32>,
    generate_keywords: bool,
    generate_caption: bool,
    generate_title: bool,
    generate_alt_text: bool,
    submit_keywords: bool,
    submit_folder_names: bool,
    /// Whether the names on the photo's faces may be sent to the model.
    ///
    /// Defaults to true, which is not the plugin's default but the right one
    /// for the wire: a plugin old enough not to send the field only ever sends
    /// `existing_face_tags` when its own keyword switch is on, so trusting
    /// what arrived keeps that client's behaviour exactly as it was. A new
    /// plugin sends the field and decides for itself.
    submit_face_tags: bool,
    /// Whether the photo's own GPS may be turned into place names and sent to
    /// the model along with the image.
    ///
    /// The plugin has always sent this field and the backend has always
    /// ignored it, reading location from the EXIF regardless — so the switch
    /// existed on the wire but not in behaviour. Defaults to true so existing
    /// installs keep the context they have been getting.
    submit_gps: bool,
    /// Batch-level location, for the single-photo transports. Per-photo
    /// [`PhotoOverrides::location`] wins when both are present.
    location: Option<LocationTags>,
    existing_keywords: Option<Vec<String>>,
    existing_face_tags: Option<Vec<String>>,
    folder_names: Option<String>,
    user_context: Option<String>,
    /// Custom system prompt from the plugin's "Instructions / Prompt" field
    /// (multipart/JSON field `prompt`). `None` falls back to
    /// `DEFAULT_SYSTEM_PROMPT`.
    system_prompt: Option<String>,
    date_time: Option<String>,
    keyword_categories: Option<KeywordCategories>,
    bilingual_keywords: bool,
    keyword_secondary_language: Option<String>,
    generate_aliases: bool,
    catalog_keywords: Option<Vec<String>>,
    /// The user's own questions for this run.
    custom_fields: Vec<CustomField>,
    ollama_base_url: Option<String>,
    lmstudio_base_url: Option<String>,
    /// The "Other AI server" address, for provider `openai_compatible`.
    server_url: Option<String>,
}

impl MetadataOptions {
    /// The text fields this run was asked for.
    fn requested_fields(&self) -> TextFields {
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
fn custom_fields_field(fields: &HashMap<String, String>) -> Result<Vec<CustomField>, String> {
    parse_fields(fields.get("custom_fields").map_or("", String::as_str))
}

/// The name of the photo's original file, when the uploader sends it.
///
/// The plugin often uploads a JPEG rendition, which the multipart part names
/// `018A0344.jpg` for a file that is `018A0344.CR3` in the catalog. The part's
/// name still decides how the bytes are decoded, so this only replaces the
/// `filename` that is stored and shown. It applies to a single-photo upload
/// only: one name cannot stand for a batch.
fn original_filename_field(fields: &HashMap<String, String>, photo_count: usize) -> Option<String> {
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
    // capture time already covers for bursts. A later full Analyze & Index run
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

pub(crate) struct UploadedImage {
    pub(crate) bytes: Vec<u8>,
    pub(crate) filename: String,
}

/// Where [`process_batch`] gets each photo's bytes.
///
/// The distinction is about peak memory, not convenience. `/v1/index/photos/by-path`
/// points at the user's originals — 25–50 MB raw files — and reading the whole
/// group before normalising any of it kept every one of them resident at once.
/// The normalised JPEG is a few hundred KB and the raw bytes are dead the
/// moment it exists, so only a bounded number of files is ever in flight (see
/// [`decode_concurrency`]). The normalised results still all live until the
/// batch finishes, because the LLM call needs them together.
pub(crate) enum ImageSource {
    /// Already in memory: the multipart path, where axum buffered the request
    /// body before the handler ran. Nothing to gain by being lazy here.
    Loaded(Vec<UploadedImage>),
    /// Paths on disk, read on demand.
    Paths(Vec<String>),
}

impl ImageSource {
    fn len(&self) -> usize {
        match self {
            ImageSource::Loaded(v) => v.len(),
            ImageSource::Paths(v) => v.len(),
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Splits the source into one independently loadable item per photo.
    ///
    /// Consuming, and per-photo rather than indexed, because the loading is no
    /// longer a `&mut self` loop: several photos are read and normalised at
    /// once, which cannot be expressed while one borrow of the whole source is
    /// held across every await.
    fn into_pending(self) -> Vec<PendingImage> {
        match self {
            ImageSource::Loaded(images) => images.into_iter().map(PendingImage::Loaded).collect(),
            ImageSource::Paths(paths) => paths.into_iter().map(PendingImage::Path).collect(),
        }
    }
}

/// What normalising one photo produces: the JPEG every later stage reads, the
/// name to report it under, and whatever the original said about where it was
/// taken before the conversion dropped its metadata.
type NormalizedImage = (Vec<u8>, String, Option<LocationTags>, Option<FullSource>);

/// Where a photo's full-size original can be had again, for measuring focus
/// on the faces found on its working copy.
///
/// Faces are detected on the ≤2048 px working copy, where an eye in a
/// half-length portrait is a dozen pixels and carries no sign of where the
/// focus landed. The face step decodes this — only for a photo that turned out
/// to have faces — and re-measures eye and face focus on it
/// (`lrg_ml::faces::refine_focus`).
enum FullSource {
    /// A file on disk, read again when needed. Nothing is held in between,
    /// which matters for raw originals of 50 MB and more.
    Path(String),
    /// An uploaded file: the plugin's export (3072 px by default), kept until
    /// the face step since there is nowhere to read it from again. Small next
    /// to a raw original.
    Bytes { bytes: Arc<[u8]>, filename: String },
}

/// At most this many full-size originals are decoded for focus at once,
/// across all requests. A 45-megapixel frame is ~135 MB as RGB, so this is
/// what keeps concurrent indexing requests from multiplying that.
static FULL_DECODES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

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

/// One photo's bytes, or where to find them.
enum PendingImage {
    Loaded(UploadedImage),
    Path(String),
}

/// How many photos are read and normalised at once.
///
/// Decode is pure CPU and embarrassingly parallel — the same reasoning that
/// already applies to [`precompute_cull_signals`] — and for a batch of raw
/// originals it is the single largest sequential cost in the request.
///
/// Deliberately small, and small by default. This is the one place a bigger
/// batch could reintroduce the memory blowup the by-reference path was built
/// to avoid: `k` raw originals are resident at once, so at 50 MB apiece the
/// default already accounts for ~150 MB before anything is normalised. Raising
/// it trades that directly against wall time.
///
/// `GENIUSAI_INDEX_DECODE_CONCURRENCY=1` restores the strictly sequential
/// behaviour this replaced.
fn decode_concurrency() -> usize {
    concurrency_from(std::env::var("GENIUSAI_INDEX_DECODE_CONCURRENCY").ok())
}

/// The parsing half of [`decode_concurrency`], split out so it can be tested
/// without reaching into the process environment.
fn concurrency_from(configured: Option<String>) -> usize {
    if let Some(raw) = configured {
        match raw.trim().parse::<usize>() {
            Ok(n) if n >= 1 => return n,
            _ => log::warn!(
                "GENIUSAI_INDEX_DECODE_CONCURRENCY={raw:?} is not a positive integer; ignoring"
            ),
        }
    }
    std::thread::available_parallelism()
        .map(|n| n.get().min(3))
        .unwrap_or(1)
        .max(1)
}

/// Produces one photo's bytes, reading from disk only for the path variant.
///
/// A read failure names the file, because it is reported against that photo's
/// own `photo_id` and the caller retries exactly that photo.
async fn load_pending(pending: PendingImage) -> Result<UploadedImage, String> {
    match pending {
        PendingImage::Loaded(img) => Ok(img),
        PendingImage::Path(path) => {
            let bytes = tokio::fs::read(&path).await.map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    format!("File not found: {path}")
                } else {
                    format!("Error reading {path}: {e}")
                }
            })?;
            let filename = std::path::Path::new(&path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or(path);
            Ok(UploadedImage { bytes, filename })
        }
    }
}

/// Reads one photo if needed and normalises it, off the async worker.
///
/// The raw bytes are dropped inside the blocking task, the moment the
/// normalised JPEG exists, so they never overlap with the next photo's read
/// any longer than they have to.
///
/// Location comes out of the *original* bytes, before that happens. It has to:
/// normalisation decodes and re-encodes anything raw or larger than
/// [`lrg_imaging::convert::default_max_long_edge`], and the JPEG it writes
/// carries no EXIF and no IPTC — so reading location from its output found a
/// place name only for the small exported JPEGs that pass through untouched,
/// and silently found nothing for every raw original and every full-size
/// camera JPEG (issue #321). For a file on disk the XMP sidecar beside it is
/// read too, which for a raw workflow is the only place Lightroom's place
/// names exist outside the catalog.
async fn load_and_normalize(
    pending: PendingImage,
    photo_id: String,
    max_edge: u32,
    quality: u8,
    read_location: bool,
    keep_full: bool,
) -> Result<NormalizedImage, String> {
    let source_path = match &pending {
        PendingImage::Path(path) => Some(path.clone()),
        PendingImage::Loaded(_) => None,
    };
    let img = load_pending(pending).await?;

    let t0 = Instant::now();
    let filename = img.filename;
    let bytes = img.bytes;
    // `normalize_image_bytes` is hundreds of milliseconds of pure CPU for a raw
    // original; it used to run directly on a tokio worker thread.
    let (result, filename, file_location, full_source) = tokio::task::spawn_blocking(move || {
        let location = read_location
            .then(|| {
                let mut tags = lrg_imaging::location::extract_location_tags(&bytes);
                if let Some(sidecar) = source_path
                    .as_deref()
                    .map(std::path::Path::new)
                    .and_then(lrg_imaging::location::read_sidecar_location)
                {
                    match tags.as_mut() {
                        // The file's own EXIF/IPTC first: a sidecar can lag
                        // behind what was last written into the image.
                        Some(tags) => tags.merge_missing(&sidecar),
                        None => tags = Some(sidecar),
                    }
                }
                tags
            })
            .flatten();
        let out = normalize_image_bytes(&bytes, Some(&filename), max_edge, quality);
        // Only where normalisation actually shrank or converted the file: a
        // small JPEG or PNG passes through byte for byte and is its own
        // full-size original.
        let full_source = match &out {
            Ok((normalized, _)) if keep_full && normalized.as_slice() != bytes.as_slice() => {
                Some(match source_path {
                    Some(path) => FullSource::Path(path),
                    None => FullSource::Bytes {
                        bytes: Arc::from(bytes),
                        filename: filename.clone(),
                    },
                })
            }
            _ => None,
        };
        (out, filename, location, full_source)
    })
    .await
    .map_err(|e| format!("image conversion panicked: {e}"))?;

    log::debug!(
        "Photo {photo_id} ({filename}): decode+resize+encode took {:?}",
        t0.elapsed()
    );
    result
        .map(|(bytes, filename)| (bytes, filename, file_location, full_source))
        .map_err(|UnsupportedImageError(msg)| msg)
}

async fn index_batch(State(state): State<Arc<AppState>>, mut multipart: Multipart) -> Response {
    log::info!("Index request received");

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

    if !llm_indices.is_empty() {
        // Token accounting for the run. The per-photo lines are `debug` — a
        // few thousand photos would drown the log — but the aggregate below
        // is `info`, because it is the number to compare across changes to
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

        match provider_for_batch(&state, &options).await {
            Ok(provider) => {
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
            let photos = llm_photos as f64;
            log::info!(
                "LLM tokens over {llm_photos} photo(s), {llm_failed} failed: in={total_in} \
                 out={total_out} (mean per photo: in={:.0} out={:.0}); {:.1}s total, {:.1} output \
                 tok/s",
                total_in as f64 / photos,
                total_out as f64 / photos,
                total_llm_secs,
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

    log::info!("Batch processing complete. Success: {success_count}, Failures: {failure_count}.");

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

/// Metadata keys written by the `species` task. The set `apply_species_metadata`
/// fills, plus the `species_checked` marker that says the photo was looked at.
pub(crate) const SPECIES_TASK_FIELDS: &[&str] = &[
    "species_rank",
    "species_taxonomy",
    "species_scientific_name",
    "species_common_name",
    "species_confidence",
    "species_alternatives",
    "species_checked",
    "species_model",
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

/// Which model measured a photo's subject, stored next to
/// [`lrg_analysis::grouping::SUBJECT_VERSION_KEY`].
const SUBJECT_MODEL_FIELD: &str = "cull_subject_model";

/// Every field the subject pass writes, so a pass that finds no subject this
/// time leaves none of an earlier pass's behind.
const SUBJECT_FIELDS: &[&str] = &[
    lrg_analysis::grouping::SUBJECT_VERSION_KEY,
    SUBJECT_MODEL_FIELD,
    "cull_subject_kind",
    "cull_subject_score",
    "cull_subject_area",
    "cull_subject_x",
    "cull_subject_y",
    "cull_subject_focus",
    "cull_background_focus",
    "cull_background_streak",
    SUBJECT_MASK_FIELD,
];

/// The subject's mask, coarse (`lrg_imaging::subject_focus::STORED_GRID`), so
/// the face pass can tell the faces of the subject from the bystanders'.
const SUBJECT_MASK_FIELD: &str = "cull_subject_mask";

/// The subject version the face aggregates were taken against. A face pass
/// that ran before the subject was measured counted every face, so a photo
/// whose subject reading is newer than its aggregates is measured again.
pub(super) const FACE_SUBJECT_KEY: &str = "cull_face_subject_version";

/// Every face the pass found, bystanders included, next to `cull_face_count`,
/// which counts only the faces culling judges (see [`subject_faces`]).
const FACES_DETECTED_FIELD: &str = "cull_faces_detected";

/// The faces found in a photo, bystanders included: what decides whether the
/// face pass has readings to bring up to date, for People as much as for
/// culling. A photo indexed before the two counts differed has only
/// `cull_face_count`, which then still counted every face.
pub(crate) fn faces_detected(metadata: &Map<String, Value>) -> i64 {
    metadata
        .get(FACES_DETECTED_FIELD)
        .or_else(|| metadata.get("cull_face_count"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

/// What the subject pass found in one photo.
struct SubjectReading {
    subject: Option<lrg_imaging::subject_focus::Subject>,
    focus: lrg_imaging::subject_focus::SubjectFocus,
}

/// Finds the subject of an RGB8 working copy and measures focus on it.
fn measure_subject(
    state: &AppState,
    pixels: &[u8],
    width: usize,
    height: usize,
) -> Result<SubjectReading, String> {
    use lrg_imaging::subject_focus::{choose_subject, measure, ObjectMask};
    let detections = state
        .subject
        .detect(pixels, width, height)
        .map_err(|e| e.to_string())?;
    let objects: Vec<ObjectMask<'_>> = detections
        .iter()
        .map(|d| ObjectMask {
            kind: d.kind.as_str(),
            score: d.score,
            grid: lrg_ml::subject::MASK_SIZE,
            mask: &d.mask,
        })
        .collect();
    let subject = choose_subject(&objects);
    let focus = subject
        .as_ref()
        .map(|s| measure(pixels, width, height, s))
        .unwrap_or_default();
    Ok(SubjectReading { subject, focus })
}

/// Writes a subject reading onto the photo, replacing any earlier one. The
/// version is written whatever was found: "no subject" is an answer too.
fn apply_subject(metadata: &mut Map<String, Value>, reading: &SubjectReading) {
    for key in SUBJECT_FIELDS {
        metadata.remove(*key);
    }
    let round = |v: f64| (v * 10_000.0).round() / 10_000.0;
    metadata.insert(
        lrg_analysis::grouping::SUBJECT_VERSION_KEY.into(),
        json!(lrg_analysis::grouping::SUBJECT_VERSION),
    );
    metadata.insert(SUBJECT_MODEL_FIELD.into(), json!(lrg_ml::subject::MODEL_ID));
    let Some(subject) = &reading.subject else {
        return;
    };
    metadata.insert("cull_subject_kind".into(), json!(subject.kind));
    metadata.insert("cull_subject_score".into(), json!(round(subject.score)));
    metadata.insert("cull_subject_area".into(), json!(round(subject.area)));
    metadata.insert("cull_subject_x".into(), json!(round(subject.center.0)));
    metadata.insert("cull_subject_y".into(), json!(round(subject.center.1)));
    metadata.insert(SUBJECT_MASK_FIELD.into(), json!(subject.stored_mask()));
    let focus = &reading.focus;
    for (key, value) in [
        ("cull_subject_focus", focus.subject),
        ("cull_background_focus", focus.background),
        ("cull_background_streak", focus.background_streak),
    ] {
        if let Some(v) = value {
            metadata.insert(key.into(), json!(round(v)));
        }
    }
}

/// The species block of a photo's metadata, in the shape the prompt wants.
///
/// Reads the stored fields rather than taking a `TaxonomyPrediction` so it
/// covers both cases with one path: the identification this run just made, and
/// the one an earlier run left behind on a photo that is only here for its
/// metadata. Returns `None` when there is no usable identification, which is
/// what keeps the line out of the prompt entirely.
fn species_for_prompt(
    metadata: &Map<String, Value>,
) -> Option<lrg_providers::types::DetectedSpecies> {
    let field = |key: &str| {
        metadata
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let rank = field("species_rank");
    if rank.is_empty() || rank == "none" {
        return None;
    }
    let species = lrg_providers::types::DetectedSpecies {
        rank,
        taxonomy: field("species_taxonomy"),
        scientific_name: field("species_scientific_name"),
        common_name: field("species_common_name"),
    };
    if species.scientific_name.is_empty() && species.common_name.is_empty() {
        return None;
    }
    Some(species)
}

/// Applies the "Replace ß with ss" option to the generated text, and nothing
/// else.
///
/// `keywords` holds a serialized JSON tree rather than a plain string; a
/// literal ß→ss substitution is safe there because neither character needs
/// escaping, so the document stays valid and only the leaf words change.
fn replace_sharp_s(metadata: &mut Map<String, Value>, generated: TextFields) {
    let mut fields = generated.names();
    if generated.keywords {
        fields.push("flattened_keywords");
    }
    for field in fields {
        if let Some(Value::String(s)) = metadata.get(field) {
            if s.contains('\u{df}') {
                let replaced = s.replace('\u{df}', "ss");
                metadata.insert(field.into(), json!(replaced));
            }
        }
    }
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
                            log::info!("Photo {photo_id}: indexed {} face(s).", faces.len());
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
                                 Run 'Analyze & Index Photos' on it again."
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

/// Run the organism gate and, if it passes, BioCLIP 2.
///
/// Returns the prediction plus the L2-normalized BioCLIP embedding, or `None`
/// for the vector when the gate rejected the photo — a rejected photo is still
/// *checked*, it just has nothing to store.
fn run_species(
    state: &AppState,
    options: &ParsedOptions,
    photo_id: &str,
    image_bytes: &[u8],
    siglip_embedding: Option<&[f32]>,
) -> Result<(lrg_ml::bioclip::TaxonomyPrediction, Option<Vec<f32>>), String> {
    // Checked before decoding, like the face path: without the model files the
    // classifier fails anyway and the decode would be pure waste.
    if !state.bioclip.is_cached() {
        // Names the fix, like the face path above.
        return Err(
            "species model is not downloaded yet — run \"Download AI models\" \
                    in Plug-in Manager and index these photos again"
                .to_string(),
        );
    }

    if options.species_prefilter {
        match siglip_embedding {
            Some(embedding) => {
                // Prepared by `process_batch` before the first photo; this is
                // a lookup, never a text-tower run.
                let score = state
                    .prompt_embeddings
                    .current()
                    .score(lrg_ml::clip_iqa::PromptSet::Organism, embedding);
                // A missing score means the prompts could not be had. Fall
                // through rather than skip: the gate is an optimization, and
                // failing it closed would silently lose species.
                if let Some(score) = score {
                    if score < options.species_prefilter_threshold {
                        log::debug!(
                            "Photo {photo_id}: organism gate {score:.2} < {:.2}, skipping BioCLIP",
                            options.species_prefilter_threshold
                        );
                        return Ok((
                            lrg_ml::bioclip::TaxonomyPrediction {
                                rank: None,
                                best: None,
                                alternatives: Vec::new(),
                            },
                            None,
                        ));
                    }
                }
            }
            // The fast `tasks=cull` ingest stores no embedding, so there is
            // nothing to gate on. Running BioCLIP is the safe direction.
            None => log::debug!(
                "Photo {photo_id}: no SigLIP embedding to gate on, running BioCLIP anyway"
            ),
        }
    }

    let t_decode = Instant::now();
    let decoded = image::load_from_memory(image_bytes)
        .map(|img| img.to_rgb8())
        .map_err(|e| format!("could not decode image: {e}"))?;
    let (width, height) = (decoded.width() as usize, decoded.height() as usize);
    let pixels = decoded.into_raw();
    log::debug!(
        "Photo {photo_id}: re-decode for species took {:?}",
        t_decode.elapsed()
    );

    let t0 = Instant::now();
    let mut vector = crate::cpu::heavy(|| state.bioclip.embed_image(&pixels, width, height))
        .map_err(|e| e.to_string())?;
    lrg_ml::siglip::l2_normalize(&mut vector);
    let prediction = state
        .bioclip
        .classify(&vector, &options.species_classify)
        .map_err(|e| e.to_string())?;
    log::debug!("Photo {photo_id}: BioCLIP took {:?}", t0.elapsed());

    Ok((prediction, Some(vector)))
}

/// Fold a prediction into the photo's metadata blob.
///
/// Every key is written on every run, including the empty ones. Leaving stale
/// values behind when a re-run downgrades a confident species to "none" would
/// be worse than writing nothing at all — the plugin would keep showing an
/// identification the backend no longer stands behind.
fn apply_species_metadata(
    metadata: &mut Map<String, Value>,
    prediction: &lrg_ml::bioclip::TaxonomyPrediction,
    model: &lrg_ml::bioclip::BioclipModel,
) {
    let best = prediction.best.as_ref();
    metadata.insert("species_rank".into(), json!(prediction.rank_label()));
    metadata.insert(
        "species_taxonomy".into(),
        json!(best.map(|c| c.taxonomy.as_str()).unwrap_or("")),
    );
    metadata.insert(
        "species_scientific_name".into(),
        json!(best.map(|c| c.scientific_name.as_str()).unwrap_or("")),
    );
    metadata.insert(
        "species_common_name".into(),
        json!(best.map(|c| c.common_name.as_str()).unwrap_or("")),
    );
    metadata.insert(
        "species_confidence".into(),
        json!(best.map(|c| c.confidence).unwrap_or(0.0)),
    );
    metadata.insert(
        "species_alternatives".into(),
        json!(prediction
            .alternatives
            .iter()
            .map(|c| json!({
                "name": c.scientific_name,
                "common_name": c.common_name,
                "taxonomy": c.taxonomy,
                "confidence": c.confidence,
            }))
            .collect::<Vec<_>>()),
    );
    metadata.insert("species_checked".into(), json!(true));
    // `None` only before the head has ever loaded, which cannot happen on a
    // path that just classified something — but a gate-rejected photo takes
    // this branch without loading, and stamping nothing is correct there:
    // `check_unprocessed` then re-runs it once a head version is known.
    if let Some(id) = model.model_id() {
        metadata.insert("species_model".into(), json!(id));
    }
}

/// Cosine distance below which a re-detected face counts as the same face as
/// one of the photo's previous rows.
///
/// Deliberately far tighter than the clustering threshold (0.5). That one asks
/// "are these the same person"; this one asks "is this the same detection",
/// re-run on the same pixels through the same model, so a genuine match lands
/// near zero. Anything looser would hand one person's identity to a different
/// face in the same frame, which is worse than carrying nothing over.
const FACE_CARRY_OVER_MAX_DISTANCE: f64 = 0.2;

/// Re-attach the person assignment from a photo's previous FACE_TABLE rows to
/// its freshly detected faces, matched by nearest embedding. Each entry is the
/// `person_id` and whether a human chose it (`person_manual`).
///
/// Pairs are assigned globally best-first rather than in detection order, so
/// the result does not depend on which face the detector happened to report
/// first. Each old row is claimed at most once, so two faces in one frame
/// cannot both inherit the same identity. Faces with no match keep an empty
/// `person_id` and are picked up by the next clustering run.
fn carry_over_person_ids(previous: &[StoreRecord], embeddings: &[&[f32]]) -> Vec<(String, bool)> {
    let mut out = vec![(String::new(), false); embeddings.len()];
    if previous.is_empty() || embeddings.is_empty() {
        return out;
    }

    let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
    for (i, emb) in embeddings.iter().enumerate() {
        for (j, old) in previous.iter().enumerate() {
            let Some(old_vec) = old.vector.as_ref() else {
                continue;
            };
            // An empty assignment is what a fresh row already carries, so
            // matching against one buys nothing and would only consume a slot
            // — unless a human put it there. "This face is not that person" is
            // a decision too, and re-detecting the photo must not forget it.
            let old_manual = old
                .metadata
                .get("person_manual")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !old_manual
                && old
                    .metadata
                    .get("person_id")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
            {
                continue;
            }
            let distance = crate::routes::edit::cosine_distance(emb, old_vec);
            if distance <= FACE_CARRY_OVER_MAX_DISTANCE {
                pairs.push((distance, i, j));
            }
        }
    }
    pairs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    let mut new_taken = vec![false; embeddings.len()];
    let mut old_taken = vec![false; previous.len()];
    for (_, i, j) in pairs {
        if new_taken[i] || old_taken[j] {
            continue;
        }
        let person = previous[j]
            .metadata
            .get("person_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let manual = previous[j]
            .metadata
            .get("person_manual")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        out[i] = (person.to_string(), manual);
        new_taken[i] = true;
        old_taken[j] = true;
    }
    out
}

/// Overlap (intersection over union) above which a re-detected face counts as
/// the same detection as a previous row from the *other* recognizer.
///
/// The detector did not change, so the same pixels give the same box and a
/// genuine match lands near 1.0; a re-export at another size or a small crop
/// change shifts it a little. Two different faces in one frame overlap far
/// less than this even in a tight group shot.
const FACE_CARRY_OVER_MIN_IOU: f64 = 0.6;

fn box_iou(a: [i64; 4], b: [i64; 4]) -> f64 {
    let ix = (a[2].min(b[2]) - a[0].max(b[0])).max(0) as f64;
    let iy = (a[3].min(b[3]) - a[1].max(b[1])).max(0) as f64;
    let inter = ix * iy;
    let area = |r: [i64; 4]| ((r[2] - r[0]).max(0) * (r[3] - r[1]).max(0)) as f64;
    let union = area(a) + area(b) - inter;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
}

fn stored_bbox(record: &StoreRecord) -> Option<[i64; 4]> {
    match record.metadata.get("bbox")? {
        Value::String(s) => serde_json::from_str::<[i64; 4]>(s).ok(),
        other => serde_json::from_value::<[i64; 4]>(other.clone()).ok(),
    }
}

/// [`carry_over_person_ids`] for previous rows whose embeddings come from the
/// other recognizer and so cannot be compared: matched by box overlap
/// instead, globally best-first, each old row claimed at most once. Faces with
/// no match get an empty assignment.
fn carry_over_person_ids_by_box(
    previous: &[StoreRecord],
    boxes: &[[i64; 4]],
) -> Vec<(String, bool)> {
    let mut out = vec![(String::new(), false); boxes.len()];
    let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
    for (j, old) in previous.iter().enumerate() {
        let manual = old
            .metadata
            .get("person_manual")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let person = old
            .metadata
            .get("person_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !manual && person.is_empty() {
            continue;
        }
        let Some(old_box) = stored_bbox(old) else {
            continue;
        };
        for (i, new_box) in boxes.iter().enumerate() {
            let iou = box_iou(*new_box, old_box);
            if iou >= FACE_CARRY_OVER_MIN_IOU {
                pairs.push((iou, i, j));
            }
        }
    }
    pairs.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut new_taken = vec![false; boxes.len()];
    let mut old_taken = vec![false; previous.len()];
    for (_, i, j) in pairs {
        if new_taken[i] || old_taken[j] {
            continue;
        }
        let meta = &previous[j].metadata;
        out[i] = (
            meta.get("person_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            meta.get("person_manual")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        );
        new_taken[i] = true;
        old_taken[j] = true;
    }
    out
}

/// The face state of a face, when it ran and could judge the eyes; a face it
/// could not judge abstains from every eye, smile and gaze aggregate.
fn judged_light(face: &lrg_ml::faces::FaceResult) -> Option<lrg_ml::face_state::FaceLight> {
    judged(face).and_then(|s| s.light)
}

fn judged(face: &lrg_ml::faces::FaceResult) -> Option<&lrg_ml::face_state::FaceState> {
    face.state
        .as_ref()
        .filter(|s| s.eye_state != lrg_ml::face_state::EyeState::Unknown)
}

fn metrics_input(f: &lrg_ml::faces::FaceResult) -> FaceMetricsInput {
    FaceMetricsInput {
        sharpness: f.sharpness,
        area_ratio: f.area_ratio,
        det_score: f.det_score,
        center_proximity: f.center_proximity,
        eye_openness: f.eye_openness,
        blink_penalty: f.blink_penalty,
        occlusion: Some(f.occlusion),
        eye_focus: f.eye_focus,
        face_focus: f.face_focus,
        eye_closed: judged(f)
            .filter(|s| s.eye_state != lrg_ml::face_state::EyeState::Down)
            .map(|s| s.eye_closed),
        looking_down: judged(f).is_some_and(|s| s.eye_state == lrg_ml::face_state::EyeState::Down),
        smile: judged(f).map(|s| s.smile),
        eye_squint: judged(f).map(|s| s.eye_squint),
        gaze_off_lens: judged(f).map(|s| s.gaze_off_lens),
        mouth_open: judged(f).map(|s| s.mouth_open),
        luminance: judged_light(f).map(|l| l.luminance),
        across_face_stops: judged_light(f).and_then(|l| l.across_face_stops),
        blown: judged_light(f).map(|l| l.blown),
    }
}

/// The faces that belong to the subject: those whose centre lies on its stored
/// mask.
///
/// - A person: only the faces on them. Beside a person a face is a bystander —
///   the spectator behind the athlete, the guest behind the couple — even
///   when it is the only face in the frame.
/// - An animal or a vehicle: the faces on it (the rider, the driver), and when
///   none is, every face — the owner beside the dog is likely the point. On
///   the public benchmark three portraits had a pet as the larger subject.
/// - A thing (a cake, a ball), or no subject: every face.
///
/// A bystander behind a shallow depth of field is soft on purpose; counted, it
/// rejected the keeper (Lightroom's assisted culling is criticised for exactly
/// this). And where the soft background hid it, the frame read "faceless" next
/// to its own twin, which cost it more still.
fn subject_faces(
    metadata: &Map<String, Value>,
    faces: &[lrg_ml::faces::FaceResult],
    (width, height): (usize, usize),
) -> Vec<bool> {
    use lrg_imaging::subject_focus::{on_stored_mask, read_stored_mask};
    let kind = metadata.get("cull_subject_kind").and_then(Value::as_str);
    let mask = (lrg_analysis::grouping::subject_is_current(metadata)
        && matches!(kind, Some("person" | "animal" | "vehicle")))
    .then(|| metadata.get(SUBJECT_MASK_FIELD).and_then(Value::as_str))
    .flatten()
    .and_then(read_stored_mask);
    let every = vec![true; faces.len()];
    let (Some(mask), true) = (&mask, width > 0 && height > 0) else {
        return every;
    };
    let on: Vec<bool> = faces
        .iter()
        .map(|f| {
            let x = (f.bbox[0] + f.bbox[2]) as f64 / 2.0 / width as f64;
            let y = (f.bbox[1] + f.bbox[3]) as f64 / 2.0 / height as f64;
            on_stored_mask(mask, x, y)
        })
        .collect();
    if kind == Some("person") || on.iter().any(|&o| o) {
        on
    } else {
        every
    }
}

fn apply_face_aggregate(
    metadata: &mut Map<String, Value>,
    faces: &[lrg_ml::faces::FaceResult],
    working_dims: (usize, usize),
    state_ran: bool,
) {
    let inputs: Vec<FaceMetricsInput> = faces
        .iter()
        .zip(subject_faces(metadata, faces, working_dims))
        .filter(|(_, on_subject)| *on_subject)
        .map(|(f, _)| metrics_input(f))
        .collect();
    let agg = aggregate_face_culling_metrics(&inputs, &FaceMetricsConfig::defaults());
    metadata.insert(FACES_DETECTED_FIELD.into(), json!(faces.len()));
    write_face_aggregate(metadata, &agg);
    // What tells "too small to measure" from "indexed before focus was
    // measured" — see `lrg_analysis::grouping::FOCUS_VERSION_KEY`.
    metadata.insert(
        lrg_analysis::grouping::FOCUS_VERSION_KEY.into(),
        json!(lrg_analysis::grouping::FOCUS_VERSION),
    );
    match metadata
        .get(lrg_analysis::grouping::SUBJECT_VERSION_KEY)
        .filter(|_| lrg_analysis::grouping::subject_is_current(metadata))
        .cloned()
    {
        Some(version) => {
            metadata.insert(FACE_SUBJECT_KEY.into(), version);
        }
        None => {
            metadata.remove(FACE_SUBJECT_KEY);
        }
    }
    // Present only when the face state model ran on this pass: a stamp left
    // from an earlier pass over different faces would claim readings these
    // rows do not have.
    if state_ran {
        metadata.insert(
            lrg_analysis::grouping::FACE_STATE_VERSION_KEY.into(),
            json!(lrg_analysis::grouping::FACE_STATE_VERSION),
        );
        metadata.insert(
            "cull_face_state_model".into(),
            json!(lrg_ml::face_state::MODEL_ID),
        );
    } else {
        metadata.remove(lrg_analysis::grouping::FACE_STATE_VERSION_KEY);
        metadata.remove("cull_face_state_model");
    }
}

/// Writes a photo's face aggregates — and only them, no version stamp — so
/// culling's key people can rank on another set of faces than indexing chose.
pub(crate) fn write_face_aggregate(
    metadata: &mut Map<String, Value>,
    agg: &lrg_analysis::face_aggregate::AggregatedFaceMetrics,
) {
    metadata.insert("cull_face_count".into(), json!(agg.cull_face_count));
    metadata.insert("cull_face_sharpness".into(), json!(agg.cull_face_sharpness));
    metadata.insert(
        "cull_face_prominence".into(),
        json!(agg.cull_face_prominence),
    );
    metadata.insert(
        "cull_face_visibility".into(),
        json!(agg.cull_face_visibility),
    );
    metadata.insert("cull_face_score".into(), json!(agg.cull_face_score));
    metadata.insert("cull_eye_openness".into(), json!(agg.cull_eye_openness));
    metadata.insert("cull_blink_penalty".into(), json!(agg.cull_blink_penalty));
    metadata.insert("cull_occlusion".into(), json!(agg.cull_occlusion));
    metadata.insert("cull_faces_present".into(), json!(agg.cull_faces_present));
    // Absent, not 0, when no prominent face was large enough to measure: a
    // stale reading from an earlier pass must not survive into this one.
    for (key, value) in [
        ("cull_eye_focus", agg.cull_eye_focus),
        ("cull_face_focus", agg.cull_face_focus),
        ("cull_eye_closed", agg.cull_eye_closed),
        ("cull_smile", agg.cull_smile),
        ("cull_eye_squint", agg.cull_eye_squint),
        ("cull_gaze_off_lens", agg.cull_gaze_off_lens),
        ("cull_mouth_open", agg.cull_mouth_open),
        ("cull_face_luminance", agg.cull_face_luminance),
        ("cull_face_across_stops", agg.cull_face_across_stops),
        ("cull_face_blown", agg.cull_face_blown),
    ] {
        match value {
            Some(v) => {
                metadata.insert(key.into(), json!(v));
            }
            None => {
                metadata.remove(key);
            }
        }
    }
    if agg.cull_looking_down {
        metadata.insert("cull_looking_down".into(), json!(true));
    } else {
        metadata.remove("cull_looking_down");
    }
    match agg.cull_eye_state {
        Some(state) => {
            metadata.insert("cull_eye_state".into(), json!(state));
        }
        None => {
            metadata.remove("cull_eye_state");
        }
    }
}

/// A face's readings from the face state model on its row. Null when the model
/// did not run for this face; `face_eye_state` is "unknown" when it ran and could
/// not judge the eyes.
fn insert_face_state(m: &mut Map<String, Value>, st: Option<&lrg_ml::face_state::FaceState>) {
    m.insert(
        "face_eye_state".into(),
        json!(st.map(|s| s.eye_state.as_str())),
    );
    m.insert("face_eye_closed".into(), json!(st.map(|s| s.eye_closed)));
    m.insert("face_smile".into(), json!(st.map(|s| s.smile)));
    m.insert("face_eye_squint".into(), json!(st.map(|s| s.eye_squint)));
    m.insert("face_mouth_open".into(), json!(st.map(|s| s.mouth_open)));
    let light = st.and_then(|s| s.light);
    m.insert("face_luminance".into(), json!(light.map(|l| l.luminance)));
    m.insert(
        "face_against_surround_stops".into(),
        json!(light.and_then(|l| l.against_surround_stops)),
    );
    m.insert(
        "face_across_stops".into(),
        json!(light.and_then(|l| l.across_face_stops)),
    );
    m.insert("face_blown".into(), json!(light.map(|l| l.blown)));
    m.insert(
        "face_gaze_off_lens".into(),
        json!(st.map(|s| s.gaze_off_lens)),
    );
    m.insert("face_yaw".into(), json!(st.map(|s| s.pose.yaw)));
    m.insert("face_pitch".into(), json!(st.map(|s| s.pose.pitch)));
    m.insert("face_roll".into(), json!(st.map(|s| s.pose.roll)));
    // All 52, in `BLENDSHAPE_NAMES` order, to three places: a later signal can
    // then read them without decoding every original again.
    m.insert(
        "face_blendshapes".into(),
        json!(st.map(|s| s
            .blendshapes
            .iter()
            .map(|v| (*v as f64 * 1000.0).round() / 1000.0)
            .collect::<Vec<f64>>())),
    );
}

/// Marks a photo whose face rows a quality-only pass could not bring up to date,
/// so the next full pass re-detects them. Its own readings are current, so nothing
/// else would ever ask for that.
const FACE_ROWS_BEHIND_KEY: &str = "face_rows_behind";

/// Brings a quality-only pass's readings to the rows a full pass wrote earlier,
/// each to the row whose box it landed on, and touches nothing else on them. A
/// catalog whose faces were indexed before the model was on disk gets its readings
/// this way, so People can ask about them without re-running identity. Returns how
/// many rows no detected face landed on: those keep no reading.
async fn merge_face_state_into_rows(
    store: &lrg_store::Store,
    photo_id: &str,
    faces: &[lrg_ml::faces::FaceResult],
) -> Result<usize, String> {
    let rows = store
        .get_by_id_prefix(FACE_TABLE, &format!("{photo_id}_"))
        .await
        .map_err(|e| e.to_string())?;
    let ids: Vec<String> = rows.into_iter().map(|r| r.id).collect();
    let mut unmatched = 0;
    let bring_up_to_date = |_: &str, row: Option<StoreRecord>| {
        let mut row = row?;
        let best = stored_bbox(&row).and_then(|old_box| {
            faces
                .iter()
                .map(|f| (box_iou(f.bbox, old_box), f))
                .filter(|(iou, _)| *iou >= FACE_CARRY_OVER_MIN_IOU)
                .max_by(|a, b| a.0.total_cmp(&b.0))
        });
        match best {
            None => {
                unmatched += 1;
                None
            }
            // A bystander too small for the model has a box and no reading,
            // which a re-detection would not change.
            Some((_, face)) if face.state.is_some() => {
                insert_face_state(&mut row.metadata, face.state.as_ref());
                Some(row)
            }
            Some(_) => None,
        }
    };
    store
        .modify(FACE_TABLE, &ids, bring_up_to_date)
        .await
        .map_err(|e| e.to_string())?;
    Ok(unmatched)
}

/// At most this many faces of one photo get the face state model, largest
/// first. Only prominent faces count towards the photo's eye state anyway, and
/// a group of forty would otherwise cost forty mesh passes.
const MAX_STATE_FACES: usize = 12;

/// What the second look at a photo's faces produced.
struct FaceMeasurements {
    faces: Vec<lrg_ml::faces::FaceResult>,
    /// Degradations to report against the photo.
    warnings: Vec<String>,
    /// The face state model ran on the faces.
    state_ran: bool,
}

/// Re-measures focus on the full-size original (when there is one) and runs
/// the face state model on the largest copy there is, in one decode and off
/// the async workers. Waits for one of [`FULL_DECODES`] only when it decodes.
async fn measure_faces(
    faces: Vec<lrg_ml::faces::FaceResult>,
    working: (usize, usize),
    working_pixels: Option<Vec<u8>>,
    source: Option<FullSource>,
    face_state: Option<Arc<lrg_ml::face_state::FaceStateModel>>,
) -> FaceMeasurements {
    let _permit = match source {
        Some(_) => FULL_DECODES.acquire().await.ok(),
        None => None,
    };
    let backup = faces.clone();
    tokio::task::spawn_blocking(move || {
        measure_faces_blocking(faces, working, working_pixels, source, face_state)
    })
    .await
    .unwrap_or_else(|e| FaceMeasurements {
        faces: backup,
        warnings: vec![format!(
            "focus and eye state were not measured again ({e}); the readings from the \
             reduced working copy stand"
        )],
        state_ran: false,
    })
}

/// The blocking half of [`measure_faces`].
fn measure_faces_blocking(
    mut faces: Vec<lrg_ml::faces::FaceResult>,
    working: (usize, usize),
    working_pixels: Option<Vec<u8>>,
    source: Option<FullSource>,
    face_state: Option<Arc<lrg_ml::face_state::FaceStateModel>>,
) -> FaceMeasurements {
    let cfg = FaceMetricsConfig::defaults();
    let mut warnings = Vec::new();

    // The full-size original, kept only when it really is the working copy
    // enlarged (`refine_focus` checks that) so the face state can use it too.
    let mut full: Option<(Vec<u8>, usize, usize)> = None;
    if let Some(source) = source {
        match decode_full(source) {
            Ok((rgb, width, height)) => {
                if lrg_ml::faces::refine_focus(
                    &mut faces, working.0, working.1, &rgb, width, height, &cfg,
                ) {
                    full = Some((rgb, width, height));
                } else {
                    // Not an error: the original is no larger than the working
                    // copy (a raw whose embedded preview is small), so the
                    // readings already taken are the best there are.
                    log::debug!(
                        "original {width}x{height} adds nothing over the {}x{} working copy",
                        working.0,
                        working.1
                    );
                }
            }
            Err(e) => warnings.push(format!(
                "eye focus was measured on the reduced working copy, because the original \
                 could not be decoded again ({e})"
            )),
        }
    }

    let mut state_ran = false;
    if let Some(model) = face_state {
        let image = match (&full, &working_pixels) {
            (Some((rgb, w, h)), _) => Some((rgb.as_slice(), *w, *h)),
            (None, Some(rgb)) => Some((rgb.as_slice(), working.0, working.1)),
            (None, None) => None,
        };
        if let Some((rgb, width, height)) = image {
            let (sx, sy) = (
                width as f64 / working.0.max(1) as f64,
                height as f64 / working.1.max(1) as f64,
            );
            // The prominent faces, largest first: the ones the photo's eye
            // state is aggregated from.
            let largest = faces.iter().map(|f| f.area_ratio).fold(0.0f64, f64::max);
            let cutoff = largest * cfg.prominent_face_area_fraction;
            let mut selected: Vec<usize> = (0..faces.len())
                .filter(|&i| faces[i].area_ratio >= cutoff)
                .collect();
            selected.sort_by(|&a, &b| faces[b].area_ratio.total_cmp(&faces[a].area_ratio));
            selected.truncate(MAX_STATE_FACES);
            let geometry: Vec<lrg_ml::face_state::FaceGeometry> = selected
                .iter()
                .map(|&i| {
                    let f = &faces[i];
                    lrg_ml::face_state::FaceGeometry {
                        bbox: [
                            f.bbox[0] as f64 * sx,
                            f.bbox[1] as f64 * sy,
                            f.bbox[2] as f64 * sx,
                            f.bbox[3] as f64 * sy,
                        ],
                        kps: f.kps.map(|p| [p[0] * sx, p[1] * sy]),
                    }
                })
                .collect();
            match model.analyze(rgb, width, height, &geometry, &cfg) {
                Ok(states) => {
                    for (&i, state) in selected.iter().zip(states) {
                        faces[i].state = state;
                    }
                    state_ran = true;
                }
                Err(e) => warnings.push(format!(
                    "eye state, smile and gaze could not be analysed ({e}); the rough eye \
                     estimate is used instead"
                )),
            }
        }
    }
    FaceMeasurements {
        faces,
        warnings,
        state_ran,
    }
}

/// The full-size, upright original as RGB8.
fn decode_full(source: FullSource) -> Result<(Vec<u8>, usize, usize), String> {
    let (data, filename): (Arc<[u8]>, String) = match source {
        FullSource::Path(path) => {
            let data = std::fs::read(&path).map_err(|e| format!("could not read {path}: {e}"))?;
            let name = std::path::Path::new(&path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| path.clone());
            (Arc::from(data), name)
        }
        FullSource::Bytes { bytes, filename } => (bytes, filename),
    };
    let image = lrg_imaging::convert::decode_oriented(&data, &filename)
        .map_err(|UnsupportedImageError(msg)| msg)?;
    drop(data);
    let rgb = image.into_rgb8();
    let (width, height) = (rgb.width() as usize, rgb.height() as usize);
    Ok((rgb.into_raw(), width, height))
}

/// The wire provider name for this run, lowercased, defaulting to "ollama".
fn provider_name(options: &ParsedOptions) -> String {
    options
        .provider
        .as_deref()
        .unwrap_or("ollama")
        .to_lowercase()
}

/// Resolve the provider once for a whole batch.
///
/// This used to happen inside the per-photo path, which for the in-process
/// backend meant re-resolving the engine for every single photo.
async fn provider_for_batch(
    state: &AppState,
    options: &ParsedOptions,
) -> Result<Arc<dyn lrg_providers::provider::LlmProvider>, String> {
    let provider = provider_name(options);
    let model = options.model.clone().unwrap_or_default();
    let mo = &options.metadata_request;
    build_provider(&ProviderSelection {
        local_engine: crate::routes::llm::engine_for_request(
            state,
            &provider,
            &model,
            options.engine,
        )
        .await?,
        name: provider,
        api_key: options.api_key.clone(),
        ollama_base_url: mo.ollama_base_url.clone(),
        lmstudio_base_url: mo.lmstudio_base_url.clone(),
        server_url: mo.server_url.clone(),
    })
}

/// Assembles one photo's location from every source that knows something, in
/// order of how much each one knows about what the photographer meant.
///
/// 1. What the plugin read out of the Lightroom catalog for this photo. It is
///    the most current — a city corrected in Lightroom is never written back
///    into a raw original — and the only source a re-encoded file cannot lose.
/// 2. What the file itself carries: its EXIF/IPTC, plus any XMP sidecar,
///    read before normalisation ([`load_and_normalize`]).
/// 3. Failing a place name, the nearest settlement to the coordinates.
///
/// Step 3 only ever runs when the first two produced no name at all. A place
/// on the photo is a statement; the nearest town to a fix is an estimate, and
/// mixing the two would pair a photographer's sub-location with a country
/// looked up from somewhere else.
fn resolve_location(
    overrides: &PhotoOverrides,
    mo: &MetadataOptions,
    file_location: Option<&LocationTags>,
    image_bytes: &[u8],
    photo_id: &str,
) -> Option<LocationTags> {
    let mut location = overrides
        .location
        .clone()
        .or_else(|| mo.location.clone())
        .unwrap_or_default();

    match file_location {
        Some(from_file) => location.merge_missing(from_file),
        // No pre-normalisation read happened (an older caller, or a test):
        // fall back to the normalised bytes, which is all this used to do.
        None => {
            if let Some(from_bytes) = lrg_imaging::location::extract_location_tags(image_bytes) {
                location.merge_missing(&from_bytes);
            }
        }
    }

    let geocoded = lrg_imaging::geocode::fill_place_from_gps(&mut location);
    if location.is_empty() {
        return None;
    }
    // One line per photo saying what the model will be told and where it came
    // from. "The location is wrong" and "the location is missing" are
    // different bugs with the same symptom in the caption, and this is what
    // tells them apart in a support log.
    log::debug!(
        "Photo {photo_id}: location {:?} ({})",
        lrg_imaging::location::format_location_for_prompt(&location),
        match (
            geocoded,
            overrides.location.is_some() || mo.location.is_some()
        ) {
            (true, _) => "looked up from GPS",
            (false, true) => "from the catalog",
            (false, false) => "from the file",
        }
    );

    Some(location)
}

/// Builds one photo's `MetadataGenerationRequest` from the parsed options.
///
/// Pure and cheap on purpose: phase 1 builds these for the whole group, and
/// only then does the provider see them.
fn build_metadata_request(
    options: &ParsedOptions,
    overrides: &PhotoOverrides,
    fields: TextFields,
    image_bytes: &[u8],
    photo_id: &str,
    file_location: Option<&LocationTags>,
    detected_species: Option<lrg_providers::types::DetectedSpecies>,
) -> lrg_providers::types::MetadataGenerationRequest {
    let provider = provider_name(options);
    let model = options.model.clone().unwrap_or_default();
    let mo = &options.metadata_request;

    // Turning "these coordinates" into a place name is what puts the place in
    // the title and the caption, so it is gated on the user's choice rather
    // than done unconditionally.
    let location_data = mo
        .submit_gps
        .then(|| resolve_location(overrides, mo, file_location, image_bytes, photo_id))
        .flatten();
    lrg_providers::types::MetadataGenerationRequest {
        image_data: image_bytes.to_vec(),
        uuid: photo_id.to_string(),
        provider: provider.clone(),
        model,
        api_key: options.api_key.clone(),
        generate_keywords: fields.keywords,
        generate_caption: fields.caption,
        generate_title: fields.title,
        generate_alt_text: fields.alt_text,
        language: mo.language.clone(),
        temperature: mo.temperature,
        reasoning_effort: mo.reasoning_effort,
        max_tokens: mo.max_tokens,
        system_prompt: mo.system_prompt.clone(),
        user_prompt: None,
        submit_keywords: mo.submit_keywords,
        submit_folder_names: mo.submit_folder_names,
        submit_face_tags: mo.submit_face_tags,
        existing_keywords: overrides
            .existing_keywords
            .clone()
            .or_else(|| mo.existing_keywords.clone()),
        existing_face_tags: overrides
            .existing_face_tags
            .clone()
            .or_else(|| mo.existing_face_tags.clone()),
        detected_species,
        location_data,
        folder_names: overrides
            .folder_names
            .clone()
            .or_else(|| mo.folder_names.clone()),
        user_context: overrides
            .user_context
            .clone()
            .or_else(|| mo.user_context.clone()),
        date_time: overrides.date_time.clone().or_else(|| mo.date_time.clone()),
        keyword_categories: mo.keyword_categories.clone(),
        bilingual_keywords: mo.bilingual_keywords,
        keyword_secondary_language: mo.keyword_secondary_language.clone(),
        generate_aliases: mo.generate_aliases,
        catalog_keywords: mo.catalog_keywords.clone(),
        // What this photo still lacks of them; see `prepare_one`.
        custom_fields: Vec::new(),
        ollama_base_url: mo.ollama_base_url.clone(),
        lmstudio_base_url: mo.lmstudio_base_url.clone(),
    }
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
mod face_carry_over_tests {
    use super::*;

    fn face_row(id: &str, person: &str, vector: Vec<f32>) -> StoreRecord {
        let mut m = Map::new();
        m.insert("person_id".into(), json!(person));
        StoreRecord {
            id: id.to_string(),
            vector: Some(vector),
            metadata: m,
        }
    }

    fn manual_row(id: &str, person: &str, vector: Vec<f32>) -> StoreRecord {
        let mut row = face_row(id, person, vector);
        row.metadata.insert("person_manual".into(), json!(true));
        row
    }

    fn guessed(person: &str) -> (String, bool) {
        (person.to_string(), false)
    }

    fn nobody() -> (String, bool) {
        (String::new(), false)
    }

    /// The regression this exists for: re-indexing a photo replaces its face
    /// rows, and a fresh row starts with an empty `person_id`, so every named
    /// person in the catalog used to be lost on a plain re-index.
    #[test]
    fn a_redetected_face_keeps_its_person() {
        let previous = vec![face_row("p_0", "person_7", vec![1.0, 0.0, 0.0])];
        // Detection is not bit-identical across runs; a slightly shifted box
        // still has to match.
        let embedding = [0.999_f32, 0.044, 0.0];
        let carried = carry_over_person_ids(&previous, &[&embedding]);
        assert_eq!(carried, vec![guessed("person_7")]);
    }

    #[test]
    fn a_different_face_inherits_nothing() {
        let previous = vec![face_row("p_0", "person_7", vec![1.0, 0.0, 0.0])];
        let embedding = [0.0_f32, 1.0, 0.0];
        assert_eq!(
            carry_over_person_ids(&previous, &[&embedding]),
            vec![nobody()]
        );
    }

    /// Two people in one frame must not both end up as the same person just
    /// because one old row happened to be the nearest match for both.
    #[test]
    fn one_old_row_can_only_be_claimed_once() {
        let previous = vec![face_row("p_0", "person_7", vec![1.0, 0.0, 0.0])];
        let a = [1.0_f32, 0.0, 0.0];
        let b = [0.995_f32, 0.1, 0.0];
        let carried = carry_over_person_ids(&previous, &[&a, &b]);
        assert_eq!(carried[0], guessed("person_7"), "the closer face wins");
        assert_eq!(carried[1], nobody(), "the other one starts unassigned");
    }

    /// Assignment is global-best-first, not detection order, so the result must
    /// not depend on which face the detector reported first.
    #[test]
    fn assignment_does_not_depend_on_detection_order() {
        let previous = vec![face_row("p_0", "person_7", vec![1.0, 0.0, 0.0])];
        let near = [1.0_f32, 0.0, 0.0];
        let far = [0.995_f32, 0.1, 0.0];

        let forward = carry_over_person_ids(&previous, &[&near, &far]);
        let reversed = carry_over_person_ids(&previous, &[&far, &near]);
        assert_eq!(forward[0], guessed("person_7"));
        assert_eq!(reversed[1], guessed("person_7"));
        assert_eq!(reversed[0], nobody());
    }

    #[test]
    fn unassigned_previous_rows_are_ignored() {
        let previous = vec![face_row("p_0", "", vec![1.0, 0.0, 0.0])];
        let embedding = [1.0_f32, 0.0, 0.0];
        assert_eq!(
            carry_over_person_ids(&previous, &[&embedding]),
            vec![nobody()]
        );
    }

    #[test]
    fn no_previous_rows_yields_empty_assignments() {
        let embedding = [1.0_f32, 0.0, 0.0];
        assert_eq!(carry_over_person_ids(&[], &[&embedding]), vec![nobody()]);
    }

    /// A person the user assigned by hand must come back marked as such, or
    /// the next clustering run would treat it as a guess and revise it.
    #[test]
    fn a_manual_assignment_stays_manual() {
        let previous = vec![manual_row("p_0", "person_7", vec![1.0, 0.0, 0.0])];
        let embedding = [1.0_f32, 0.0, 0.0];
        assert_eq!(
            carry_over_person_ids(&previous, &[&embedding]),
            vec![("person_7".to_string(), true)]
        );
    }

    fn boxed_row(id: &str, person: &str, bbox: [i64; 4], manual: bool) -> StoreRecord {
        let mut row = face_row(id, person, vec![0.0, 0.0, 1.0]);
        row.metadata
            .insert("bbox".into(), json!(serde_json::to_string(&bbox).unwrap()));
        if manual {
            row.metadata.insert("person_manual".into(), json!(true));
        }
        row
    }

    /// Switching recognizer (FaceNet <-> AuraFace) leaves embeddings that
    /// cannot be compared, but the detector is the same, so a face lands on
    /// its old box and keeps the name the user gave it.
    #[test]
    fn a_recognizer_switch_carries_names_by_box() {
        let previous = vec![
            boxed_row("p_0", "person_7", [100, 100, 200, 220], false),
            boxed_row("p_1", "person_9", [300, 90, 390, 200], true),
        ];
        // Detected in the other order, one box shifted by a few pixels.
        let boxes = [[302, 92, 391, 203], [100, 100, 200, 220]];
        assert_eq!(
            carry_over_person_ids_by_box(&previous, &boxes),
            vec![("person_9".to_string(), true), guessed("person_7")]
        );
    }

    #[test]
    fn a_box_elsewhere_in_the_frame_inherits_nothing() {
        let previous = vec![boxed_row("p_0", "person_7", [100, 100, 200, 220], false)];
        // Overlaps the old face a little, as a neighbour in a group shot can.
        let boxes = [[170, 110, 270, 230]];
        assert_eq!(
            carry_over_person_ids_by_box(&previous, &boxes),
            vec![nobody()]
        );
    }

    #[test]
    fn a_row_without_a_box_or_a_name_is_skipped() {
        let previous = vec![
            face_row("p_0", "person_7", vec![1.0]),
            boxed_row("p_1", "", [0, 0, 50, 50], false),
        ];
        assert_eq!(
            carry_over_person_ids_by_box(&previous, &[[0, 0, 50, 50]]),
            vec![nobody()]
        );
    }

    /// "This face is not that person" is a decision with an *empty*
    /// `person_id`. Re-detection has to carry it, or the correction is undone
    /// by the next re-index.
    #[test]
    fn a_face_the_user_detached_stays_detached() {
        let previous = vec![manual_row("p_0", "", vec![1.0, 0.0, 0.0])];
        let embedding = [1.0_f32, 0.0, 0.0];
        assert_eq!(
            carry_over_person_ids(&previous, &[&embedding]),
            vec![(String::new(), true)]
        );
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

#[cfg(test)]
mod keyword_option_tests {
    use super::*;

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

#[cfg(test)]
mod sharp_s_tests {
    use super::*;

    fn meta(pairs: &[(&str, &str)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), json!(v)))
            .collect()
    }

    #[test]
    fn generated_text_is_converted() {
        // The whole point of the option, and the case the old placement in
        // `prepare_one` could never reach: these fields do not exist yet
        // before the LLM answers.
        let mut m = meta(&[
            ("title", "Straße bei Nacht"),
            ("caption", "Ein Fußgänger auf der Straße"),
            ("alt_text", "Große Straße"),
            ("flattened_keywords", "Straße, Fußweg"),
        ]);
        let generated = TextFields::from_names(["title", "caption", "alt_text", "keywords"]);
        replace_sharp_s(&mut m, generated);

        assert_eq!(m["title"], json!("Strasse bei Nacht"));
        assert_eq!(m["caption"], json!("Ein Fussgänger auf der Strasse"));
        assert_eq!(m["alt_text"], json!("Grosse Strasse"));
        assert_eq!(m["flattened_keywords"], json!("Strasse, Fussweg"));
    }

    /// Text the photo had before this run is the user's, not the model's.
    #[test]
    fn text_this_run_did_not_generate_is_left_alone() {
        let mut m = meta(&[
            ("title", "Straße bei Nacht"),
            ("caption", "Große Straße"),
            ("flattened_keywords", "Straße"),
        ]);
        replace_sharp_s(&mut m, TextFields::from_names(["title"]));
        assert_eq!(m["title"], json!("Strasse bei Nacht"));
        assert_eq!(m["caption"], json!("Große Straße"));
        assert_eq!(m["flattened_keywords"], json!("Straße"));
    }

    #[test]
    fn the_keyword_tree_stays_valid_json() {
        let tree = json!({"Orte": ["Straße", "Fußweg"]}).to_string();
        let mut m = meta(&[("keywords", tree.as_str())]);
        let generated = TextFields::stored_in(&m);
        replace_sharp_s(&mut m, generated);

        let parsed: Value = serde_json::from_str(m["keywords"].as_str().unwrap())
            .expect("substitution must not break the serialized tree");
        assert_eq!(parsed, json!({"Orte": ["Strasse", "Fussweg"]}));
    }

    #[test]
    fn the_filename_is_left_alone() {
        // The old blanket loop over `main_metadata.values_mut()` rewrote the
        // stored filename too, so a photo called `Straße.jpg` was recorded
        // under a name no file on disk has.
        let mut m = meta(&[("filename", "Straße.jpg"), ("title", "Straße")]);
        let generated = TextFields::stored_in(&m);
        replace_sharp_s(&mut m, generated);

        assert_eq!(m["filename"], json!("Straße.jpg"));
        assert_eq!(m["title"], json!("Strasse"));
    }

    #[test]
    fn text_without_the_character_is_untouched() {
        let mut m = meta(&[("title", "Bridge at night")]);
        let generated = TextFields::stored_in(&m);
        replace_sharp_s(&mut m, generated);
        assert_eq!(m["title"], json!("Bridge at night"));
    }
}

#[cfg(test)]
mod image_source_tests {
    use super::*;

    #[test]
    fn into_pending_preserves_order_for_both_variants() {
        let loaded = ImageSource::Loaded(vec![
            UploadedImage {
                bytes: vec![1, 2, 3],
                filename: "a.jpg".into(),
            },
            UploadedImage {
                bytes: vec![4, 5],
                filename: "b.jpg".into(),
            },
        ])
        .into_pending();
        assert_eq!(loaded.len(), 2);
        let PendingImage::Loaded(first) = &loaded[0] else {
            panic!("multipart images stay in memory")
        };
        assert_eq!(first.filename, "a.jpg", "order must survive the split");

        let paths =
            ImageSource::Paths(vec!["/one.cr3".to_string(), "/two.cr3".to_string()]).into_pending();
        let PendingImage::Path(second) = &paths[1] else {
            panic!("by-reference images stay unread")
        };
        assert_eq!(second, "/two.cr3");
    }

    #[tokio::test]
    async fn a_path_is_read_lazily_and_keeps_only_its_filename() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("Straße.jpg");
        std::fs::write(&path, b"jpegbytes").expect("write");

        let img = load_pending(PendingImage::Path(path.to_string_lossy().to_string()))
            .await
            .expect("existing file reads");
        assert_eq!(img.bytes, b"jpegbytes");
        assert_eq!(img.filename, "Straße.jpg", "filename, not the whole path");
    }

    #[tokio::test]
    async fn a_missing_file_is_an_error_for_that_photo_only() {
        // It used to be an anonymous string in `pre_failures` with no photo_id,
        // so the plugin could not tell which photo to retry.
        let Err(err) = load_pending(PendingImage::Path("/nonexistent/nope.cr3".to_string())).await
        else {
            panic!("a missing file must not read successfully")
        };
        assert!(
            err.contains("File not found") && err.contains("nope.cr3"),
            "the message has to name the file, got {err:?}"
        );
    }

    #[tokio::test]
    async fn concurrent_loads_stay_in_batch_order_around_a_failure() {
        // The whole per-photo error attribution downstream rests on `buffered`
        // handing results back in submission order, not completion order.
        let dir = tempfile::tempdir().expect("temp dir");
        let first = dir.path().join("first.jpg");
        let third = dir.path().join("third.jpg");
        std::fs::write(&first, b"one").expect("write");
        std::fs::write(&third, b"three").expect("write");

        let pending = vec![
            PendingImage::Path(first.to_string_lossy().to_string()),
            PendingImage::Path("/nonexistent/second.cr3".to_string()),
            PendingImage::Path(third.to_string_lossy().to_string()),
        ];

        let loaded: Vec<Result<UploadedImage, String>> = futures_util::stream::iter(pending)
            .map(load_pending)
            .buffered(3)
            .collect()
            .await;

        assert_eq!(loaded[0].as_ref().expect("first reads").bytes, b"one");
        let Err(second) = &loaded[1] else {
            panic!("the middle photo must not read successfully")
        };
        assert!(
            second.contains("second.cr3"),
            "the middle photo keeps its own failure, got {second:?}"
        );
        assert_eq!(loaded[2].as_ref().expect("third reads").bytes, b"three");
    }

    #[test]
    fn concurrency_override_is_honoured_but_never_zero() {
        assert_eq!(
            concurrency_from(Some("1".into())),
            1,
            "1 restores sequential"
        );
        assert_eq!(concurrency_from(Some(" 8 ".into())), 8);

        // A bad value must not become a batch that never decodes anything.
        for bad in ["0", "-2", "lots", ""] {
            assert!(
                concurrency_from(Some(bad.into())) >= 1,
                "{bad:?} must fall back to the default"
            );
        }
        assert!(concurrency_from(None) >= 1);
    }
}

#[cfg(test)]
mod subject_face_tests {
    use super::*;
    use lrg_imaging::subject_focus::{Subject, STORED_GRID};

    fn face(bbox: [i64; 4], area_ratio: f64, eye_focus: f64) -> lrg_ml::faces::FaceResult {
        lrg_ml::faces::FaceResult {
            embedding: Vec::new(),
            thumbnail_base64: String::new(),
            bbox,
            area_ratio,
            sharpness: eye_focus,
            det_score: 0.9,
            center_proximity: 0.8,
            eye_openness: 0.8,
            blink_penalty: 0.0,
            occlusion: 0.0,
            kps: [[0.0; 2]; 5],
            eye_focus: Some(eye_focus),
            face_focus: Some(eye_focus),
            eye_px: 40.0,
            focus_scale: 1.0,
            state: None,
            from_tiles: false,
        }
    }

    /// A portrait on a 1000×1000 working copy: the subject fills the left
    /// half, and a second person stands soft in the background on the right.
    fn portrait_metadata() -> Map<String, Value> {
        subject_metadata("person")
    }

    fn subject_metadata(kind: &str) -> Map<String, Value> {
        let grid = STORED_GRID;
        let mut mask = vec![false; grid * grid];
        for y in 2..grid {
            for x in 2..grid / 2 {
                mask[y * grid + x] = true;
            }
        }
        let subject = Subject {
            kind: kind.into(),
            score: 0.9,
            grid,
            mask,
            area: 0.4,
            center: (0.25, 0.55),
        };
        let mut m = Map::new();
        m.insert("cull_subject_kind".into(), json!(kind));
        m.insert(
            lrg_analysis::grouping::SUBJECT_VERSION_KEY.into(),
            json!(lrg_analysis::grouping::SUBJECT_VERSION),
        );
        m.insert(SUBJECT_MASK_FIELD.into(), json!(subject.stored_mask()));
        m
    }

    #[test]
    fn a_soft_bystander_beside_the_subject_does_not_count() {
        let faces = [
            face([180, 100, 330, 280], 0.03, 0.9),
            face([700, 150, 820, 290], 0.02, 0.1),
        ];
        let mut m = portrait_metadata();
        apply_face_aggregate(&mut m, &faces, (1000, 1000), false);
        assert_eq!(m["cull_face_count"], json!(1));
        assert_eq!(m["cull_eye_focus"], json!(0.9));
        assert_eq!(
            m[FACE_SUBJECT_KEY],
            json!(lrg_analysis::grouping::SUBJECT_VERSION)
        );

        // Without a subject reading every face counts, the bystander's soft
        // eyes included, and nothing is stamped.
        let mut bare = Map::new();
        apply_face_aggregate(&mut bare, &faces, (1000, 1000), false);
        assert_eq!(bare["cull_face_count"], json!(2));
        assert_eq!(bare["cull_eye_focus"], json!(0.1));
        assert!(!bare.contains_key(FACE_SUBJECT_KEY));
    }

    #[test]
    fn beside_a_person_no_face_counts_but_beside_a_thing_all_do() {
        // Spectators on the right of an athlete seen from behind: the frame
        // has no face that matters.
        let faces = [
            face([700, 150, 820, 290], 0.02, 0.8),
            face([850, 150, 950, 290], 0.02, 0.6),
        ];
        let mut m = portrait_metadata();
        apply_face_aggregate(&mut m, &faces, (1000, 1000), false);
        assert_eq!(m["cull_face_count"], json!(0));
        assert_eq!(m["cull_faces_present"], json!(false));
        // Still a photo with faces for the face pass, and for People.
        assert_eq!(faces_detected(&m), 2);

        // The same faces around a cake, or beside a dog: they are the point.
        for kind in ["object", "animal"] {
            let mut m = subject_metadata(kind);
            apply_face_aggregate(&mut m, &faces, (1000, 1000), false);
            assert_eq!(m["cull_face_count"], json!(2), "{kind}");
        }
    }

    #[test]
    fn on_a_horse_only_the_rider_counts() {
        // The rider's face is on the joined subject; a spectator's is not.
        let faces = [
            face([180, 100, 330, 280], 0.03, 0.9),
            face([700, 150, 820, 290], 0.02, 0.1),
        ];
        let mut m = subject_metadata("animal");
        apply_face_aggregate(&mut m, &faces, (1000, 1000), false);
        assert_eq!(m["cull_face_count"], json!(1));
        assert_eq!(m["cull_eye_focus"], json!(0.9));
    }
}
