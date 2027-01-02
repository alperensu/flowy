//! Yerel JSON ayar dosyası ve çalma listesi dışa aktarımı.
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, bail, ensure};
use flowy_plugin_api::Track;
use flowy_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::display_prefs::{self, DisplayPrefs};
use crate::{keys, prefs};

/// 2: tüm tercihleri taşıyan anahtar → değer tablosu (1, yalnız temel tercihlerdi).
const VERSION: u32 = 2;
const PLAYLIST_VERSION: u32 = 1;
/// Ayar dosyasının en büyük boyutu. Tercihler birkaç KiB tutar; geri kalanı kişisel veridir
/// (en çok `MAX_PERSONAL_TRACKS` şarkının puanı, notu ve etiketleri).
const MAX_SETTINGS_BYTES: u64 = 32 * 1024 * 1024;
/// İçe aktarmada kabul edilen en büyük ses önbelleği (varsayılan 2 GiB).
const CACHE_MAX_IMPORT_BYTES: i64 = 64 * 1024 * 1024 * 1024;
/// Güvenlikle ilgili olduğu için dosyadan alınmayan tercihler: dışa aktarılır ama içe aktarma
/// bunları değiştirmez ve silmez (bir dosya otomatik güncellemeyi sessizce kapatamaz).
const IMPORT_KEEPS_LOCAL: &[&str] = &[crate::update::AUTO_KEY];
static PICKING: AtomicBool = AtomicBool::new(false);

/// Bir ayarın içe aktarmada kabul edilen değer biçimi.
#[derive(Clone, Copy)]
enum Rule {
    Bool,
    Int(i64, i64),
    OneOfInt(&'static [i64]),
    OneOf(&'static [&'static str]),
    Accent,
    Preload,
    CoverBackground,
    Display,
    Equalizer,
    /// Kullanıcının kayıtlı ekolayzer ayarları.
    EqPresets,
}

impl Rule {
    fn accepts(self, v: &Value) -> bool {
        match self {
            Rule::Bool => v.is_boolean(),
            Rule::Int(lo, hi) => v.as_i64().is_some_and(|n| (lo..=hi).contains(&n)),
            Rule::OneOfInt(set) => v.as_i64().is_some_and(|n| set.contains(&n)),
            Rule::OneOf(set) => v.as_str().is_some_and(|t| set.contains(&t)),
            Rule::Accent => v
                .as_str()
                .is_some_and(|t| t == "cover" || prefs::accent_index(t) > 0),
            // Eski sürüm bool yazardı.
            Rule::Preload => {
                v.is_boolean() || v.as_str().is_some_and(|t| matches!(t, "on" | "off"))
            }
            Rule::CoverBackground => v.is_boolean() || v.as_str() == Some("flat"),
            Rule::Display => DisplayPrefs::is_valid_export(v),
            Rule::Equalizer => serde_json::from_value::<flowy_audio::EqSettings>(v.clone())
                .is_ok_and(|eq| eq.clone().sanitized() == eq),
            Rule::EqPresets => serde_json::from_value::<flowy_audio::UserPresets>(v.clone())
                .is_ok_and(|p| p.clone().sanitized() == p),
        }
    }

    /// Denetimden geçen değerin saklanacak biçimi: yapılı değerler yeniden serileştirilir, böylece
    /// dosyadaki bilinmeyen iç içe alanlar veritabanına geçmez.
    fn normalized(self, v: &Value) -> Value {
        let again = match self {
            Rule::Equalizer => serde_json::from_value::<flowy_audio::EqSettings>(v.clone())
                .ok()
                .and_then(|eq| serde_json::to_value(eq).ok()),
            Rule::EqPresets => serde_json::from_value::<flowy_audio::UserPresets>(v.clone())
                .ok()
                .and_then(|p| serde_json::to_value(p).ok()),
            Rule::Display => serde_json::from_value::<DisplayPrefs>(v.clone())
                .ok()
                .and_then(|d| serde_json::to_value(d).ok()),
            _ => None,
        };
        again.unwrap_or_else(|| v.clone())
    }
}

