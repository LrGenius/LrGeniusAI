//! Distances between embedding vectors.

/// Cosine distance, `1 - similarity`, in `0..=2`. `None` when a vector has no
/// direction (all zeros), so there is nothing to compare.
///
/// A search runs this over every photo in the catalog. The sums are kept in
/// lanes because the compiler may not reorder a plain float sum, and so could
/// not vectorize it.
pub fn cosine_distance(a: &[f32], b: &[f32]) -> Option<f64> {
    const LANES: usize = 8;
    let (mut dot, mut norm_a, mut norm_b) = ([0f64; LANES], [0f64; LANES], [0f64; LANES]);
    let mut add = |lane: usize, x: f32, y: f32| {
        let (x, y) = (x as f64, y as f64);
        dot[lane] += x * y;
        norm_a[lane] += x * x;
        norm_b[lane] += y * y;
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
    let [dot, norm_a, norm_b] = [dot, norm_a, norm_b].map(|lanes| lanes.iter().sum::<f64>());
    if norm_a == 0.0 || norm_b == 0.0 {
        return None;
    }
    Some(1.0 - (dot / (norm_a.sqrt() * norm_b.sqrt())).clamp(-1.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_depends_on_direction_only() {
        assert_eq!(cosine_distance(&[1.0, 0.0], &[3.0, 0.0]), Some(0.0));
        assert_eq!(cosine_distance(&[1.0, 0.0], &[0.0, 2.0]), Some(1.0));
        assert_eq!(cosine_distance(&[1.0, 0.0], &[-1.0, 0.0]), Some(2.0));
    }

    #[test]
    fn distance_covers_every_element() {
        // 19 = two full lanes and a remainder.
        let a: Vec<f32> = (0..19).map(|i| i as f32 - 7.5).collect();
        let b: Vec<f32> = (0..19).map(|i| (i * i) as f32 * 0.1).collect();
        let sum = |x: &[f32], y: &[f32]| -> f64 {
            x.iter().zip(y).map(|(x, y)| *x as f64 * *y as f64).sum()
        };
        let want = 1.0 - sum(&a, &b) / (sum(&a, &a) * sum(&b, &b)).sqrt();
        assert!((cosine_distance(&a, &b).unwrap() - want).abs() < 1e-12);
    }

    #[test]
    fn a_zero_vector_has_no_distance() {
        assert_eq!(cosine_distance(&[0.0, 0.0], &[1.0, 0.0]), None);
    }
}
