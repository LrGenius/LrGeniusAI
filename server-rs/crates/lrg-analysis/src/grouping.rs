//! Port of `services/chroma.py::group_and_sort_images` +
//! `_rank_group_records` + `_derive_grouping_thresholds`: groups photos
//! into near-duplicate/burst clusters (pHash + CLIP cosine + capture-time
//! adjacency, connected components) and ranks each group (winner /
//! alternates / reject candidates) with human-readable reason codes.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use crate::culling_config::{get_culling_config, CullingConfig, IntentionalSet, RankingConfig};
use crate::sets::{detect_intentional_set, SetFrame};

#[derive(Debug, Clone)]
pub struct GroupingInput {
    pub photo_id: String,
    pub filename: String,
    pub capture_time: Option<f64>,
    /// `None` for metadata-only records (nullable-vector convention);
    /// an explicit all-zero vector is also treated as absent, matching
    /// `_embedding_to_array`'s `np.allclose(arr, 0.0)` check.
    pub embedding: Option<Vec<f32>>,
    pub phash: Option<u64>,
    pub metadata: Map<String, Value>,
}

fn effective_embedding(v: &Option<Vec<f32>>) -> Option<&[f32]> {
    let v = v.as_ref()?;
    if v.iter().all(|x| *x == 0.0) {
        None
    } else {
        Some(v.as_slice())
    }
}

fn cosine_distance(a: Option<&[f32]>, b: Option<&[f32]>) -> Option<f64> {
    let (a, b) = (a?, b?);
    let dot: f64 = a.iter().zip(b).map(|(x, y)| *x as f64 * *y as f64).sum();
    let norm_a: f64 = a.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    let norm_b: f64 = b.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    if norm_a == 0.0 || norm_b == 0.0 {
        return None;
    }
    let similarity = (dot / (norm_a * norm_b)).clamp(-1.0, 1.0);
    Some(1.0 - similarity)
}

/// [`cosine_distance`] with the L2 norms supplied by the caller instead of
/// recomputed per pair. Arithmetic is otherwise identical, so results match
/// bit-for-bit; the point is to pay O(n) norms instead of O(n^2).
fn cosine_distance_pre(a: Option<(&[f32], f64)>, b: Option<(&[f32], f64)>) -> Option<f64> {
    let ((va, norm_a), (vb, norm_b)) = (a?, b?);
    let dot: f64 = va.iter().zip(vb).map(|(x, y)| *x as f64 * *y as f64).sum();
    let similarity = (dot / (norm_a * norm_b)).clamp(-1.0, 1.0);
    Some(1.0 - similarity)
}

fn phash_hamming(a: Option<u64>, b: Option<u64>) -> Option<u32> {
    Some((a? ^ b?).count_ones())
}

fn round4(v: f64) -> f64 {
    (v * 10000.0).round_ties_even() / 10000.0
}

fn unit(v: f64) -> f64 {
    v.clamp(0.0, 1.0)
}

struct Thresholds {
    phash_hamming_threshold: u32,
    duplicate_distance_threshold: f64,
    burst_distance_threshold: f64,
    duplicate_time_window_seconds: f64,
    time_window_seconds: f64,
}

/// `phash_threshold`/`clip_threshold`: `None` means "auto".
fn derive_grouping_thresholds(
    phash_threshold: Option<f64>,
    clip_threshold: Option<f64>,
    time_delta: Option<i64>,
    cfg: &CullingConfig,
) -> Thresholds {
    // `None` means the caller did not specify a burst window, so the preset's
    // own default applies. That field existed since the Python port but nothing
    // ever read it: the window was taken from the request unconditionally, with
    // a hardcoded fallback of 1, so `event`'s 2s and `sports`'s 3s were dead.
    let time_delta = time_delta.unwrap_or(cfg.grouping.time_window_default_seconds);
    let time_window_seconds = time_delta.max(0) as f64;

    let burst_distance_threshold = clip_threshold
        .map(|v| v.max(0.0))
        .unwrap_or(cfg.grouping.burst_distance_auto);

    let phash_hamming_threshold = match phash_threshold {
        Some(v) => v.max(0.0).min(cfg.grouping.phash_max) as u32,
        None => cfg.grouping.phash_hamming_auto as u32,
    };

    let phash_max = cfg.grouping.phash_max;
    let normalized = (phash_hamming_threshold as f64).clamp(0.0, phash_max) / phash_max;
    let duplicate_distance_threshold =
        cfg.grouping.duplicate_distance_min + normalized * cfg.grouping.duplicate_distance_span;

    let duplicate_time_window_seconds = (time_window_seconds
        * cfg.grouping.duplicate_time_window_multiplier as f64)
        .max(cfg.grouping.duplicate_time_window_min_seconds as f64);

    Thresholds {
        phash_hamming_threshold,
        duplicate_distance_threshold,
        burst_distance_threshold,
        duplicate_time_window_seconds,
        time_window_seconds,
    }
}

/// `(capture_time_is_none, capture_time_or_inf, filename, photo_id)` ascending.
fn record_sort_key(r: &GroupingInput) -> (bool, f64, String, String) {
    (
        r.capture_time.is_none(),
        r.capture_time.unwrap_or(f64::INFINITY),
        r.filename.clone(),
        r.photo_id.clone(),
    )
}

fn metric(metadata: &Map<String, Value>, key: &str, default: f64) -> f64 {
    let v = metadata.get(key).and_then(Value::as_f64).unwrap_or(default);
    unit(v)
}

struct UnionFind {
    parent: Vec<usize>,
}
impl UnionFind {
    fn new(n: usize) -> Self {
        UnionFind {
            parent: (0..n).collect(),
        }
    }
    fn find(&mut self, x: usize) -> usize {
        if self.parent[x] != x {
            self.parent[x] = self.find(self.parent[x]);
        }
        self.parent[x]
    }
    fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            self.parent[ra] = rb;
        }
    }
}

#[derive(Debug, Clone)]
pub struct RankedPhoto {
    pub photo_id: String,
    pub rank: usize,
    pub cull_score: f64,
    pub winner: bool,
    pub reject_candidate: bool,
    pub reason_codes: Vec<String>,
    pub explanation: String,
    pub metrics: Map<String, Value>,
}

#[derive(Debug, Clone)]
pub struct Group {
    pub group_id: String,
    pub group_type: &'static str,
    pub group_size: usize,
    pub primary_photo_id: String,
    pub photo_ids: Vec<String>,
    /// The pick: the best-ranked frame that is not a reject candidate. `None`
    /// when every frame is — a single that is noticeably blurred, or a burst
    /// that is blurred throughout. Usually the rank-1 frame.
    pub winner_photo_id: Option<String>,
    pub alternate_photo_ids: Vec<String>,
    pub reject_candidate_photo_ids: Vec<String>,
    pub photos: Vec<RankedPhoto>,
    pub min_capture_time: Option<f64>,
    pub max_capture_time: Option<f64>,
    pub time_span_seconds: f64,
    pub pairwise_distances: Vec<f64>,
    pub pairwise_phash_distances: Vec<u32>,
    pub edge_types: Vec<&'static str>,
    pub thresholds: (u32, f64, f64, f64, f64),
    /// `Some` when the group is a bracket, focus stack or panorama. Ranking
    /// still ran — `winner_photo_id` names the set's representative frame,
    /// and is never `None` here — but `reject_candidate_photo_ids` is
    /// guaranteed empty.
    pub intentional_set: Option<IntentionalSet>,
    /// The preset this group was ranked with, when the caller chose one per
    /// group (`culling_preset: "auto"`); `None` when one config ranked all.
    pub preset: Option<&'static str>,
}

impl Group {
    /// Every frame in this group is wanted; nothing in it should be offered for
    /// deletion. The plugin routes these to their own collection.
    pub fn keep_all(&self) -> bool {
        self.intentional_set.is_some()
    }
}

struct Scored<'a> {
    record: &'a GroupingInput,
    cull_sharpness: f64,
    /// The sharpness the score actually uses: a blend of the frame-wide value
    /// and the sharpest tile, per `ranking.sharpness_peak_weight`. Equal to
    /// `cull_sharpness` for photos indexed before tiles existed.
    sharpness_effective: f64,
    cull_motion_anisotropy: f64,
    /// The genre's zero-shot semantic score, injected by the API layer from
    /// whichever prompt set `ranking.semantic_prompt_set` names. `None` when
    /// there is no embedding, no text tower, or the preset has no axis.
    cull_semantic: Option<f64>,
    /// The emotion question's score, from `ranking.emotion_prompt_set`. Same
    /// provenance and absence rules as `cull_semantic`.
    cull_emotion: Option<f64>,
    /// What ranking actually uses: the stronger of `cull_semantic` and
    /// `cull_emotion`. `None` for every member of a group in which any member
    /// has neither, so frames are never compared on a signal only some of them
    /// carry.
    moment: Option<f64>,
    /// The eyes-closed gate cleared: closed eyes here are a kiss or a laugh,
    /// and do not count as a blink.
    eyes_closed_intended: bool,
    /// The blur defect on its own: soft, and under the relative rules clearly
    /// softer than the sharpest frame of the group.
    soft: bool,
    /// The blink and occlusion *labels*: the reason thresholds, which are
    /// looser than the reject ones, and relative to the group where the
    /// rules are.
    blink: bool,
    occluded: bool,
    /// Eye and face focus at full resolution (`cull_eye_focus`,
    /// `cull_face_focus`); `None` when the faces were too small to measure or
    /// the photo predates the measurement.
    cull_eye_focus: Option<f64>,
    cull_face_focus: Option<f64>,
    /// The photo went through the face pass that measures focus
    /// (`cull_focus_version` is stored), whether or not any face was large
    /// enough to measure. Tells "not measurable" apart from "not measured".
    focus_measured: bool,
    /// The focus *labels*, at the reason thresholds: the eyes are clearly
    /// softer than the group's sharpest, or — where the eyes could not be
    /// measured — the face is.
    eyes_soft: bool,
    face_soft: bool,
    /// From the face state model (`cull_eye_closed`, `cull_smile`,
    /// `cull_eye_squint`, `cull_gaze_off_lens`); `None` when no prominent face
    /// could be judged. The last is in degrees, the others `0..1`.
    cull_eye_closed: Option<f64>,
    cull_smile: Option<f64>,
    cull_eye_squint: Option<f64>,
    cull_gaze_off_lens: Option<f64>,
    /// Labels only, until a hand-culled shoot says what they are worth to the
    /// ranking: `cull_mouth_open`, `cull_face_luminance`,
    /// `cull_face_across_stops` (in stops) and `cull_face_blown`.
    cull_mouth_open: Option<f64>,
    cull_face_luminance: Option<f64>,
    cull_face_across_stops: Option<f64>,
    cull_face_blown: Option<f64>,
    /// Focus on the subject and on the background, and how streaked the
    /// background is (`lrg_imaging::subject_focus`); `None` when there was no
    /// subject or too little of it to measure.
    cull_subject_focus: Option<f64>,
    cull_background_focus: Option<f64>,
    cull_background_streak: Option<f64>,
    /// The photo went through the subject pass (`cull_subject_version` is
    /// current), whether or not it found a subject.
    subject_measured: bool,
    /// Grain at full working size (`cull_noise_fine`), and whether it makes
    /// this frame a noisy twin of a sibling — see
    /// `RankingConfig::noise_twin_ratio`.
    cull_noise_fine: Option<f64>,
    noisy_twin: bool,
    /// What [`RankingConfig::noise_twin_penalty`] took off the final score,
    /// after the moment blend: given back when deciding rejects.
    noise_cost: f64,
    /// The subject labels: clearly softer than the group's sharpest subject,
    /// and of those, sharper behind than on the subject.
    subject_soft: bool,
    focus_on_background: bool,
    /// Subject sharp, background streaked along one axis: a pan.
    panning: bool,
    /// A prominent face has its lids down on a lowered head: looking down.
    looking_down: bool,
    /// The photo went through the face state pass (`cull_face_state_version`
    /// is stored), whether or not its faces could be judged.
    state_measured: bool,
    /// The eyes read half closed: a squint, a mid-blink. A label only.
    half_closed: bool,
    /// Blurred, eyes shut or face obstructed: the defects that make a frame
    /// unusable however strong its moment, because no edit repairs them.
    hard_defect: bool,
    /// The composite face score fell below the reject threshold — and, under
    /// the relative rules, clearly below the group's best.
    weak_face: bool,
    cull_exposure: f64,
    /// The noise penalty the score uses: `cull_noise_flat` when the row has
    /// it, else the frame-wide `cull_noise`.
    cull_noise: f64,
    /// The frame-wide estimate, kept only when the flat-region one was used
    /// in its place, so the response can show both when they disagree.
    cull_noise_frame_wide: Option<f64>,
    cull_highlight_clip: f64,
    cull_shadow_clip: f64,
    cull_technical_score: f64,
    cull_aesthetic: f64,
    cull_face_count: i64,
    cull_face_sharpness: f64,
    cull_face_prominence: f64,
    cull_face_visibility: f64,
    cull_face_score: f64,
    cull_occlusion: f64,
    cull_eye_openness: f64,
    cull_blink_penalty: f64,
    cull_score: f64,
}

/// Stored on every photo whose faces went through the pass that measures eye
/// and face focus, faces or not. Its presence is what tells a face too small
/// to measure (no `cull_eye_focus`, key present) from a photo indexed before
/// the measurement existed (key absent).
pub const FOCUS_VERSION_KEY: &str = "cull_focus_version";

/// The value stored under [`FOCUS_VERSION_KEY`]. Bump it when a change to the
/// measurement makes stored readings incomparable with new ones; `/index/
/// unprocessed` then has every photo with faces measured again.
pub const FOCUS_VERSION: i64 = 1;

/// Stored on every photo whose faces went through the face state pass
/// (`lrg_ml::face_state`, MediaPipe's face mesh and blendshapes). Like
/// [`FOCUS_VERSION_KEY`], its presence tells "the model could not judge these
/// eyes" from "indexed before the model ran".
pub const FACE_STATE_VERSION_KEY: &str = "cull_face_state_version";

/// The value stored under [`FACE_STATE_VERSION_KEY`]. Bump it when stored
/// readings become incomparable with new ones; `/index/unprocessed` then has
/// those photos analysed again, and until then they rank like photos without
/// the model.
///
/// 2: `cull_eye_closed` is the more closed eye instead of the mean of both, and
/// `cull_gaze_off_lens` replaces `cull_gaze_away`.
/// 3: lids down on a lowered head read `down`, no longer closed.
pub const FACE_STATE_VERSION: i64 = 3;

/// Whether a photo's face state was read by this version of the analysis. The
/// key's value counts, not its presence, or a bump would change nothing.
pub fn face_state_is_current(metadata: &serde_json::Map<String, Value>) -> bool {
    metadata.get(FACE_STATE_VERSION_KEY).and_then(Value::as_i64) == Some(FACE_STATE_VERSION)
}

/// Stored on every photo that went through the subject pass (the subject
/// found by `lrg_ml::subject`, focus measured on it by
/// `lrg_imaging::subject_focus`), subject or not. Like [`FOCUS_VERSION_KEY`],
/// its presence tells "no subject in this photo" from "prepared before the
/// pass existed".
pub const SUBJECT_VERSION_KEY: &str = "cull_subject_version";

/// The value stored under [`SUBJECT_VERSION_KEY`]. Bump it when stored
/// readings become incomparable with new ones; `/index/unprocessed` then has
/// those photos measured again, and until then they rank as before the pass.
pub const SUBJECT_VERSION: i64 = 1;

/// Whether a photo's subject was measured by this version of the pass.
pub fn subject_is_current(metadata: &serde_json::Map<String, Value>) -> bool {
    metadata.get(SUBJECT_VERSION_KEY).and_then(Value::as_i64) == Some(SUBJECT_VERSION)
}

/// How much eye focus one point of the 0–10 in the explanation is worth.
///
/// On the reference portrait (`testdata/astronaut.jpg`) a Gaussian blur of
/// sigma 1 costs the eye 0.09, sigma 1.5 0.16, sigma 2 0.22 and sigma 3 0.29,
/// so at 0.03 a point those read 7, 5, 3 and 0.
const EYE_FOCUS_POINT: f64 = 0.03;

/// Eye focus against the sharpest eyes of the group, as the 0–10 a
/// photographer reads in the explanation: 10 is the sharpest frame, each point
/// below it [`EYE_FOCUS_POINT`] softer.
///
/// Relative on purpose. The raw reading is sharpness *per pixel*, which depends
/// on the camera, the lens, the ISO and how large the face is in the frame as
/// much as on focus: a 6x enlargement of a sharp portrait read 0.39 on its
/// sharp eye, where the same eye at its own size reads 0.69. Two frames of one
/// burst share all of that, so the difference between them is the focus.
fn eye_focus_out_of_ten(eye_focus: f64, best: f64) -> u32 {
    (10.0 - (best - eye_focus).max(0.0) / EYE_FOCUS_POINT)
        .round()
        .clamp(0.0, 10.0) as u32
}

/// The key person a reason is about, by name, where culling's key people
/// recorded one (`cull_who_*`, written at rank time by the API and never
/// stored): "Anna: eyes closed" rather than "eyes closed" on a frame of eight.
pub const WHO_EYES_CLOSED_KEY: &str = "cull_who_eyes_closed";
pub const WHO_EYE_FOCUS_KEY: &str = "cull_who_eye_focus";
pub const WHO_LOOKING_AWAY_KEY: &str = "cull_who_looking_away";

fn who_for(code: &str) -> Option<&'static str> {
    match code {
        "eyes_closed" | "eyes_half_closed" | "possible_blink" => Some(WHO_EYES_CLOSED_KEY),
        "eyes_out_of_focus" | "face_out_of_focus" => Some(WHO_EYE_FOCUS_KEY),
        "looking_away" => Some(WHO_LOOKING_AWAY_KEY),
        _ => None,
    }
}

