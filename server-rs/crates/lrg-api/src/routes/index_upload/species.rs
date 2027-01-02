//! Species identification: the BioCLIP pass and the fields it writes.

use std::time::Instant;

use serde_json::{json, Map, Value};

use super::options::ParsedOptions;
use crate::state::AppState;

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

/// The species block of a photo's metadata, in the shape the prompt wants.
///
/// Reads the stored fields rather than taking a `TaxonomyPrediction` so it
/// covers both cases with one path: the identification this run just made, and
/// the one an earlier run left behind on a photo that is only here for its
/// metadata. Returns `None` when there is no usable identification, which is
/// what keeps the line out of the prompt entirely.
pub(super) fn species_for_prompt(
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

/// Run the organism gate and, if it passes, BioCLIP 2.
///
/// Returns the prediction plus the L2-normalized BioCLIP embedding, or `None`
/// for the vector when the gate rejected the photo — a rejected photo is still
/// *checked*, it just has nothing to store.
pub(super) fn run_species(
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
pub(super) fn apply_species_metadata(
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