/// Dışa aktarılan her tercih: anahtar ve değer kuralı. Hesap bilgileri (jetonlar, kullanıcı
/// adları, API anahtarları), konum/boyut, son kuyruk, ses düzeyi, pencere ve mini oynatıcı
/// konumu, çıkış aygıtı (makineye özel) ve sanatçı ziyaret istatistikleri bilerek yoktur.
/// Sıfırlanabilir her tercih buradadır (`every_resettable_key_is_exported` sınar).
const ENTRIES: &[(&str, Rule)] = &[
    (display_prefs::KEY, Rule::Display),
    (keys::LIGHT_MODE, Rule::Bool),
    (keys::TRANSPARENCY, Rule::Bool),
    (keys::BACKDROP, Rule::OneOf(&["none", "mica", "acrylic"])),
    (keys::MOTION_LEVEL, Rule::Int(0, 3)),
    (keys::MOTION_FOLLOW_SYSTEM, Rule::Bool),
    (keys::COVER_BACKGROUND, Rule::CoverBackground),
    (
        keys::IMAGE_CACHE,
        Rule::OneOf(&["small", "medium", "large"]),
    ),
    (keys::ACCENT, Rule::Accent),
    (keys::TEXT_SCALE, Rule::OneOfInt(&[90, 100, 110, 120])),
    (keys::COMPACT, Rule::Bool),
    (keys::COVER_ROUND, Rule::Int(0, 2)),
    (keys::SHOW_SMART_PLAYLISTS, Rule::Bool),
    (flowy_core::LISTS_ENABLED_KEY, Rule::Bool),
    (keys::LOCAL_WATCH, Rule::Bool),
    (keys::SPOTIFY_LISTENERS, Rule::Bool),
    (keys::TRACK_RATINGS, Rule::Bool),
    (
        keys::TITLEBAR,
        Rule::OneOf(&["flowy", "windows", "minimal", "mac"]),
    ),
    (keys::WAVEFORM, Rule::Bool),
    (keys::NOW_PANEL_OPEN, Rule::Bool),
    (keys::NOW_PANEL_WIDTH, Rule::Int(280, 420)),
    (crate::pages::settings::SIDEBAR_WIDTH, Rule::Int(0, 584)),
    (crate::pages::settings::LIBRARY_DENSITY, Rule::Int(0, 3)),
    (keys::PRELOAD, Rule::Preload),
    (keys::RESTORE_QUEUE, Rule::Bool),
    (keys::PAUSE_ON_MUTE, Rule::Bool),
    (keys::VISUALIZER, Rule::Int(0, 2)),
    (keys::VOLUME_STEP, Rule::OneOfInt(&[2, 5, 10])),
    (keys::CHORDS_PANEL, Rule::Bool),
    (keys::CHORDS_INSTRUMENT, Rule::Int(0, 2)),
    (keys::LYRIC_READING, Rule::Bool),
    (keys::HOME_SHOW_GENERIC, Rule::Bool),
    (keys::HOME_PERSONALIZE, Rule::Bool),
    (keys::SHARE_FILE_EXPORT, Rule::Bool),
    (
        crate::pages::settings::CROSSFADE_KEY,
        Rule::Int(0, crate::pages::settings::CROSSFADE_MAX_MS as i64),
    ),
    (crate::pages::settings::NORMALIZE_KEY, Rule::Bool),
    (flowy_core::SEARCH_PERSONALIZE_KEY, Rule::Bool),
    (flowy_core::SPONSORBLOCK_KEY, Rule::Bool),
    (flowy_store::STATS_ENABLED_KEY, Rule::Bool),
    (crate::game::keys::MODE, Rule::OneOf(&["auto", "on", "off"])),
    (crate::game::keys::PAUSE_DOWNLOADS, Rule::Bool),
    (flowy_store::AUTO_FREQUENT_KEY, Rule::Bool),
    (flowy_store::AUTO_LIKED_KEY, Rule::Bool),
    (flowy_store::WIFI_ONLY_KEY, Rule::Bool),
    (
        flowy_store::AUTO_QUOTA_KEY,
        Rule::OneOfInt(&[
            256 * 1024 * 1024,
            1024 * 1024 * 1024,
            2 * 1024 * 1024 * 1024,
            5 * 1024 * 1024 * 1024,
            10 * 1024 * 1024 * 1024,
        ]),
    ),
    (
        flowy_store::WIFI_QUALITY_KEY,
        Rule::OneOf(&["auto", "best", "saver"]),
    ),
    (
        flowy_store::MOBILE_QUALITY_KEY,
        Rule::OneOf(&["auto", "best", "saver"]),
    ),
    (flowy_store::keys::AUDIO_EQ, Rule::Equalizer),
    (flowy_store::keys::AUDIO_SKIP_SILENCE, Rule::Bool),
    (flowy_store::keys::AUDIO_EQ_PER_DEVICE, Rule::Bool),
    (flowy_store::keys::AUDIO_EQ_PRESETS, Rule::EqPresets),
    (flowy_store::keys::AUDIO_CROSSFEED, Rule::Int(0, 3)),
    (flowy_store::keys::AUDIO_SMART_TRANSITIONS, Rule::Bool),
    (flowy_store::keys::AUDIO_BEAT_MATCH, Rule::Bool),
    (flowy_store::keys::AUDIO_REMEMBER_TUNE, Rule::Bool),
    (flowy_store::keys::SLEEP_FADE_SECS, Rule::Int(10, 30)),
    (crate::update::AUTO_KEY, Rule::Bool),
    (keys::CLOSE_TO_TRAY, Rule::Bool),
    (keys::GLOBAL_HOTKEYS, Rule::Bool),
    (crate::pages::sidebar_artists::SHOW_KEY, Rule::Bool),
    (keys::SMART_SHUFFLE, Rule::Bool),
    (keys::PLAYLIST_RESUME, Rule::Bool),
    (keys::CRASH_REPORTS, Rule::Bool),
    (
        flowy_store::CACHE_MAX_BYTES_KEY,
        Rule::Int(0, CACHE_MAX_IMPORT_BYTES),
    ),
    (
        flowy_store::CACHE_PREFETCH_KEY,
        Rule::OneOf(&["off", "next", "next2"]),
    ),
    (
        flowy_store::DOWNLOADS_QUALITY_KEY,
        Rule::OneOf(&["best", "saver"]),
    ),
    // Windows medya denetimleri anahtarı (`ui.media_controls`).
    ("ui.media_controls", Rule::Bool),
];

