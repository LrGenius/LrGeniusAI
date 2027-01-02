//! A photo's faces: carrying identities over, measuring focus and eye state on
//! the original, and the aggregates culling reads.

use std::sync::Arc;

use serde_json::{json, Map, Value};

use lrg_analysis::face_aggregate::{aggregate_face_culling_metrics, FaceMetricsInput};
use lrg_imaging::cull_config::FaceMetricsConfig;
use lrg_store::{StoreRecord, FACE_TABLE};

use super::images::{decode_full, FullSource, FULL_DECODES};
use super::subject::SUBJECT_MASK_FIELD;

/// The subject version the face aggregates were taken against. A face pass
/// that ran before the subject was measured counted every face, so a photo
/// whose subject reading is newer than its aggregates is measured again.
pub(crate) const FACE_SUBJECT_KEY: &str = "cull_face_subject_version";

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
pub(super) fn carry_over_person_ids(
    previous: &[StoreRecord],
    embeddings: &[&[f32]],
) -> Vec<(String, bool)> {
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
            let distance = crate::vectors::cosine_distance(emb, old_vec);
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
pub(super) fn carry_over_person_ids_by_box(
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

pub(super) fn apply_face_aggregate(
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
pub(super) fn insert_face_state(
    m: &mut Map<String, Value>,
    st: Option<&lrg_ml::face_state::FaceState>,
) {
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
pub(super) const FACE_ROWS_BEHIND_KEY: &str = "face_rows_behind";

/// Brings a quality-only pass's readings to the rows a full pass wrote earlier,
/// each to the row whose box it landed on, and touches nothing else on them. A
/// catalog whose faces were indexed before the model was on disk gets its readings
/// this way, so People can ask about them without re-running identity. Returns how
/// many rows no detected face landed on: those keep no reading.
pub(super) async fn merge_face_state_into_rows(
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
pub(super) struct FaceMeasurements {
    pub(super) faces: Vec<lrg_ml::faces::FaceResult>,
    /// Degradations to report against the photo.
    pub(super) warnings: Vec<String>,
    /// The face state model ran on the faces.
    pub(super) state_ran: bool,
}

/// Re-measures focus on the full-size original (when there is one) and runs
/// the face state model on the largest copy there is, in one decode and off
/// the async workers. Waits for one of [`FULL_DECODES`] only when it decodes.
pub(super) async fn measure_faces(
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
