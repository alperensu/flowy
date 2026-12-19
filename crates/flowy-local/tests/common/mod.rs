//! Generated fixtures: tiny valid audio files built in code (no recorded audio).
#![allow(dead_code)]

use std::fs;
use std::io::Cursor;
use std::path::Path;

use flowy_local::LocalLibrary;
use flowy_store::Store;
use lofty::config::WriteOptions;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::tag::{Accessor, ItemKey, Tag, TagExt, TagType};

pub struct Env {
    pub _dir: tempfile::TempDir,
    pub root: std::path::PathBuf,
    pub lib: LocalLibrary,
}

pub fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("müzik");
    fs::create_dir_all(&root).unwrap();
    let store = Store::open_in_memory().unwrap();
    let lib = LocalLibrary::new(store, dir.path().join("kapaklar"));
    Env {
        _dir: dir,
        root,
        lib,
    }
}

/// 0.1 s of 8 kHz mono silence.
pub fn wav_bytes() -> Vec<u8> {
    let data_len: u32 = 1600;
    let mut v = Vec::new();
    v.extend(b"RIFF");
    v.extend((36 + data_len).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(8000u32.to_le_bytes());
    v.extend(16000u32.to_le_bytes());
    v.extend(2u16.to_le_bytes());
    v.extend(16u16.to_le_bytes());
    v.extend(b"data");
    v.extend(data_len.to_le_bytes());
    v.extend(vec![0u8; data_len as usize]);
    v
}

/// Ten silent MPEG-1 Layer III frames (128 kbit/s, 44.1 kHz).
pub fn mp3_bytes() -> Vec<u8> {
    let mut v = Vec::new();
    for _ in 0..10 {
        v.extend([0xFF, 0xFB, 0x90, 0x00]);
        v.extend(vec![0u8; 413]);
    }
    v
}

/// FLAC with only a STREAMINFO block (44.1 kHz, stereo, 16 bit, 1 s).
pub fn flac_bytes() -> Vec<u8> {
    let mut v = Vec::new();
    v.extend(b"fLaC");
    v.extend([0x80, 0, 0, 34]);
    v.extend(4096u16.to_be_bytes());
    v.extend(4096u16.to_be_bytes());
    v.extend([0, 0, 0]);
    v.extend([0, 0, 0]);
    let packed: u64 = (44100u64 << 44) | (1u64 << 41) | (15u64 << 36) | 44100;
    v.extend(packed.to_be_bytes());
    v.extend([0u8; 16]);
    v
}

pub fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 251) as u8, (y % 241) as u8, 9])
    });
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

pub struct Meta<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    pub album: &'a str,
    pub track: u32,
    pub cover: Option<Vec<u8>>,
}

pub fn write_tags(path: &Path, tag_type: TagType, meta: &Meta) {
    let mut tag = Tag::new(tag_type);
    tag.set_title(meta.title.to_string());
    tag.set_artist(meta.artist.to_string());
    tag.set_album(meta.album.to_string());
    tag.set_track(meta.track);
    tag.insert_text(ItemKey::AlbumArtist, meta.artist.to_string());
    if let Some(data) = &meta.cover {
        tag.push_picture(
            Picture::unchecked(data.clone())
                .pic_type(PictureType::CoverFront)
                .mime_type(MimeType::Png)
                .build(),
        );
    }
    tag.save_to_path(path, WriteOptions::default()).unwrap();
}

pub fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

pub fn tagged_mp3(root: &Path, rel: &str, meta: &Meta) {
    put(root, rel, &mp3_bytes());
    write_tags(&root.join(rel), TagType::Id3v2, meta);
}

pub fn tagged_flac(root: &Path, rel: &str, meta: &Meta) {
    put(root, rel, &flac_bytes());
    write_tags(&root.join(rel), TagType::VorbisComments, meta);
}
