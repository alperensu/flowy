//! Embedded cover → bounded JPEG thumbnail in the app cache directory.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageReader, Limits};
use sha2::{Digest, Sha256};

use crate::tags::MAX_COVER_BYTES;

/// Longest side of the stored thumbnail.
pub const THUMB_MAX_PX: u32 = flowy_store::LOCAL_COVER_MAX_PX;
/// Largest input picture (pixels).
pub const MAX_INPUT_PIXELS: u64 = 16_000_000;
const JPEG_QUALITY: u8 = 85;
const DECODE_ALLOC_LIMIT: u64 = 96 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCover {
    pub key: String,
    pub width: u32,
    pub height: u32,
    pub byte_count: u64,
}

/// Path of a stored thumbnail. `key` must be a key this module produced (hex).
pub fn cover_path(cache_dir: &Path, key: &str) -> Option<PathBuf> {
    (key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| cache_dir.join(format!("{key}.jpg")))
}

fn key_of(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Dimensions straight from a PNG header, before any decoder (and its metadata chunks) runs.
fn png_header_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    const SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
    if data.len() < 24 || &data[..8] != SIG || &data[12..16] != b"IHDR" {
        return None;
    }
    Some((
        u32::from_be_bytes(data[16..20].try_into().ok()?),
        u32::from_be_bytes(data[20..24].try_into().ok()?),
    ))
}

fn limits_for(w: u32, h: u32) -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(w);
    limits.max_image_height = Some(h);
    limits.max_alloc = Some(DECODE_ALLOC_LIMIT);
    limits
}

/// A reader with the memory budget applied from the very first read.
fn reader(data: &[u8], w: u32, h: u32) -> anyhow::Result<ImageReader<Cursor<&[u8]>>> {
    let mut rd = ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    rd.limits(limits_for(w, h));
    Ok(rd)
}

/// Decodes `data` within the limits and writes `<cache_dir>/<key>.jpg` (skipped when it already
/// exists). The same picture on many tracks yields one file.
pub(crate) fn store_cover(data: &[u8], cache_dir: &Path) -> anyhow::Result<StoredCover> {
    if data.is_empty() || data.len() > MAX_COVER_BYTES {
        bail!("kapak boyutu sınır dışı");
    }
    // Pixel budget from the header alone where we can read it ourselves.
    let (w, h) = match png_header_dimensions(data) {
        Some(d) => d,
        None => reader(data, 16_384, 16_384)?
            .into_dimensions()
            .context("kapak okunamadı")?,
    };
    if u64::from(w) * u64::from(h) > MAX_INPUT_PIXELS {
        bail!("kapak çözünürlüğü sınır dışı");
    }
    let key = key_of(data);
    let path = cover_path(cache_dir, &key).context("kapak anahtarı")?;
    if path.is_file() {
        let (tw, th) = ImageReader::open(&path)?
            .with_guessed_format()?
            .into_dimensions()?;
        let byte_count = fs::metadata(&path)?.len();
        return Ok(StoredCover {
            key,
            width: tw,
            height: th,
            byte_count,
        });
    }
    let img = reader(data, w, h)?.decode().context("kapak çözülemedi")?;
    let img = if img.width() > THUMB_MAX_PX || img.height() > THUMB_MAX_PX {
        img.thumbnail(THUMB_MAX_PX, THUMB_MAX_PX)
    } else {
        img
    };
    let rgb = DynamicImage::ImageRgb8(img.to_rgb8());
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, JPEG_QUALITY)
        .encode_image(&rgb)
        .context("kapak kodlanamadı")?;
    fs::create_dir_all(cache_dir)?;
    let tmp = cache_dir.join(format!("{key}.{}.tmp", uuid::Uuid::new_v4().simple()));
    fs::write(&tmp, &bytes)?;
    if let Err(e) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        // A parallel worker may have finished the same file first.
        if !path.is_file() {
            return Err(e.into());
        }
    }
    Ok(StoredCover {
        key,
        width: rgb.width(),
        height: rgb.height(),
        byte_count: bytes.len() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 7])
        });
        let mut out = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn large_cover_is_scaled_down_and_deduplicated() {
        let dir = tempfile::tempdir().unwrap();
        let data = png(1200, 600);
        let a = store_cover(&data, dir.path()).unwrap();
        assert_eq!((a.width, a.height), (512, 256));
        let b = store_cover(&data, dir.path()).unwrap();
        assert_eq!(a, b);
        assert!(cover_path(dir.path(), &a.key).unwrap().is_file());
    }

    #[test]
    fn small_cover_is_not_upscaled() {
        let dir = tempfile::tempdir().unwrap();
        let c = store_cover(&png(64, 48), dir.path()).unwrap();
        assert_eq!((c.width, c.height), (64, 48));
    }

    #[test]
    fn a_png_header_claiming_huge_dimensions_is_refused_before_decoding() {
        let dir = tempfile::tempdir().unwrap();
        let mut data = png(8, 8);
        data[16..20].copy_from_slice(&100_000u32.to_be_bytes());
        data[20..24].copy_from_slice(&100_000u32.to_be_bytes());
        let err = store_cover(&data, dir.path()).unwrap_err().to_string();
        assert!(err.contains("çözünürlüğü"), "{err}");
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    }

    #[test]
    fn garbage_and_oversized_input_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(store_cover(b"not an image", dir.path()).is_err());
        assert!(store_cover(&vec![0u8; MAX_COVER_BYTES + 1], dir.path()).is_err());
        assert!(cover_path(dir.path(), "../x").is_none());
    }
}
