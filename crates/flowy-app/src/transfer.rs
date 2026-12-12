//! Yerel JSON ayar dosyası ve çalma listesi dışa aktarımı.
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, bail, ensure};
use flowy_plugin_api::Track;
use flowy_store::Store;
use serde::{Deserialize, Serialize};

use crate::display_prefs::{self, DisplayPrefs};
use crate::{keys, prefs};

const VERSION: u32 = 1;
const MAX_SETTINGS_BYTES: u64 = 64 * 1024;
static PICKING: AtomicBool = AtomicBool::new(false);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsFile {
    version: u32,
    display: DisplayPrefs,
    motion: u8,
    follow_system: bool,
    transparency: bool,
    backdrop: String,
    accent: String,
    text_scale: u32,
    compact: bool,
    cover_round: u8,
    cover_background: bool,
    image_cache: String,
    preload: bool,
    restore_queue: bool,
    pause_on_mute: bool,
    volume_step: u32,
    chords_panel: bool,
    chords_instrument: i32,
    crossfade_ms: u32,
    normalize: bool,
    titlebar: String,
}

impl SettingsFile {
    fn read_store(store: &Store) -> Self {
        let p = crate::pages::settings::load_ui_prefs(store);
        Self {
            version: VERSION,
            display: p.display,
            motion: p.perf.motion,
            follow_system: p.follow_system,
            transparency: p.perf.transparency,
            backdrop: crate::pages::settings::backdrop_value(p.perf.backdrop).into(),
            accent: if prefs::accent_index(&p.accent) == 0 {
                "cover".into()
            } else {
                p.accent
            },
            text_scale: p.text_scale,
            compact: p.compact,
            cover_round: p.cover_round,
            cover_background: p.perf.cover_background,
            image_cache: p.perf.image_cache.as_str().into(),
            preload: p.perf.preload,
            restore_queue: p.restore_queue,
            pause_on_mute: p.pause_on_mute,
            volume_step: p.volume_step,
            chords_panel: p.chords_panel,
            chords_instrument: p.chords_instrument,
            crossfade_ms: store
                .get::<u32>(crate::pages::settings::CROSSFADE_KEY)
                .unwrap_or(0)
                .min(12_000),
            normalize: store
                .get(crate::pages::settings::NORMALIZE_KEY)
                .unwrap_or(false),
            titlebar: if crate::titlebar::uses_flowy_bar(
                store.get::<String>(keys::TITLEBAR).as_deref(),
            ) {
                "flowy"
            } else {
                "windows"
            }
            .into(),
        }
    }

    fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            self.version == VERSION,
            "Desteklenmeyen ayar dosyası sürümü"
        );
        ensure!(
            self.motion <= 3
                && matches!(self.backdrop.as_str(), "none" | "mica" | "acrylic")
                && (self.accent == "cover" || prefs::accent_index(&self.accent) > 0)
                && matches!(self.text_scale, 90 | 100 | 110 | 120)
                && self.cover_round <= 2
                && matches!(self.image_cache.as_str(), "small" | "medium" | "large")
                && matches!(self.volume_step, 2 | 5 | 10)
                && (0..=2).contains(&self.chords_instrument)
                && self.crossfade_ms <= 12_000
                && matches!(self.titlebar.as_str(), "flowy" | "windows"),
            "Ayar dosyasında geçersiz değer var"
        );
        Ok(())
    }

    fn write_store(&self, store: &Store) -> anyhow::Result<()> {
        self.validate()?;
        use serde_json::json;
        store.set_settings(&[
            (display_prefs::KEY, json!(self.display)),
            (keys::MOTION_LEVEL, json!(self.motion)),
            (keys::MOTION_FOLLOW_SYSTEM, json!(self.follow_system)),
            (keys::TRANSPARENCY, json!(self.transparency)),
            (keys::BACKDROP, json!(self.backdrop)),
            (keys::ACCENT, json!(self.accent)),
            (keys::TEXT_SCALE, json!(self.text_scale)),
            (keys::COMPACT, json!(self.compact)),
            (keys::COVER_ROUND, json!(self.cover_round)),
            (keys::COVER_BACKGROUND, json!(self.cover_background)),
            (keys::IMAGE_CACHE, json!(self.image_cache)),
            (
                keys::PRELOAD,
                json!(if self.preload { "on" } else { "off" }),
            ),
            (keys::RESTORE_QUEUE, json!(self.restore_queue)),
            (keys::PAUSE_ON_MUTE, json!(self.pause_on_mute)),
            (keys::VOLUME_STEP, json!(self.volume_step)),
            (keys::CHORDS_PANEL, json!(self.chords_panel)),
            (keys::CHORDS_INSTRUMENT, json!(self.chords_instrument)),
            (
                crate::pages::settings::CROSSFADE_KEY,
                json!(self.crossfade_ms),
            ),
            (crate::pages::settings::NORMALIZE_KEY, json!(self.normalize)),
            (keys::TITLEBAR, json!(self.titlebar)),
        ])
    }
}

pub(crate) fn import_settings(path: &Path, store: &Store) -> anyhow::Result<()> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_SETTINGS_BYTES,
        "Ayar dosyası çok büyük"
    );
    let settings: SettingsFile = serde_json::from_slice(&bytes).context("Geçersiz ayar dosyası")?;
    settings.write_store(store)
}

pub(crate) fn export_settings(path: &Path, store: &Store) -> anyhow::Result<()> {
    let settings = SettingsFile::read_store(store);
    settings.validate()?;
    save(path, &serde_json::to_vec_pretty(&settings)?)
}