/// The reasons in words, with the key person named where `metadata` says who
/// a reason is about.
fn explanation_naming(codes: &[String], metadata: &Map<String, Value>) -> String {
    if codes.is_empty() {
        return "single image in group".to_string();
    }
    let label = |code: &str| -> String {
        match code {
            "sharpest_in_group" => "sharpest in group".to_string(),
            "blurred" => "noticeably blurred".to_string(),
            "motion_blur" => "softness looks like camera shake or subject motion".to_string(),
            "peak_action" => "strongest moment in the sequence".to_string(),
            "peak_behaviour" => "the animal is doing the most in this frame".to_string(),
            "best_expression" => "best expression in the group".to_string(),
            "strongest_moment" => "the most genuine, unposed moment in the group".to_string(),
            "strongest_emotion" => "strongest emotion in the group".to_string(),
            "strong_moment_but_unusable" => {
                "strongest moment in the group, but it has a technical flaw — look before deleting"
                    .to_string()
            }
            "eyes_closed_intentional" => {
                "eyes closed in a kiss or a laugh — not counted as a blink".to_string()
            }
            "bracket_frame_kept" => "part of an exposure bracket — kept, not culled".to_string(),
            "focus_stack_frame_kept" => "part of a focus stack — kept, not culled".to_string(),
            "panorama_frame_kept" => "part of a panorama sweep — kept, not culled".to_string(),
            "underexposed" => "darker than stronger alternatives".to_string(),
            "overexposed" => "brighter than stronger alternatives".to_string(),
            "highlights_clipped" => {
                "highlights blown out where a sibling frame kept them".to_string()
            }
            "low_aesthetic" => "weaker aesthetic impression than alternatives".to_string(),
            "best_face_quality" => "best face quality in group".to_string(),
            "weak_face_quality" => "weaker face quality than alternatives".to_string(),
            "no_face_detected_in_group" => {
                "no clear face detected while alternatives have faces".to_string()
            }
            "possible_occlusion" => "possible facial occlusion or weak visibility".to_string(),
            "eyes_out_of_focus" => "the eyes are not sharp — focus landed elsewhere".to_string(),
            "subject_out_of_focus" => "the subject is not sharp".to_string(),
            "focus_on_background" => {
                "the subject is soft and the background sharp — focus landed behind it".to_string()
            }
            "subject_sharpest_in_group" => "sharpest subject in group".to_string(),
            "panning" => "a pan: the subject sharp, the background streaked".to_string(),
            "noisier_than_sibling" => {
                "visibly grainier than an equally sharp sibling frame".to_string()
            }
            "face_out_of_focus" => "the face is not sharp".to_string(),
            "eyes_sharpest_in_group" => "sharpest eyes in group".to_string(),
            "eyes_open_best" => "best eyes-open result in group".to_string(),
            "possible_blink" => "possible blink or eyes less open".to_string(),
            "eyes_closed" => "eyes closed".to_string(),
            "eyes_half_closed" => "eyes half closed or squinting".to_string(),
            "looking_away" => "looking away from the camera".to_string(),
            "looking_down" => "looking down, which is not counted as a blink".to_string(),
            "best_smile" => "best smile in group".to_string(),
            "mouth_open" => "mouth open, caught mid-word — a sibling has it closed".to_string(),
            "face_darker" => "the face is darker than in a sibling frame".to_string(),
            "face_blown" => "the skin on the face is blown out".to_string(),
            "face_hard_light" => "harder light across the face than in a sibling frame".to_string(),
            "near_duplicate_weaker" => "weaker duplicate or burst alternative".to_string(),
            other => other.replace('_', " "),
        }
    };
    codes
        .iter()
        .map(|c| {
            match who_for(c)
                .and_then(|key| metadata.get(key))
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
            {
                Some(name) => format!("{name}: {}", label(c)),
                None => label(c),
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Blends `value` towards where it sits between the group's own worst and best.
///
/// Polarity carries over from the input and needs no flag: for exposure, where
/// high is good, the frame nearest the top of the group's range lands near 1;
/// for the noise *penalty*, where high is bad, the noisiest frame lands near 1.
/// Either way the metric keeps meaning what it meant.
///
/// Returns `value` untouched when the group has one member — "relative to the
/// group" means nothing there — and when the group agrees to within
/// `relative_min_spread`, because stretching a two-percent spread across the
/// full range manufactures a ranking out of measurement noise.
fn relative_to_group(values: &[f64], value: f64, cfg: &CullingConfig) -> f64 {
    let w = cfg.ranking.relative_normalization_weight;
    if w <= 0.0 || values.len() < 2 {
        return value;
    }
    let min = values.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let spread = max - min;
    if spread < cfg.ranking.relative_min_spread {
        return value;
    }
    unit((1.0 - w) * value + w * ((value - min) / spread))
}

/// The group-wide readings every member's score is judged against. Collected
/// before scoring because every member's exposure and noise are judged against
/// all of them.
struct GroupInputs {
    group_size: usize,
    exposures: Vec<f64>,
    least_clipped: f64,
    subject_values: Vec<f64>,
    blend_subject: bool,
    all_have_flat_noise: bool,
}

impl GroupInputs {
    fn of(records: &[&GroupingInput], cfg: &CullingConfig) -> Self {
        let exposures: Vec<f64> = records
            .iter()
            .map(|r| metric(&r.metadata, "cull_exposure", 0.0))
            .collect();
        // The least clipped frame of the group, for the clipping penalty: blown
        // highlights count only beyond what every frame of the burst shares.
        let least_clipped = records
            .iter()
            .map(|r| metric(&r.metadata, "cull_highlight_clip", 0.0))
            .fold(f64::INFINITY, f64::min);
        // Subject focus takes part in the sharpness only when every frame of the
        // group went through the subject pass and has a reading — all or nothing,
        // like the moment, so frames are never compared on two different
        // questions. A single has nothing to compare with.
        let subject_values: Vec<f64> = records
            .iter()
            .filter_map(|r| r.metadata.get("cull_subject_focus").and_then(Value::as_f64))
            .map(unit)
            .collect();
        let blend_subject = cfg.ranking.subject_focus_weight > 0.0
            && records.len() > 1
            && subject_values.len() == records.len()
            && records.iter().all(|r| subject_is_current(&r.metadata));
        // `cull_noise_flat` is read only when every frame of the group has it.
        // The two estimators answer different questions (the frame-wide one reads
        // detail as grain), so a group indexed half before and half after the
        // flat one shipped must not compare one frame's grain with another's
        // texture. All or nothing per group, like the moment.
        let all_have_flat_noise = records.iter().all(|r| {
            r.metadata
                .get("cull_noise_flat")
                .and_then(Value::as_f64)
                .is_some()
        });
        GroupInputs {
            group_size: records.len(),
            exposures,
            least_clipped,
            subject_values,
            blend_subject,
            all_have_flat_noise,
        }
    }

    /// Blown highlights count only beyond what every frame of the burst
    /// shares; a single has nothing to share them with.
    fn clip_excess(&self, clip: f64, cfg: &CullingConfig) -> f64 {
        if self.group_size < 2 || cfg.ranking.clip_penalty_scale <= 0.0 {
            return 0.0;
        }
        ((clip - self.least_clipped).max(0.0) / cfg.ranking.clip_penalty_scale).min(1.0)
    }
}

/// One frame's readings and its technical, aesthetic and face scores, judged
/// against the group where they are relative. What the group decides as a
/// whole comes after, in [`GroupBaseline::settle`].
fn score_record<'a>(
    record: &'a GroupingInput,
    group: &GroupInputs,
    cfg: &CullingConfig,
) -> Scored<'a> {
    let fm = &cfg.face_metrics;
    let im = &cfg.image_metrics;
    let rk_peak_weight = cfg.ranking.sharpness_peak_weight.clamp(0.0, 1.0);
    let GroupInputs {
        ref exposures,
        ref subject_values,
        blend_subject,
        all_have_flat_noise,
        ..
    } = *group;
    let m = &record.metadata;
    let sharpness = metric(m, "cull_sharpness", 0.0);
    // Absent for photos indexed before the tiled pass shipped, in which
    // case the frame-wide value carries the full weight and this knob
    // is inert rather than wrong.
    let sharpness_effective = match m.get("cull_sharpness_peak").and_then(Value::as_f64) {
        Some(peak) => (1.0 - rk_peak_weight) * sharpness + rk_peak_weight * unit(peak),
        None => sharpness,
    };
    // What the technical score reads as sharpness: part of it from the
    // subject, scored against the group. `sharpness_effective` itself
    // stays the frame's own reading, for the blur rules and the
    // explanation.
    let sharpness_scored = match m.get("cull_subject_focus").and_then(Value::as_f64) {
        Some(subject) if blend_subject => {
            let w = cfg.ranking.subject_focus_weight.clamp(0.0, 1.0);
            (1.0 - w) * sharpness_effective
                + w * relative_to_group(subject_values, unit(subject), cfg)
        }
        _ => sharpness_effective,
    };
    let motion_anisotropy = metric(m, "cull_motion_anisotropy", 0.0);
    let exposure_absolute = metric(m, "cull_exposure", 0.0);
    let exposure = relative_to_group(exposures, exposure_absolute, cfg);
    // Noise is deliberately *not* normalized against the group, though
    // the plan grouped it with exposure. Measured on two frames of one
    // scene differing only in focus, the raw estimator already ranks
    // the sharp frame dirtier than the blurred one — 0.082 against
    // 0.012 — because it is a high-pass residual and real detail looks
    // like grain to it. Rescaling that to the group's range stretched
    // the gap to 0.535, an eightfold amplification of a signal that is
    // pointing the wrong way.
    //
    // The stated reason for normalizing it does not survive contact
    // either: a whole group shot at the same high ISO is penalised
    // *equally*, and a constant offset cannot change a within-group
    // ranking. Relative noise buys nothing and costs this.
    //
    // The fix is `cull_noise_flat`: the same residual, measured only
    // where the smoothed frame carries no gradient, so detail no
    // longer reads as grain. Preferred whenever the row has it; rows
    // indexed before it existed fall back to the frame-wide number,
    // and both are reported so a disagreement between them is visible.
    let noise_frame_wide = metric(m, "cull_noise", 1.0);
    let noise_flat = if all_have_flat_noise {
        m.get("cull_noise_flat").and_then(Value::as_f64).map(unit)
    } else {
        None
    };
    let noise_penalty = noise_flat.unwrap_or(noise_frame_wide);
    let highlight_clip = metric(m, "cull_highlight_clip", 0.0);
    let shadow_clip = metric(m, "cull_shadow_clip", 0.0);
    let clipping_penalty = unit(highlight_clip + shadow_clip);
    let technical_default = 0.5 * sharpness_effective
        + 0.3 * exposure
        + 0.1 * (1.0 - noise_penalty)
        + 0.1 * (1.0 - clipping_penalty);
    // The stored composite was frozen at index time under the default
    // config and cannot see the preset's weights, the peak-sharpness
    // blend or the relative pass. Re-derive it from the sub-scores that
    // *can*, and fall back to the stored value only when they are gone.
    let technical_score = if cfg.ranking.recompute_technical_score {
        let weight_sum = im.technical_weight_sharpness
            + im.technical_weight_exposure
            + im.technical_weight_noise;
        unit(
            (im.technical_weight_sharpness * sharpness_scored
                + im.technical_weight_exposure * exposure
                + im.technical_weight_noise * (1.0 - noise_penalty))
                / weight_sum.max(1e-6)
                - cfg.ranking.clip_penalty_weight * group.clip_excess(highlight_clip, cfg),
        )
    } else {
        metric(m, "cull_technical_score", technical_default)
    };
    // `cull_aesthetic_model` is injected by the API layer from the
    // AestheticSigLIP score stored with the photo, scaled to 0..1.
    // Absent for a photo that has no score from the current export, in
    // which case the heuristic carries the whole aesthetic term.
    let aesthetic_heuristic = metric(m, "cull_aesthetic", 0.0);
    let aesthetic_score = match m.get("cull_aesthetic_model").and_then(Value::as_f64) {
        Some(model) => {
            let w = cfg.ranking.aesthetic_model_weight.clamp(0.0, 1.0);
            unit((1.0 - w) * aesthetic_heuristic + w * unit(model))
        }
        None => aesthetic_heuristic,
    };
    let face_count = m
        .get("cull_face_count")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let face_sharpness = metric(m, "cull_face_sharpness", 0.0);
    let face_prominence = metric(m, "cull_face_prominence", 0.0);
    let face_visibility = metric(m, "cull_face_visibility", 0.0);
    let occlusion_penalty = metric(m, "cull_occlusion", 0.0);
    let eye_openness = metric(m, "cull_eye_openness", 0.0);
    let face_weight_sum = fm.score_weight_sharpness
        + fm.score_weight_prominence
        + fm.score_weight_visibility
        + fm.score_weight_eye_openness
        + fm.score_weight_occlusion;
    let face_default = (fm.score_weight_sharpness * face_sharpness
        + fm.score_weight_prominence * face_prominence
        + fm.score_weight_visibility * face_visibility
        + fm.score_weight_eye_openness * eye_openness
        + fm.score_weight_occlusion * (1.0 - occlusion_penalty))
        / face_weight_sum.max(1e-6);
    let face_score = metric(m, "cull_face_score", face_default);
    let blink_penalty = metric(m, "cull_blink_penalty", 1.0);
    let cull_eye_focus = m.get("cull_eye_focus").and_then(Value::as_f64).map(unit);
    let cull_face_focus = m.get("cull_face_focus").and_then(Value::as_f64).map(unit);
    let focus_measured = m.contains_key(FOCUS_VERSION_KEY);
    let read = |key: &str| m.get(key).and_then(Value::as_f64).map(unit);
    let (cull_eye_closed, cull_smile, cull_eye_squint) = (
        read("cull_eye_closed"),
        read("cull_smile"),
        read("cull_eye_squint"),
    );
    // Degrees, so not through `read`'s clamp to `0..1`.
    let cull_gaze_off_lens = m.get("cull_gaze_off_lens").and_then(Value::as_f64);
    let cull_face_across_stops = m.get("cull_face_across_stops").and_then(Value::as_f64);
    let state_measured = face_state_is_current(m);
    // Injected by the API layer only when the preset asks the gate
    // question, so an absent score never lifts a blink.
    let intent_threshold = cfg.ranking.eyes_closed_intent_threshold;
    let eyes_closed_intended = intent_threshold > 0.0
        && m.get("cull_eyes_closed_intent_iqa")
            .and_then(Value::as_f64)
            .is_some_and(|v| v >= intent_threshold);

    Scored {
        record,
        cull_sharpness: sharpness,
        sharpness_effective,
        cull_motion_anisotropy: motion_anisotropy,
        cull_semantic: m.get("cull_semantic_iqa").and_then(Value::as_f64).map(unit),
        // Read only when the preset asks the question, so a fixture
        // replayed with the emotion set switched off ranks without it.
        cull_emotion: cfg
            .ranking
            .emotion_prompt_set
            .and(m.get("cull_emotion_iqa").and_then(Value::as_f64))
            .map(unit),
        moment: None,
        eyes_closed_intended,
        soft: false,
        blink: false,
        occluded: false,
        cull_eye_focus,
        cull_face_focus,
        focus_measured,
        eyes_soft: false,
        face_soft: false,
        cull_eye_closed,
        cull_smile,
        cull_eye_squint,
        cull_gaze_off_lens,
        cull_mouth_open: read("cull_mouth_open"),
        cull_face_luminance: read("cull_face_luminance"),
        cull_face_across_stops,
        cull_face_blown: read("cull_face_blown"),
        cull_subject_focus: read("cull_subject_focus"),
        cull_background_focus: read("cull_background_focus"),
        cull_background_streak: read("cull_background_streak"),
        subject_measured: subject_is_current(m),
        cull_noise_fine: m.get("cull_noise_fine").and_then(Value::as_f64),
        noisy_twin: false,
        noise_cost: 0.0,
        subject_soft: false,
        focus_on_background: false,
        panning: false,
        looking_down: m
            .get("cull_looking_down")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        state_measured,
        half_closed: false,
        hard_defect: false,
        weak_face: false,
        cull_exposure: exposure,
        cull_noise: noise_penalty,
        cull_noise_frame_wide: noise_flat.map(|_| noise_frame_wide),
        cull_highlight_clip: highlight_clip,
        cull_shadow_clip: shadow_clip,
        cull_technical_score: technical_score,
        cull_aesthetic: aesthetic_score,
        cull_face_count: face_count,
        cull_face_sharpness: face_sharpness,
        cull_face_prominence: face_prominence,
        cull_face_visibility: face_visibility,
        cull_face_score: face_score,
        cull_occlusion: occlusion_penalty,
        cull_eye_openness: eye_openness,
        cull_blink_penalty: blink_penalty,
        cull_score: 0.0,
    }
}

/// What each frame of a scored group is judged against: which measurements
/// take part at all — most of them all or nothing per group, so frames of one
/// burst are never compared on two different questions — and the group's best
/// readings, which the relative rules measure each frame against.
struct GroupBaseline<'c> {
    cfg: &'c CullingConfig,
    group_size: usize,
    least_clipped: f64,
    group_has_faces: bool,
    moment_active: bool,
    state_active: bool,
    reject_blink: f64,
    reason_blink: f64,
    smile_values: Vec<f64>,
    blend_smile: bool,
    best_smile: Option<f64>,
    least_open_mouth: Option<f64>,
    brightest_face: Option<f64>,
    softest_light: Option<f64>,
    best_eye_openness: f64,
    least_occlusion: f64,
    best_face_score: f64,
    best_sharpness: f64,
    relative: bool,
    margin: f64,
    occlusion_margin: f64,
    focus_active: bool,
    eye_focus_values: Vec<f64>,
    best_eye_focus: Option<f64>,
    best_face_focus: Option<f64>,
    blend_eye_focus: bool,
    focus_margin: f64,
    subject_active: bool,
    best_subject: Option<f64>,
    subject_margin: f64,
}

impl<'c> GroupBaseline<'c> {
    /// Settles on the scored frames what the group decides as a whole — noisy
    /// twins, the moment, the face state model — then collects its baseline.
    fn settle(scored: &mut [Scored], least_clipped: f64, cfg: &'c CullingConfig) -> Self {
        let group_has_faces = scored.iter().any(|s| s.cull_face_count > 0);
        let rk = &cfg.ranking;

        // A frame clearly grainier than a sibling of the same frame-wide sharpness:
        // the same picture at a higher ISO, whose grain every focus measure reads
        // as detail. See `RankingConfig::noise_twin_ratio`.
        let noisy: Vec<bool> = scored
            .iter()
            .enumerate()
            .map(|(i, item)| {
                rk.noise_twin_ratio > 0.0
                    && item.cull_noise_fine.is_some_and(|mine| {
                        scored.iter().enumerate().any(|(j, other)| {
                            j != i
                                && (other.cull_sharpness - item.cull_sharpness).abs()
                                    <= rk.noise_twin_sharpness_delta
                                && other
                                    .cull_noise_fine
                                    .is_some_and(|theirs| mine >= theirs * rk.noise_twin_ratio)
                        })
                    })
            })
            .collect();
        for (item, noisy) in scored.iter_mut().zip(&noisy) {
            item.noisy_twin = *noisy;
        }

        // The moment is the stronger of the genre axis and the emotion question,
        // not their mean: the goal celebration has no ball in it, and the shot on
        // goal has nobody cheering yet. Either one is the moment.
        //
        // All or nothing per group. A frame indexed before it had an embedding
        // carries no moment, and comparing it against frames that do would rank
        // it on a different question from its neighbours — upward or downward
        // depending only on which pass happened to reach it. Such a group ranks
        // exactly as it did before moments existed, and the API layer says so.
        let moments: Vec<Option<f64>> = scored
            .iter()
            .map(|s| match (s.cull_semantic, s.cull_emotion) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            })
            .collect();
        let moment_active = rk.semantic_weight > 0.0 && moments.iter().all(Option::is_some);
        for (item, moment) in scored.iter_mut().zip(moments) {
            item.moment = if moment_active { moment } else { None };
        }

        // The face state model replaces the eye-openness proxy where the whole
        // group has it — all or nothing, like the moment and focus, so a burst is
        // never judged on two different instruments. From here on, blink penalty
        // and eye openness *are* the model's reading; a face it could not judge
        // (turned away, too small) carries no penalty and is never called a blink.
        let state_active = group_has_faces
            && scored
                .iter()
                .filter(|s| s.cull_face_count > 0)
                .all(|s| s.state_measured);
        if state_active {
            for item in scored.iter_mut().filter(|s| s.cull_face_count > 0) {
                let closed = item.cull_eye_closed.unwrap_or(0.0);
                item.cull_blink_penalty = closed;
                item.cull_eye_openness = 1.0 - closed;
                // A broad smile with the eyes shut is a laugh, not a blink —
                // per face, where the CLIP gate above judges the whole scene.
                if rk.laugh_smile_threshold > 0.0
                    && item
                        .cull_smile
                        .is_some_and(|s| s >= rk.laugh_smile_threshold)
                    && closed >= rk.reason_eye_closed_threshold
                {
                    item.eyes_closed_intended = true;
                }
            }
        }
        // The proxy's thresholds were tuned against a reading that said "closed"
        // on nearly every small face; the model's mean what they say.
        let (reject_blink, reason_blink) = if state_active {
            (
                rk.reject_eye_closed_threshold,
                rk.reason_eye_closed_threshold,
            )
        } else {
            (
                rk.reject_blink_penalty_threshold,
                rk.reason_possible_blink_threshold,
            )
        };
        let smile_values: Vec<f64> = scored
            .iter()
            .filter(|s| s.cull_face_count > 0)
            .filter_map(|s| s.cull_smile)
            .collect();
        let blend_smile = state_active
            && rk.smile_weight > 0.0
            && scored
                .iter()
                .filter(|s| s.cull_face_count > 0)
                .all(|s| s.cull_smile.is_some());
        let best_smile = smile_values.iter().cloned().reduce(f64::max);
        // The group's best face readings for the labels below, which only ever say
        // that one frame is worse than a sibling.
        let least_open_mouth = scored
            .iter()
            .filter_map(|s| s.cull_mouth_open)
            .reduce(f64::min);
        let brightest_face = scored
            .iter()
            .filter_map(|s| s.cull_face_luminance)
            .reduce(f64::max);
        let softest_light = scored
            .iter()
            .filter_map(|s| s.cull_face_across_stops)
            .reduce(f64::min);

        // The group's best face readings, for the relative defect rules: a proxy
        // that reads "closed" on every frame of a burst says nothing about any one
        // of them, but a frame that reads clearly worse than its siblings does.
        let faced = scored.iter().filter(|s| s.cull_face_count > 0);
        let best_eye_openness = faced
            .clone()
            .map(|s| s.cull_eye_openness)
            .fold(f64::MIN, f64::max);
        let least_occlusion = faced
            .clone()
            .map(|s| s.cull_occlusion)
            .fold(f64::MAX, f64::min);
        let best_face_score = faced.map(|s| s.cull_face_score).fold(f64::MIN, f64::max);
        let best_sharpness = scored
            .iter()
            .map(|s| s.sharpness_effective)
            .fold(f64::MIN, f64::max);
        let group_size = scored.len();
        let relative = rk.relative_defect_rules;
        let margin = rk.relative_defect_margin.max(0.0);
        let occlusion_margin = rk.relative_occlusion_margin.max(0.0);

        // Eye and face focus are judged only when every frame of the group that
        // has a face went through the pass that measures them — all or nothing,
        // like the moment, so frames indexed before it existed never sit next to
        // frames judged on it. A face too small to measure is fine: it simply
        // carries no value and abstains.
        let focus_active = group_has_faces
            && scored
                .iter()
                .filter(|s| s.cull_face_count > 0)
                .all(|s| s.focus_measured);
        // A noisy twin's focus readings are its grain as much as its focus, so it
        // does not set the bar its siblings are held to.
        let eye_focus_values: Vec<f64> = scored
            .iter()
            .filter(|s| s.cull_face_count > 0 && !s.noisy_twin)
            .filter_map(|s| s.cull_eye_focus)
            .collect();
        let best_eye_focus = eye_focus_values.iter().cloned().reduce(f64::max);
        let best_face_focus = scored
            .iter()
            .filter(|s| s.cull_face_count > 0 && !s.noisy_twin)
            .filter_map(|s| s.cull_face_focus)
            .reduce(f64::max);
        // In the score only when *every* frame with a face has a reading: a frame
        // with none would otherwise be compared on a different question.
        let blend_eye_focus = focus_active
            && rk.eye_focus_weight > 0.0
            && scored
                .iter()
                .filter(|s| s.cull_face_count > 0)
                .all(|s| s.cull_eye_focus.is_some());
        let focus_margin = rk.relative_focus_margin.max(0.0);

        // The subject's focus is judged only when every frame went through the
        // subject pass — all or nothing, like eye focus. A frame in which no
        // subject was found, or too little of one to measure, abstains.
        let subject_active = scored.iter().all(|s| s.subject_measured);
        let best_subject = scored
            .iter()
            .filter(|s| subject_active && !s.noisy_twin)
            .filter_map(|s| s.cull_subject_focus)
            .reduce(f64::max);
        let subject_margin = rk.relative_subject_margin.max(0.0);

        GroupBaseline {
            cfg,
            group_size,
            least_clipped,
            group_has_faces,
            moment_active,
            state_active,
            reject_blink,
            reason_blink,
            smile_values,
            blend_smile,
            best_smile,
            least_open_mouth,
            brightest_face,
            softest_light,
            best_eye_openness,
            least_occlusion,
            best_face_score,
            best_sharpness,
            relative,
            margin,
            occlusion_margin,
            focus_active,
            eye_focus_values,
            best_eye_focus,
            best_face_focus,
            blend_eye_focus,
            focus_margin,
            subject_active,
            best_subject,
            subject_margin,
        }
    }

    /// The eyes were measured sharp, which settles a soft frame-wide reading.
    fn eyes_in_focus(&self, item: &Scored) -> bool {
        let rk = &self.cfg.ranking;
        self.focus_active
            && rk.reason_eye_focus_threshold > 0.0
            && item.cull_face_count > 0
            && item
                .cull_eye_focus
                .is_some_and(|v| v >= rk.reason_eye_focus_threshold)
    }

    /// In focus: the subject reads sharp, absolutely and against the group's
    /// sharpest subject. Then a soft frame-wide reading is a shallow depth of
    /// field or a pan and not a blur defect — as sharp eyes already settle it
    /// for a face. A burst whose subject missed focus throughout has no frame
    /// that qualifies, so its blur rules stand.
    fn subject_in_focus(&self, item: &Scored) -> bool {
        let rk = &self.cfg.ranking;
        self.subject_active
            && rk.reason_subject_focus_threshold > 0.0
            && item.cull_subject_focus.is_some_and(|v| {
                v >= rk.reason_subject_focus_threshold
                    && self
                        .best_subject
                        .is_none_or(|b| v >= b - self.subject_margin)
            })
    }

    /// Clearly behind the group's sharpest subject: the focus missed it.
    fn subject_behind(&self, value: f64, threshold: f64) -> bool {
        threshold > 0.0
            && value < threshold
            && self.group_size > 1
            && self
                .best_subject
                .is_some_and(|b| value < b - self.subject_margin)
    }

    /// Clearly behind the group on focus: below `threshold`, with a sibling to
    /// compare against, and — under the relative rules — behind the group's
    /// best by the margin. A single never qualifies: with nothing sharper
    /// beside it there is no evidence the shot could have been sharper, and
    /// the measure is not calibrated enough to reject on its own.
    fn behind(&self, value: f64, threshold: f64, best: Option<f64>) -> bool {
        threshold > 0.0
            && value < threshold
            && self.group_size > 1
            && (!self.relative || best.is_some_and(|b| value < b - self.focus_margin))
    }

    /// The frame's score: its quality signals weighed for a group with or
    /// without faces, less the noisy-twin penalty, with the moment blended
    /// over the result.
    fn score(&self, item: &mut Scored) {
        let &GroupBaseline {
            cfg,
            group_has_faces,
            ref eye_focus_values,
            blend_eye_focus,
            ref smile_values,
            blend_smile,
            ..
        } = self;
        let rk = &cfg.ranking;
        // A kiss or a laugh with the eyes shut is not a blink, so the gate
        // lifts the penalty. See `RankingConfig::eyes_closed_intent_threshold`.
        let blink_penalty = if item.eyes_closed_intended {
            0.0
        } else {
            item.cull_blink_penalty
        };
        item.cull_score = if group_has_faces {
            if item.cull_face_count > 0 {
                let weight_sum = rk.face_group_weight_technical
                    + rk.face_group_weight_face
                    + rk.face_group_weight_aesthetic;
                // The stored composite cannot tell focus on the eyes from focus
                // on the nose; where the group has eye focus throughout, part
                // of the face term is taken from it, scored against the group.
                // The smile, where the preset asks about it and the whole
                // group has a reading, is scored against the group the same way.
                let eye_part = item.cull_eye_focus.filter(|_| blend_eye_focus).map(|v| {
                    (
                        rk.eye_focus_weight,
                        relative_to_group(eye_focus_values, v, cfg),
                    )
                });
                let smile_part = item
                    .cull_smile
                    .filter(|_| blend_smile)
                    .map(|v| (rk.smile_weight, relative_to_group(smile_values, v, cfg)));
                let (mut share, mut blended) = (0.0, 0.0);
                for (w, v) in [eye_part, smile_part].into_iter().flatten() {
                    let w = w.clamp(0.0, 1.0 - share);
                    share += w;
                    blended += w * v;
                }
                let face_term = (1.0 - share) * item.cull_face_score + blended;
                let weighted = rk.face_group_weight_technical * item.cull_technical_score
                    + rk.face_group_weight_face * face_term
                    + rk.face_group_weight_aesthetic * item.cull_aesthetic;
                let base = unit(weighted / weight_sum.max(1e-6));
                unit(
                    base - (rk.face_group_blink_penalty_weight * blink_penalty
                        + rk.face_group_occlusion_penalty_weight * item.cull_occlusion),
                )
            } else {
                (rk.face_missing_technical_weight * item.cull_technical_score
                    - rk.face_missing_penalty)
                    .max(0.0)
            }
        } else {
            let weight_sum = 1.0 + rk.no_face_group_weight_aesthetic;
            let weighted =
                item.cull_technical_score + rk.no_face_group_weight_aesthetic * item.cull_aesthetic;
            unit(weighted / weight_sum.max(1e-6))
        };

        if item.noisy_twin {
            let before = item.cull_score;
            item.cull_score = unit(item.cull_score - rk.noise_twin_penalty);
            item.noise_cost = before - item.cull_score;
        }

        // The moment, blended over whatever the quality signals concluded.
        //
        // A convex blend rather than another weighted term, because it answers
        // a different question from everything above it: those rank *how well
        // made* a frame is, this ranks *what it is of* — the ball at the foot,
        // the celebration, the genuine smile, the unposed reaction. Inside one
        // burst the quality signals are near-constant and this is the only
        // term with range left, which is the point. What stops it promoting a
        // badly blurred frame just because the subject is right is the usable
        // gate below, which is why `semantic_weight` may lead.
        //
        // Absent — no embedding, no text tower, or a preset with no axis —
        // leaves the score exactly as it was.
        if let Some(moment) = item.moment {
            let w = rk.semantic_weight.clamp(0.0, 1.0);
            item.cull_score = unit((1.0 - w) * item.cull_score + w * moment);
            // Both terms are in 0..1, so the blend never clamps and scales
            // the penalty by exactly its weight.
            item.noise_cost *= 1.0 - w;
        }
    }

    /// The defects that make a frame unusable, and the labels its
    /// explanation carries.
    fn judge(&self, item: &mut Scored) {
        let &GroupBaseline {
            cfg,
            group_size,
            group_has_faces,
            state_active,
            reject_blink,
            reason_blink,
            best_eye_openness,
            least_occlusion,
            best_face_score,
            best_sharpness,
            relative,
            margin,
            occlusion_margin,
            focus_active,
            best_eye_focus,
            best_face_focus,
            subject_active,
            ..
        } = self;
        let rk = &cfg.ranking;
        // Defects no edit can repair, at the thresholds the reject rules have
        // always used. Exposure is not one of them: it is judged against the
        // group, and Lightroom lifts a stop without a trace, so a slightly
        // darker celebration must still be able to beat a bright empty frame.
        // Nor is the composite face score, which also falls for a face that
        // is merely small in the frame.
        //
        // Under `relative_defect_rules` the two face proxies also have to be
        // clearly worse than the group's best before they count: measured on a
        // real shoot they sat past their absolute thresholds on almost every
        // frame, which made every non-pick a "clear defect".
        let blink_defect = !item.eyes_closed_intended
            && item.cull_blink_penalty > reject_blink
            && (!relative || item.cull_eye_openness < best_eye_openness - margin);
        // Occlusion gets its own, wider margin: head turns and side light move
        // it by 0.1–0.35 inside one group of people (median 0.11 measured),
        // so the shared margin fired on a frame in most multi-face groups.
        let occlusion_defect = item.cull_occlusion > rk.reject_occlusion_threshold
            && (!relative || item.cull_occlusion > least_occlusion + occlusion_margin);
        // Blur too: inside one burst the frames are within 0.01–0.10 of each
        // other, so an absolute threshold either rejects the whole burst or
        // none of it. A frame is a blur defect when it is soft *and*, where
        // it has siblings, clearly softer than the sharpest of them. A single
        // keeps the absolute test — there is nothing to compare it with.
        // When the sharpest frame is itself soft there is no usable sibling
        // to measure against, and the burst missed focus throughout: every
        // frame is a defect, as before.
        //
        // Unless the eyes were measured sharp, which settles it. The frame-wide
        // reading also falls for a small face against something dark or out of
        // focus: on a shoot, ten frames of a child behind birthday candles all
        // read "blurred" with sharp eyes and lost the group its pick.
        let blur_defect = !self.eyes_in_focus(item)
            && !self.subject_in_focus(item)
            && item.sharpness_effective < rk.reason_blur_threshold
            && (!relative
                || !rk.relative_blur_rule
                || group_size == 1
                || best_sharpness < rk.reason_blur_threshold
                || item.sharpness_effective < best_sharpness - margin);
        item.soft = blur_defect;
        // Labelled at the *reason* thresholds (looser than the reject ones),
        // relative to the group where the rules are relative.
        item.blink = group_has_faces
            && item.cull_face_count > 0
            && !item.eyes_closed_intended
            && item.cull_blink_penalty > reason_blink
            && (!relative || item.cull_eye_openness < best_eye_openness - margin);
        // Half closed is a label, never a defect: a squint into the sun is
        // often the frame the photographer wants.
        item.half_closed = state_active
            && item.cull_face_count > 0
            && !item.blink
            && !item.eyes_closed_intended
            && rk.reason_eyes_half_closed_threshold > 0.0
            && (item
                .cull_eye_closed
                .is_some_and(|v| v >= rk.reason_eyes_half_closed_threshold && v < reason_blink)
                || item
                    .cull_eye_squint
                    .is_some_and(|v| v >= rk.reason_eye_squint_threshold));
        item.occluded = group_has_faces
            && item.cull_face_count > 0
            && item.cull_occlusion > rk.reason_occlusion_threshold
            && (!relative || item.cull_occlusion > least_occlusion + occlusion_margin);
        // Focus that missed the eyes — or, where the eyes are too small to
        // measure, the face — is a defect no edit repairs, like blur. The face
        // reading is only consulted when the eye one is absent: on a face
        // large enough to have measurable eyes, the eyes are the question.
        let has_face = focus_active && item.cull_face_count > 0;
        let eye_focus = item.cull_eye_focus.filter(|_| has_face);
        let face_focus = item
            .cull_face_focus
            .filter(|_| has_face && eye_focus.is_none());
        let eye_focus_defect = eye_focus
            .is_some_and(|v| self.behind(v, rk.reject_eye_focus_threshold, best_eye_focus));
        let face_focus_defect = face_focus
            .is_some_and(|v| self.behind(v, rk.reject_face_focus_threshold, best_face_focus));
        item.eyes_soft = eye_focus
            .is_some_and(|v| self.behind(v, rk.reason_eye_focus_threshold, best_eye_focus));
        item.face_soft = face_focus
            .is_some_and(|v| self.behind(v, rk.reason_face_focus_threshold, best_face_focus));
        // Focus that landed beside the subject, judged like eye focus: a label
        // below the reason threshold, a defect below the reject one, both only
        // against a sharper sibling. Where the eyes were measured sharp the
        // face has settled it.
        let subject_focus = item
            .cull_subject_focus
            .filter(|_| subject_active && !self.eyes_in_focus(item));
        let subject_defect = subject_focus
            .is_some_and(|v| self.subject_behind(v, rk.reject_subject_focus_threshold));
        item.subject_soft = subject_focus
            .is_some_and(|v| self.subject_behind(v, rk.reason_subject_focus_threshold));
        item.focus_on_background = item.subject_soft
            && match (item.cull_subject_focus, item.cull_background_focus) {
                (Some(subject), Some(background)) => {
                    background >= subject + rk.reason_background_sharper_margin
                }
                _ => false,
            };
        item.panning = rk.reason_panning_streak > 0.0
            && self.subject_in_focus(item)
            && item
                .cull_background_streak
                .is_some_and(|streak| streak >= rk.reason_panning_streak)
            && match (item.cull_subject_focus, item.cull_background_focus) {
                (Some(subject), Some(background)) => background < subject,
                _ => false,
            };
        item.hard_defect = blur_defect
            || subject_defect
            || (group_has_faces
                && item.cull_face_count > 0
                && (blink_defect || occlusion_defect || eye_focus_defect || face_focus_defect));
        item.weak_face = group_has_faces
            && item.cull_face_count > 0
            && item.cull_face_score < rk.reject_face_score_threshold
            && (!relative || item.cull_face_score < best_face_score - margin);
    }

    /// Decided for every frame before any reason code, because the pick is the
    /// best-ranked frame that is *not* a reject candidate, and the codes say
    /// why the pick won. `scored` is sorted and not empty.
    fn reject_candidates(
        &self,
        scored: &[Scored],
        intentional_set: Option<IntentionalSet>,
    ) -> Vec<bool> {
        let rk = &self.cfg.ranking;
        let group_has_faces = self.group_has_faces;
        let winner_score = scored[0].cull_score;
        scored
            .iter()
            .enumerate()
            .map(|(i, item)| {
                // A bracket's dark frame *is* clipped shadows and its bright frame
                // *is* clipped highlights; a focus stack's near frame *is* soft at
                // the back. Every reject rule fires on exactly the frames these
                // sets exist to capture, so for an intentional set none of them
                // apply. Ordering is still produced — the top frame becomes the
                // set's representative — but nothing is ever nominated for
                // deletion.
                if intentional_set.is_some() {
                    return false;
                }
                let is_soft = item.sharpness_effective < rk.reason_blur_threshold
                    && !self.eyes_in_focus(item)
                    && !self.subject_in_focus(item);
                if i == 0 {
                    // Nothing better to compare with: a single, or the best of its
                    // group. Only blur counts here; see
                    // `RankingConfig::reject_blurred_without_alternative` for why
                    // exposure and the blink proxy do not.
                    return rk.reject_blurred_without_alternative && is_soft;
                }
                // Grain against a twin decides the order, never a deletion on its
                // own: the grainier frame is the same picture, and noise reduction
                // takes most of it back. On the public benchmark the penalty alone
                // pushed pans past this line, whose streaked background keeps more
                // grain than a twin blurred all round.
                //
                // So does a face not found beside siblings whose was, when the
                // frame's subject is in focus: the face turned away, or the
                // detector missed it in this exposure — on the benchmark a soft
                // background or a stop less light was enough to lose a small face
                // the other frames had. It ranks below them; only a real defect
                // deletes it.
                let faceless_but_sharp =
                    group_has_faces && item.cull_face_count == 0 && self.subject_in_focus(item);
                (!faceless_but_sharp
                    && item.cull_score + item.noise_cost
                        <= (winner_score - rk.reject_score_delta).max(0.0))
                    || item.hard_defect
                    || item.cull_exposure < rk.reject_exposure_threshold
                    || item.weak_face
            })
            .collect()
    }

    /// The reason codes for the frame ranked `i`-th (from 0).
    fn reason_codes(
        &self,
        item: &Scored,
        i: usize,
        reject_candidate: bool,
        podium: &Podium,
    ) -> Vec<String> {
        let &GroupBaseline {
            cfg,
            group_size,
            least_clipped,
            group_has_faces,
            state_active,
            reason_blink,
            ref smile_values,
            blend_smile,
            best_smile,
            least_open_mouth,
            brightest_face,
            softest_light,
            focus_active,
            ref eye_focus_values,
            best_eye_focus,
            subject_active,
            best_subject,
            ..
        } = self;
        let &Podium {
            group_type,
            intentional_set,
            winner_index,
            winner_moment,
            max_sharpness,
            max_face_score,
            max_eye_openness,
            max_aesthetic,
            max_moment,
            ..
        } = podium;
        let rk = &cfg.ranking;
        let index = i + 1;
        let is_winner = winner_index == Some(i);
        let mut reason_codes = Vec::new();
        // The label follows the defect decision, so a frame is not called
        // "blurred" in the explanation while ranking as usable.
        let is_soft = item.soft;
        if is_soft {
            // Same threshold, different diagnosis. A soft frame whose gradients
            // all point one way is camera shake; one whose gradients point
            // everywhere is missed focus. The score does not read this — only
            // the label the user sees does, because directional *content*
            // (architecture, horizons) raises the same measure.
            reason_codes.push(
                if item.cull_motion_anisotropy > rk.reason_motion_anisotropy_threshold {
                    "motion_blur".to_string()
                } else {
                    "blurred".to_string()
                },
            );
        }
        if item.focus_on_background {
            reason_codes.push("focus_on_background".to_string());
        } else if item.subject_soft {
            reason_codes.push("subject_out_of_focus".to_string());
        }
        if item.panning {
            reason_codes.push("panning".to_string());
        }
        if item.noisy_twin {
            reason_codes.push("noisier_than_sibling".to_string());
        }
        if is_winner
            && group_size > 1
            && subject_active
            && item
                .cull_subject_focus
                .is_some_and(|v| best_subject.is_some_and(|b| v >= b - rk.reason_sharpest_delta))
            && podium.subjects_measured > 1
        {
            reason_codes.push("subject_sharpest_in_group".to_string());
        }
        // Named on its own, whatever the exposure term says: a frame can sit
        // nearer mid-grey than its sibling and still have lost its highlights.
        let blown = rk.clip_penalty_weight > 0.0
            && group_size > 1
            && item.cull_highlight_clip - least_clipped >= rk.clip_penalty_scale;
        if blown {
            reason_codes.push("highlights_clipped".to_string());
        }
        if !blown && item.cull_exposure < rk.reason_exposure_threshold {
            reason_codes.push(if item.cull_shadow_clip >= item.cull_highlight_clip {
                "underexposed".to_string()
            } else {
                "overexposed".to_string()
            });
        }
        if item.cull_aesthetic < rk.reason_low_aesthetic_threshold
            && item.cull_aesthetic < (max_aesthetic - 0.08).max(0.0)
        {
            reason_codes.push("low_aesthetic".to_string());
        }
        if is_winner
            && group_size > 1
            && item.sharpness_effective >= max_sharpness - rk.reason_sharpest_delta
        {
            reason_codes.push("sharpest_in_group".to_string());
        }
        if group_has_faces {
            if item.cull_face_count == 0 {
                reason_codes.push("no_face_detected_in_group".to_string());
            } else if item.cull_face_score >= max_face_score - rk.reason_best_face_delta
                && is_winner
            {
                reason_codes.push("best_face_quality".to_string());
            } else if item.cull_face_score < (max_face_score - rk.reason_weak_face_delta).max(0.0) {
                reason_codes.push("weak_face_quality".to_string());
            }
            // The labels follow the defect decisions. Under the relative
            // rules a proxy that reads the same on every frame of a burst is
            // not reported on any of them — "possible blink" on 400 frames of
            // one shoot explained nothing.
            if item.occluded {
                reason_codes.push("possible_occlusion".to_string());
            }
            if item.eyes_soft {
                reason_codes.push("eyes_out_of_focus".to_string());
            } else if item.face_soft {
                reason_codes.push("face_out_of_focus".to_string());
            }
            // Named only when there was a comparison to win: two or more
            // frames whose eyes were measured.
            if is_winner
                && focus_active
                && eye_focus_values.len() > 1
                && item.cull_eye_focus.is_some_and(|v| {
                    best_eye_focus.is_some_and(|b| v >= b - rk.reason_eye_focus_delta)
                })
            {
                reason_codes.push("eyes_sharpest_in_group".to_string());
            }
            // With the face state model, a frame whose eyes it could not judge
            // has won nothing on them.
            let eyes_judged = !state_active || item.cull_eye_closed.is_some();
            // The most open eyes of a group can still be shut, and a single is
            // always its own best: only the model can say so.
            let eyes_open =
                !state_active || (item.cull_blink_penalty <= reason_blink && !item.looking_down);
            if item.cull_eye_openness >= (max_eye_openness - rk.reason_eyes_open_delta).max(0.0)
                && is_winner
                && eyes_judged
                && eyes_open
            {
                reason_codes.push("eyes_open_best".to_string());
            } else if item.eyes_closed_intended && item.cull_blink_penalty > reason_blink {
                reason_codes.push("eyes_closed_intentional".to_string());
            } else if item.blink {
                // The model's reading is a statement; the proxy's a suspicion.
                reason_codes.push(if state_active {
                    "eyes_closed".to_string()
                } else {
                    "possible_blink".to_string()
                });
            } else if item.half_closed {
                reason_codes.push("eyes_half_closed".to_string());
            }
            if state_active && item.looking_down {
                reason_codes.push("looking_down".to_string());
            } else if state_active
                && rk.reason_gaze_off_lens_degrees > 0.0
                && item
                    .cull_gaze_off_lens
                    .is_some_and(|g| g > rk.reason_gaze_off_lens_degrees)
            {
                reason_codes.push("looking_away".to_string());
            }
            if is_winner
                && blend_smile
                && smile_values.len() > 1
                && item
                    .cull_smile
                    .is_some_and(|v| best_smile.is_some_and(|b| v >= b - rk.reason_smile_delta))
            {
                reason_codes.push("best_smile".to_string());
            }
            if rk.reason_mouth_open_threshold > 0.0
                && !item.eyes_closed_intended
                && item.cull_mouth_open.is_some_and(|open| {
                    open >= rk.reason_mouth_open_threshold
                        && least_open_mouth.is_some_and(|l| open >= l + rk.reason_mouth_open_delta)
                })
            {
                reason_codes.push("mouth_open".to_string());
            }
            if rk.reason_face_darker_stops > 0.0
                && item.cull_face_luminance.is_some_and(|l| {
                    brightest_face.is_some_and(|b| {
                        (b.max(1e-4) / l.max(1e-4)).log2() >= rk.reason_face_darker_stops
                    })
                })
            {
                reason_codes.push("face_darker".to_string());
            }
            if rk.reason_face_blown_threshold > 0.0
                && item
                    .cull_face_blown
                    .is_some_and(|b| b >= rk.reason_face_blown_threshold)
            {
                reason_codes.push("face_blown".to_string());
            }
            if rk.reason_face_hard_light_stops > 0.0
                && item.cull_face_across_stops.is_some_and(|a| {
                    a >= rk.reason_face_hard_light_stops
                        && softest_light.is_some_and(|s| a >= s + rk.reason_face_hard_light_delta)
                })
            {
                reason_codes.push("face_hard_light".to_string());
            }
        }
        // Explains the pick a technical reading would not have made. Emitted
        // for the winner only, and only when the moment is what carried it — a
        // user who disagrees with a pick needs to see that the ranking was
        // arguing about the moment or the emotion, not about sharpness.
        //
        // The code names the axis rather than saying "semantic", because
        // "strongest emotion in the group" is actionable feedback and
        // "semantic score 0.83" is not. Emotion and the preset's own axis are
        // combined by max, so the code names whichever of the two was higher.
        if let Some(moment) = item.moment {
            let strongest = group_size > 1 && moment >= max_moment && moment > 0.5;
            if is_winner && strongest {
                let emotion_led = match (item.cull_emotion, item.cull_semantic) {
                    (Some(emotion), Some(semantic)) => emotion > semantic,
                    (Some(_), None) => true,
                    _ => false,
                };
                if emotion_led {
                    reason_codes.push("strongest_emotion".to_string());
                } else if let Some(axis) = rk.semantic_prompt_set {
                    reason_codes.push(match axis {
                        "action" => "peak_action".to_string(),
                        "wildlife" => "peak_behaviour".to_string(),
                        "expression" => "best_expression".to_string(),
                        "candid" => "strongest_moment".to_string(),
                        other => format!("strongest_{other}"),
                    });
                }
            }
            // The usable gate put this frame below the pick although it had
            // the group's strongest moment. Deleting it may still be right —
            // a blurred celebration is still blurred — but that is the user's
            // call, so the reason says so instead of a bare "blurred".
            let beats_pick = winner_moment.is_none_or(|w| moment >= w + rk.reason_moment_margin);
            if reject_candidate && strongest && beats_pick {
                reason_codes.push("strong_moment_but_unusable".to_string());
            }
        }
        if !is_winner && index > 1 && group_type != "single" && intentional_set.is_none() {
            reason_codes.push("near_duplicate_weaker".to_string());
        }
        if let Some(kind) = intentional_set {
            reason_codes.push(format!("{}_frame_kept", kind.as_str()));
        }
        reason_codes
    }

    /// The explanation the reason codes add up to, with the eye focus
    /// measured against the group where there is a comparison.
    fn explanation(&self, item: &Scored, reason_codes: &[String]) -> String {
        let &GroupBaseline {
            focus_active,
            ref eye_focus_values,
            best_eye_focus,
            ..
        } = self;
        let mut explanation = explanation_naming(reason_codes, &item.record.metadata);
        // Only where there is a comparison: a frame alone has no sharpest
        // sibling to be measured against.
        if focus_active && item.cull_face_count > 0 && eye_focus_values.len() > 1 {
            if let (Some(eye_focus), Some(best)) = (item.cull_eye_focus, best_eye_focus) {
                explanation.push_str(&format!(
                    "; eye focus {}/10 within the group",
                    eye_focus_out_of_ten(eye_focus, best)
                ));
            }
        }
        explanation
    }
}

