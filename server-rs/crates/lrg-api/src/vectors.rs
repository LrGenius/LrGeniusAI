//! Embedding distances as the routes rank by them.

/// [`lrg_analysis::vectors::cosine_distance`], with a vector that has no
/// direction counted as unrelated.
pub(crate) fn cosine_distance(a: &[f32], b: &[f32]) -> f64 {
    lrg_analysis::vectors::cosine_distance(a, b).unwrap_or(1.0)
}
