use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbaImage};
use slint::{Rgba8Pixel, SharedPixelBuffer};

use crate::i18n::t;

const FILE_NAME: &str = "sinema-background.png";
const MAX_FILE_BYTES: u64 = 24 * 1024 * 1024;
/// Phone cameras go up to 50 megapixels.
const MAX_PIXELS: u64 = 52_000_000;
const MAX_DECODED_BYTES: u64 = MAX_PIXELS * 4;
const MAX_EDGE: u32 = 32_768;
const OUTPUT_EDGE: u32 = 1_920;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundError {
    FileTooLarge,
    ImageTooLarge,
    InvalidImage,
    Io,
}

impl BackgroundError {
    pub fn message(self) -> &'static str {
        match self {
            Self::FileTooLarge => t("Dosya 24 MB sınırını aşıyor."),
            Self::ImageTooLarge => t("Resim 50 megapiksel sınırını aşıyor."),
            Self::InvalidImage => t("Resim dosyası okunamadı."),
            Self::Io => t("Arka plan görseli işlenemedi."),
        }
    }
}

static GENERATION: AtomicU64 = AtomicU64::new(0);
static OPERATIONS: Mutex<()> = Mutex::new(());

pub fn begin_operation() -> u64 {
    GENERATION.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
}

pub fn is_current(generation: u64) -> bool {
    GENERATION.load(Ordering::Acquire) == generation
}

fn operation_guard() -> MutexGuard<'static, ()> {
    OPERATIONS.lock().unwrap_or_else(|error| error.into_inner())
}

fn stored_path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE_NAME)
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, BackgroundError> {
    let file = File::open(path).map_err(|_| BackgroundError::Io)?;
    if file.metadata().map_err(|_| BackgroundError::Io)?.len() > MAX_FILE_BYTES {
        return Err(BackgroundError::FileTooLarge);
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| BackgroundError::Io)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(BackgroundError::FileTooLarge);
    }
    Ok(bytes)
}

/// Decodes, turns the picture upright (camera orientation tag) and scales it down.
fn decode(bytes: &[u8]) -> Result<RgbaImage, BackgroundError> {
    let format = image::guess_format(bytes).map_err(|_| BackgroundError::InvalidImage)?;
    let dimensions = ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .map_err(|_| BackgroundError::InvalidImage)?;
    let (width, height) = dimensions;
    if width == 0
        || height == 0
        || width > MAX_EDGE
        || height > MAX_EDGE
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err(BackgroundError::ImageTooLarge);
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    limits.max_alloc = Some(MAX_PIXELS * 6);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|_| BackgroundError::InvalidImage)?;
    // `from_decoder` does not apply `max_alloc` to its output buffer: 16-bit pictures need twice
    // the memory for the same dimensions.
    if decoder.total_bytes() > MAX_DECODED_BYTES {
        return Err(BackgroundError::InvalidImage);
    }
    let orientation = decoder.orientation().ok();
    let mut image =
        DynamicImage::from_decoder(decoder).map_err(|_| BackgroundError::InvalidImage)?;
    if image.width().max(image.height()) > OUTPUT_EDGE {
        image = image.thumbnail(OUTPUT_EDGE, OUTPUT_EDGE);
    }
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    Ok(image.into_rgba8())
}

fn encode(image: &RgbaImage) -> Result<Vec<u8>, BackgroundError> {
    let mut bytes = Cursor::new(Vec::new());
    image
        .write_to(&mut bytes, ImageFormat::Png)
        .map_err(|_| BackgroundError::Io)?;
    Ok(bytes.into_inner())
}

fn to_pixels(image: RgbaImage) -> SharedPixelBuffer<Rgba8Pixel> {
    let (width, height) = image.dimensions();
    let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    for (target, source) in pixels.make_mut_slice().iter_mut().zip(image.pixels()) {
        *target = Rgba8Pixel::new(source[0], source[1], source[2], source[3]);
    }
    pixels
}