/// Ayar dosyası: sürüm ve anahtar → değer tablosu. Dosyada olmayan tercih varsayılana döner.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsFile {
    version: u32,
    settings: BTreeMap<String, Value>,
    /// Şarkılara verilen puan, not ve etiketler. Dosyada varsa içe aktarma bütün kişisel veriyi
    /// bununla değiştirir; yoksa kişisel veriye dokunmaz (eski dışa aktarımlar).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    personal: Option<Vec<PersonalRecord>>,
    /// Hızı hatırlanan şarkılar. Dosyada varsa hepsini değiştirir; yoksa dokunulmaz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    song_tunes: Option<Vec<SongTuneRecord>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SongTuneRecord {
    provider: String,
    id: String,
    speed: f32,
    pitch: f32,
    preserve_pitch: bool,
}

impl SongTuneRecord {
    fn from_entry(e: flowy_store::SongTuneEntry) -> Self {
        Self {
            provider: e.provider,
            id: e.id,
            speed: e.tune.speed,
            pitch: e.tune.pitch_semitones,
            preserve_pitch: e.tune.preserve_pitch,
        }
    }

    fn entry(&self) -> flowy_store::SongTuneEntry {
        flowy_store::SongTuneEntry {
            provider: self.provider.clone(),
            id: self.id.clone(),
            tune: flowy_store::SongTune {
                speed: self.speed,
                pitch_semitones: self.pitch,
                preserve_pitch: self.preserve_pitch,
            },
        }
    }

    /// Yalnız oynatıcının kendi adımlarındaki değerler.
    fn is_valid(&self) -> bool {
        id_ok(&self.provider)
            && id_ok(&self.id)
            && flowy_audio::snap_speed(self.speed) == self.speed
            && flowy_audio::snap_pitch(self.pitch) == self.pitch
    }
}

