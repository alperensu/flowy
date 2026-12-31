use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use image::{ImageFormat, ImageReader, RgbaImage, imageops};
use slint::{Rgba8Pixel, SharedPixelBuffer};

use crate::i18n::t;

const FILE_NAME: &str = "sinema-background.png";
const MAX_FILE_BYTES: u64 = 24 * 1024 * 1024;
const MAX_PIXELS: u64 = 20_000_000;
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
            Self::ImageTooLarge => t("Resim 20 megapiksel sınırını aşıyor."),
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
    if file
        .metadata()
        .map_err(|_| BackgroundError::Io)?
        .len()
        > MAX_FILE_BYTES
    {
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
    limits.max_alloc = Some(MAX_PIXELS * 8);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    reader
        .decode()
        .map(|image| image.into_rgba8())
        .map_err(|_| BackgroundError::InvalidImage)
}

fn encode_scaled(image: RgbaImage) -> Result<(RgbaImage, Vec<u8>), BackgroundError> {
    let (width, height) = image.dimensions();
    let scaled = if width.max(height) > OUTPUT_EDGE {
        imageops::thumbnail(&image, OUTPUT_EDGE, OUTPUT_EDGE)
    } else {
        image
    };
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(scaled.clone())
        .write_to(&mut bytes, ImageFormat::Png)
        .map_err(|_| BackgroundError::Io)?;
    Ok((scaled, bytes.into_inner()))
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
    let backup = data_dir.join(format!(
        "sinema-background-{}-{generation}.bak",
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

    let had_previous = target.exists();
    if had_previous && fs::rename(&target, &backup).is_err() {
        let _ = fs::remove_file(&temp);
        return Err(BackgroundError::Io);
    }
    if fs::rename(&temp, &target).is_err() {
        if had_previous {
            let _ = fs::rename(&backup, &target);
        }
        let _ = fs::remove_file(&temp);
        return Err(BackgroundError::Io);
    }
    if had_previous {
        let _ = fs::remove_file(backup);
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
    let (image, encoded) = encode_scaled(decode(&bytes)?)?;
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

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = RgbaImage::from_pixel(width, height, image::Rgba([120, 80, 40, 255]));
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    fn bmp_header(width: i32, height: i32) -> Vec<u8> {
        let mut bytes = vec![0; 54];
        bytes[0..2].copy_from_slice(b"BM");
        bytes[2..6].copy_from_slice(&54u32.to_le_bytes());
        bytes[10..14].copy_from_slice(&54u32.to_le_bytes());
        bytes[14..18].copy_from_slice(&40u32.to_le_bytes());
        bytes[18..22].copy_from_slice(&width.to_le_bytes());
        bytes[22..26].copy_from_slice(&height.to_le_bytes());
        bytes[26..28].copy_from_slice(&1u16.to_le_bytes());
        bytes[28..30].copy_from_slice(&24u16.to_le_bytes());
        bytes
    }

    #[test]
    fn stored_image_restores_scaled_and_bad_selections_leave_it_unchanged() {
        let _guard = TEST_LOCK.lock().unwrap();
        let source_dir = tempfile::tempdir().unwrap();
        let data_dir = tempfile::tempdir().unwrap();
        let source = source_dir.path().join("picked.png");
        fs::write(&source, png(2_400, 1_200)).unwrap();

        let generation = begin_operation();
        let selected = store_selected(&source, data_dir.path(), generation)
            .unwrap()
            .unwrap();
        assert_eq!((selected.width(), selected.height()), (1_920, 960));
        let stored_before = fs::read(stored_path(data_dir.path())).unwrap();

        let broken = source_dir.path().join("broken.png");
        fs::write(&broken, b"not an image").unwrap();
        let generation = begin_operation();
        assert!(matches!(
            store_selected(&broken, data_dir.path(), generation),
            Err(BackgroundError::InvalidImage)
        ));
        assert_eq!(fs::read(stored_path(data_dir.path())).unwrap(), stored_before);

        let oversized = source_dir.path().join("oversized.png");
        File::create(&oversized)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        let generation = begin_operation();
        assert!(matches!(
            store_selected(&oversized, data_dir.path(), generation),
            Err(BackgroundError::FileTooLarge)
        ));
        assert_eq!(fs::read(stored_path(data_dir.path())).unwrap(), stored_before);

        let generation = begin_operation();
        let restored = restore(data_dir.path(), generation).unwrap().unwrap();
        assert_eq!((restored.width(), restored.height()), (1_920, 960));

        let generation = begin_operation();
        assert!(remove(data_dir.path(), generation).unwrap());
        let generation = begin_operation();
        assert!(restore(data_dir.path(), generation).unwrap().is_none());
    }

    #[test]
    fn oversized_pixel_dimensions_are_rejected_before_decode() {
        let _guard = TEST_LOCK.lock().unwrap();
        let data_dir = tempfile::tempdir().unwrap();
        let source_dir = tempfile::tempdir().unwrap();
        let source = source_dir.path().join("oversized-dimensions.bmp");
        fs::write(&source, bmp_header(5_000, 5_000)).unwrap();
        let generation = begin_operation();
        assert!(matches!(
            store_selected(&source, data_dir.path(), generation),
            Err(BackgroundError::ImageTooLarge)
        ));
        assert!(!stored_path(data_dir.path()).exists());
    }
}
