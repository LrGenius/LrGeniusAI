//! `/search` — port of `routes/search.py::search_route` +
//! `services/search.py::search_images`. Scope for M6: SigLIP2 semantic
//! search (brute-force cosine over `image_embeddings` — small enough
//! per-catalog to skip building a LanceDB ANN index for now) + in-memory
//! metadata substring search, merged and knee-filtered exactly like
//! Python.
//!
//! On top of that, the stored AestheticSigLIP score and genre: a search can be
//! ordered by them (`sort`), restricted by them (`min_aesthetic`, `genres`), and
//! needs no `term` at all — without one it is "the best N" of the scope, ranked
//! by aesthetic score from stored metadata alone (no text tower, no vectors).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Json, Response};
use serde_json::{json, Map, Value};

use lrg_analysis::face_expression::{ExpressionFilter, Verdict};
use lrg_analysis::relevance_filter::{
    clamp_max_results, clamp_strictness, smart_filter_by_relevance, ScoredResult,
};
use lrg_store::{meta, IMAGE_TABLE};

use crate::state::AppState;

pub fn router() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route("/search", axum::routing::get(search).post(search))
        .route("/search/prepare", axum::routing::post(prepare))
        .route("/search/genres", axum::routing::get(search_genres))
}

/// The genres a search can be restricted to, from the one list the classifier
/// itself uses, so a UI never offers one the backend cannot name.
async fn search_genres() -> Json<Value> {
    let mut genres: Vec<Value> = lrg_ml::genre::GENRES
        .iter()
        .map(|g| json!({"id": g.id, "label": g.label}))
        .collect();
    genres.push(json!({"id": lrg_ml::genre::OTHER_ID, "label": lrg_ml::genre::OTHER_LABEL}));
    Json(json!({"genres": genres}))
}

/// Starts loading the text tower, for a search form that has just opened: it
/// takes seconds, which the user then spends typing instead of waiting.
/// Answers at once.
async fn prepare(State(state): State<Arc<AppState>>) -> Json<Value> {
    if !state.siglip.is_cached() {
        return Json(json!({"status": "not_downloaded"}));
    }
    let siglip = Arc::clone(&state.siglip);
    tokio::task::spawn_blocking(move || {
        // Not reported here: nobody has asked for a search yet, and the one
        // that follows tries again and says in its `warnings` what is wrong.
        if let Err(e) = siglip.warm_text() {
            log::warn!("Could not load the search model ahead of a search: {e}");
        }
    });
    Json(json!({"status": "loading"}))
}

const DEFAULT_METADATA_FIELDS: [&str; 4] = ["flattened_keywords", "alt_text", "caption", "title"];

#[derive(serde::Deserialize, Default)]
struct SearchQuery {
    term: Option<String>,
    catalog_id: Option<String>,
    relevance_strictness: Option<i64>,
    max_results: Option<i64>,
}

/// `1 - cos(a, b)`, or 1 when either vector is zero.
///
/// A search runs this over every photo in the catalog. The sums are kept in
/// lanes because the compiler may not reorder a plain float sum, and so could
/// not vectorize it.
pub(crate) fn cosine_distance(a: &[f32], b: &[f32]) -> f64 {
    const LANES: usize = 8;
    let (mut dot, mut na, mut nb) = ([0f64; LANES], [0f64; LANES], [0f64; LANES]);
    let mut add = |lane: usize, x: f32, y: f32| {
        let (x, y) = (x as f64, y as f64);
        dot[lane] += x * y;
        na[lane] += x * x;
        nb[lane] += y * y;
    };
    let ((xs, x_rest), (ys, y_rest)) = (a.as_chunks::<LANES>(), b.as_chunks::<LANES>());
    for (x, y) in xs.iter().zip(ys) {
        for lane in 0..LANES {
            add(lane, x[lane], y[lane]);
        }
    }
    for (x, y) in x_rest.iter().zip(y_rest) {
        add(0, *x, *y);
    }
    let [dot, na, nb] = [dot, na, nb].map(|lanes| lanes.iter().sum::<f64>());
    if na <= 0.0 || nb <= 0.0 {
        1.0
    } else {
        1.0 - dot / (na.sqrt() * nb.sqrt())
    }
}

fn round4(v: f64) -> f64 {
    (v * 10000.0).round_ties_even() / 10000.0
}

/// How the results are ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortMode {
    /// By the search's own distance; semantic hits first, then metadata hits.
    Relevance,
    /// By the stored aesthetic score, best first.
    Aesthetic,
    /// A weighted mix of relevance and aesthetic score.
    Combined,
}

