//! The language model's share: which provider answers, the request it gets and
//! the replacement of ß in what it wrote.

use std::sync::Arc;

use serde_json::{json, Map, Value};

use lrg_imaging::location::LocationTags;
use lrg_providers::provider::{build_provider, ProviderSelection};

use super::options::{MetadataOptions, ParsedOptions, PhotoOverrides};
use crate::state::AppState;
use crate::text_fields::TextFields;

/// Applies the "Replace ß with ss" option to the generated text, and nothing
/// else.
///
/// `keywords` holds a serialized JSON tree rather than a plain string; a
/// literal ß→ss substitution is safe there because neither character needs
/// escaping, so the document stays valid and only the leaf words change.
pub(super) fn replace_sharp_s(metadata: &mut Map<String, Value>, generated: TextFields) {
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
pub(super) async fn provider_for_batch(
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
pub(super) fn build_metadata_request(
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
