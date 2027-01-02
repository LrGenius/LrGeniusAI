//! Distances between embedding vectors.

/// Cosine distance, `1 - similarity`, in `0..=2`. `None` when a vector has no
/// direction (all zeros), so there is nothing to compare.
pub fn cosine_distance(a: &[f32], b: &[f32]) -> Option<f64> {
    cosine_distance_with_norms(a, norm(a), b, norm(b))
}

/// [`cosine_distance`] for a caller that compares many vectors with each other
/// and computes each [`norm`] once. Gives bit for bit the same result.
pub fn cosine_distance_with_norms(a: &[f32], norm_a: f64, b: &[f32], norm_b: f64) -> Option<f64> {
    if norm_a == 0.0 || norm_b == 0.0 {
        return None;
    }
    Some(1.0 - (dot(a, b) / (norm_a * norm_b)).clamp(-1.0, 1.0))
}

/// The length (L2 norm) of a vector.
pub fn norm(v: &[f32]) -> f64 {
    dot(v, v).sqrt()
}

/// A search runs this over every photo in the catalog. The sum is kept in
/// lanes because the compiler may not reorder a plain float sum, and so could
/// not vectorize it.
fn dot(a: &[f32], b: &[f32]) -> f64 {
    const LANES: usize = 8;
    let common = a.len().min(b.len());
    let (xs, x_rest) = a[..common].as_chunks::<LANES>();
    let (ys, y_rest) = b[..common].as_chunks::<LANES>();
    let mut lanes = [0f64; LANES];
    for (x, y) in xs.iter().zip(ys) {
        for lane in 0..LANES {
            lanes[lane] += x[lane] as f64 * y[lane] as f64;
        }
    }
    let rest: f64 = x_rest
        .iter()
        .zip(y_rest)
        .map(|(x, y)| *x as f64 * *y as f64)
        .sum();
    lanes.iter().sum::<f64>() + rest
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