impl SortMode {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_lowercase().as_str() {
            "relevance" => Some(SortMode::Relevance),
            "aesthetic" => Some(SortMode::Aesthetic),
            "combined" => Some(SortMode::Combined),
            _ => None,
        }
    }
}

/// The metadata fields a search reads of every photo, besides the texts it
/// matches: scope, which model embedded it, aesthetic score, genre, and what
/// [`ExpressionFilter::judge_photo`] looks at.
const ROW_FIELDS: [&str; 11] = [
    meta::CATALOG_IDS_FIELD,
    meta::HAS_EMBEDDING_FIELD,
    meta::EMBEDDING_MODEL_FIELD,
    meta::AESTHETIC_SCORE_FIELD,
    meta::AESTHETIC_MODEL_FIELD,
    meta::GENRE_FIELD,
    "cull_face_count",
    lrg_analysis::grouping::FACE_STATE_VERSION_KEY,
    "cull_eye_state",
    "cull_smile",
    "cull_gaze_off_lens",
];

/// A photo in scope that may become a result.
struct Row {
    photo_id: String,
    /// To the search term, when both have a comparable embedding.
    distance: Option<f64>,
    /// The term is in one of the searched texts.
    matched: bool,
    /// [`ROW_FIELDS`] only.
    metadata: Map<String, Value>,
}

/// One search hit: a photo and, for a semantic hit, its distance.
struct Hit {
    photo_id: String,
    distance: Option<f64>,
}

/// The photo's aesthetic score, when it is from the current export. A score
/// from another export is not comparable with this one's, so it counts as none.
/// Public so the MCP tools report the same score this search ranks by.
pub fn current_aesthetic(m: &Map<String, Value>) -> Option<f64> {
    let current = m.get(meta::AESTHETIC_MODEL_FIELD).and_then(Value::as_str)
        == Some(lrg_ml::aesthetic::MODEL_ID);
    m.get(meta::AESTHETIC_SCORE_FIELD)
        .and_then(Value::as_f64)
        .filter(|_| current)
}

/// The photo's stored genre id, if it has one.
pub fn genre_of(m: &Map<String, Value>) -> Option<&str> {
    m.get(meta::GENRE_FIELD)
        .and_then(Value::as_str)
        .filter(|g| !g.is_empty())
}

/// Every genre id a search can be restricted to, `other` last — the same list
/// `/search/genres` serves.
pub fn genre_ids() -> Vec<&'static str> {
    lrg_ml::genre::GENRES
        .iter()
        .map(|g| g.id)
        .chain(std::iter::once(lrg_ml::genre::OTHER_ID))
        .collect()
}

/// The display label of a genre id, `None` for one this build does not know.
pub fn genre_label(id: &str) -> Option<&'static str> {
    lrg_ml::genre::label_for(id)
}

/// The model export whose scores are current; others count as no score.
pub const AESTHETIC_MODEL_ID: &str = lrg_ml::aesthetic::MODEL_ID;

/// The aesthetic score's range, (lowest, highest).
pub const AESTHETIC_RANGE: (f32, f32) =
    (lrg_ml::aesthetic::SCORE_MIN, lrg_ml::aesthetic::SCORE_MAX);

/// What `min_aesthetic` and `genres` ask of a photo.
#[derive(Default)]
struct Restrictions {
    min_aesthetic: Option<f64>,
    genres: Option<HashSet<String>>,
    expression: ExpressionFilter,
}

/// What a restriction says about one photo. "Cannot be judged" is kept apart
/// from "judged and found short": the first is a data problem the user can fix
/// by indexing, the second is simply not a match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Judgement {
    Keep,
    NoMatch,
    NoScore,
    NoGenre,
    NoFaceState,
}

impl Restrictions {
    fn judge(&self, m: &Map<String, Value>) -> Judgement {
        if let Some(min) = self.min_aesthetic {
            match current_aesthetic(m) {
                Some(score) if score >= min => {}
                Some(_) => return Judgement::NoMatch,
                None => return Judgement::NoScore,
            }
        }
        if let Some(wanted) = &self.genres {
            match genre_of(m) {
                Some(genre) if wanted.contains(genre) => {}
                Some(_) => return Judgement::NoMatch,
                None => return Judgement::NoGenre,
            }
        }
        if !self.expression.is_empty() {
            match self.expression.judge_photo(m) {
                Verdict::Yes => {}
                Verdict::No => return Judgement::NoMatch,
                Verdict::Unknown => return Judgement::NoFaceState,
            }
        }
        Judgement::Keep
    }
}