#[derive(Clone, Copy)]
pub(crate) enum PlaylistFormat {
    M3u8,
    Json,
}

impl PlaylistFormat {
    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::M3u8 => "m3u8",
            Self::Json => "json",
        }
    }
}

pub(crate) fn export_playlist(
    path: &Path,
    title: &str,
    tracks: &[Track],
    format: PlaylistFormat,
) -> anyhow::Result<()> {
    let bytes = match format {
        PlaylistFormat::M3u8 => m3u8(tracks)?.into_bytes(),
        PlaylistFormat::Json => {
            let tracks: Vec<_> = tracks
                .iter()
                .map(|track| {
                    serde_json::json!({
                        "provider": track.provider, "id": track.id, "title": track.title,
                        "artists": track.artists.iter().map(|a| &a.name).collect::<Vec<_>>(),
                        "album": track.album.as_ref().map(|album| &album.name),
                        "duration_ms": track.duration_ms,
                    })
                })
                .collect();
            serde_json::to_vec_pretty(
                &serde_json::json!({"version": VERSION, "title": title, "tracks": tracks}),
            )?
        }
    };
    save(path, &bytes)
}

fn m3u8(tracks: &[Track]) -> anyhow::Result<String> {
    use std::fmt::Write as _;
    let mut out = String::from("#EXTM3U\n");
    for track in tracks {
        if track.provider != flowy_ytmusic::PROVIDER_ID
            || track.id.is_empty()
            || !track
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            bail!("Bir parçanın M3U8 için kullanılabilir bağlantısı yok");
        }
        let seconds = track
            .duration_ms
            .map_or_else(|| "-1".into(), |ms| (ms / 1000).to_string());
        let mut label = track
            .artists
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if !label.is_empty() {
            label.push_str(" - ");
        }
        label.push_str(&track.title);
        label.retain(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}'));
        writeln!(
            out,
            "#EXTINF:{seconds},{label}\nhttps://music.youtube.com/watch?v={}",
            track.id
        )?;
    }
    Ok(out)
}

fn save(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let parent = path.parent().context("Dosya klasörü yok")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub(crate) fn select_file(
    write: bool,
    ext: &'static str,
    suggestion: &'static str,
    done: impl FnOnce(anyhow::Result<Option<PathBuf>>) + Send + 'static,
) {
    if PICKING.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Err(e) = std::thread::Builder::new()
        .name("flowy-file-picker".into())
        .spawn(move || {
            let selected = pick(write, ext, suggestion);
            PICKING.store(false, Ordering::Release);
            done(selected);
        })
    {
        PICKING.store(false, Ordering::Release);
        crate::warn(e);
    }
}

#[cfg(windows)]
fn pick(write: bool, ext: &str, suggestion: &str) -> anyhow::Result<Option<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST,
        OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    let filter: Vec<_> = format!("{} dosyası\0*.{ext}\0\0", ext.to_uppercase())
        .encode_utf16()
        .collect();
    let extension: Vec<_> = ext.encode_utf16().chain([0]).collect();
    let mut path = vec![0u16; 32768];
    if write {
        for (out, ch) in path.iter_mut().zip(suggestion.encode_utf16()) {
            *out = ch;
        }
    }
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as u32,
        lpstrDefExt: extension.as_ptr(),
        Flags: OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST
            | if write {
                OFN_OVERWRITEPROMPT
            } else {
                OFN_FILEMUSTEXIST
            },
        ..Default::default()
    };
    // SAFETY: Dialog fields reference live, NUL-terminated UTF-16 buffers.
    let ok = unsafe {
        if write {
            GetSaveFileNameW(&mut dialog)
        } else {
            GetOpenFileNameW(&mut dialog)
        }
    };
    if ok == 0 {
        // SAFETY: reads this thread's last common-dialog error.
        let error = unsafe { CommDlgExtendedError() };
        ensure!(error == 0, "Dosya seçici açılamadı ({error})");
        return Ok(None);
    }
    let len = path.iter().position(|ch| *ch == 0).unwrap_or(path.len());
    Ok(Some(std::ffi::OsString::from_wide(&path[..len]).into()))
}

#[cfg(not(windows))]
fn pick(_: bool, _: &str, _: &str) -> anyhow::Result<Option<PathBuf>> {
    bail!("Yerel dosya seçimi Windows gerektirir")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_reject_unknown_fields_and_restore_defaults() {
        let store = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        export_settings(&path, &store).unwrap();
        store.set(keys::MOTION_LEVEL, &0).unwrap();
        import_settings(&path, &store).unwrap();
        assert_eq!(store.get::<u8>(keys::MOTION_LEVEL), Some(2));
        let mut payload: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        payload["unknown"] = true.into();
        payload["motion"] = 3.into();
        std::fs::write(&path, serde_json::to_vec(&payload).unwrap()).unwrap();
        assert!(import_settings(&path, &store).is_err());
        assert_eq!(store.get::<u8>(keys::MOTION_LEVEL), Some(2));
    }

    #[test]
    fn m3u8_sanitizes_metadata_control_characters() {
        let track = Track {
            provider: flowy_ytmusic::PROVIDER_ID.into(),
            id: "video_1".into(),
            title: "Çizgi\n#EXTINF".into(),
            artists: vec![],
            album: None,
            duration_ms: Some(122_000),
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        };
        assert_eq!(
            m3u8(&[track]).unwrap(),
            "#EXTM3U\n#EXTINF:122,Çizgi#EXTINF\nhttps://music.youtube.com/watch?v=video_1\n"
        );
    }
}
