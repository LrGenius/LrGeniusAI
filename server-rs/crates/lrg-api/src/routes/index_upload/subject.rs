//! The subject of a photo and the focus on it.

use serde_json::{json, Map, Value};

use crate::state::AppState;

/// Which model measured a photo's subject, stored next to
/// [`lrg_analysis::grouping::SUBJECT_VERSION_KEY`].
pub(super) const SUBJECT_MODEL_FIELD: &str = "cull_subject_model";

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
pub(super) const SUBJECT_MASK_FIELD: &str = "cull_subject_mask";

/// What the subject pass found in one photo.
pub(super) struct SubjectReading {
    pub(super) subject: Option<lrg_imaging::subject_focus::Subject>,
    pub(super) focus: lrg_imaging::subject_focus::SubjectFocus,
}

/// Finds the subject of an RGB8 working copy and measures focus on it.
pub(super) fn measure_subject(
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
pub(super) fn apply_subject(metadata: &mut Map<String, Value>, reading: &SubjectReading) {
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