/// How many photos a restriction left out because they could not be judged, for
/// the warnings.
#[derive(Debug, Default, PartialEq, Eq)]
struct Dropped {
    no_score: usize,
    no_genre: usize,
    no_face_state: usize,
}

impl Dropped {
    fn count(&mut self, judgement: Judgement) {
        match judgement {
            Judgement::Keep | Judgement::NoMatch => {}
            Judgement::NoScore => self.no_score += 1,
            Judgement::NoGenre => self.no_genre += 1,
            Judgement::NoFaceState => self.no_face_state += 1,
        }
    }
}

/// The semantic half's results: the `n_results` closest photos the restrictions
/// let through, after the relevance cut.
///
/// Restrictions narrow the candidates *before* the list is cut to `n_results`,
/// exactly like a catalog or a `photo_ids` scope does. Applied afterwards they
/// only thin out the closest `n_results` of the whole catalog, and the matches
/// of the wanted genre further down are never looked at.
///
/// The second value is the photos that could not be judged but are close enough
/// that they would have been among the results. Counting every unjudgeable
/// photo instead would report most of a partly indexed catalog on each search.
fn select_semantic(
    candidates: Vec<(ScoredResult, Judgement)>,
    n_results: usize,
    strictness: i64,
) -> (Vec<ScoredResult>, Vec<(String, Judgement)>) {
    let cut = |mut list: Vec<ScoredResult>| {
        list.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        list.truncate(n_results);
        smart_filter_by_relevance(list, Some(strictness))
    };
    let mut passed: Vec<ScoredResult> = Vec::new();
    let mut unjudged: Vec<(ScoredResult, Judgement)> = Vec::new();
    for (result, judgement) in candidates {
        match judgement {
            Judgement::Keep => passed.push(result),
            Judgement::NoMatch => {}
            _ => unjudged.push((result, judgement)),
        }
    }
    let kept = cut(passed);
    // How far down the results reach. With nothing let through at all, as far
    // as they would have reached among the photos that could not be judged.
    let edge = match kept.last() {
        Some(last) => Some(last.distance),
        None => cut(unjudged.iter().map(|(r, _)| r.clone()).collect())
            .last()
            .map(|r| r.distance),
    };
    let missed = unjudged
        .into_iter()
        .filter(|(r, _)| edge.is_some_and(|edge| r.distance <= edge))
        .map(|(r, judgement)| (r.photo_id, judgement))
        .collect();
    (kept, missed)
}

/// Orders `hits`. Hits without a current score go last, in their earlier order:
/// they cannot be placed on a scale they are not on, and the caller says how
/// many there were.
fn order(
    mut hits: Vec<Hit>,
    sort: SortMode,
    aesthetic_weight: f64,
    rows: &HashMap<&str, &Map<String, Value>>,
) -> Vec<Hit> {
    if sort == SortMode::Relevance {
        return hits;
    }
    let score_of = |hit: &Hit| {
        rows.get(hit.photo_id.as_str())
            .and_then(|m| current_aesthetic(m))
    };

    // Relevance within this result set, 1 best: a semantic hit by where its
    // distance falls between the closest and the farthest, a metadata hit — a
    // literal match in the title, caption or keywords — as best.
    let distances: Vec<f64> = hits.iter().filter_map(|h| h.distance).collect();
    let (dmin, dmax) = distances
        .iter()
        .fold((f64::MAX, f64::MIN), |(lo, hi), d| (lo.min(*d), hi.max(*d)));
    let relevance = |hit: &Hit| match hit.distance {
        Some(d) if dmax > dmin => 1.0 - (d - dmin) / (dmax - dmin),
        _ => 1.0,
    };
    let aesthetic_unit = |score: f64| {
        ((score - lrg_ml::aesthetic::SCORE_MIN as f64)
            / (lrg_ml::aesthetic::SCORE_MAX as f64 - lrg_ml::aesthetic::SCORE_MIN as f64))
            .clamp(0.0, 1.0)
    };

    let (mut scored, unscored): (Vec<(f64, Hit)>, Vec<Hit>) =
        hits.drain(..)
            .fold((Vec::new(), Vec::new()), |(mut s, mut u), hit| {
                match score_of(&hit) {
                    Some(score) => {
                        let key = match sort {
                            SortMode::Combined => {
                                (1.0 - aesthetic_weight) * relevance(&hit)
                                    + aesthetic_weight * aesthetic_unit(score)
                            }
                            _ => score,
                        };
                        s.push((key, hit));
                    }
                    None => u.push(hit),
                }
                (s, u)
            });
    // Stable, so equal scores keep the order the search gave them.
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    scored
        .into_iter()
        .map(|(_, hit)| hit)
        .chain(unscored)
        .collect()
}