/// First usable, then the moment: every frame without a clear defect ranks
/// above every frame with one. Only when the moment is deciding — that is
/// when a strong moment could otherwise lift a frame nobody can use. See
/// `RankingConfig::usable_gate`.
fn sort_ranked(scored: &mut [Scored], usable_gate: bool) {
    scored.sort_by(|a, b| {
        let usable_first = if usable_gate {
            a.hard_defect.cmp(&b.hard_defect)
        } else {
            std::cmp::Ordering::Equal
        };
        usable_first
            .then_with(|| b.cull_score.partial_cmp(&a.cull_score).unwrap())
            .then_with(|| b.cull_face_score.partial_cmp(&a.cull_face_score).unwrap())
            .then_with(|| b.cull_sharpness.partial_cmp(&a.cull_sharpness).unwrap())
            .then_with(|| b.cull_exposure.partial_cmp(&a.cull_exposure).unwrap())
            .then_with(|| a.cull_noise.partial_cmp(&b.cull_noise).unwrap())
            .then_with(|| a.record.photo_id.cmp(&b.record.photo_id))
    });
}

/// The ranked group's best readings and its pick, which the reason codes
/// measure each frame against.
struct Podium<'g> {
    group_type: &'g str,
    intentional_set: Option<IntentionalSet>,
    winner_index: Option<usize>,
    winner_moment: Option<f64>,
    max_sharpness: f64,
    max_face_score: f64,
    max_eye_openness: f64,
    max_aesthetic: f64,
    max_moment: f64,
    /// Frames whose subject focus was measured.
    subjects_measured: usize,
}

