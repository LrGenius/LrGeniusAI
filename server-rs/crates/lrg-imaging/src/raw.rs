//! Camera RAW decoding via `rawler` (the dnglab project) — replaces the
//! Python backend's `rawpy`/LibRaw dependency.
//!
//! Mirrors `utils/image_convert.py::_convert_raw`'s two-tier strategy:
//! prefer the embedded JPEG/bitmap preview (milliseconds) and only fall
//! back to a full per-pixel demosaic when a file has no usable preview.
//! `rawler`'s `preview_image` extracts the big embedded JPEG for the common
//! formats (CR2, CR3, NEF, ARW, RAF, RW2, PEF, DNG); the others have no
//! override and fall through. `thumbnail_image` and `full_image` are kept
//! behind it for the few decoders that only have those.

use image::DynamicImage;
use rawler::decoders::RawDecodeParams;
use rawler::imgop::develop::RawDevelop;
use rawler::rawsource::RawSource;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct RawDecodeError(pub String);

/// An embedded preview shorter than this on its long side is a thumbnail. It
/// would cost sharpness, faces and embeddings their detail, so the sensor data
/// is developed instead.
const MIN_PREVIEW_EDGE: u32 = 1024;

/// A decoded RAW and which way up it belongs.
pub struct DecodedRaw {
    pub image: DynamicImage,
    /// The EXIF orientation `rawler` read from the file. It knows containers a
    /// plain EXIF reader does not (CR3, RAF).
    pub orientation: Option<u16>,
}

/// Decode RAW `data`, preferring an embedded preview and falling back to a
/// full demosaic. Does not apply the orientation: neither path does, so the
/// caller turns the picture once.
pub fn decode_raw(data: &[u8]) -> Result<DecodedRaw, RawDecodeError> {
    let source = RawSource::new_from_slice(data);
    let decoder = rawler::get_decoder(&source).map_err(|e| RawDecodeError(e.to_string()))?;
    let params = RawDecodeParams::default();
    let orientation = decoder
        .raw_metadata(&source, &params)
        .map_err(|e| log::debug!("raw metadata unreadable: {e}"))
        .ok()
        .and_then(|m| m.exif.orientation);
    let done = |image| Ok(DecodedRaw { image, orientation });

    // A preview that cannot be read is no reason to give up on the photo.
    let mut small: Option<DynamicImage> = None;
    type Extract<'a> = &'a dyn Fn() -> rawler::Result<Option<DynamicImage>>;
    let embedded: [(&str, Extract); 3] = [
        ("preview", &|| decoder.preview_image(&source, &params)),
        ("full image", &|| decoder.full_image(&source, &params)),
        ("thumbnail", &|| decoder.thumbnail_image(&source, &params)),
    ];
    for (name, extract) in embedded {
        match extract() {
            Ok(Some(image)) if long_edge(&image) >= MIN_PREVIEW_EDGE => return done(image),
            Ok(Some(image)) => {
                if small
                    .as_ref()
                    .is_none_or(|s| long_edge(s) < long_edge(&image))
                {
                    small = Some(image);
                }
            }
            Ok(None) => {}
            Err(e) => log::debug!("embedded {name} unusable: {e}"),
        }
    }

    match develop(&source, &params) {
        Ok(image) => done(image),
        // Better a small picture than none.
        Err(e) => match small {
            Some(image) => {
                log::warn!("RAW development failed ({e}); using the small embedded preview");
                done(image)
            }
            None => Err(e),
        },
    }
}

fn long_edge(image: &DynamicImage) -> u32 {
    image.width().max(image.height())
}

fn develop(source: &RawSource, params: &RawDecodeParams) -> Result<DynamicImage, RawDecodeError> {
    let raw_image = rawler::decode(source, params).map_err(|e| RawDecodeError(e.to_string()))?;
    RawDevelop::default()
        .develop_intermediate(&raw_image)
        .map_err(|e| RawDecodeError(e.to_string()))?
        .to_dynamic_image()
        .ok_or_else(|| RawDecodeError("demosaic produced no usable image data".to_string()))
}