fn replace_stored(data_dir: &Path, bytes: &[u8], generation: u64) -> Result<(), BackgroundError> {
    fs::create_dir_all(data_dir).map_err(|_| BackgroundError::Io)?;
    let target = stored_path(data_dir);
    let temp = data_dir.join(format!(
        "sinema-background-{}-{generation}.tmp",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|_| BackgroundError::Io)?;
    if file.write_all(bytes).is_err() || file.sync_all().is_err() {
        let _ = fs::remove_file(&temp);
        return Err(BackgroundError::Io);
    }
    drop(file);

    // Replaces the old picture in one step, so a crash leaves either the old or the new one.
    if fs::rename(&temp, &target).is_err() {
        let _ = fs::remove_file(&temp);
        return Err(BackgroundError::Io);
    }
    Ok(())
}

pub fn store_selected(
    source: &Path,
    data_dir: &Path,
    generation: u64,
) -> Result<Option<SharedPixelBuffer<Rgba8Pixel>>, BackgroundError> {
    let _operation = operation_guard();
    if !is_current(generation) {
        return Ok(None);
    }
    let bytes = read_bounded(source)?;
    let image = decode(&bytes)?;
    let encoded = encode(&image)?;
    if encoded.len() as u64 > MAX_FILE_BYTES {
        return Err(BackgroundError::FileTooLarge);
    }
    if !is_current(generation) {
        return Ok(None);
    }
    replace_stored(data_dir, &encoded, generation)?;
    Ok(Some(to_pixels(image)))
}

pub fn restore(
    data_dir: &Path,
    generation: u64,
) -> Result<Option<SharedPixelBuffer<Rgba8Pixel>>, BackgroundError> {
    let _operation = operation_guard();
    if !is_current(generation) {
        return Ok(None);
    }
    let path = stored_path(data_dir);
    if !path.exists() {
        return Ok(None);
    }
    read_bounded(&path)
        .and_then(|bytes| decode(&bytes))
        .map(to_pixels)
        .map(Some)
}

pub fn remove(data_dir: &Path, generation: u64) -> Result<bool, BackgroundError> {
    let _operation = operation_guard();
    if !is_current(generation) {
        return Ok(false);
    }
    match fs::remove_file(stored_path(data_dir)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(_) => Err(BackgroundError::Io),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Other tests in this process start operations of their own, so a call can be superseded
    /// (`Ok(None)`) at any moment: ask again.
    fn store(
        source: &Path,
        data_dir: &Path,
    ) -> Result<SharedPixelBuffer<Rgba8Pixel>, BackgroundError> {
        loop {
            if let Some(pixels) = store_selected(source, data_dir, begin_operation())? {
                return Ok(pixels);
            }
        }
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = RgbaImage::from_pixel(width, height, image::Rgba([120, 80, 40, 255]));
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    fn blank_png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image::GrayImage::new(width, height)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    #[test]
    fn stored_image_restores_scaled_and_bad_selections_leave_it_unchanged() {
        let source_dir = tempfile::tempdir().unwrap();
        let data_dir = tempfile::tempdir().unwrap();
        let source = source_dir.path().join("picked.png");
        fs::write(&source, png(2_400, 1_200)).unwrap();

        let selected = store(&source, data_dir.path()).unwrap();
        assert_eq!((selected.width(), selected.height()), (1_920, 960));
        let stored_before = fs::read(stored_path(data_dir.path())).unwrap();

        let broken = source_dir.path().join("broken.png");
        fs::write(&broken, b"not an image").unwrap();
        assert!(matches!(
            store(&broken, data_dir.path()),
            Err(BackgroundError::InvalidImage)
        ));
        assert_eq!(
            fs::read(stored_path(data_dir.path())).unwrap(),
            stored_before
        );

        let oversized = source_dir.path().join("oversized.png");
        File::create(&oversized)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        assert!(matches!(
            store(&oversized, data_dir.path()),
            Err(BackgroundError::FileTooLarge)
        ));
        assert_eq!(
            fs::read(stored_path(data_dir.path())).unwrap(),
            stored_before
        );

        let restored = loop {
            if let Some(pixels) = restore(data_dir.path(), begin_operation()).unwrap() {
                break pixels;
            }
        };
        assert_eq!((restored.width(), restored.height()), (1_920, 960));

        while !remove(data_dir.path(), begin_operation()).unwrap() {}
        let generation = begin_operation();
        assert!(restore(data_dir.path(), generation).unwrap().is_none());
    }

    #[test]
    fn camera_orientation_is_applied() {
        let mut jpeg = Cursor::new(Vec::new());
        image::RgbImage::from_pixel(80, 40, image::Rgb([120, 80, 40]))
            .write_to(&mut jpeg, ImageFormat::Jpeg)
            .unwrap();
        let jpeg = jpeg.into_inner();
        // APP1 with one EXIF tag: orientation 6 (turn 90 degrees clockwise).
        let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01".to_vec();
        exif.extend_from_slice(b"\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0");
        let mut turned = jpeg[..2].to_vec();
        turned.extend_from_slice(&[0xff, 0xe1]);
        turned.extend_from_slice(&(exif.len() as u16 + 2).to_be_bytes());
        turned.extend_from_slice(&exif);
        turned.extend_from_slice(&jpeg[2..]);
        assert_eq!(decode(&jpeg).unwrap().dimensions(), (80, 40));
        assert_eq!(decode(&turned).unwrap().dimensions(), (40, 80));
    }

    #[test]
    fn deep_colour_picture_over_the_memory_limit_is_rejected() {
        let mut bytes = Cursor::new(Vec::new());
        image::ImageBuffer::<image::Rgba<u16>, _>::new(6_000, 5_000)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        assert_eq!(
            decode(&bytes.into_inner()).unwrap_err(),
            BackgroundError::InvalidImage
        );
    }

    #[test]
    fn oversized_pixel_dimensions_are_rejected_before_decode() {
        assert_eq!(
            decode(&blank_png(8_000, 7_000)).unwrap_err(),
            BackgroundError::ImageTooLarge
        );
        assert_eq!(
            decode(&blank_png(40_000, 1)).unwrap_err(),
            BackgroundError::ImageTooLarge
        );
    }
}