impl<'g> Podium<'g> {
    fn of(
        scored: &[Scored],
        rejects: &[bool],
        group_type: &'g str,
        intentional_set: Option<IntentionalSet>,
    ) -> Self {
        let max_sharpness = scored
            .iter()
            .map(|s| s.sharpness_effective)
            .fold(f64::MIN, f64::max);
        let max_face_score = scored
            .iter()
            .map(|s| s.cull_face_score)
            .fold(f64::MIN, f64::max);
        let max_eye_openness = scored
            .iter()
            .map(|s| s.cull_eye_openness)
            .fold(f64::MIN, f64::max);
        let max_aesthetic = scored
            .iter()
            .map(|s| s.cull_aesthetic)
            .fold(f64::MIN, f64::max);
        let max_moment = scored
            .iter()
            .filter_map(|s| s.moment)
            .fold(f64::MIN, f64::max);
        let winner_index = rejects.iter().position(|r| !r);
        let winner_moment = winner_index.and_then(|w| scored[w].moment);
        Podium {
            group_type,
            intentional_set,
            winner_index,
            winner_moment,
            max_sharpness,
            max_face_score,
            max_eye_openness,
            max_aesthetic,
            max_moment,
            subjects_measured: scored
                .iter()
                .filter(|s| s.cull_subject_focus.is_some())
                .count(),
        }
    }
}

/// The readings behind a frame's rank, as the response reports them.
fn ranking_metrics(item: &Scored, state_active: bool, rk: &RankingConfig) -> Map<String, Value> {
    let mut metrics = Map::new();
    metrics.insert("sharpness".into(), Value::from(round4(item.cull_sharpness)));
    metrics.insert("exposure".into(), Value::from(round4(item.cull_exposure)));
    metrics.insert("noise".into(), Value::from(round4(item.cull_noise)));
    // Present only when `noise` came from the flat-region estimate, so a
    // reader can see what the frame-wide residual would have said.
    if let Some(frame_wide) = item.cull_noise_frame_wide {
        metrics.insert("noise_frame_wide".into(), Value::from(round4(frame_wide)));
    }
    metrics.insert(
        "highlight_clip".into(),
        Value::from(round4(item.cull_highlight_clip)),
    );
    metrics.insert(
        "shadow_clip".into(),
        Value::from(round4(item.cull_shadow_clip)),
    );
    metrics.insert(
        "technical_score".into(),
        Value::from(round4(item.cull_technical_score)),
    );
    metrics.insert("aesthetic".into(), Value::from(round4(item.cull_aesthetic)));
    metrics.insert("face_count".into(), Value::from(item.cull_face_count));
    metrics.insert(
        "face_sharpness".into(),
        Value::from(round4(item.cull_face_sharpness)),
    );
    metrics.insert(
        "face_prominence".into(),
        Value::from(round4(item.cull_face_prominence)),
    );
    metrics.insert(
        "face_visibility".into(),
        Value::from(round4(item.cull_face_visibility)),
    );
    metrics.insert(
        "face_score".into(),
        Value::from(round4(item.cull_face_score)),
    );
    metrics.insert("occlusion".into(), Value::from(round4(item.cull_occlusion)));
    metrics.insert(
        "eye_openness".into(),
        Value::from(round4(item.cull_eye_openness)),
    );
    metrics.insert(
        "blink_penalty".into(),
        Value::from(round4(item.cull_blink_penalty)),
    );
    // Emitted alongside `sharpness` rather than replacing it: when the two
    // disagree, that disagreement *is* the diagnosis, and a user asking why
    // a frame won needs to see both.
    metrics.insert(
        "sharpness_effective".into(),
        Value::from(round4(item.sharpness_effective)),
    );
    metrics.insert(
        "motion_anisotropy".into(),
        Value::from(round4(item.cull_motion_anisotropy)),
    );
    // Emitted only when it was actually computed, so an absent key means
    // "not scored" rather than "scored zero" — the difference between "no
    // embedding" and "nothing is happening here". The axis rides along so
    // the number is self-describing: 0.83 means nothing without knowing
    // whether the question was about action or expression.
    if let Some(semantic) = item.cull_semantic {
        metrics.insert("semantic".into(), Value::from(round4(semantic)));
        if let Some(axis) = rk.semantic_prompt_set {
            metrics.insert("semantic_axis".into(), Value::from(axis));
        }
    }
    if let Some(emotion) = item.cull_emotion {
        metrics.insert("emotion".into(), Value::from(round4(emotion)));
        if let Some(axis) = rk.emotion_prompt_set {
            metrics.insert("emotion_axis".into(), Value::from(axis));
        }
    }
    // What the ranking actually used: max of the two above, and absent
    // when either was missing anywhere in the group (all or nothing, so
    // frames of one burst are always compared on the same terms).
    if let Some(moment) = item.moment {
        metrics.insert("moment".into(), Value::from(round4(moment)));
    }
    if item.eyes_closed_intended {
        metrics.insert("eyes_closed_intended".into(), Value::from(true));
    }
    // Absent rather than 0 when not measured, so "too small to judge"
    // is never read as "out of focus".
    if let Some(eye_focus) = item.cull_eye_focus {
        metrics.insert("eye_focus".into(), Value::from(round4(eye_focus)));
    }
    if let Some(face_focus) = item.cull_face_focus {
        metrics.insert("face_focus".into(), Value::from(round4(face_focus)));
    }
    if state_active {
        for (key, value) in [
            ("eye_closed", item.cull_eye_closed),
            ("smile", item.cull_smile),
            ("eye_squint", item.cull_eye_squint),
            ("gaze_off_lens", item.cull_gaze_off_lens),
            ("mouth_open", item.cull_mouth_open),
            ("face_luminance", item.cull_face_luminance),
            ("face_across_stops", item.cull_face_across_stops),
            ("face_blown", item.cull_face_blown),
        ] {
            if let Some(v) = value {
                metrics.insert(key.into(), Value::from(round4(v)));
            }
        }
    }
    for (key, value) in [
        ("noise_fine", item.cull_noise_fine),
        ("subject_focus", item.cull_subject_focus),
        ("background_focus", item.cull_background_focus),
        ("background_streak", item.cull_background_streak),
    ] {
        if let Some(v) = value {
            metrics.insert(key.into(), Value::from(round4(v)));
        }
    }
    metrics.insert("clear_defect".into(), Value::from(item.hard_defect));
    metrics
}

/// Ranks one group: every frame scored, then judged against the group, sorted,
/// the reject candidates and the pick decided, and each frame explained.
fn rank_group_records(
    records: &[&GroupingInput],
    group_type: &str,
    intentional_set: Option<IntentionalSet>,
    cfg: &CullingConfig,
) -> Vec<RankedPhoto> {
    let inputs = GroupInputs::of(records, cfg);
    let mut scored: Vec<Scored> = records
        .iter()
        .map(|record| score_record(record, &inputs, cfg))
        .collect();
    let baseline = GroupBaseline::settle(&mut scored, inputs.least_clipped, cfg);
    for item in scored.iter_mut() {
        baseline.score(item);
        baseline.judge(item);
    }
    sort_ranked(
        &mut scored,
        cfg.ranking.usable_gate && baseline.moment_active,
    );

    if scored.is_empty() {
        return Vec::new();
    }
    let rejects = baseline.reject_candidates(&scored, intentional_set);
    let podium = Podium::of(&scored, &rejects, group_type, intentional_set);

    scored
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let reason_codes = baseline.reason_codes(item, i, rejects[i], &podium);
            RankedPhoto {
                photo_id: item.record.photo_id.clone(),
                rank: i + 1,
                cull_score: round4(item.cull_score),
                winner: podium.winner_index == Some(i),
                reject_candidate: rejects[i],
                explanation: baseline.explanation(item, &reason_codes),
                reason_codes,
                metrics: ranking_metrics(item, baseline.state_active, &cfg.ranking),
            }
        })
        .collect()
}

/// `phash_threshold`/`clip_threshold` of `None` mean "auto" (Python's
/// string sentinel). `time_delta` seconds; `culling_preset` name.
pub fn group_and_sort_images(
    records: Vec<GroupingInput>,
    phash_threshold: Option<f64>,
    clip_threshold: Option<f64>,
    time_delta: Option<i64>,
    culling_preset: &str,
) -> Vec<Group> {
    let cfg = get_culling_config(culling_preset);
    group_and_sort_images_with_config(records, phash_threshold, clip_threshold, time_delta, &cfg)
}

/// [`group_and_sort_images`] with the config supplied directly rather than
/// looked up by preset name.
///
/// Exists for two callers that need a config no preset name maps to: the
/// Python-parity golden test (see [`CullingConfig::python_parity`]) and the
/// evaluation harness, which sweeps individual knobs to measure what each one
/// is worth.
pub fn group_and_sort_images_with_config(
    records: Vec<GroupingInput>,
    phash_threshold: Option<f64>,
    clip_threshold: Option<f64>,
    time_delta: Option<i64>,
    cfg: &CullingConfig,
) -> Vec<Group> {
    let cfg = *cfg;
    partition_records(records, phash_threshold, clip_threshold, time_delta, &cfg)
        .rank(|_| (cfg, None))
}

/// The groups of a set of photos before any of them is ranked: the first half
/// of [`group_and_sort_images_with_config`], for a caller that decides how to
/// rank each group by what is in it. `culling_preset: "auto"` picks a preset
/// per group from its photos' genre, and has to score that preset's prompts on
/// them before they are ranked.
pub struct Partition {
    records: Vec<GroupingInput>,
    group_of: Vec<usize>,
    members: Vec<Vec<usize>>,
    edge_kinds: HashMap<(usize, usize), &'static str>,
    th: Thresholds,
    cfg: CullingConfig,
}