fn id_ok(s: &str) -> bool {
    !s.trim().is_empty() && s.chars().count() <= 200
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonalRecord {
    track: Track,
    #[serde(default)]
    rating: u8,
    #[serde(default)]
    note: String,
    #[serde(default)]
    tags: Vec<String>,
}

impl PersonalRecord {
    fn from_entry(e: flowy_store::PersonalEntry) -> Self {
        Self {
            track: e.track,
            rating: e.data.rating,
            note: e.data.note,
            tags: e.data.tags,
        }
    }

    fn into_entry(self) -> flowy_store::PersonalEntry {
        flowy_store::PersonalEntry {
            track: self.track,
            data: flowy_store::TrackPersonal {
                rating: self.rating,
                note: self.note,
                tags: self.tags,
            },
        }
    }

    /// Dosyadan gelen kayıt sınırların içinde mi (sınırı aşan dosya baştan reddedilir).
    fn is_valid(&self) -> bool {
        id_ok(&self.track.provider)
            && id_ok(&self.track.id)
            && self.rating <= flowy_store::MAX_RATING
            && self.note.chars().count() <= flowy_store::MAX_NOTE_CHARS
            && self.tags.len() <= flowy_store::MAX_TAGS_PER_TRACK
            && self.tags.iter().all(|t| {
                flowy_store::clean_tag(t).is_some_and(|c| &c == t)
                    && t.chars().count() <= flowy_store::MAX_TAG_CHARS
            })
    }
}

/// Dosyadan gelen anahtar adı günlüğe ve hataya kısaltılıp denetim karakterleri kaçırılarak girer.
fn shown_key(key: &str) -> String {
    format!("{:?}", key.chars().take(64).collect::<String>())
}

impl SettingsFile {
    fn read_store(store: &Store) -> Self {
        // Depoda bozuk kalmış bir değer dışa aktarılmaz: dosya her zaman içe aktarılabilir.
        let settings = ENTRIES
            .iter()
            .filter_map(|(key, rule)| {
                let v = store.get::<Value>(key)?;
                rule.accepts(&v).then(|| ((*key).to_owned(), v))
            })
            .collect();
        // Okunamayan kişisel veri dışa aktarmayı bozmaz: ayarlar yine yazılır.
        let personal = store
            .export_personal()
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| v.into_iter().map(PersonalRecord::from_entry).collect());
        let song_tunes = store
            .export_song_tunes()
            .ok()
            .map(|v| {
                v.into_iter()
                    .map(SongTuneRecord::from_entry)
                    .filter(SongTuneRecord::is_valid)
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty());
        Self {
            version: VERSION,
            settings,
            personal,
            song_tunes,
        }
    }

    fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            self.version == VERSION,
            "Desteklenmeyen ayar dosyası sürümü"
        );
        for (key, value) in &self.settings {
            let rule = ENTRIES
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, rule)| *rule)
                .with_context(|| format!("Bilinmeyen ayar: {}", shown_key(key)))?;
            ensure!(
                rule.accepts(value),
                "Ayar dosyasında geçersiz değer: {}",
                shown_key(key)
            );
        }
        if let Some(records) = &self.personal {
            ensure!(
                records.len() <= flowy_store::MAX_PERSONAL_TRACKS,
                "Ayar dosyasında çok fazla puanlı şarkı var"
            );
            ensure!(
                records.iter().all(PersonalRecord::is_valid),
                "Ayar dosyasında geçersiz puan, not ya da etiket var"
            );
        }
        if let Some(records) = &self.song_tunes {
            ensure!(
                records.len() <= flowy_store::MAX_SONG_TUNES,
                "Ayar dosyasında hızı hatırlanan çok fazla şarkı var"
            );
            ensure!(
                records.iter().all(SongTuneRecord::is_valid),
                "Ayar dosyasında geçersiz şarkı hızı var"
            );
        }
        Ok(())
    }

    /// Tüm tercihleri tek işlemde değiştirir: dosyada olmayanlar silinir (varsayılan).
    fn write_store(&self, store: &Store) -> anyhow::Result<()> {
        self.validate()?;
        let imported = || {
            ENTRIES
                .iter()
                .filter(|(k, _)| !IMPORT_KEEPS_LOCAL.contains(k))
        };
        let scope: Vec<&str> = imported().map(|(k, _)| *k).collect();
        let entries: Vec<(&str, Value)> = imported()
            .filter_map(|(k, rule)| self.settings.get(*k).map(|v| (*k, rule.normalized(v))))
            .collect();
        store.replace_settings(&scope, &entries)?;
        if let Some(records) = &self.personal {
            let entries: Vec<_> = records
                .iter()
                .map(|r| {
                    PersonalRecord {
                        track: r.track.clone(),
                        rating: r.rating,
                        note: r.note.clone(),
                        tags: r.tags.clone(),
                    }
                    .into_entry()
                })
                .collect();
            store.import_personal(&entries)?;
        }
        if let Some(records) = &self.song_tunes {
            let entries: Vec<_> = records.iter().map(SongTuneRecord::entry).collect();
            store.import_song_tunes(&entries)?;
        }
        Ok(())
    }
}

/// Ayar içe aktarma bu anahtarı yazar mı (MCP gibi güvenlik anahtarları yazılmaz).
#[cfg(test)]
pub(crate) fn imports_key(key: &str) -> bool {
    ENTRIES
        .iter()
        .any(|(k, _)| *k == key && !IMPORT_KEEPS_LOCAL.contains(k))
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

/// Listeyi yazar; dönen sayı M3U8 için uygun olmadığından dışarıda kalan şarkı sayısıdır
/// (JSON hepsini yazar).
pub(crate) fn export_playlist(
    path: &Path,
    title: &str,
    tracks: &[Track],
    format: PlaylistFormat,
) -> anyhow::Result<usize> {
    let mut skipped = 0;
    let bytes = match format {
        PlaylistFormat::M3u8 => {
            let (text, left_out) = m3u8(tracks)?;
            skipped = left_out;
            text.into_bytes()
        }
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
                &serde_json::json!({"version": PLAYLIST_VERSION, "title": title, "tracks": tracks}),
            )?
        }
    };
    save(path, &bytes)?;
    Ok(skipped)
}

