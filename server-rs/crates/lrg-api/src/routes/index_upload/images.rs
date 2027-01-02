//! Reading a photo's file and turning it into the working copy every later
//! stage reads.

use std::sync::Arc;
use std::time::Instant;

use lrg_imaging::convert::{normalize_image_bytes, UnsupportedImageError};
use lrg_imaging::location::LocationTags;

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
    pub(super) fn len(&self) -> usize {
        match self {
            ImageSource::Loaded(v) => v.len(),
            ImageSource::Paths(v) => v.len(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Splits the source into one independently loadable item per photo.
    ///
    /// Consuming, and per-photo rather than indexed, because the loading is no
    /// longer a `&mut self` loop: several photos are read and normalised at
    /// once, which cannot be expressed while one borrow of the whole source is
    /// held across every await.
    pub(super) fn into_pending(self) -> Vec<PendingImage> {
        match self {
            ImageSource::Loaded(images) => images.into_iter().map(PendingImage::Loaded).collect(),
            ImageSource::Paths(paths) => paths.into_iter().map(PendingImage::Path).collect(),
        }
    }
}

/// What normalising one photo produces: the JPEG every later stage reads, the
/// name to report it under, and whatever the original said about where it was
/// taken before the conversion dropped its metadata.
pub(super) type NormalizedImage = (Vec<u8>, String, Option<LocationTags>, Option<FullSource>);

/// Where a photo's full-size original can be had again, for measuring focus
/// on the faces found on its working copy.
///
/// Faces are detected on the ≤2048 px working copy, where an eye in a
/// half-length portrait is a dozen pixels and carries no sign of where the
/// focus landed. The face step decodes this — only for a photo that turned out
/// to have faces — and re-measures eye and face focus on it
/// (`lrg_ml::faces::refine_focus`).
pub(super) enum FullSource {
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
pub(super) static FULL_DECODES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

/// One photo's bytes, or where to find them.
pub(super) enum PendingImage {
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
pub(super) fn decode_concurrency() -> usize {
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
pub(super) async fn load_and_normalize(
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

/// The full-size, upright original as RGB8.
pub(super) fn decode_full(source: FullSource) -> Result<(Vec<u8>, usize, usize), String> {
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

#[cfg(test)]
mod image_source_tests {
    use super::*;
    use futures_util::StreamExt;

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