impl Partition {
    /// Every photo, in the grouper's order.
    pub fn records(&self) -> &[GroupingInput] {
        &self.records
    }

    /// The same, to add what ranking reads — prompt scores — before
    /// [`Self::rank`].
    pub fn records_mut(&mut self) -> &mut [GroupingInput] {
        &mut self.records
    }

    /// The group of each photo in [`Self::records`], `0..group_count()`.
    pub fn group_of(&self) -> &[usize] {
        &self.group_of
    }

    pub fn group_count(&self) -> usize {
        self.members.len()
    }

    /// The photos of one group.
    pub fn members(&self, group: usize) -> impl Iterator<Item = &GroupingInput> {
        self.members[group].iter().map(|&i| &self.records[i])
    }

    /// Ranks each group with the config `choose` gives for it, and records the
    /// preset name it gives as [`Group::preset`]. What makes a group, and
    /// which groups are brackets, focus stacks or panoramas, stays with the
    /// config the partition was made with.
    pub fn rank(
        self,
        choose: impl Fn(usize) -> (CullingConfig, Option<&'static str>),
    ) -> Vec<Group> {
        let Partition {
            records,
            members,
            edge_kinds,
            th,
            cfg,
            ..
        } = self;
        let mut groups: Vec<Group> = Vec::with_capacity(members.len());
        for (g, idxs) in members.into_iter().enumerate() {
            // idxs are already in ascending original-index order, which is
            // global-sort order, so component_records is pre-sorted.
            let component: Vec<&GroupingInput> = idxs.iter().map(|&i| &records[i]).collect();
            let group_photo_ids: Vec<String> =
                component.iter().map(|r| r.photo_id.clone()).collect();

            let capture_times: Vec<f64> = component.iter().filter_map(|r| r.capture_time).collect();
            let time_span_seconds = if capture_times.len() >= 2 {
                capture_times.iter().cloned().fold(f64::MIN, f64::max)
                    - capture_times.iter().cloned().fold(f64::MAX, f64::min)
            } else {
                0.0
            };

            let mut pairwise_distances = Vec::new();
            let mut pairwise_phash_distances = Vec::new();
            let mut group_edge_types: HashSet<&'static str> = HashSet::new();
            for a in 0..idxs.len() {
                for b in (a + 1)..idxs.len() {
                    let (gi, gj) = (idxs[a].min(idxs[b]), idxs[a].max(idxs[b]));
                    let (left, right) = (&records[gi], &records[gj]);
                    if let Some(d) = cosine_distance(
                        effective_embedding(&left.embedding),
                        effective_embedding(&right.embedding),
                    ) {
                        pairwise_distances.push(round4(d));
                    }
                    if let Some(d) = phash_hamming(left.phash, right.phash) {
                        pairwise_phash_distances.push(d);
                    }
                    if let Some(&kind) = edge_kinds.get(&(gi, gj)) {
                        group_edge_types.insert(kind);
                    }
                }
            }

            // `component` is in global-sort order, which for timed records is
            // ascending capture time — the adjacency order the panorama rule needs.
            let set_frames: Vec<SetFrame> = component
                .iter()
                .map(|r| SetFrame {
                    capture_time: r.capture_time,
                    exposure_bias: r.metadata.get("exposure_bias").and_then(Value::as_f64),
                    phash: r.phash,
                    embedding: effective_embedding(&r.embedding),
                    faces: r
                        .metadata
                        .get("cull_face_count")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize,
                    peak_sharpness: r
                        .metadata
                        .get("cull_sharpness_peak")
                        .and_then(Value::as_f64),
                    sharp_region: match (
                        r.metadata
                            .get("cull_sharp_region_x")
                            .and_then(Value::as_f64),
                        r.metadata
                            .get("cull_sharp_region_y")
                            .and_then(Value::as_f64),
                    ) {
                        (Some(x), Some(y)) => Some((x, y)),
                        _ => None,
                    },
                })
                .collect();
            let intentional_set = detect_intentional_set(&set_frames, &cfg.sets);

            let group_type: &'static str = if let Some(kind) = intentional_set {
                kind.as_str()
            } else if group_photo_ids.len() == 1 {
                "single"
            } else if group_edge_types.contains("near_duplicate")
                && !group_edge_types.contains("burst")
            {
                "near_duplicate"
            } else if time_span_seconds <= th.time_window_seconds {
                "burst"
            } else {
                "near_duplicate"
            };

            let (rank_cfg, preset) = choose(g);
            let ranked = rank_group_records(&component, group_type, intentional_set, &rank_cfg);
            let group_id = format!("group_{:04}", g + 1);
            // `None` when every frame is a reject candidate: a blurred single, or a
            // burst where nothing came out. The best-ranked frame is still first
            // in `photos`, but nothing is nominated as the pick.
            let winner_photo_id = if ranked.is_empty() {
                Some(group_photo_ids[0].clone())
            } else {
                ranked.iter().find(|r| r.winner).map(|r| r.photo_id.clone())
            };
            let alternate_photo_ids: Vec<String> = ranked
                .iter()
                .filter(|r| !r.winner && !r.reject_candidate)
                .map(|r| r.photo_id.clone())
                .collect();
            let reject_candidate_photo_ids: Vec<String> = ranked
                .iter()
                .filter(|r| r.reject_candidate)
                .map(|r| r.photo_id.clone())
                .collect();

            let mut edge_types: Vec<&'static str> = group_edge_types.into_iter().collect();
            edge_types.sort_unstable();

            groups.push(Group {
                group_id,
                group_type,
                group_size: group_photo_ids.len(),
                primary_photo_id: group_photo_ids[0].clone(),
                photo_ids: group_photo_ids,
                winner_photo_id,
                alternate_photo_ids,
                reject_candidate_photo_ids,
                intentional_set,
                photos: ranked,
                min_capture_time: capture_times
                    .iter()
                    .cloned()
                    .fold(None, |acc: Option<f64>, v| {
                        Some(acc.map_or(v, |a| a.min(v)))
                    }),
                max_capture_time: capture_times
                    .iter()
                    .cloned()
                    .fold(None, |acc: Option<f64>, v| {
                        Some(acc.map_or(v, |a| a.max(v)))
                    }),
                time_span_seconds: (time_span_seconds * 1000.0).round_ties_even() / 1000.0,
                pairwise_distances,
                pairwise_phash_distances,
                edge_types,
                thresholds: (
                    th.phash_hamming_threshold,
                    round4(th.duplicate_distance_threshold),
                    round4(th.burst_distance_threshold),
                    th.duplicate_time_window_seconds,
                    th.time_window_seconds,
                ),
                preset,
            });
        }

        groups.sort_by(|a, b| {
            a.min_capture_time
                .is_none()
                .cmp(&b.min_capture_time.is_none())
                .then(
                    a.min_capture_time
                        .unwrap_or(f64::INFINITY)
                        .partial_cmp(&b.min_capture_time.unwrap_or(f64::INFINITY))
                        .unwrap(),
                )
                .then(a.primary_photo_id.cmp(&b.primary_photo_id))
        });

        groups
    }
}