/// M3U8 metni ve dışarıda kalan şarkı sayısı. Bağlantısı olmayan (başka sağlayıcı, yerel,
/// geçersiz kimlik) şarkılar atlanır; hiçbiri yazılamıyorsa hata.
fn m3u8(tracks: &[Track]) -> anyhow::Result<(String, usize)> {
    use std::fmt::Write as _;
    let mut out = String::from("#EXTM3U\n");
    let mut skipped = 0;
    for track in tracks {
        if track.provider != flowy_ytmusic::PROVIDER_ID
            || track.id.is_empty()
            || !track
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            skipped += 1;
            continue;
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
    if skipped > 0 && skipped == tracks.len() {
        bail!("Hiçbir parçanın M3U8 için kullanılabilir bağlantısı yok");
    }
    Ok((out, skipped))
}

pub(crate) fn save(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let parent = path.parent().context("Dosya klasörü yok")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub(crate) fn sanitize_log_message(message: &str) -> String {
    message
        .chars()
        .take(200)
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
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
    let label = crate::i18n::tf("{ext} dosyası", &[("ext", &ext.to_uppercase())]);
    let filter: Vec<_> = format!("{label}\0*.{ext}\0\0").encode_utf16().collect();
    let extension: Vec<_> = ext.encode_utf16().chain([0]).collect();
    let mut path = vec![0u16; 32768];
    if write {
        for (out, ch) in path.iter_mut().zip(suggestion.encode_utf16()) {
            *out = ch;
        }
    }
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: std::ptr::null_mut(),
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

/// Android: yalnız dosya AÇMA (SAF `ACTION_OPEN_DOCUMENT`; belge önbelleğe kopyalanır). Kaydetme
/// (`ACTION_CREATE_DOCUMENT`) henüz yok: çağıran hata bildirimi gösterir.
#[cfg(target_os = "android")]
fn pick(write: bool, _ext: &str, _suggestion: &str) -> anyhow::Result<Option<PathBuf>> {
    use crate::android_platform::{DocPick, pick_document};
    ensure!(!write, "Android'de dosya kaydetme henüz desteklenmiyor");
    let (tx, rx) = std::sync::mpsc::channel();
    ensure!(
        pick_document(move |pick| {
            let _ = tx.send(pick);
        }),
        "Belge seçici açılamadı"
    );
    match rx.recv() {
        Ok(DocPick::Picked(path)) => Ok(Some(path)),
        Ok(DocPick::Cancelled) | Err(_) => Ok(None),
        Ok(DocPick::Failed) => bail!("Belge okunamadı"),
    }
}

#[cfg(target_os = "linux")]
fn pick(write: bool, _: &str, suggestion: &str) -> anyhow::Result<Option<PathBuf>> {
    crate::linux_desktop::choose("Flowy", false, write.then_some(suggestion))
}

#[cfg(not(any(windows, target_os = "android", target_os = "linux")))]
fn pick(_: bool, _: &str, _: &str) -> anyhow::Result<Option<PathBuf>> {
    bail!("Yerel dosya seçimi Windows gerektirir")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_message_sanitization_replaces_controls_and_caps_length() {
        assert_eq!(
            sanitize_log_message("first\nsecond\rthird\t\u{0001}"),
            "first second third  "
        );
        assert_eq!(sanitize_log_message(&"x".repeat(201)).chars().count(), 200);
    }

    fn exported(store: &Store) -> (tempfile::TempDir, PathBuf, Value) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        export_settings(&path, store).unwrap();
        let json = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        (dir, path, json)
    }

    #[test]
    fn every_resettable_key_is_exported() {
        for key in keys::RESETTABLE {
            assert!(
                ENTRIES.iter().any(|(k, _)| k == key),
                "{key} dışa aktarılan tercihlerde yok"
            );
        }
        // Hesap ve makineye özel anahtarlar asla.
        for (key, _) in ENTRIES {
            for banned in [
                "token",
                "api_key",
                "user",
                "output_device",
                "window",
                "last_queue",
            ] {
                assert!(!key.contains(banned), "{key}");
            }
        }
    }

    #[test]
    fn all_preferences_round_trip_and_import_replaces_everything() {
        let store = Store::open_in_memory().unwrap();
        store.set(keys::MOTION_LEVEL, &3).unwrap();
        store.set(keys::SMART_SHUFFLE, &false).unwrap();
        crate::pages::sidebar_artists::visit(&store, "a", "A", "").unwrap();
        store.set(keys::TEXT_SCALE, &110).unwrap();
        store.set(keys::HOME_PERSONALIZE, &false).unwrap();
        store.set(flowy_store::STATS_ENABLED_KEY, &false).unwrap();
        store.set(crate::game::keys::MODE, &"on").unwrap();
        store.set(flowy_store::keys::SLEEP_FADE_SECS, &25).unwrap();
        store
            .set(flowy_store::keys::AUDIO_SKIP_SILENCE, &true)
            .unwrap();
        store
            .set(
                flowy_store::keys::AUDIO_EQ,
                &flowy_audio::EqSettings::from_preset("rock").unwrap(),
            )
            .unwrap();
        store.set(keys::CLOSE_TO_TRAY, &true).unwrap();
        store.set(flowy_core::SPONSORBLOCK_KEY, &true).unwrap();
        store
            .set(flowy_store::CACHE_PREFETCH_KEY, &"next2")
            .unwrap();
        let prefs = display_prefs::DisplayPrefs {
            seasonal: false,
            pulse: false,
            ..Default::default()
        };
        store.set(display_prefs::KEY, &prefs).unwrap();
        // Hesap ve makine verisi dosyaya girmez.
        store.set("scrobble.lastfm.api_key", &"gizli").unwrap();
        store.set("audio.output_device", &"cihaz").unwrap();
        store.set(keys::VOLUME, &0.3).unwrap();
        let (_dir, path, json) = exported(&store);
        assert_eq!(json["version"], 2);
        let text = json.to_string();
        assert!(
            !text.contains("gizli") && !text.contains("cihaz") && !text.contains("player.volume")
        );
        assert_eq!(json["settings"][keys::MOTION_LEVEL], 3);
        assert_eq!(json["settings"][keys::SMART_SHUFFLE], false);
        assert_eq!(json["settings"][flowy_core::SPONSORBLOCK_KEY], true);
        assert!(
            json["settings"]
                .get(crate::pages::sidebar_artists::VISITS_KEY)
                .is_none()
        );

        let other = Store::open_in_memory().unwrap();
        // Dosyada olmayan tercih (burada sleep.fade_secs yok) varsayılana döner.
        other.set(flowy_store::keys::SLEEP_FADE_SECS, &12).unwrap();
        other.set(keys::VOLUME, &0.9).unwrap();
        let mut partial = json.clone();
        partial["settings"]
            .as_object_mut()
            .unwrap()
            .remove(flowy_store::keys::SLEEP_FADE_SECS);
        std::fs::write(&path, serde_json::to_vec(&partial).unwrap()).unwrap();
        import_settings(&path, &other).unwrap();
        assert_eq!(other.get::<u8>(keys::MOTION_LEVEL), Some(3));
        assert_eq!(other.get::<bool>(keys::SMART_SHUFFLE), Some(false));
        assert_eq!(other.get::<bool>(flowy_core::SPONSORBLOCK_KEY), Some(true));
        assert_eq!(other.get::<bool>(keys::HOME_PERSONALIZE), Some(false));
        assert_eq!(
            other.get::<bool>(flowy_store::STATS_ENABLED_KEY),
            Some(false)
        );
        assert_eq!(
            other.get::<String>(crate::game::keys::MODE).as_deref(),
            Some("on")
        );
        assert_eq!(other.get::<bool>(keys::CLOSE_TO_TRAY), Some(true));
        assert_eq!(other.get::<u32>(flowy_store::keys::SLEEP_FADE_SECS), None);
        assert_eq!(
            other
                .get::<flowy_audio::EqSettings>(flowy_store::keys::AUDIO_EQ)
                .unwrap()
                .preset,
            "rock"
        );
        let got: display_prefs::DisplayPrefs = other.get(display_prefs::KEY).unwrap();
        assert!(!got.seasonal && !got.pulse);
        // Ses düzeyi gibi tercih olmayanlara dokunulmaz.
        assert_eq!(other.get::<f32>(keys::VOLUME), Some(0.9));
    }

    #[test]
    fn import_rejects_bad_files_and_changes_nothing() {
        let store = Store::open_in_memory().unwrap();
        store.set(keys::MOTION_LEVEL, &1).unwrap();
        let (dir, path, good) = exported(&store);
        let mut cases: Vec<Value> = Vec::new();
        let mut c = good.clone();
        c["unknown"] = true.into();
        cases.push(c);
        let mut c = good.clone();
        c["version"] = 1.into();
        cases.push(c);
        let mut c = good.clone();
        c["settings"][keys::MOTION_LEVEL] = 9.into();
        cases.push(c);
        let mut c = good.clone();
        c["settings"]["scrobble.lastfm.api_key"] = "x".into();
        cases.push(c);
        let mut c = good.clone();
        c["settings"][keys::TEXT_SCALE] = 105.into();
        cases.push(c);
        let mut c = good.clone();
        c["settings"][display_prefs::KEY] = serde_json::json!({"theme": "light", "tuhaf": 1});
        cases.push(c);
        let mut c = good.clone();
        c["settings"][flowy_store::keys::AUDIO_EQ] =
            serde_json::json!({"preamp_db": 99.0, "gains_db": [0,0,0,0,0,0,0,0,0,0]});
        cases.push(c);
        for case in cases {
            std::fs::write(&path, serde_json::to_vec(&case).unwrap()).unwrap();
            assert!(import_settings(&path, &store).is_err(), "{case}");
            assert_eq!(store.get::<u8>(keys::MOTION_LEVEL), Some(1));
        }
        // Dosya sınırı.
        let big = dir.path().join("big.json");
        std::fs::write(&big, vec![b' '; (MAX_SETTINGS_BYTES + 1) as usize]).unwrap();
        assert!(import_settings(&big, &store).is_err());
    }

    fn personal_track(id: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: format!("Şarkı {id}"),
            artists: vec![],
            album: None,
            duration_ms: Some(180_000),
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn ratings_notes_and_tags_round_trip_through_the_profile_file() {
        let store = Store::open_in_memory().unwrap();
        store.set(keys::TRACK_RATINGS, &true).unwrap();
        let (a, b) = (personal_track("a"), personal_track("b"));
        store.set_rating(&a, 4).unwrap();
        store
            .set_note(&a, "ilk dinleyiş: yağmurlu bir akşam")
            .unwrap();
        store.set_tags(&a, &["gece", "Yol"]).unwrap();
        store.set_tags(&b, &["gece"]).unwrap();
        let (_dir, path, json) = exported(&store);
        assert_eq!(json["settings"][keys::TRACK_RATINGS], true);
        assert_eq!(json["personal"].as_array().unwrap().len(), 2);

        // Başka bir kuruluma aktarılınca birebir aynı gelir; eski kişisel veri silinir.
        let other = Store::open_in_memory().unwrap();
        other.set_rating(&personal_track("eski"), 1).unwrap();
        import_settings(&path, &other).unwrap();
        assert_eq!(other.get::<bool>(keys::TRACK_RATINGS), Some(true));
        assert_eq!(other.personal_all().unwrap(), store.personal_all().unwrap());
        assert_eq!(
            other.tracks_with_tags(&["gece"]).unwrap().len(),
            2,
            "etiket süzgeci aktarılan şarkıları bulur"
        );
        assert!(other.personal_of("ytmusic", "eski").unwrap().is_empty());

        // Kişisel veri yoksa alan dosyada yer almaz ve içe aktarma mevcut veriye dokunmaz.
        let empty = Store::open_in_memory().unwrap();
        let (_d, empty_path, empty_json) = exported(&empty);
        assert!(empty_json.get("personal").is_none());
        import_settings(&empty_path, &other).unwrap();
        assert_eq!(other.export_personal().unwrap().len(), 2);
    }

    #[test]
    fn song_speeds_travel_with_the_settings_file() {
        let tune = |speed: f32| flowy_store::SongTune {
            speed,
            pitch_semitones: -1.0,
            preserve_pitch: false,
        };
        let store = Store::open_in_memory().unwrap();
        let empty = serde_json::to_value(SettingsFile::read_store(&store)).unwrap();
        assert!(
            empty.get("song_tunes").is_none(),
            "eski sürümler boş dosyayı okur"
        );
        store.set_song_tune("ytmusic", "a", tune(0.85)).unwrap();
        let json = serde_json::to_value(SettingsFile::read_store(&store)).unwrap();
        let other = Store::open_in_memory().unwrap();
        other.set_song_tune("ytmusic", "eski", tune(1.5)).unwrap();
        let read = |v: &Value| serde_json::from_value::<SettingsFile>(v.clone()).unwrap();
        // Alanı olmayan dosya kayıtlara dokunmaz.
        read(&empty).write_store(&other).unwrap();
        assert!(other.song_tune("ytmusic", "eski").unwrap().is_some());
        read(&json).write_store(&other).unwrap();
        assert_eq!(other.song_tune("ytmusic", "a").unwrap(), Some(tune(0.85)));
        assert!(other.song_tune("ytmusic", "eski").unwrap().is_none());
        // Aralık ya da adım dışı değer dosyanın tamamını geçersiz kılar.
        for (field, bad) in [
            ("speed", 3.0),
            ("speed", 0.87),
            ("pitch", 7.0),
            ("pitch", 0.5),
        ] {
            let mut c = json.clone();
            c["song_tunes"][0][field] = bad.into();
            assert!(read(&c).write_store(&other).is_err(), "{field} {bad}");
        }
        assert_eq!(other.song_tune("ytmusic", "a").unwrap(), Some(tune(0.85)));
    }

    #[test]
    fn import_rejects_out_of_range_personal_data_and_changes_nothing() {
        let store = Store::open_in_memory().unwrap();
        store.set_rating(&personal_track("a"), 5).unwrap();
        store.set(keys::MOTION_LEVEL, &1).unwrap();
        let (_dir, path, good) = exported(&store);
        let mut cases: Vec<Value> = Vec::new();
        let mut c = good.clone();
        c["personal"][0]["rating"] = 6.into();
        cases.push(c);
        let mut c = good.clone();
        c["personal"][0]["note"] = "x".repeat(501).into();
        cases.push(c);
        let mut c = good.clone();
        c["personal"][0]["tags"] = serde_json::json!(["  Gece "]);
        cases.push(c);
        let mut c = good.clone();
        c["personal"][0]["tags"] =
            serde_json::json!((0..21).map(|i| format!("t{i}")).collect::<Vec<_>>());
        cases.push(c);
        let mut c = good.clone();
        c["personal"][0]["tags"] = serde_json::json!(["x".repeat(31)]);
        cases.push(c);
        let mut c = good.clone();
        c["personal"][0]["tuhaf"] = 1.into();
        cases.push(c);
        let mut c = good.clone();
        c["personal"][0]["track"]["id"] = "".into();
        cases.push(c);
        for case in cases {
            std::fs::write(&path, serde_json::to_vec(&case).unwrap()).unwrap();
            assert!(import_settings(&path, &store).is_err(), "{case}");
            assert_eq!(store.get::<u8>(keys::MOTION_LEVEL), Some(1));
            assert_eq!(store.personal_of("ytmusic", "a").unwrap().rating, 5);
        }
    }

    #[test]
    fn import_keeps_auto_update_clamps_cache_and_drops_unknown_nested_fields() {
        let store = Store::open_in_memory().unwrap();
        store.set(crate::update::AUTO_KEY, &true).unwrap();
        let (_dir, path, good) = exported(&store);
        // Dosya otomatik güncellemeyi kapatsa da yerel değer korunur.
        let mut c = good.clone();
        c["settings"][crate::update::AUTO_KEY] = false.into();
        c["settings"][flowy_store::CACHE_MAX_BYTES_KEY] = (1u64 << 30).into();
        let mut eq =
            serde_json::to_value(flowy_audio::EqSettings::from_preset("rock").unwrap()).unwrap();
        eq["fazladan"] = "x".into();
        c["settings"][flowy_store::keys::AUDIO_EQ] = eq;
        std::fs::write(&path, serde_json::to_vec(&c).unwrap()).unwrap();
        import_settings(&path, &store).unwrap();
        assert_eq!(store.get::<bool>(crate::update::AUTO_KEY), Some(true));
        assert_eq!(
            store.get::<u64>(flowy_store::CACHE_MAX_BYTES_KEY),
            Some(1 << 30)
        );
        let stored: Value = store.get(flowy_store::keys::AUDIO_EQ).unwrap();
        assert!(stored.get("fazladan").is_none());
        // Aşırı büyük önbellek sınırı dosyayı reddettirir.
        c["settings"][flowy_store::CACHE_MAX_BYTES_KEY] = (1u64 << 40).into();
        std::fs::write(&path, serde_json::to_vec(&c).unwrap()).unwrap();
        assert!(import_settings(&path, &store).is_err());
    }

    #[test]
    fn logged_key_names_are_truncated_and_escaped() {
        let long = format!("a\nb{}", "x".repeat(200));
        let shown = shown_key(&long);
        assert!(shown.len() < 80 && !shown.contains('\n'));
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
            (
                "#EXTM3U\n#EXTINF:122,Çizgi#EXTINF\nhttps://music.youtube.com/watch?v=video_1\n"
                    .to_owned(),
                0
            )
        );
    }

    fn track(provider: &str, id: &str) -> Track {
        Track {
            provider: provider.into(),
            id: id.into(),
            title: "Şarkı".into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn m3u8_skips_tracks_without_a_link_and_counts_them() {
        let yt = flowy_ytmusic::PROVIDER_ID;
        let (text, skipped) =
            m3u8(&[track(yt, "a_1"), track("yerel", "x"), track(yt, "k/otu")]).unwrap();
        assert_eq!(skipped, 2);
        assert_eq!(text.matches("https://").count(), 1);
        assert!(m3u8(&[track("yerel", "x")]).is_err());
        assert_eq!(m3u8(&[]).unwrap().1, 0);
    }
}