fn bad_request(message: &str) -> Response {
    (
        axum::http::StatusCode::BAD_REQUEST,
        Json(json!({"error": message})),
    )
        .into_response()
}

fn server_error(e: impl std::fmt::Display) -> Response {
    (
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"error": e.to_string()})),
    )
        .into_response()
}

async fn search(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SearchQuery>,
    body: Option<Json<Value>>,
) -> Response {
    log::info!("Search request received");
    let body = body.map(|Json(v)| v).unwrap_or(Value::Null);

    // Optional now: without one this is "the best N", ordered by the stored
    // aesthetic score.
    let term = q
        .term
        .clone()
        .or_else(|| body.get("term").and_then(Value::as_str).map(str::to_string))
        .filter(|t| !t.trim().is_empty());

    let sort = match body.get("sort").and_then(Value::as_str) {
        Some(raw) => match SortMode::parse(raw) {
            Some(mode) => Some(mode),
            None => {
                return bad_request(&format!(
                    "Unknown sort {raw:?}; use \"relevance\", \"aesthetic\" or \"combined\""
                ))
            }
        },
        None => None,
    };
    // Relevance is how close a photo is to the term, so without one there is
    // nothing to be relevant to. Said rather than quietly reinterpreted.
    if term.is_none() && matches!(sort, Some(SortMode::Relevance | SortMode::Combined)) {
        return bad_request("sort \"relevance\" and \"combined\" need a search term");
    }
    let sort = sort.unwrap_or(if term.is_some() {
        SortMode::Relevance
    } else {
        SortMode::Aesthetic
    });
    let aesthetic_weight = body
        .get("aesthetic_weight")
        .and_then(Value::as_f64)
        .unwrap_or(0.5)
        .clamp(0.0, 1.0);
    let wants = |key: &str| body.get(key).and_then(Value::as_bool).unwrap_or(false);
    let restrictions = Restrictions {
        min_aesthetic: body
            .get("min_aesthetic")
            .and_then(Value::as_f64)
            .filter(|v| *v > 0.0),
        genres: body
            .get("genres")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<HashSet<_>>()
            })
            .filter(|set| !set.is_empty()),
        expression: ExpressionFilter {
            eyes_open: wants("eyes_open"),
            smiling: wants("smiling"),
            looking_at_camera: wants("looking_at_camera"),
        },
    };

    let photo_ids_to_search: Option<HashSet<String>> = body
        .get("photo_ids")
        .or_else(|| body.get("uuids"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });

    let catalog_id = body
        .get("catalog_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or(q.catalog_id)
        .filter(|s| !s.is_empty());

    let relevance_strictness = body
        .get("relevance_strictness")
        .and_then(Value::as_i64)
        .or(q.relevance_strictness);
    let max_results = body
        .get("max_results")
        .and_then(Value::as_i64)
        .or(q.max_results);
    let n_results = clamp_max_results(max_results) as usize;
    let strictness = clamp_strictness(relevance_strictness);

    let sources = body.get("search_sources");
    let semantic_siglip = sources
        .and_then(|s| s.get("semantic_siglip"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let metadata_enabled = sources
        .and_then(|s| s.get("metadata"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let metadata_fields: Vec<String> = sources
        .and_then(|s| s.get("metadata_fields"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|f| DEFAULT_METADATA_FIELDS.contains(f))
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            DEFAULT_METADATA_FIELDS
                .iter()
                .map(|s| s.to_string())
                .collect()
        });

    let mut warnings: Vec<String> = Vec::new();
    let Some(store) = state.store() else {
        return Json(json!({"results": Value::Array(vec![])})).into_response();
    };

    // Both filters, always both. The metadata pass used to apply the catalog
    // filter only when no `photo_ids` list was given, so a request carrying
    // both leaked photos from other catalogs.
    let in_scope = |photo_id: &str, m: &Map<String, Value>| -> bool {
        if let Some(ids) = &photo_ids_to_search {
            if !ids.contains(photo_id) {
                return false;
            }
        }
        if let Some(cid) = &catalog_id {
            if !meta::parse_catalog_ids(m).contains(cid.as_str()) {
                return false;
            }
        }
        true
    };

    // The term's embedding, when there is a term to embed and a model for it.
    let mut query_vec: Option<Vec<f32>> = None;
    if let Some(term) = term.as_ref().filter(|_| semantic_siglip) {
        match super::search_history::query_vector(&state, &store, term).await {
            Ok(vector) => query_vec = Some(vector),
            Err(e) => {
                log::info!("SigLIP model not available: {e}");
                // Said as what happened to the search and what to do; the
                // model's own error last, for a bug report.
                warnings.push(format!(
                    "The AI search model could not be used, so this search only looked at \
                     keywords, titles and captions. If it is not downloaded yet, run \
                     \"Download AI models\" in Plug-in Manager. ({e})"
                ));
            }
        }
    }

    // One pass over the table for both halves and everything after them,
    // keeping only the rows that can still become a result.
    let term_lower = term.as_ref().map(|t| t.to_lowercase());
    let mut keys = ROW_FIELDS.to_vec();
    if term.is_some() && metadata_enabled {
        keys.extend(metadata_fields.iter().map(String::as_str));
    }
    let mut outdated = 0usize;
    let mut rows: Vec<Row> = Vec::new();
    let scan = store
        .for_each_row(
            IMAGE_TABLE,
            query_vec.is_some(),
            &keys,
            |id, vector, mut metadata| {
                if !in_scope(id, &metadata) {
                    return;
                }
                let mut distance = None;
                if let Some(query) = query_vec.as_deref() {
                    if meta::embedding_is_outdated(&metadata, lrg_ml::siglip::MODEL_ID) {
                        outdated += 1;
                    } else if meta::has_embedding(&metadata) {
                        distance = vector.map(|v| round4(cosine_distance(query, v)));
                    }
                }
                let matched = term_lower.as_ref().is_some_and(|term| {
                    metadata_enabled
                        && metadata_fields.iter().any(|field| {
                            metadata
                                .get(field)
                                .and_then(Value::as_str)
                                .is_some_and(|v| v.to_lowercase().contains(term.as_str()))
                        })
                });
                if term_lower.is_some() && distance.is_none() && !matched {
                    return;
                }
                // Read above for the last time; the texts are most of a row.
                for field in DEFAULT_METADATA_FIELDS {
                    metadata.remove(field);
                }
                rows.push(Row {
                    photo_id: id.to_string(),
                    distance,
                    matched,
                    metadata,
                });
            },
        )
        .await;
    if let Err(e) = scan {
        return server_error(e);
    }
    if outdated > 0 {
        warnings.push(format!(
            "{outdated} photo(s) were analyzed with an earlier AI search model \
             and could only be searched by keywords, titles and captions. Run \
             'Tag & Describe Photos' on them again to include them."
        ));
    }

    let mut hits: Vec<Hit> = Vec::new();
    let mut dropped = Dropped::default();

    if term.is_some() {
        // 1. Semantic search (SigLIP2).
        let candidates: Vec<(ScoredResult, Judgement)> = rows
            .iter()
            .filter_map(|row| {
                let scored = ScoredResult {
                    photo_id: row.photo_id.clone(),
                    distance: row.distance?,
                };
                Some((scored, restrictions.judge(&row.metadata)))
            })
            .collect();
        let (semantic_results, missed) = select_semantic(candidates, n_results, strictness);
        // Photos the semantic half has dealt with, shown or counted as not
        // judgeable, so the metadata half neither repeats nor recounts them.
        let mut semantic_ids: HashSet<String> = semantic_results
            .iter()
            .map(|r| r.photo_id.clone())
            .collect();
        for (photo_id, judgement) in missed {
            dropped.count(judgement);
            semantic_ids.insert(photo_id);
        }
        // The "Max results" slider used to bind the semantic half only, so a
        // common substring returned the whole catalog however low it was set.
        let metadata_budget = n_results.saturating_sub(semantic_results.len());
        hits = semantic_results
            .into_iter()
            .map(|r| Hit {
                photo_id: r.photo_id,
                distance: Some(r.distance),
            })
            .collect();

        // 2. Metadata substring search.
        let mut metadata_results: Vec<Hit> = Vec::new();
        for row in rows.iter().filter(|row| row.matched) {
            if metadata_results.len() >= metadata_budget {
                break;
            }
            if semantic_ids.contains(&row.photo_id) {
                continue;
            }
            // Judged here, so that a photo the restrictions leave out does
            // not use up the budget of one further on that they let in.
            match restrictions.judge(&row.metadata) {
                Judgement::Keep => metadata_results.push(Hit {
                    photo_id: row.photo_id.clone(),
                    distance: None,
                }),
                left_out => dropped.count(left_out),
            }
        }
        hits.extend(metadata_results);
    } else {
        // "The best N": every photo in scope is a candidate, ranked below by
        // its stored score.
        let mut unscored = 0usize;
        for row in &rows {
            if current_aesthetic(&row.metadata).is_none() {
                unscored += 1;
                continue;
            }
            match restrictions.judge(&row.metadata) {
                Judgement::Keep => hits.push(Hit {
                    photo_id: row.photo_id.clone(),
                    distance: None,
                }),
                left_out => dropped.count(left_out),
            }
        }
        if unscored > 0 {
            warnings.push(format!(
                "{unscored} photo(s) in scope have no aesthetic score from the current model, so \
                 they are not in these results. Run 'Tag & Describe Photos' on them to score \
                 them."
            ));
        }
    }

    // The metadata every later step reads, by photo id.
    let rows: HashMap<&str, &Map<String, Value>> = rows
        .iter()
        .map(|row| (row.photo_id.as_str(), &row.metadata))
        .collect();

    if dropped.no_score > 0 {
        warnings.push(format!(
            "{} matching photo(s) have no aesthetic score from the current model and were left \
             out by the minimum aesthetic score. Run 'Tag & Describe Photos' on them to score \
             them.",
            dropped.no_score
        ));
    }
    if dropped.no_genre > 0 {
        warnings.push(format!(
            "{} matching photo(s) have no genre yet and were left out by the genre filter. Run \
             'Tag & Describe Photos' with smart photo search on them.",
            dropped.no_genre
        ));
    }
    if dropped.no_face_state > 0 {
        warnings.push(format!(
            "{} matching photo(s) could not be judged for {} and were left out. A face too small \
             or turned too far cannot be read. One analysed before the eye and expression model \
             was on disk can: choose 'Prepare now' in 'Cull Similar Photos' for those photos, or \
             run 'Tag & Describe Photos' with face detection, after \"Download AI models\" in \
             Plug-in Manager.",
            dropped.no_face_state,
            restrictions.expression.describe()
        ));
    }

    let mut hits = order(hits, sort, aesthetic_weight, &rows);
    if sort != SortMode::Relevance && term.is_some() {
        let unscored = hits
            .iter()
            .filter(|h| {
                rows.get(h.photo_id.as_str())
                    .and_then(|m| current_aesthetic(m))
                    .is_none()
            })
            .count();
        if unscored > 0 {
            warnings.push(format!(
                "{unscored} matching photo(s) have no aesthetic score from the current model, so \
                 they come last. Run 'Tag & Describe Photos' on them to score them."
            ));
        }
    }
    hits.truncate(n_results);

    // Whether the browser search page has a picture to show for the photo
    // (`crate::thumbnails`); a stat per result, at most `max_results` of them.
    let lance_root = state.lance_root();
    let results: Vec<Value> = hits
        .into_iter()
        .map(|hit| {
            let m = rows.get(hit.photo_id.as_str());
            let genre = m.and_then(|m| genre_of(m));
            let has_thumbnail = lance_root
                .as_deref()
                .is_some_and(|root| crate::thumbnails::exists(root, &hit.photo_id));
            json!({
                "photo_id": hit.photo_id,
                "uuid": hit.photo_id,
                "distance": hit.distance,
                "aesthetic_score": m.and_then(|m| current_aesthetic(m)),
                "genre": genre,
                "genre_label": genre.and_then(lrg_ml::genre::label_for),
                "has_thumbnail": has_thumbnail,
            })
        })
        .collect();

    let mut response = json!({"results": results});
    if !warnings.is_empty() {
        response["warnings"] = json!(warnings);
        response["warning"] = json!(warnings.join("\n\n"));
    }
    Json(response).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_distance_covers_every_element() {
        // 19 = two full lanes and a remainder.
        let a: Vec<f32> = (0..19).map(|i| i as f32 - 7.5).collect();
        let b: Vec<f32> = (0..19).map(|i| (i * i) as f32 * 0.1).collect();
        let sum = |x: &[f32], y: &[f32]| -> f64 {
            x.iter().zip(y).map(|(x, y)| *x as f64 * *y as f64).sum()
        };
        let want = 1.0 - sum(&a, &b) / (sum(&a, &a) * sum(&b, &b)).sqrt();
        assert!((cosine_distance(&a, &b) - want).abs() < 1e-12);
        assert_eq!(cosine_distance(&a, &[0.0; 19]), 1.0);
    }

    fn row(score: Option<f64>, model: &str, genre: Option<&str>) -> Map<String, Value> {
        let mut m = Map::new();
        if let Some(score) = score {
            m.insert(meta::AESTHETIC_SCORE_FIELD.into(), json!(score));
            m.insert(meta::AESTHETIC_MODEL_FIELD.into(), json!(model));
        }
        if let Some(genre) = genre {
            m.insert(meta::GENRE_FIELD.into(), json!(genre));
        }
        m
    }

    fn hit(id: &str, distance: Option<f64>) -> Hit {
        Hit {
            photo_id: id.into(),
            distance,
        }
    }

    fn ids(hits: &[Hit]) -> Vec<&str> {
        hits.iter().map(|h| h.photo_id.as_str()).collect()
    }

    fn rows_of<'a>(
        data: &'a [(&'static str, Map<String, Value>)],
    ) -> HashMap<&'a str, &'a Map<String, Value>> {
        data.iter().map(|(id, m)| (*id, m)).collect()
    }

    #[test]
    fn a_score_from_another_export_counts_as_none() {
        let current = lrg_ml::aesthetic::MODEL_ID;
        assert_eq!(current_aesthetic(&row(Some(6.5), current, None)), Some(6.5));
        assert_eq!(current_aesthetic(&row(Some(6.5), "another", None)), None);
        assert_eq!(current_aesthetic(&row(None, current, None)), None);
    }

    #[test]
    fn aesthetic_order_puts_the_best_first_and_unscored_last_in_their_order() {
        let c = lrg_ml::aesthetic::MODEL_ID;
        let data = [
            ("a", row(Some(5.0), c, None)),
            ("none1", row(None, c, None)),
            ("b", row(Some(7.0), c, None)),
            ("stale", row(Some(9.0), "another", None)),
            ("c", row(Some(6.0), c, None)),
        ];
        let rows = rows_of(&data);
        let hits = ["a", "none1", "b", "stale", "c"]
            .iter()
            .map(|id| hit(id, None))
            .collect();
        let ordered = order(hits, SortMode::Aesthetic, 0.5, &rows);
        // The other export's 9.0 does not buy "stale" a place at the top.
        assert_eq!(ids(&ordered), ["b", "c", "a", "none1", "stale"]);
    }

    #[test]
    fn relevance_order_is_left_alone() {
        let data = [("a", row(Some(9.0), lrg_ml::aesthetic::MODEL_ID, None))];
        let rows = rows_of(&data);
        let hits = vec![hit("x", Some(0.9)), hit("a", Some(0.95))];
        let ordered = order(hits, SortMode::Relevance, 0.5, &rows);
        assert_eq!(ids(&ordered), ["x", "a"]);
    }

    /// A mix of the two: the weight decides which one wins, and at the extremes
    /// it is exactly one of them.
    #[test]
    fn combined_order_follows_the_weight() {
        let c = lrg_ml::aesthetic::MODEL_ID;
        // `near` matches the term best but is plain; `pretty` matches worst and
        // scores highest.
        let data = [
            ("near", row(Some(4.0), c, None)),
            ("mid", row(Some(6.0), c, None)),
            ("pretty", row(Some(8.0), c, None)),
        ];
        let rows = rows_of(&data);
        let make = || {
            vec![
                hit("near", Some(0.80)),
                hit("mid", Some(0.90)),
                hit("pretty", Some(1.00)),
            ]
        };
        assert_eq!(
            ids(&order(make(), SortMode::Combined, 0.0, &rows)),
            ["near", "mid", "pretty"]
        );
        assert_eq!(
            ids(&order(make(), SortMode::Combined, 1.0, &rows)),
            ["pretty", "mid", "near"]
        );
        // In between the weight decides, by plain arithmetic. Relevance is the
        // distance's position in the result set (near 1, mid 0.5, pretty 0) and
        // aesthetic is (score - 1) / 8 (0.375, 0.625, 0.875):
        //   0.5: near 0.6875, mid 0.5625, pretty 0.4375
        //   0.7: near 0.5625, mid 0.5875, pretty 0.6125
        assert_eq!(
            ids(&order(make(), SortMode::Combined, 0.5, &rows)),
            ["near", "mid", "pretty"]
        );
        assert_eq!(
            ids(&order(make(), SortMode::Combined, 0.7, &rows)),
            ["pretty", "mid", "near"]
        );
    }

    /// A literal match in the title or keywords has no distance and counts as
    /// the most relevant a hit can be.
    #[test]
    fn a_metadata_hit_counts_as_fully_relevant_when_combining() {
        let c = lrg_ml::aesthetic::MODEL_ID;
        let data = [
            ("near", row(Some(6.0), c, None)),
            ("far", row(Some(6.0), c, None)),
            ("literal", row(Some(6.0), c, None)),
        ];
        let rows = rows_of(&data);
        // Equal scores, so relevance decides: the literal match ties with the
        // closest semantic hit (both 1.0, in their search order) and beats the
        // farthest (0.0).
        let hits = vec![
            hit("near", Some(0.80)),
            hit("far", Some(0.90)),
            hit("literal", None),
        ];
        let ordered = order(hits, SortMode::Combined, 0.5, &rows);
        assert_eq!(ids(&ordered), ["near", "literal", "far"]);
    }

    #[test]
    fn restrictions_tell_a_photo_found_short_from_one_that_cannot_be_judged() {
        let c = lrg_ml::aesthetic::MODEL_ID;
        let restrictions = Restrictions {
            min_aesthetic: Some(6.0),
            genres: Some(["macro".to_string()].into_iter().collect()),
            ..Default::default()
        };
        let judge = |score, genre| restrictions.judge(&row(score, c, genre));
        assert_eq!(judge(Some(7.0), Some("macro")), Judgement::Keep);
        assert_eq!(judge(Some(5.0), Some("macro")), Judgement::NoMatch);
        assert_eq!(judge(Some(8.0), Some("street")), Judgement::NoMatch);
        assert_eq!(judge(None, Some("macro")), Judgement::NoScore);
        // Judged on score, passed, and cannot be judged on genre.
        assert_eq!(judge(Some(8.0), None), Judgement::NoGenre);
    }

    #[test]
    fn no_restrictions_keep_everything() {
        let bare = row(None, "any", None);
        assert_eq!(Restrictions::default().judge(&bare), Judgement::Keep);
    }

    fn candidate(id: String, distance: f64, judgement: Judgement) -> (ScoredResult, Judgement) {
        let scored = ScoredResult {
            photo_id: id,
            distance,
        };
        (scored, judgement)
    }

    /// The photos of the wanted genre all sit behind more than `n_results`
    /// closer ones of another genre. Cutting first left none of them.
    #[test]
    fn restrictions_narrow_the_candidates_before_the_list_is_cut() {
        let mut candidates: Vec<_> = (0..50)
            .map(|i| {
                let distance = 0.50 + f64::from(i) * 0.001;
                candidate(format!("other{i}"), distance, Judgement::NoMatch)
            })
            .collect();
        candidates.extend((0..20).rev().map(|i| {
            let distance = 0.60 + f64::from(i) * 0.001;
            candidate(format!("wanted{i}"), distance, Judgement::Keep)
        }));
        // Strictness 0: no relevance cut, so only the list's length limits it.
        let (kept, missed) = select_semantic(candidates, 10, 0);
        let ids: Vec<_> = kept.iter().map(|r| r.photo_id.clone()).collect();
        let closest: Vec<_> = (0..10).map(|i| format!("wanted{i}")).collect();
        assert_eq!(ids, closest);
        assert!(missed.is_empty());
    }

    #[test]
    fn only_unjudgeable_photos_close_enough_to_be_results_are_counted() {
        let candidates = vec![
            candidate("near".into(), 0.50, Judgement::Keep),
            candidate("unscored_near".into(), 0.55, Judgement::NoScore),
            candidate("far".into(), 0.60, Judgement::Keep),
            candidate("unscored_far".into(), 0.90, Judgement::NoScore),
        ];
        let (kept, missed) = select_semantic(candidates, 10, 0);
        assert_eq!(kept.len(), 2);
        assert_eq!(missed, [("unscored_near".to_string(), Judgement::NoScore)]);
    }

    /// Nothing passes because nothing has a genre yet: that has to be said, not
    /// answered with an empty result and no reason.
    #[test]
    fn photos_that_cannot_be_judged_are_counted_when_none_pass() {
        let candidates = (0..5)
            .map(|i| candidate(format!("p{i}"), 0.5, Judgement::NoGenre))
            .collect();
        let (kept, missed) = select_semantic(candidates, 10, 50);
        assert!(kept.is_empty());
        assert_eq!(missed.len(), 5);
    }

    #[test]
    fn sort_names_parse_and_unknown_ones_do_not() {
        assert_eq!(SortMode::parse(" Aesthetic "), Some(SortMode::Aesthetic));
        assert_eq!(SortMode::parse("combined"), Some(SortMode::Combined));
        assert_eq!(SortMode::parse("relevance"), Some(SortMode::Relevance));
        assert_eq!(SortMode::parse("best"), None);
    }
}