/// Groups photos without ranking them; see [`Partition`].
pub fn partition_records(
    mut records: Vec<GroupingInput>,
    phash_threshold: Option<f64>,
    clip_threshold: Option<f64>,
    time_delta: Option<i64>,
    cfg: &CullingConfig,
) -> Partition {
    let cfg = *cfg;
    let th = derive_grouping_thresholds(phash_threshold, clip_threshold, time_delta, &cfg);

    records.sort_by(|a, b| {
        let (ka, kb) = (record_sort_key(a), record_sort_key(b));
        ka.0.cmp(&kb.0)
            .then(ka.1.partial_cmp(&kb.1).unwrap())
            .then(ka.2.cmp(&kb.2))
            .then(ka.3.cmp(&kb.3))
    });
    let n = records.len();

    let mut uf = UnionFind::new(n);
    // sorted-pair (i,j) with i<j -> "near_duplicate" | "burst"
    let mut edge_kinds: HashMap<(usize, usize), &'static str> = HashMap::new();

    // Hoist the L2 norms out of the pair loop. `cosine_distance` recomputed
    // both of them on every call, which is two thirds of the work in an
    // O(n^2) sweep over 1152-dimensional vectors. The arithmetic is unchanged,
    // so distances stay bit-identical.
    let normed: Vec<Option<(&[f32], f64)>> = records
        .iter()
        .map(|r| {
            let v = effective_embedding(&r.embedding)?;
            let norm: f64 = v.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
            if norm == 0.0 {
                None
            } else {
                Some((v, norm))
            }
        })
        .collect();

    // `record_sort_key` puts records that *have* a capture time first (the key
    // leads with `capture_time.is_none()`), ascending. So the timed records are
    // a sorted prefix and the undated ones are a suffix.
    let timed = records
        .iter()
        .take_while(|r| r.capture_time.is_some())
        .count();

    // Neither edge type can survive a time gap wider than this:
    //   - near-duplicate requires `gap <= duplicate_time_window_seconds`
    //   - burst requires `gap <= time_window_seconds`
    // so once a pair exceeds the wider of the two, every later `j` (sorted
    // ascending) is further still and can be skipped. Taking the max rather
    // than assuming `duplicate >= burst` keeps this correct even if a config
    // sets `duplicate_time_window_multiplier` below 1.
    let max_edge_gap = th.duplicate_time_window_seconds.max(th.time_window_seconds);

    let consider = |i: usize,
                    j: usize,
                    uf: &mut UnionFind,
                    edge_kinds: &mut HashMap<(usize, usize), &'static str>| {
        let (left, right) = (&records[i], &records[j]);
        let time_gap = match (left.capture_time, right.capture_time) {
            (Some(lt), Some(rt)) => Some((rt - lt).abs()),
            _ => None,
        };

        let phash_distance = phash_hamming(left.phash, right.phash);
        let time_ok_for_duplicate = time_gap.is_none_or(|g| g <= th.duplicate_time_window_seconds);
        let phash_says_duplicate =
            phash_distance.is_some_and(|d| d as f64 <= th.phash_hamming_threshold as f64);

        // Bracket edge: neither similarity signal can see that these frames go
        // together, because changing the exposure is what breaks both of them.
        // See `GroupingConfig::bracket_edges`. Being in one group does not make
        // them a bracket — `sets::detect_intentional_set` decides that.
        if cfg.grouping.bracket_edges {
            let exposure_step = match (
                left.metadata.get("exposure_bias").and_then(Value::as_f64),
                right.metadata.get("exposure_bias").and_then(Value::as_f64),
            ) {
                (Some(a), Some(b)) => (a - b).abs(),
                _ => 0.0,
            };
            if exposure_step > cfg.sets.uniform_ev_tolerance
                && time_gap.is_some_and(|g| g <= th.time_window_seconds)
            {
                uf.union(i, j);
                edge_kinds.entry((i, j)).or_insert("bracket_candidate");
                return;
            }
        }

        // A matching pHash already settles it: the pair is a near-duplicate and
        // the edge is labelled `near_duplicate` whatever the cosine says, so
        // skip the embedding comparison entirely. This is the common case
        // inside a burst, where consecutive frames hash identically.
        let (is_near_duplicate, is_burst) = if phash_says_duplicate && time_ok_for_duplicate {
            (true, false)
        } else {
            let distance = cosine_distance_pre(normed[i], normed[j]);
            let is_near_duplicate = (phash_says_duplicate
                || distance.is_some_and(|d| d <= th.duplicate_distance_threshold))
                && time_ok_for_duplicate;
            let is_burst = distance.is_some_and(|d| d <= th.burst_distance_threshold)
                && time_gap.is_some_and(|g| g <= th.time_window_seconds);
            (is_near_duplicate, is_burst)
        };

        if !is_near_duplicate && !is_burst {
            return;
        }
        uf.union(i, j);
        edge_kinds.insert(
            (i, j),
            if is_near_duplicate {
                "near_duplicate"
            } else {
                "burst"
            },
        );
    };

    // Timed records against the sliding window of timed records that follow.
    let times: Vec<f64> = records
        .iter()
        .take(timed)
        .map(|r| r.capture_time.unwrap_or(f64::INFINITY))
        .collect();
    for (i, &ti) in times.iter().enumerate() {
        for (offset, &tj) in times[(i + 1)..].iter().enumerate() {
            if (tj - ti).abs() > max_edge_gap {
                break;
            }
            consider(i, i + 1 + offset, &mut uf, &mut edge_kinds);
        }
    }
    // Undated records still need the full sweep: with no capture time the gap
    // is unknown, and `is_near_duplicate` treats that as "not disqualifying".
    for i in 0..n {
        for j in (i + 1).max(timed)..n {
            consider(i, j, &mut uf, &mut edge_kinds);
        }
    }

    // Assign group numbers in global-sort discovery order (this is what
    // Python's group_XXXX numbering is actually keyed on, independent of
    // the final min-capture-time sort applied below).
    let mut root_to_group: HashMap<usize, usize> = HashMap::new();
    let mut group_counter = 0usize;
    let mut group_of = vec![0usize; n];
    for (i, slot) in group_of.iter_mut().enumerate() {
        let root = uf.find(i);
        let gid = *root_to_group.entry(root).or_insert_with(|| {
            let g = group_counter;
            group_counter += 1;
            g
        });
        *slot = gid;
    }

    let mut members: Vec<Vec<usize>> = vec![Vec::new(); group_counter];
    for (i, &g) in group_of.iter().enumerate() {
        members[g].push(i);
    }

    Partition {
        records,
        group_of,
        members,
        edge_kinds,
        th,
        cfg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: &str, capture_time: Option<f64>, phash: Option<u64>) -> GroupingInput {
        GroupingInput {
            photo_id: id.to_string(),
            filename: format!("{id}.jpg"),
            capture_time,
            embedding: None,
            phash,
            metadata: Map::new(),
        }
    }

    /// Group id per photo, for comparing partitions regardless of ordering.
    fn partition(groups: &[Group]) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for g in groups {
            for id in &g.photo_ids {
                out.insert(id.clone(), g.group_id.clone());
            }
        }
        out
    }

    fn run(records: Vec<GroupingInput>) -> Vec<Group> {
        group_and_sort_images(records, None, None, Some(1), "default")
    }

    /// The sliding window skips pairs beyond the duplicate window. That is only
    /// sound because no edge can form there — this pins the behaviour.
    #[test]
    fn identical_hashes_far_apart_in_time_do_not_group() {
        let hash = Some(0xffff_ffff_ffff_ffff);
        // Default duplicate window is max(1*4, 10) = 10s; 60s apart is well out.
        let groups = run(vec![
            rec("a", Some(1000.0), hash),
            rec("b", Some(1060.0), hash),
            rec("c", Some(1120.0), hash),
        ]);
        assert_eq!(groups.len(), 3, "each frame should stand alone");
        assert!(groups.iter().all(|g| g.group_type == "single"));
    }

    #[test]
    fn identical_hashes_inside_the_window_group() {
        let hash = Some(0xffff_ffff_ffff_ffff);
        let groups = run(vec![
            rec("a", Some(1000.0), hash),
            rec("b", Some(1002.0), hash),
            rec("c", Some(1004.0), hash),
        ]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].group_size, 3);
    }

    /// A chain of frames each within the window of the next spans further than
    /// the window overall. Union-find must still connect them transitively —
    /// the window prunes *pair* checks, not connectivity.
    #[test]
    fn window_pruning_preserves_transitive_chains() {
        let hash = Some(0xffff_ffff_ffff_ffff);
        let records: Vec<GroupingInput> = (0..12)
            .map(|i| rec(&format!("p{i}"), Some(1000.0 + i as f64 * 3.0), hash))
            .collect();
        // Span is 33s, far wider than the 10s window, but consecutive gaps are 3s.
        let groups = run(records);
        assert_eq!(groups.len(), 1, "chain must stay connected");
        assert_eq!(groups[0].group_size, 12);
    }

    /// Records with no capture time cannot be pruned by the window, because
    /// `is_near_duplicate` treats an unknown gap as "not disqualifying".
    #[test]
    fn undated_records_still_match_across_the_whole_set() {
        let hash = Some(0xffff_ffff_ffff_ffff);
        let groups = run(vec![
            rec("timed", Some(1000.0), hash),
            rec("undated_a", None, hash),
            rec("undated_b", None, hash),
        ]);
        assert_eq!(groups.len(), 1, "undated frames join on pHash alone");
        assert_eq!(groups[0].group_size, 3);
    }

    /// Undated records sort last, so they are exactly the suffix the second
    /// loop sweeps. A dated frame far from another dated frame must still not
    /// join, even when undated frames are present in the same request.
    #[test]
    fn undated_suffix_does_not_leak_edges_between_distant_dated_frames() {
        let groups = run(vec![
            rec("a", Some(1000.0), Some(0x0000_0000_0000_0000)),
            rec("b", Some(9000.0), Some(0xffff_ffff_ffff_ffff)),
            rec("c", None, Some(0x0f0f_0f0f_0f0f_0f0f)),
        ]);
        let p = partition(&groups);
        assert_ne!(p["a"], p["b"], "distinct hashes, 8000s apart");
        assert_eq!(groups.len(), 3);
    }

    /// Differing pHashes beyond the threshold must not group even when the
    /// frames are adjacent in time, otherwise the pHash short-circuit would be
    /// masking a real comparison.
    #[test]
    fn distinct_hashes_close_in_time_do_not_group_without_embeddings() {
        let groups = run(vec![
            rec("a", Some(1000.0), Some(0x0000_0000_0000_0000)),
            rec("b", Some(1001.0), Some(0xffff_ffff_ffff_ffff)),
        ]);
        assert_eq!(groups.len(), 2);
    }

    /// Embeddings and pHashes must agree with the pre-normed distance path.
    #[test]
    fn embedding_only_records_group_by_cosine() {
        let mut a = rec("a", Some(1000.0), None);
        let mut b = rec("b", Some(1001.0), None);
        let mut far = rec("far", Some(1002.0), None);
        a.embedding = Some(vec![1.0, 0.0, 0.0]);
        b.embedding = Some(vec![1.0, 0.001, 0.0]); // cosine distance ~5e-7
        far.embedding = Some(vec![0.0, 1.0, 0.0]); // orthogonal
        let groups = run(vec![a, b, far]);
        let p = partition(&groups);
        assert_eq!(p["a"], p["b"], "near-identical vectors group");
        assert_ne!(p["a"], p["far"], "orthogonal vector stays separate");
    }

    /// Attaches culling metrics to a record.
    fn with_metrics(mut r: GroupingInput, pairs: &[(&str, f64)]) -> GroupingInput {
        for (k, v) in pairs {
            r.metadata.insert((*k).into(), Value::from(*v));
        }
        r
    }

    fn winner_of(groups: &[Group]) -> String {
        assert_eq!(groups.len(), 1, "expected one group");
        groups[0].winner_photo_id.clone().expect("group has a pick")
    }

    /// A frame with the subject pass's readings: frame-wide sharpness, focus on
    /// the subject and on the background.
    fn subject_frame(
        id: &str,
        t: f64,
        sharpness: f64,
        subject: f64,
        background: f64,
    ) -> GroupingInput {
        let mut r = with_metrics(
            rec(id, Some(t), Some(0xffff_ffff_ffff_ffff)),
            &[
                ("cull_sharpness", sharpness),
                ("cull_sharpness_peak", sharpness),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.1),
                ("cull_subject_focus", subject),
                ("cull_background_focus", background),
                ("cull_background_streak", 0.02),
            ],
        );
        r.metadata
            .insert(SUBJECT_VERSION_KEY.into(), Value::from(SUBJECT_VERSION));
        r
    }

    /// A face found in two frames and missed in the third, whose subject is as
    /// sharp: the third ranks last, but is no reject for the face alone.
    #[test]
    fn a_face_missed_on_a_sharp_subject_ranks_lower_but_is_kept() {
        let with_face = |id: &str, t: f64| {
            let mut r = subject_frame(id, t, 0.4, 0.66, 0.6);
            for (k, v) in [
                ("cull_face_score", 0.6),
                ("cull_face_sharpness", 0.5),
                ("cull_eye_openness", 0.9),
                ("cull_blink_penalty", 0.1),
            ] {
                r.metadata.insert(k.into(), Value::from(v));
            }
            r.metadata.insert("cull_face_count".into(), Value::from(1));
            r
        };
        let groups = run(vec![
            with_face("a", 1000.0),
            with_face("b", 1000.4),
            subject_frame("missed", 1000.8, 0.4, 0.66, 0.6),
        ]);
        let missed = groups[0]
            .photos
            .iter()
            .find(|p| p.photo_id == "missed")
            .unwrap();
        assert_eq!(missed.rank, 3);
        assert!(
            missed
                .reason_codes
                .iter()
                .any(|c| c == "no_face_detected_in_group"),
            "{:?}",
            missed.reason_codes
        );
        assert!(!missed.reject_candidate, "{:?}", missed.reason_codes);
    }

    /// A shallow depth of field: the frame reads soft, the subject sharp. The
    /// subject settles it — not blurred, not a reject — where the frame-wide
    /// reading alone made it a blur defect against its busier sibling.
    #[test]
    fn a_sharp_subject_on_a_soft_background_is_not_blurred() {
        let burst = vec![
            subject_frame("deep", 1000.0, 0.35, 0.62, 0.6),
            subject_frame("shallow", 1000.4, 0.08, 0.63, 0.25),
        ];
        let groups = run(burst.clone());
        let shallow = groups[0]
            .photos
            .iter()
            .find(|p| p.photo_id == "shallow")
            .unwrap();
        assert!(!shallow.reject_candidate, "{:?}", shallow.reason_codes);
        assert!(
            !shallow.reason_codes.iter().any(|c| c == "blurred"),
            "{:?}",
            shallow.reason_codes
        );

        // Without the subject pass the same pair is a blur defect.
        let bare: Vec<GroupingInput> = burst
            .into_iter()
            .map(|mut r| {
                r.metadata.remove(SUBJECT_VERSION_KEY);
                r
            })
            .collect();
        let groups = run(bare);
        let shallow = groups[0]
            .photos
            .iter()
            .find(|p| p.photo_id == "shallow")
            .unwrap();
        assert!(shallow.reject_candidate, "documenting the fault it fixes");
    }

    /// Focus behind the subject: the frame reads as sharp as its sibling, but
    /// its subject is soft and its background sharp. Named and rejected.
    #[test]
    fn focus_behind_the_subject_is_named_and_rejected() {
        let groups = run(vec![
            subject_frame("on_subject", 1000.0, 0.30, 0.62, 0.40),
            subject_frame("behind", 1000.4, 0.31, 0.30, 0.65),
        ]);
        assert_eq!(winner_of(&groups), "on_subject");
        let behind = groups[0]
            .photos
            .iter()
            .find(|p| p.photo_id == "behind")
            .unwrap();
        assert!(behind.reject_candidate, "{:?}", behind.reason_codes);
        assert!(
            behind
                .reason_codes
                .iter()
                .any(|c| c == "focus_on_background"),
            "{:?}",
            behind.reason_codes
        );
    }

    /// The same picture at a higher ISO: grain lifts its eye focus above the
    /// clean frame's. It loses, is named, and the clean frame is not called
    /// out of focus beside it.
    #[test]
    fn a_noisy_twin_loses_and_does_not_set_the_bar() {
        let frame = |id: &str, t: f64, eye: f64, grain: f64| {
            let mut r = with_metrics(
                rec(id, Some(t), Some(0xffff_ffff_ffff_ffff)),
                &[
                    ("cull_sharpness", 0.30),
                    ("cull_sharpness_peak", 0.5),
                    ("cull_exposure", 0.7),
                    ("cull_noise", 0.1),
                    ("cull_face_score", 0.6),
                    ("cull_face_sharpness", 0.5),
                    ("cull_eye_openness", 0.9),
                    ("cull_blink_penalty", 0.1),
                    ("cull_eye_focus", eye),
                    ("cull_noise_fine", grain),
                ],
            );
            r.metadata.insert("cull_face_count".into(), Value::from(1));
            r.metadata
                .insert(FOCUS_VERSION_KEY.into(), Value::from(FOCUS_VERSION));
            r
        };
        let groups = run(vec![
            frame("clean", 1000.0, 0.50, 0.004),
            frame("grainy", 1000.4, 0.62, 0.020),
        ]);
        assert_eq!(winner_of(&groups), "clean");
        let clean = groups[0]
            .photos
            .iter()
            .find(|p| p.photo_id == "clean")
            .unwrap();
        assert!(
            !clean.reason_codes.iter().any(|c| c == "eyes_out_of_focus"),
            "{:?}",
            clean.reason_codes
        );
        let grainy = groups[0]
            .photos
            .iter()
            .find(|p| p.photo_id == "grainy")
            .unwrap();
        assert!(
            grainy
                .reason_codes
                .iter()
                .any(|c| c == "noisier_than_sibling"),
            "{:?}",
            grainy.reason_codes
        );
        // Below its twin, but not deleted for the grain alone.
        assert!(!grainy.reject_candidate, "{:?}", grainy.reason_codes);
    }

    /// The shallow-depth-of-field case. `shallow` has a razor-sharp subject on
    /// smooth bokeh: low frame-wide variance, high peak. `busy` is soft
    /// everywhere over detailed foliage: higher frame-wide variance, no peak.
    /// Frame-wide sharpness alone crowns `busy`, which is the bug.
    #[test]
    fn a_sharp_subject_on_bokeh_beats_a_uniformly_soft_but_busy_frame() {
        let hash = Some(0xffff_ffff_ffff_ffff);
        let shallow = with_metrics(
            rec("shallow", Some(1000.0), hash),
            &[
                ("cull_sharpness", 0.25),
                ("cull_sharpness_peak", 0.97),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.1),
            ],
        );
        let busy = with_metrics(
            rec("busy", Some(1000.5), hash),
            &[
                ("cull_sharpness", 0.45),
                ("cull_sharpness_peak", 0.47),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.1),
            ],
        );
        assert_eq!(
            winner_of(&run(vec![shallow.clone(), busy.clone()])),
            "shallow"
        );

        // ...and with the peak blend disabled it is the other way round, which
        // is exactly the behaviour this change exists to fix.
        let mut cfg = get_culling_config("default");
        cfg.ranking.sharpness_peak_weight = 0.0;
        let groups =
            group_and_sort_images_with_config(vec![shallow, busy], None, None, Some(1), &cfg);
        assert_eq!(winner_of(&groups), "busy");
    }

    /// The real-shoot failure: on small faces the eye proxy reads "closed" on
    /// every frame (0.07–0.26 across a whole baptism), and occlusion and the
    /// face score sit past their thresholds just as uniformly. Under the
    /// absolute rules every non-pick of such a burst is a clear defect and a
    /// reject candidate; under the relative rules a frame is only a blink,
    /// occluded or weak-faced when it reads clearly worse than its siblings.
    #[test]
    fn uniformly_poor_face_proxies_do_not_reject_a_whole_burst() {
        let hash = Some(0xffff_ffff_ffff_ffff);
        let frame = |id: &str, t: f64, eye: f64, occlusion: f64| {
            let mut r = with_metrics(
                rec(id, Some(t), hash),
                &[
                    ("cull_sharpness", 0.5),
                    ("cull_sharpness_peak", 0.5),
                    ("cull_exposure", 0.7),
                    ("cull_noise", 0.1),
                    ("cull_face_score", 0.25),
                    ("cull_face_sharpness", 0.4),
                    ("cull_eye_openness", eye),
                    ("cull_blink_penalty", 1.0 - eye),
                    ("cull_occlusion", occlusion),
                ],
            );
            // Read as an integer by ranking, so it must be stored as one.
            r.metadata.insert("cull_face_count".into(), Value::from(3));
            r
        };
        // Every frame reads as a blink (penalty 0.85 > 0.75), obstructed
        // and weak-faced (0.25 < 0.30) under the absolute rules.
        let burst = vec![
            frame("a", 1000.0, 0.15, 0.70),
            frame("b", 1000.5, 0.14, 0.70),
            frame("c", 1001.0, 0.15, 0.70),
        ];
        let groups = run(burst.clone());
        assert_eq!(groups.len(), 1);
        assert!(
            groups[0].reject_candidate_photo_ids.is_empty(),
            "nothing is clearly worse than its siblings: {:?}",
            groups[0].reject_candidate_photo_ids
        );
        assert!(groups[0]
            .photos
            .iter()
            .all(|p| p.metrics["clear_defect"] == false));

        // ...but a frame whose eyes are visibly less open than the best, or
        // whose face is visibly more obstructed, still is.
        let mut worse = burst.clone();
        // 0.15 below the most open eyes: past `relative_defect_margin` (0.14).
        worse.push(frame("blink", 1001.5, 0.0, 0.80));
        // 0.25 above the clearest face: past occlusion's own, wider margin.
        worse.push(frame("covered", 1002.0, 0.15, 0.95));
        let groups = run(worse);
        let rejects = &groups[0].reject_candidate_photo_ids;
        assert!(rejects.contains(&"blink".to_string()), "{rejects:?}");
        assert!(rejects.contains(&"covered".to_string()), "{rejects:?}");
        assert!(!rejects.contains(&"a".to_string()), "{rejects:?}");

        // The absolute rules are what the Python port pinned.
        let mut cfg = get_culling_config("default");
        cfg.ranking.relative_defect_rules = false;
        let groups = group_and_sort_images_with_config(burst, None, None, Some(1), &cfg);
        assert_eq!(groups[0].reject_candidate_photo_ids.len(), 2);
    }

    /// Two frames of one scene, differing only in focus. The frame-wide noise
    /// residual reads the sharp frame's detail as grain (0.08 vs 0.01 measured
    /// on real frames), so on that signal alone the *soft* frame looks
    /// cleaner. With `cull_noise_flat` present, ranking must read it instead,
    /// and report the frame-wide number alongside so the disagreement shows.
    #[test]
    fn flat_region_noise_is_preferred_over_the_frame_wide_residual() {
        let hash = Some(0xffff_ffff_ffff_ffff);
        // Sharpness is held equal so that noise is the only thing deciding.
        let sharp_detail = with_metrics(
            rec("sharp_detail", Some(1000.0), hash),
            &[
                ("cull_sharpness", 0.6),
                ("cull_sharpness_peak", 0.6),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.95),
                ("cull_noise_flat", 0.05),
            ],
        );
        let soft_detail = with_metrics(
            rec("soft_detail", Some(1000.5), hash),
            &[
                ("cull_sharpness", 0.6),
                ("cull_sharpness_peak", 0.6),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.15),
                ("cull_noise_flat", 0.60),
            ],
        );
        let groups = run(vec![sharp_detail.clone(), soft_detail]);
        assert_eq!(winner_of(&groups), "sharp_detail");
        let winner = &groups[0].photos[0];
        assert_eq!(winner.metrics["noise"], 0.05);
        assert_eq!(winner.metrics["noise_frame_wide"], 0.95);

        // Rows indexed before the flat estimate existed rank on the frame-wide
        // value and do not pretend otherwise.
        let legacy = with_metrics(
            rec("legacy", Some(2000.0), hash),
            &[
                ("cull_sharpness", 0.6),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.3),
            ],
        );
        let groups = run(vec![legacy.clone()]);
        let only = &groups[0].photos[0];
        assert_eq!(only.metrics["noise"], 0.3);
        assert!(only.metrics.get("noise_frame_wide").is_none());

        // ...and a group indexed half before and half after must compare all
        // its frames on the same estimator: the flat value is read only when
        // every frame has it, otherwise the frame-wide one for all.
        let mut mixed_legacy = legacy;
        mixed_legacy.capture_time = Some(1000.2);
        let groups = run(vec![sharp_detail, mixed_legacy]);
        assert_eq!(groups.len(), 1, "same burst");
        for p in &groups[0].photos {
            assert!(
                p.metrics.get("noise_frame_wide").is_none(),
                "{}",
                p.photo_id
            );
        }
        let by_id = |id: &str| groups[0].photos.iter().find(|p| p.photo_id == id).unwrap();
        assert_eq!(by_id("sharp_detail").metrics["noise"], 0.95);
        assert_eq!(by_id("legacy").metrics["noise"], 0.3);
    }

    /// A three-stop bracket must come back with every frame kept. Before set
    /// detection the dark and bright frames tripped the exposure reject rules
    /// and the sequence was offered up for deletion.
    #[test]
    fn a_bracket_group_nominates_nothing_for_rejection() {
        let hash = Some(0xabcd_ef01_2345_6789);
        let frame = |id: &str, t: f64, ev: f64, exposure: f64, shadow: f64, highlight: f64| {
            with_metrics(
                rec(id, Some(t), hash),
                &[
                    ("exposure_bias", ev),
                    ("cull_sharpness", 0.8),
                    ("cull_sharpness_peak", 0.85),
                    ("cull_exposure", exposure),
                    ("cull_noise", 0.1),
                    ("cull_shadow_clip", shadow),
                    ("cull_highlight_clip", highlight),
                ],
            )
        };
        let groups = run(vec![
            frame("under", 1000.0, -2.0, 0.15, 0.30, 0.0),
            frame("normal", 1000.5, 0.0, 0.85, 0.0, 0.0),
            frame("over", 1001.0, 2.0, 0.18, 0.0, 0.28),
        ]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].group_type, "bracket");
        assert!(groups[0].keep_all());
        assert!(
            groups[0].reject_candidate_photo_ids.is_empty(),
            "a bracket must never nominate rejects, got {:?}",
            groups[0].reject_candidate_photo_ids
        );
        assert_eq!(
            groups[0].alternate_photo_ids.len(),
            2,
            "the non-representative frames stay alternates, not rejects"
        );
        for photo in &groups[0].photos {
            assert!(
                photo.reason_codes.iter().any(|c| c == "bracket_frame_kept"),
                "{}: {:?}",
                photo.photo_id,
                photo.reason_codes
            );
        }
    }

    /// The same three frames without exposure compensation are an ordinary
    /// burst, and the badly exposed ones must still be nominated. This is the
    /// guard against set detection swallowing real culls.
    #[test]
    fn the_same_frames_without_exposure_bias_still_get_culled() {
        let hash = Some(0xabcd_ef01_2345_6789);
        let frame = |id: &str, t: f64, exposure: f64, shadow: f64| {
            with_metrics(
                rec(id, Some(t), hash),
                &[
                    ("cull_sharpness", 0.8),
                    ("cull_sharpness_peak", 0.85),
                    ("cull_exposure", exposure),
                    ("cull_noise", 0.1),
                    ("cull_shadow_clip", shadow),
                ],
            )
        };
        let groups = run(vec![
            frame("under", 1000.0, 0.15, 0.30),
            frame("normal", 1000.5, 0.85, 0.0),
            frame("over", 1001.0, 0.18, 0.0),
        ]);
        assert_eq!(groups.len(), 1);
        assert_ne!(groups[0].group_type, "bracket");
        assert!(!groups[0].keep_all());
        assert!(
            !groups[0].reject_candidate_photo_ids.is_empty(),
            "badly exposed burst frames are still reject candidates"
        );
    }

    /// A deliberately low-key set: every frame sits far from the absolute
    /// mid-grey target, so the absolute score cannot separate them by much.
    /// Relative normalisation restores the ordering within the group.
    #[test]
    fn relative_normalisation_separates_a_uniformly_dark_group() {
        let hash = Some(0x1234_5678_9abc_def0);
        let frame = |id: &str, t: f64, exposure: f64| {
            with_metrics(
                rec(id, Some(t), hash),
                &[
                    ("cull_sharpness", 0.6),
                    ("cull_sharpness_peak", 0.6),
                    ("cull_exposure", exposure),
                    ("cull_noise", 0.2),
                ],
            )
        };
        let records = vec![
            frame("darkest", 1000.0, 0.10),
            frame("best", 1000.5, 0.28),
            frame("dark", 1001.0, 0.18),
        ];

        let mut relative = get_culling_config("default");
        relative.ranking.relative_normalization_weight = 0.8;
        let with_relative =
            group_and_sort_images_with_config(records.clone(), None, None, Some(1), &relative);
        assert_eq!(winner_of(&with_relative), "best");

        // The absolute-only run agrees on the winner here — ordering by a
        // monotone transform of one metric cannot disagree. What changes is the
        // *spread*: relative scoring pulls the group apart so the reject rules
        // and `reject_score_delta` can act on it at all.
        let mut absolute = get_culling_config("default");
        absolute.ranking.relative_normalization_weight = 0.0;
        let with_absolute =
            group_and_sort_images_with_config(records, None, None, Some(1), &absolute);
        let spread = |groups: &[Group]| {
            let scores: Vec<f64> = groups[0].photos.iter().map(|p| p.cull_score).collect();
            scores.iter().cloned().fold(f64::MIN, f64::max)
                - scores.iter().cloned().fold(f64::MAX, f64::min)
        };
        assert!(
            spread(&with_relative) > spread(&with_absolute) * 1.5,
            "relative {} should clearly exceed absolute {}",
            spread(&with_relative),
            spread(&with_absolute)
        );
    }

    /// A soft frame with strongly directional gradients is reported as shake,
    /// not as missed focus. Both still count as blurred for the score.
    #[test]
    fn directional_softness_is_labelled_motion_blur() {
        let hash = Some(0x0f0f_0f0f_0f0f_0f0f);
        let shaken = with_metrics(
            rec("shaken", Some(1000.0), hash),
            &[
                ("cull_sharpness", 0.05),
                ("cull_sharpness_peak", 0.06),
                ("cull_motion_anisotropy", 0.9),
                ("cull_exposure", 0.7),
            ],
        );
        let defocused = with_metrics(
            rec("defocused", Some(1000.5), hash),
            &[
                ("cull_sharpness", 0.05),
                ("cull_sharpness_peak", 0.06),
                ("cull_motion_anisotropy", 0.1),
                ("cull_exposure", 0.7),
            ],
        );
        let groups = run(vec![shaken, defocused]);
        let code_for = |id: &str| -> Vec<String> {
            groups[0]
                .photos
                .iter()
                .find(|p| p.photo_id == id)
                .unwrap()
                .reason_codes
                .clone()
        };
        assert!(code_for("shaken").contains(&"motion_blur".to_string()));
        assert!(code_for("defocused").contains(&"blurred".to_string()));
    }

    /// The model's score, when the API layer supplies one, must move the
    /// aesthetic term — otherwise the whole path is decorative.
    #[test]
    fn an_injected_model_score_overrides_the_heuristic() {
        let hash = Some(0x5555_5555_5555_5555);
        // Identical technically; the heuristic prefers `punchy`, the model
        // prefers `muted`. The model carries 0.9 of the aesthetic term by default.
        let punchy = with_metrics(
            rec("punchy", Some(1000.0), hash),
            &[
                ("cull_sharpness", 0.7),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.1),
                ("cull_aesthetic", 0.9),
                ("cull_aesthetic_model", 0.2),
            ],
        );
        let muted = with_metrics(
            rec("muted", Some(1000.5), hash),
            &[
                ("cull_sharpness", 0.7),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.1),
                ("cull_aesthetic", 0.2),
                ("cull_aesthetic_model", 0.9),
            ],
        );
        assert_eq!(winner_of(&run(vec![punchy, muted])), "muted");
    }

    /// The soccer case. Two frames from one burst that are technically
    /// indistinguishable except that the *softer* one is where the ball is.
    /// Sharpness alone crowns the empty frame; that is the complaint this
    /// signal exists to answer.
    #[test]
    fn the_moment_score_can_outrank_a_marginally_sharper_empty_frame() {
        let hash = Some(0x0f0f_0f0f_0f0f_0f0f);
        let action = with_metrics(
            rec("action", Some(1000.0), hash),
            &[
                ("cull_sharpness", 0.60),
                ("cull_sharpness_peak", 0.62),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.2),
                ("cull_semantic_iqa", 0.92),
            ],
        );
        let empty = with_metrics(
            rec("empty", Some(1000.2), hash),
            &[
                ("cull_sharpness", 0.66),
                ("cull_sharpness_peak", 0.68),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.2),
                ("cull_semantic_iqa", 0.12),
            ],
        );

        let sports = get_culling_config("sports");
        let groups = group_and_sort_images_with_config(
            vec![action.clone(), empty.clone()],
            None,
            None,
            Some(3),
            &sports,
        );
        assert_eq!(winner_of(&groups), "action");
        assert!(
            groups[0].photos[0]
                .reason_codes
                .iter()
                .any(|c| c == "peak_action"),
            "the pick must say why: {:?}",
            groups[0].photos[0].reason_codes
        );

        // `default` names no axis at all — it spans every genre, and there is
        // no semantic question that is right for all of them — so the same two
        // frames rank on sharpness alone.
        let groups = group_and_sort_images_with_config(
            vec![action, empty],
            None,
            None,
            Some(3),
            &get_culling_config("default"),
        );
        assert_eq!(winner_of(&groups), "empty");
    }

    /// Each genre preset must name an axis the API layer can actually resolve,
    /// and give it weight. A typo here would silently disable the signal for a
    /// whole genre, which is precisely the class of bug that left every preset
    /// knob dead before the config unification.
    #[test]
    fn every_preset_axis_is_a_known_name_with_a_weight() {
        // Mirrors `lrg_ml::clip_iqa::PromptSet::SEMANTIC`, which this crate
        // cannot reach. Note this is *not* every set `from_name` resolves:
        // `quality` always applies and is not selectable, and `organism` gates
        // the species task rather than grading anything, so a preset naming
        // either would be a bug and this test is what catches it.
        const KNOWN: [&str; 4] = ["action", "expression", "candid", "wildlife"];
        let mut with_axis = 0;
        for preset in crate::culling_config::available_presets() {
            let rk = get_culling_config(preset).ranking;
            match rk.semantic_prompt_set {
                Some(axis) => {
                    assert!(KNOWN.contains(&axis), "{preset}: unknown axis {axis:?}");
                    assert!(
                        rk.semantic_weight > 0.0,
                        "{preset}: names {axis:?} but weights it 0, so it does nothing"
                    );
                    with_axis += 1;
                }
                None => assert_eq!(
                    rk.semantic_weight, 0.0,
                    "{preset}: weights a semantic axis it does not name"
                ),
            }
        }
        assert!(with_axis >= 3, "expected several genre presets to use one");
    }

    /// Same guard for the emotion question: a typo would silently drop it, and
    /// a preset that asks it with no moment weight would pay for a prompt pass
    /// that changes nothing.
    #[test]
    fn every_preset_emotion_set_is_a_known_name_with_a_weight() {
        const KNOWN: [&str; 2] = ["sport_emotion", "event_emotion"];
        let mut with_emotion = Vec::new();
        for preset in crate::culling_config::available_presets() {
            let rk = get_culling_config(preset).ranking;
            if let Some(set) = rk.emotion_prompt_set {
                assert!(
                    KNOWN.contains(&set),
                    "{preset}: unknown emotion set {set:?}"
                );
                assert!(
                    rk.semantic_weight > 0.0,
                    "{preset}: asks {set:?} but weights the moment 0"
                );
                with_emotion.push(preset);
            }
        }
        assert!(with_emotion.contains(&"sports"), "{with_emotion:?}");
        assert!(with_emotion.contains(&"event"), "{with_emotion:?}");
    }

    /// The reason code names the axis, not the machinery. "Best expression in
    /// the group" is feedback a photographer can argue with; "semantic 0.83" is
    /// not.
    #[test]
    fn each_axis_explains_itself_in_its_own_words() {
        let hash = Some(0x0f0f_0f0f_0f0f_0f0f);
        let strong = with_metrics(
            rec("strong", Some(1000.0), hash),
            &[
                ("cull_sharpness", 0.6),
                ("cull_sharpness_peak", 0.6),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.2),
                ("cull_semantic_iqa", 0.95),
            ],
        );
        let weak = with_metrics(
            rec("weak", Some(1000.2), hash),
            &[
                ("cull_sharpness", 0.62),
                ("cull_sharpness_peak", 0.62),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.2),
                ("cull_semantic_iqa", 0.10),
            ],
        );
        for (preset, expected) in [
            ("sports", "peak_action"),
            ("portrait", "best_expression"),
            ("street", "strongest_moment"),
            ("event", "strongest_moment"),
        ] {
            let groups = group_and_sort_images_with_config(
                vec![strong.clone(), weak.clone()],
                None,
                None,
                Some(3),
                &get_culling_config(preset),
            );
            let winner = &groups[0].photos[0];
            assert_eq!(winner.photo_id, "strong", "{preset}");
            assert!(
                winner.reason_codes.iter().any(|c| c == expected),
                "{preset}: expected {expected:?}, got {:?}",
                winner.reason_codes
            );
            assert_eq!(
                winner.metrics.get("semantic_axis").and_then(Value::as_str),
                get_culling_config(preset).ranking.semantic_prompt_set,
                "{preset}: the emitted axis must match the preset's"
            );
        }
    }

    /// The usable gate, so a frame that is genuinely unusable cannot be
    /// promoted just because the ball is in it.
    #[test]
    fn a_high_moment_score_cannot_rescue_an_unusable_frame() {
        let hash = Some(0x0f0f_0f0f_0f0f_0f0f);
        let ruined = with_metrics(
            rec("ruined", Some(1000.0), hash),
            &[
                ("cull_sharpness", 0.01),
                ("cull_sharpness_peak", 0.01),
                ("cull_exposure", 0.05),
                ("cull_noise", 0.9),
                ("cull_semantic_iqa", 0.99),
            ],
        );
        let clean = with_metrics(
            rec("clean", Some(1000.2), hash),
            &[
                ("cull_sharpness", 0.75),
                ("cull_sharpness_peak", 0.85),
                ("cull_exposure", 0.72),
                ("cull_noise", 0.15),
                ("cull_semantic_iqa", 0.40),
            ],
        );
        let groups = group_and_sort_images_with_config(
            vec![ruined, clean],
            None,
            None,
            Some(3),
            &get_culling_config("sports"),
        );
        assert_eq!(winner_of(&groups), "clean");
    }

    /// Photos with no embedding carry no moment score, and must rank exactly as
    /// they did before the signal existed — that is every photo on the fast
    /// `tasks=cull` path.
    #[test]
    fn a_missing_moment_score_leaves_the_ranking_untouched() {
        let hash = Some(0x0f0f_0f0f_0f0f_0f0f);
        let make = |id: &str, t: f64, sharp: f64| {
            with_metrics(
                rec(id, Some(t), hash),
                &[
                    ("cull_sharpness", sharp),
                    ("cull_sharpness_peak", sharp),
                    ("cull_exposure", 0.7),
                    ("cull_noise", 0.2),
                ],
            )
        };
        let records = vec![make("a", 1000.0, 0.4), make("b", 1000.2, 0.8)];
        let sports = get_culling_config("sports");
        let with_moment =
            group_and_sort_images_with_config(records.clone(), None, None, Some(3), &sports);
        let mut without = sports;
        without.ranking.semantic_weight = 0.0;
        let no_moment = group_and_sort_images_with_config(records, None, None, Some(3), &without);
        assert_eq!(
            with_moment[0].photos[0].cull_score,
            no_moment[0].photos[0].cull_score
        );
        assert_eq!(winner_of(&with_moment), "b");
    }

    /// A sharp, well-exposed frame with a given moment score on both questions.
    fn moment_frame(id: &str, t: f64, sharp: f64, semantic: f64, emotion: f64) -> GroupingInput {
        with_metrics(
            rec(id, Some(t), Some(0x0f0f_0f0f_0f0f_0f0f)),
            &[
                ("cull_sharpness", sharp),
                ("cull_sharpness_peak", sharp),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.2),
                ("cull_semantic_iqa", semantic),
                ("cull_emotion_iqa", emotion),
            ],
        )
    }

    fn rank(records: Vec<GroupingInput>, preset: &str) -> Vec<Group> {
        group_and_sort_images_with_config(records, None, None, Some(3), &get_culling_config(preset))
    }

    fn photo<'a>(group: &'a Group, id: &str) -> &'a RankedPhoto {
        group.photos.iter().find(|p| p.photo_id == id).unwrap()
    }

    /// A frame of a portrait burst with one face. `eye`/`face` are the focus
    /// readings (`None` = too small to measure); `measured` is whether the
    /// photo went through the pass that measures them at all.
    fn focus_frame(
        id: &str,
        t: f64,
        sharp: f64,
        eye: Option<f64>,
        face: Option<f64>,
        measured: bool,
    ) -> GroupingInput {
        let mut r = with_metrics(
            rec(id, Some(t), Some(0x3c3c_3c3c_3c3c_3c3c)),
            &[
                ("cull_sharpness", sharp),
                ("cull_sharpness_peak", sharp),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.1),
                ("cull_face_score", 0.6),
                ("cull_face_sharpness", 0.5),
                ("cull_eye_openness", 0.8),
                ("cull_blink_penalty", 0.2),
                ("cull_occlusion", 0.1),
            ],
        );
        r.metadata.insert("cull_face_count".into(), Value::from(1));
        if measured {
            r.metadata.insert(FOCUS_VERSION_KEY.into(), Value::from(1));
        }
        if let Some(eye) = eye {
            r.metadata.insert("cull_eye_focus".into(), Value::from(eye));
        }
        if let Some(face) = face {
            r.metadata
                .insert("cull_face_focus".into(), Value::from(face));
        }
        r
    }

    fn cull(records: Vec<GroupingInput>, preset: &str) -> Vec<Group> {
        group_and_sort_images(records, None, None, Some(2), preset)
    }

    /// The portrait decision the frame metrics cannot make: two frames of one
    /// burst, the one focused on the nose slightly *sharper* overall. Eye
    /// focus has to put the eye-sharp frame first.
    #[test]
    fn the_frame_with_sharp_eyes_beats_the_one_focused_on_the_nose() {
        let burst = vec![
            focus_frame("nose", 1000.0, 0.62, Some(0.52), Some(0.56), true),
            focus_frame("eyes", 1000.4, 0.60, Some(0.69), Some(0.55), true),
        ];
        for preset in ["default", "portrait", "event"] {
            let groups = cull(burst.clone(), preset);
            assert_eq!(winner_of(&groups), "eyes", "{preset}");
            let eyes = photo(&groups[0], "eyes");
            assert!(
                eyes.reason_codes
                    .contains(&"eyes_sharpest_in_group".to_string()),
                "{preset}: {:?}",
                eyes.reason_codes
            );
            assert_eq!(eyes.metrics["eye_focus"], 0.69);
            assert!(
                eyes.explanation
                    .contains("eye focus 10/10 within the group"),
                "{}",
                eyes.explanation
            );
            // 0.17 behind the sharpest: about six points down.
            let nose = photo(&groups[0], "nose");
            assert!(
                nose.explanation.contains("eye focus 4/10 within the group"),
                "{}",
                nose.explanation
            );
        }
    }

    /// Focus that clearly missed the eyes — below the reject bar and well
    /// behind the sharpest sibling — is a clear defect, like blur.
    #[test]
    fn eyes_clearly_out_of_focus_are_a_defect_with_a_sharper_sibling() {
        let groups = cull(
            vec![
                focus_frame("sharp", 1000.0, 0.6, Some(0.69), Some(0.55), true),
                focus_frame("missed", 1000.5, 0.6, Some(0.40), Some(0.50), true),
            ],
            "portrait",
        );
        let missed = photo(&groups[0], "missed");
        assert!(missed.reject_candidate, "{:?}", missed.reason_codes);
        assert!(missed
            .reason_codes
            .contains(&"eyes_out_of_focus".to_string()));
        assert_eq!(missed.metrics["clear_defect"], true);
        assert_eq!(winner_of(&groups), "sharp");
    }

    /// Without a sibling there is nothing to say the shot could have been
    /// sharper, and the measure is not calibrated enough to reject alone.
    #[test]
    fn a_single_with_soft_eyes_is_not_rejected_for_it() {
        let groups = cull(
            vec![focus_frame(
                "only",
                1000.0,
                0.6,
                Some(0.40),
                Some(0.30),
                true,
            )],
            "portrait",
        );
        let only = photo(&groups[0], "only");
        assert!(!only.reject_candidate);
        assert!(!only.reason_codes.iter().any(|c| c.contains("out_of_focus")));
        // The reading is still reported, but no 0-10: there is nothing to
        // compare it with.
        assert_eq!(only.metrics["eye_focus"], 0.4);
        assert!(
            !only.explanation.contains("eye focus"),
            "{}",
            only.explanation
        );
    }

    /// Frames of one burst are never compared on a signal only some of them
    /// carry: with one frame from before the measurement existed, the group
    /// ranks exactly as it did without eye focus.
    #[test]
    fn a_group_with_an_unmeasured_frame_ignores_focus_entirely() {
        let with_old = vec![
            focus_frame("old", 1000.0, 0.62, None, None, false),
            focus_frame("new", 1000.4, 0.60, Some(0.69), Some(0.55), true),
        ];
        let without_focus = vec![
            focus_frame("old", 1000.0, 0.62, None, None, false),
            focus_frame("new", 1000.4, 0.60, None, None, false),
        ];
        let a = cull(with_old, "portrait");
        let b = cull(without_focus, "portrait");
        for id in ["old", "new"] {
            assert_eq!(
                photo(&a[0], id).cull_score,
                photo(&b[0], id).cull_score,
                "{id}"
            );
            assert!(!photo(&a[0], id).explanation.contains("eye focus"));
        }
    }

    /// Eyes too small to measure abstain; the face reading stands in for them.
    #[test]
    fn face_focus_stands_in_when_the_eyes_are_too_small() {
        let groups = cull(
            vec![
                focus_frame("sharp", 1000.0, 0.6, None, Some(0.55), true),
                focus_frame("soft", 1000.5, 0.6, None, Some(0.25), true),
            ],
            "default",
        );
        let soft = photo(&groups[0], "soft");
        assert!(soft.reason_codes.contains(&"face_out_of_focus".to_string()));
        assert!(soft.reject_candidate);
        assert!(!photo(&groups[0], "sharp")
            .reason_codes
            .iter()
            .any(|c| c.contains("out_of_focus")));
    }

    /// A portrait frame with one face and a face-state reading: `closed` is
    /// `eyeBlink`, `None` a face the model could not judge.
    fn state_frame(
        id: &str,
        t: f64,
        closed: Option<f64>,
        smile: Option<f64>,
        measured: bool,
    ) -> GroupingInput {
        let mut r = focus_frame(id, t, 0.6, None, Some(0.5), true);
        // The proxy reads "closed" everywhere, as it did on the real shoot.
        r.metadata
            .insert("cull_eye_openness".into(), Value::from(0.1));
        r.metadata
            .insert("cull_blink_penalty".into(), Value::from(0.9));
        if measured {
            r.metadata.insert(
                FACE_STATE_VERSION_KEY.into(),
                Value::from(FACE_STATE_VERSION),
            );
        }
        if let Some(v) = closed {
            r.metadata.insert("cull_eye_closed".into(), Value::from(v));
        }
        if let Some(v) = smile {
            r.metadata.insert("cull_smile".into(), Value::from(v));
        }
        r
    }

    #[test]
    fn the_face_state_model_finds_the_real_blink_the_proxy_could_not() {
        let groups = cull(
            vec![
                state_frame("open", 1000.0, Some(0.04), Some(0.5), true),
                state_frame("blink", 1000.5, Some(0.81), Some(0.5), true),
                state_frame("open2", 1001.0, Some(0.05), Some(0.5), true),
            ],
            "event",
        );
        let blink = photo(&groups[0], "blink");
        assert!(blink.reject_candidate, "{:?}", blink.reason_codes);
        assert!(blink.reason_codes.contains(&"eyes_closed".to_string()));
        assert_eq!(blink.metrics["eye_closed"], 0.81);
        // The open frames are not blinks, though the proxy said they were.
        for id in ["open", "open2"] {
            let p = photo(&groups[0], id);
            assert!(
                !p.reason_codes
                    .iter()
                    .any(|c| c.contains("blink") || c == "eyes_closed"),
                "{id}: {:?}",
                p.reason_codes
            );
        }
    }

    #[test]
    fn a_laugh_with_the_eyes_shut_is_not_a_blink() {
        let groups = cull(
            vec![
                state_frame("laugh", 1000.0, Some(0.8), Some(0.85), true),
                state_frame("neutral", 1000.5, Some(0.04), Some(0.2), true),
            ],
            "event",
        );
        let laugh = photo(&groups[0], "laugh");
        assert!(!laugh.reject_candidate, "{:?}", laugh.reason_codes);
        assert!(laugh
            .reason_codes
            .contains(&"eyes_closed_intentional".to_string()));
    }

    #[test]
    fn a_face_the_model_could_not_judge_is_never_a_blink() {
        let groups = cull(
            vec![
                state_frame("profile", 1000.0, None, None, true),
                state_frame("open", 1000.5, Some(0.04), Some(0.3), true),
            ],
            "portrait",
        );
        let profile = photo(&groups[0], "profile");
        assert!(
            !profile.reason_codes.iter().any(|c| c.contains("blink")
                || c.starts_with("eyes_closed")
                || c == "eyes_open_best"),
            "{:?}",
            profile.reason_codes
        );
        assert_eq!(profile.metrics["clear_defect"], false);
    }

    #[test]
    fn half_closed_eyes_are_labelled_not_rejected() {
        let groups = cull(
            vec![
                state_frame("open", 1000.0, Some(0.04), Some(0.3), true),
                state_frame("squint", 1000.5, Some(0.40), Some(0.3), true),
            ],
            "event",
        );
        let squint = photo(&groups[0], "squint");
        assert!(squint
            .reason_codes
            .contains(&"eyes_half_closed".to_string()));
        assert_eq!(squint.metrics["clear_defect"], false);
    }

    #[test]
    fn shut_eyes_are_never_the_best_open_eyes() {
        let groups = cull(
            vec![state_frame("shut", 1000.0, Some(0.66), Some(0.2), true)],
            "portrait",
        );
        let shut = photo(&groups[0], "shut");
        assert!(
            !shut.reason_codes.contains(&"eyes_open_best".to_string()),
            "{:?}",
            shut.reason_codes
        );
        let groups = cull(
            vec![state_frame("open", 1000.0, Some(0.05), Some(0.2), true)],
            "portrait",
        );
        assert!(photo(&groups[0], "open")
            .reason_codes
            .contains(&"eyes_open_best".to_string()));
    }

    /// A child looking at the candles next to one looking up: a note, no defect,
    /// and no claim about the best open eyes.
    #[test]
    fn looking_down_is_named_and_never_a_defect() {
        let mut down = state_frame("down", 1000.0, None, Some(0.2), true);
        down.metadata
            .insert("cull_looking_down".into(), Value::Bool(true));
        down.metadata
            .insert("cull_gaze_off_lens".into(), Value::from(40.0));
        let groups = cull(
            vec![down, state_frame("up", 1000.5, Some(0.05), Some(0.2), true)],
            "portrait",
        );
        let down = photo(&groups[0], "down");
        assert!(down.reason_codes.contains(&"looking_down".to_string()));
        assert!(!down.reason_codes.contains(&"looking_away".to_string()));
        assert!(!down.reason_codes.contains(&"eyes_closed".to_string()));
        assert!(!down.reason_codes.contains(&"eyes_open_best".to_string()));
        assert!(!down.reject_candidate, "{:?}", down.reason_codes);
        assert_eq!(down.metrics["clear_defect"], false);
    }

    /// Candlelight: little detail anywhere in the frame, the child's eyes sharp.
    /// Readings from a real group of ten, which used to lose its pick.
    #[test]
    fn eyes_measured_sharp_overrule_a_soft_frame() {
        let groups = cull(
            vec![
                focus_frame("a", 1000.0, 0.04, Some(0.60), Some(0.47), true),
                focus_frame("b", 1000.5, 0.03, Some(0.57), Some(0.48), true),
            ],
            "portrait",
        );
        let a = photo(&groups[0], "a");
        assert!(!a.reason_codes.contains(&"blurred".to_string()));
        assert_eq!(a.metrics["clear_defect"], false);
        // The group has its pick, and the best frame is no reject candidate.
        assert!(a.winner, "{:?}", a.reason_codes);
        assert!(!a.reject_candidate);
    }

    /// Soft eyes are no rescue, and neither are eyes nobody measured.
    #[test]
    fn a_soft_frame_without_sharp_eyes_stays_blurred() {
        let groups = cull(
            vec![
                focus_frame("soft_eyes", 1000.0, 0.04, Some(0.42), Some(0.39), true),
                focus_frame("no_reading", 1000.5, 0.04, None, Some(0.40), true),
            ],
            "portrait",
        );
        for id in ["soft_eyes", "no_reading"] {
            let p = photo(&groups[0], id);
            assert!(p.reason_codes.contains(&"blurred".to_string()), "{id}");
        }
    }

    fn frame_with(id: &str, t: f64, readings: &[(&str, f64)]) -> GroupingInput {
        let mut r = state_frame(id, t, Some(0.04), Some(0.2), true);
        for (key, value) in readings {
            r.metadata.insert((*key).into(), Value::from(*value));
        }
        r
    }

    #[test]
    fn an_open_mouth_is_named_only_against_a_sibling_and_where_the_preset_asks() {
        let records = || {
            vec![
                frame_with("closed", 1000.0, &[("cull_mouth_open", 0.02)]),
                frame_with("word", 1000.5, &[("cull_mouth_open", 0.4)]),
            ]
        };
        let groups = cull(records(), "event");
        let word = photo(&groups[0], "word");
        assert!(word.reason_codes.contains(&"mouth_open".to_string()));
        // A label, never a defect.
        assert_eq!(word.metrics["clear_defect"], false);
        let closed = photo(&groups[0], "closed");
        assert!(!closed.reason_codes.contains(&"mouth_open".to_string()));

        let groups = cull(records(), "default");
        let word = photo(&groups[0], "word");
        assert!(!word.reason_codes.contains(&"mouth_open".to_string()));

        // Speaking all the way through a burst says nothing about any one frame.
        let groups = cull(
            vec![
                frame_with("a", 1000.0, &[("cull_mouth_open", 0.4)]),
                frame_with("b", 1000.5, &[("cull_mouth_open", 0.45)]),
            ],
            "event",
        );
        for id in ["a", "b"] {
            assert!(!photo(&groups[0], id)
                .reason_codes
                .contains(&"mouth_open".to_string()));
        }
    }

    /// Dark skin is not an underexposed face: the reading only ever compares a
    /// frame with its siblings, so a burst that is uniformly dark says nothing.
    #[test]
    fn a_dark_face_is_named_only_against_a_brighter_sibling() {
        let groups = cull(
            vec![
                frame_with("even1", 1000.0, &[("cull_face_luminance", 0.05)]),
                frame_with("even2", 1000.5, &[("cull_face_luminance", 0.052)]),
            ],
            "event",
        );
        for id in ["even1", "even2"] {
            assert!(!photo(&groups[0], id)
                .reason_codes
                .contains(&"face_darker".to_string()));
        }
        let groups = cull(
            vec![
                frame_with("bright", 1000.0, &[("cull_face_luminance", 0.2)]),
                frame_with("dark", 1000.5, &[("cull_face_luminance", 0.08)]),
            ],
            "event",
        );
        let dark = photo(&groups[0], "dark");
        assert!(dark.reason_codes.contains(&"face_darker".to_string()));
        assert_eq!(dark.metrics["clear_defect"], false);
    }

    #[test]
    fn blown_skin_is_named_even_on_a_single() {
        let groups = cull(
            vec![frame_with("hot", 1000.0, &[("cull_face_blown", 0.3)])],
            "default",
        );
        assert!(photo(&groups[0], "hot")
            .reason_codes
            .contains(&"face_blown".to_string()));
        let groups = cull(
            vec![frame_with("mask", 1000.0, &[("cull_face_blown", 0.08)])],
            "default",
        );
        assert!(!photo(&groups[0], "mask")
            .reason_codes
            .contains(&"face_blown".to_string()));
    }

    #[test]
    fn hard_light_is_named_against_a_softer_sibling_in_stops() {
        let groups = cull(
            vec![
                frame_with("soft", 1000.0, &[("cull_face_across_stops", 0.5)]),
                frame_with("hard", 1000.5, &[("cull_face_across_stops", 3.5)]),
            ],
            "default",
        );
        let hard = photo(&groups[0], "hard");
        assert!(hard.reason_codes.contains(&"face_hard_light".to_string()));
        assert_eq!(hard.metrics["face_across_stops"], 3.5);
        let groups = cull(
            vec![frame_with(
                "alone",
                1000.0,
                &[("cull_face_across_stops", 3.5)],
            )],
            "default",
        );
        assert!(!photo(&groups[0], "alone")
            .reason_codes
            .contains(&"face_hard_light".to_string()));
    }

    /// Eyes narrowed against the sun with the lids reading open: the label, and
    /// still no defect.
    #[test]
    fn a_squint_with_the_lids_reading_open_is_labelled() {
        let mut squint = state_frame("squint", 1000.5, Some(0.25), Some(0.1), true);
        squint
            .metadata
            .insert("cull_eye_squint".into(), Value::from(0.82));
        let groups = cull(
            vec![
                state_frame("open", 1000.0, Some(0.04), Some(0.1), true),
                squint,
            ],
            "event",
        );
        let squint = photo(&groups[0], "squint");
        assert!(squint
            .reason_codes
            .contains(&"eyes_half_closed".to_string()));
        assert_eq!(squint.metrics["eye_squint"], 0.82);
        assert_eq!(squint.metrics["clear_defect"], false);
        let open = photo(&groups[0], "open");
        assert!(!open.reason_codes.contains(&"eyes_half_closed".to_string()));
    }

    /// Degrees from the lens, not clamped to `0..1`, and only where the preset
    /// asks.
    #[test]
    fn looking_away_is_judged_in_degrees_from_the_lens() {
        let frame = |id, t, off: f64| {
            let mut r = state_frame(id, t, Some(0.04), Some(0.5), true);
            r.metadata
                .insert("cull_gaze_off_lens".into(), Value::from(off));
            r
        };
        let records = || vec![frame("at_lens", 1000.0, 6.0), frame("away", 1000.5, 38.0)];
        let groups = cull(records(), "portrait");
        let away = photo(&groups[0], "away");
        assert!(away.reason_codes.contains(&"looking_away".to_string()));
        assert_eq!(away.metrics["gaze_off_lens"], 38.0);
        assert_eq!(away.metrics["clear_defect"], false);
        let at_lens = photo(&groups[0], "at_lens");
        assert!(!at_lens.reason_codes.contains(&"looking_away".to_string()));

        let groups = cull(records(), "event");
        let away = photo(&groups[0], "away");
        assert!(!away.reason_codes.contains(&"looking_away".to_string()));
    }

    /// The version's value counts: a reading from before a bump means something
    /// else, and must not be ranked as if it were today's.
    #[test]
    fn a_reading_from_an_older_analysis_counts_as_unanalysed() {
        let mut stale = state_frame("stale", 1000.0, Some(0.04), Some(0.5), true);
        stale.metadata.insert(
            FACE_STATE_VERSION_KEY.into(),
            Value::from(FACE_STATE_VERSION - 1),
        );
        assert!(!face_state_is_current(&stale.metadata));
        let current = state_frame("current", 1000.5, Some(0.04), Some(0.5), true);
        assert!(face_state_is_current(&current.metadata));
        let groups = cull(vec![stale, current], "event");
        for p in &groups[0].photos {
            assert!(!p.metrics.contains_key("eye_closed"), "{}", p.photo_id);
        }
    }

    /// A burst with one frame from before the model ran keeps the proxy for
    /// all of them, rather than judging two frames on two instruments.
    #[test]
    fn a_group_with_an_unanalysed_frame_keeps_the_proxy() {
        let groups = cull(
            vec![
                state_frame("old", 1000.0, None, None, false),
                state_frame("new", 1000.5, Some(0.04), Some(0.5), true),
            ],
            "event",
        );
        for p in &groups[0].photos {
            assert!(!p.metrics.contains_key("eye_closed"), "{}", p.photo_id);
            assert!(!p.reason_codes.contains(&"eyes_closed".to_string()));
        }
    }

    #[test]
    fn the_broader_smile_wins_a_portrait_burst() {
        let groups = cull(
            vec![
                state_frame("flat", 1000.0, Some(0.04), Some(0.15), true),
                state_frame("smile", 1000.5, Some(0.04), Some(0.85), true),
            ],
            "portrait",
        );
        assert_eq!(winner_of(&groups), "smile");
        assert!(photo(&groups[0], "smile")
            .reason_codes
            .contains(&"best_smile".to_string()));
    }

    /// Street is judged on the moment; eye focus neither ranks nor rejects.
    #[test]
    fn street_ignores_eye_focus() {
        let groups = cull(
            vec![
                focus_frame("a", 1000.0, 0.62, Some(0.40), Some(0.30), true),
                focus_frame("b", 1000.4, 0.60, Some(0.69), Some(0.55), true),
            ],
            "street",
        );
        assert!(groups[0].photos.iter().all(|p| !p
            .reason_codes
            .iter()
            .any(|c| c.contains("focus"))
            && p.metrics["clear_defect"] == false));
    }

    /// A single used to land in Picks however blurred it was, because there was
    /// nothing to compare it with. Blur needs no comparison.
    #[test]
    fn a_blurred_single_is_a_reject_with_no_pick() {
        let blurred = with_metrics(
            rec("blurred", Some(1000.0), None),
            &[
                ("cull_sharpness", 0.05),
                ("cull_sharpness_peak", 0.06),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.2),
            ],
        );
        let groups = run(vec![blurred.clone()]);
        assert_eq!(groups[0].group_type, "single");
        assert_eq!(groups[0].winner_photo_id, None);
        assert_eq!(groups[0].reject_candidate_photo_ids, vec!["blurred"]);
        assert!(!groups[0].photos[0].winner);
        assert!(groups[0].photos[0]
            .reason_codes
            .iter()
            .any(|c| c == "blurred"));

        // A sharp single is still the pick, and a dark one is not rejected:
        // with nothing to compare against, exposure says nothing reliable.
        let sharp_dark = with_metrics(
            rec("sharp_dark", Some(1000.0), None),
            &[
                ("cull_sharpness", 0.7),
                ("cull_sharpness_peak", 0.8),
                ("cull_exposure", 0.1),
                ("cull_noise", 0.2),
            ],
        );
        let groups = run(vec![sharp_dark]);
        assert_eq!(groups[0].winner_photo_id.as_deref(), Some("sharp_dark"));
        assert!(groups[0].reject_candidate_photo_ids.is_empty());

        // The parity config keeps the old behaviour: every single is a pick.
        let groups = group_and_sort_images_with_config(
            vec![blurred],
            None,
            None,
            Some(1),
            &CullingConfig::python_parity(),
        );
        assert_eq!(groups[0].winner_photo_id.as_deref(), Some("blurred"));
        assert!(groups[0].reject_candidate_photo_ids.is_empty());
    }

    /// The top frame of a burst used to be immune too, so a burst that missed
    /// focus throughout kept its least-bad frame as a pick.
    #[test]
    fn a_burst_blurred_throughout_is_rejected_whole() {
        let hash = Some(0xffff_ffff_ffff_ffff);
        let make = |id: &str, t: f64, sharp: f64| {
            with_metrics(
                rec(id, Some(t), hash),
                &[
                    ("cull_sharpness", sharp),
                    ("cull_sharpness_peak", sharp),
                    ("cull_exposure", 0.7),
                    ("cull_noise", 0.2),
                ],
            )
        };
        let groups = run(vec![
            make("a", 1000.0, 0.08),
            make("b", 1000.2, 0.10),
            make("c", 1000.4, 0.06),
        ]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].winner_photo_id, None);
        assert_eq!(groups[0].reject_candidate_photo_ids.len(), 3);
        assert!(groups[0].alternate_photo_ids.is_empty());
        assert!(groups[0].photos.iter().all(|p| !p.winner));
        // Ranked all the same, so the user still sees the least-bad first.
        assert_eq!(groups[0].photos[0].photo_id, "b");
        assert!(
            !groups[0].photos[0]
                .reason_codes
                .iter()
                .any(|c| c == "near_duplicate_weaker"),
            "rank 1 is not weaker than anything: {:?}",
            groups[0].photos[0].reason_codes
        );
    }

    /// First usable, then the moment. The celebration is the stronger moment by
    /// far, but it is blurred; the gate keeps it out of the pick, and its reason
    /// says it was the strongest moment so nobody deletes it unseen.
    #[test]
    fn a_blurred_celebration_loses_to_a_sharp_frame_and_says_why() {
        let celebration = moment_frame("celebration", 1000.0, 0.12, 0.30, 0.97);
        let sharp = moment_frame("sharp", 1000.2, 0.70, 0.35, 0.40);
        let groups = rank(vec![celebration, sharp], "sports");
        assert_eq!(winner_of(&groups), "sharp");
        let celebration = photo(&groups[0], "celebration");
        assert!(celebration.reject_candidate);
        assert!(
            celebration
                .reason_codes
                .iter()
                .any(|c| c == "strong_moment_but_unusable"),
            "{:?}",
            celebration.reason_codes
        );
        assert_eq!(
            celebration
                .metrics
                .get("clear_defect")
                .and_then(Value::as_bool),
            Some(true)
        );
    }

    /// Measured live: a blurred copy of a frame can score a little *higher* on
    /// the moment than the sharp original. That is noise, not a stronger
    /// moment, and must not be reported as one.
    #[test]
    fn a_blurred_near_copy_does_not_claim_the_stronger_moment() {
        let sharp = moment_frame("sharp", 1000.0, 0.62, 0.87, 0.31);
        let blurred = moment_frame("blurred", 1000.2, 0.01, 0.95, 0.35);
        let groups = rank(vec![sharp, blurred], "sports");
        assert_eq!(winner_of(&groups), "sharp");
        let blurred = photo(&groups[0], "blurred");
        assert!(blurred.reject_candidate);
        assert!(
            !blurred
                .reason_codes
                .iter()
                .any(|c| c == "strong_moment_but_unusable"),
            "{:?}",
            blurred.reason_codes
        );
    }

    /// Among usable frames the moment leads in `sports`: a clearly sharper
    /// frame with nothing happening loses to the one where the emotion is.
    #[test]
    fn emotion_carries_the_pick_when_it_is_the_stronger_question() {
        let emotion = moment_frame("emotion", 1000.0, 0.45, 0.30, 0.95);
        let action = moment_frame("action", 1000.2, 0.80, 0.55, 0.20);
        let groups = rank(vec![emotion, action], "sports");
        assert_eq!(winner_of(&groups), "emotion");
        let winner = photo(&groups[0], "emotion");
        assert!(
            winner.reason_codes.iter().any(|c| c == "strongest_emotion"),
            "{:?}",
            winner.reason_codes
        );
        assert!(winner.explanation.contains("strongest emotion"));
        assert_eq!(
            winner.metrics.get("emotion_axis").and_then(Value::as_str),
            Some("sport_emotion")
        );
        assert_eq!(
            winner.metrics.get("moment").and_then(Value::as_f64),
            Some(0.95)
        );
        // Not rejected: it is a clean frame, just a less eventful one.
        assert!(!photo(&groups[0], "action").reject_candidate);
    }

    /// The moment is all or nothing per group. A frame indexed before it had an
    /// embedding cannot be outranked by a neighbour that happens to have one.
    #[test]
    fn a_moment_only_some_frames_carry_is_ignored_for_the_whole_group() {
        let hash = Some(0x0f0f_0f0f_0f0f_0f0f);
        let scored = moment_frame("scored", 1000.0, 0.45, 0.99, 0.99);
        let unscored = with_metrics(
            rec("unscored", Some(1000.2), hash),
            &[
                ("cull_sharpness", 0.80),
                ("cull_sharpness_peak", 0.80),
                ("cull_exposure", 0.7),
                ("cull_noise", 0.2),
            ],
        );
        let groups = rank(vec![scored, unscored], "sports");
        assert_eq!(winner_of(&groups), "unscored");
        assert!(groups[0]
            .photos
            .iter()
            .all(|p| !p.metrics.contains_key("moment")));
    }

    /// The kiss: eyes shut on purpose. Without the gate the blink proxy makes it
    /// a clear defect and the usable gate buries it; with the gate it is the
    /// moment of the day.
    #[test]
    fn a_kiss_with_closed_eyes_is_not_a_blink() {
        let hash = Some(0x0f0f_0f0f_0f0f_0f0f);
        let face = |id: &str, t: f64, blink: f64, intent: f64, emotion: f64| {
            with_metrics(
                rec(id, Some(t), hash),
                &[
                    ("cull_sharpness", 0.65),
                    ("cull_sharpness_peak", 0.70),
                    ("cull_exposure", 0.7),
                    ("cull_noise", 0.2),
                    ("cull_face_count", 2.0),
                    ("cull_face_score", 0.6),
                    ("cull_eye_openness", 1.0 - blink),
                    ("cull_blink_penalty", blink),
                    ("cull_semantic_iqa", 0.4),
                    ("cull_emotion_iqa", emotion),
                    ("cull_eyes_closed_intent_iqa", intent),
                ],
            )
        };
        let mut records = vec![
            face("kiss", 1000.0, 0.95, 0.90, 0.92),
            face("before", 1000.2, 0.10, 0.10, 0.45),
        ];
        // `cull_face_count` is an integer in real metadata.
        for r in &mut records {
            r.metadata.insert("cull_face_count".into(), Value::from(2));
        }

        let groups = rank(records.clone(), "event");
        assert_eq!(winner_of(&groups), "kiss");
        let kiss = photo(&groups[0], "kiss");
        assert!(!kiss.reject_candidate);
        assert!(
            kiss.reason_codes
                .iter()
                .any(|c| c == "eyes_closed_intentional"),
            "{:?}",
            kiss.reason_codes
        );
        assert!(!kiss.reason_codes.iter().any(|c| c == "possible_blink"));

        let mut no_gate = get_culling_config("event");
        no_gate.ranking.eyes_closed_intent_threshold = 0.0;
        let groups = group_and_sort_images_with_config(records, None, None, Some(3), &no_gate);
        assert_eq!(winner_of(&groups), "before");
        assert!(photo(&groups[0], "kiss").reject_candidate);
    }

    /// Hoisting the L2 norms out of the pair loop must not change any distance.
    #[test]
    fn pre_normed_cosine_matches_the_original() {
        let a: Vec<f32> = (0..64).map(|i| (i as f32 * 0.37).sin()).collect();
        let b: Vec<f32> = (0..64).map(|i| (i as f32 * 0.11).cos()).collect();
        let norm = |v: &[f32]| -> f64 { v.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt() };
        let want = cosine_distance(Some(&a), Some(&b)).unwrap();
        let got = cosine_distance_pre(Some((&a, norm(&a))), Some((&b, norm(&b)))).unwrap();
        assert_eq!(want.to_bits(), got.to_bits(), "must be bit-identical");
    }
}
