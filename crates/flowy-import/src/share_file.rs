//! Arkadaşa gönderilen `.flowy-share` dosyası: bir şarkı ya da çalma listesi için YouTube
//! Music kimliklerinden oluşan küçük bir JSON. Ses, yerel yol, hesap kimliği ya da çerez
//! taşımaz. Dosyayı çözmek hiçbir ağ isteği yapmaz; yalnız doğrulanmış metin ve kimlikler
//! döner.
//!
//! Dışa aktarma bugün her şarkının YouTube Music kimliğini doğrudan yazar. YouTube Music
//! dışındaki bir sağlayıcının şarkıları ([`needs_matching`]) `Importer::match_tracks` ile
//! eşleştirilir ([`resolve_with`]); eşleşmeyenler dosyaya girmez ve sayılır
//! ([`ExportOutcome::omitted`]).

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use flowy_plugin_api::{ArtistRef, Track};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::types::{ImportItem, ImportResult, MatchOutcome, SourceKind, SourceTrack};
use crate::{Importer, is_unsafe_text_char, source_from_track};

/// `format` alanının değeri.
pub const FORMAT: &str = "flowy-share";
/// Dosya uzantısı (noktasız).
pub const EXTENSION: &str = "flowy-share";
/// Okunan ve yazılan en büyük sürüm.
pub const SCHEMA_VERSION: u32 = 1;
/// En büyük dosya boyutu (bayt).
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Bir dosyadaki en çok şarkı.
pub const MAX_ENTRIES: usize = 1000;
/// Her metin alanının en çok karakteri.
pub const MAX_STRING_CHARS: usize = 256;
/// Bir şarkıdaki en çok sanatçı.
pub const MAX_ENTRY_ARTISTS: usize = 10;
/// En uzun süre (100 saat, ms); daha büyüğü bozuk sayılır.
pub const MAX_DURATION_MS: u64 = 100 * 3600 * 1000;
/// JSON iç içe geçme derinliği sınırı (gerçek dosya 4 düzeydir).
const MAX_DEPTH: usize = 6;
/// Eşleştirme için en çok bu kadar bekler.
pub const MATCH_TIME_LIMIT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ShareError {
    #[error("dosya çok büyük")]
    TooLarge,
    #[error("dosya okunamadı")]
    Unreadable,
    #[error("dosya bir Flowy paylaşım dosyası değil ya da bozuk")]
    Malformed,
    #[error("dosya daha yeni bir Flowy sürümüyle hazırlanmış")]
    UnsupportedVersion,
    #[error("dosyada şarkı yok")]
    Empty,
    #[error("dosyada çok fazla şarkı var")]
    TooManyEntries,
    #[error("dosyada geçersiz bir şarkı kimliği var")]
    InvalidId,
    #[error("dosyadaki bir metin geçersiz ya da çok uzun")]
    InvalidText,
    #[error("paylaşılabilir şarkı yok")]
    NothingToShare,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShareKind {
    Track,
    Playlist,
}

/// Bir şarkıya başvuru: yalnız kimlik ve gösterim bilgisi.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareEntry {
    pub video_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artists: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareFile {
    pub format: String,
    pub schema_version: u32,
    pub kind: ShareKind,
    #[serde(default)]
    pub title: String,
    pub entries: Vec<ShareEntry>,
}

/// YouTube video kimliği: tam 11 karakter `[A-Za-z0-9_-]`.
pub fn is_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| !is_unsafe_text_char(*c))
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_STRING_CHARS)
        .collect()
}

fn text_ok(s: &str) -> bool {
    s.chars().count() <= MAX_STRING_CHARS && !s.chars().any(is_unsafe_text_char)
}

/// Ayraçlar ve metinler dışındaki en derin `[`/`{` düzeyi.
fn json_depth(bytes: &[u8]) -> usize {
    let (mut depth, mut max, mut in_str, mut esc) = (0usize, 0usize, false, false);
    for &b in bytes {
        if in_str {
            match (esc, b) {
                (true, _) => esc = false,
                (false, b'\\') => esc = true,
                (false, b'"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'[' | b'{' => {
                depth += 1;
                max = max.max(depth);
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    max
}

impl ShareFile {
    /// Biçim, sürüm, sayı ve metin sınırları. Hem okurken hem yazarken uygulanır.
    pub fn validate(&self) -> Result<(), ShareError> {
        if self.format != FORMAT {
            return Err(ShareError::Malformed);
        }
        if self.schema_version == 0 {
            return Err(ShareError::Malformed);
        }
        if self.schema_version > SCHEMA_VERSION {
            return Err(ShareError::UnsupportedVersion);
        }
        if self.entries.is_empty() {
            return Err(ShareError::Empty);
        }
        if self.entries.len() > MAX_ENTRIES
            || (self.kind == ShareKind::Track && self.entries.len() != 1)
        {
            return Err(ShareError::TooManyEntries);
        }
        if !text_ok(&self.title) {
            return Err(ShareError::InvalidText);
        }
        for e in &self.entries {
            if !is_video_id(&e.video_id) {
                return Err(ShareError::InvalidId);
            }
            if !text_ok(&e.title)
                || e.artists.len() > MAX_ENTRY_ARTISTS
                || !e.artists.iter().all(|a| text_ok(a))
            {
                return Err(ShareError::InvalidText);
            }
            if e.duration_ms.is_some_and(|d| d > MAX_DURATION_MS) {
                return Err(ShareError::InvalidText);
            }
        }
        Ok(())
    }

    /// Dosya baytlarına çevirir (doğrulanmış ve boyut sınırı içinde).
    pub fn encode(&self) -> Result<Vec<u8>, ShareError> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self).map_err(|_| ShareError::Malformed)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(ShareError::TooLarge);
        }
        Ok(bytes)
    }

    /// Baytlardan okur. Ağ isteği yapmaz; bilinmeyen alan, fazla derinlik, boy ve metin
    /// sınırı aşımı reddedilir.
    pub fn decode(bytes: &[u8]) -> Result<ShareFile, ShareError> {
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(ShareError::TooLarge);
        }
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        if json_depth(bytes) > MAX_DEPTH {
            return Err(ShareError::Malformed);
        }
        let file: ShareFile = serde_json::from_slice(bytes).map_err(|_| ShareError::Malformed)?;
        file.validate()?;
        Ok(file)
    }

    /// Dosyayı sınırlı okur (boyut önce kontrol edilir; sıradan dosya olmalı).
    pub fn read(path: &Path) -> Result<ShareFile, ShareError> {
        let file = std::fs::File::open(path).map_err(|_| ShareError::Unreadable)?;
        let meta = file.metadata().map_err(|_| ShareError::Unreadable)?;
        if !meta.is_file() {
            return Err(ShareError::Unreadable);
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(ShareError::TooLarge);
        }
        let mut buf = Vec::new();
        file.take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|_| ShareError::Unreadable)?;
        Self::decode(&buf)
    }

    /// Alıcının önizlemesi: her şarkı eşleşmiş sayılır (kimlik dosyadan gelir). Kapak
    /// resmi eklenmez; böylece önizleme hiçbir ağ isteği başlatmaz.
    pub fn to_import_result(&self) -> ImportResult {
        let items = self
            .entries
            .iter()
            .map(|e| {
                let track = entry_track(e);
                ImportItem {
                    source: source_from_track(&track),
                    outcome: MatchOutcome::Matched {
                        track,
                        confidence: 1.0,
                    },
                }
            })
            .collect();
        ImportResult {
            title: self.title.clone(),
            kind: SourceKind::ShareFile,
            items,
            truncated: false,
            source_total: u32::try_from(self.entries.len()).ok(),
            stopped: None,
        }
    }
}

fn entry_track(e: &ShareEntry) -> Track {
    Track {
        provider: flowy_ytmusic::PROVIDER_ID.to_string(),
        id: e.video_id.clone(),
        title: e.title.clone(),
        artists: e
            .artists
            .iter()
            .map(|name| ArtistRef {
                id: None,
                name: name.clone(),
            })
            .collect(),
        album: None,
        duration_ms: e.duration_ms,
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

/// Kaydedilecek şarkıya YouTube kapak adresi ekler (kullanıcı kaydetmeyi ya da çalmayı onayladıktan
/// sonra; önizlemede kullanılmaz). Kimlik doğrulanmamışsa dokunmaz.
pub fn add_cover(track: &mut Track) {
    if track.provider == flowy_ytmusic::PROVIDER_ID
        && is_video_id(&track.id)
        && track.thumbnails.is_empty()
    {
        track.thumbnails.push(flowy_plugin_api::Thumbnail {
            url: format!("https://i.ytimg.com/vi/{}/mqdefault.jpg", track.id),
            width: 320,
            height: 180,
        });
    }
}

/// Dışa aktarma sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOutcome {
    pub file: ShareFile,
    /// Eşleşmediği ya da kimliği geçersiz olduğu için dosyaya girmeyen şarkı sayısı.
    pub omitted: usize,
    /// Şarkı sınırını aştığı için dosyaya girmeyen şarkı sayısı.
    pub over_limit: usize,
}

/// YouTube Music dışından gelen ve dosyaya girmeden önce eşleştirilmesi gereken şarkılar
/// (dizin, kaynak bilgisi). Bugün her şarkı YouTube Music'tir, bu yüzden boş döner; yerel
/// dosya sağlayıcısı eklenince bu yoldan geçer.
pub fn needs_matching(tracks: &[Track]) -> Vec<(usize, SourceTrack)> {
    tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.provider != flowy_ytmusic::PROVIDER_ID)
        .map(|(i, t)| (i, source_from_track(t)))
        .collect()
}

/// [`needs_matching`] şarkılarını `Importer::match_tracks` ile eşleştirir; yalnız kesin
/// eşleşmeler döner (dizin → YouTube Music şarkısı). Bu çağrı ağa gider; kullanıcı
/// dışa aktarmayı onayladıktan sonra çağrılmalıdır.
pub async fn resolve_with(importer: &Importer, tracks: &[Track]) -> HashMap<usize, Track> {
    let todo = needs_matching(tracks);
    if todo.is_empty() {
        return HashMap::new();
    }
    let (indexes, sources): (Vec<_>, Vec<_>) = todo.into_iter().unzip();
    let (mut rx, handle) = importer.match_tracks(sources, MATCH_TIME_LIMIT);
    while rx.recv().await.is_some() {}
    let Ok(Ok(batch)) = handle.await else {
        return HashMap::new();
    };
    indexes
        .into_iter()
        .zip(batch.items)
        .filter_map(|(i, item)| match item.outcome {
            MatchOutcome::Matched { track, .. } => Some((i, track)),
            _ => None,
        })
        .collect()
}

fn entry_from(track: &Track) -> Option<ShareEntry> {
    is_video_id(&track.id).then(|| ShareEntry {
        video_id: track.id.clone(),
        title: clean(&track.title),
        artists: track
            .artists
            .iter()
            .map(|a| clean(&a.name))
            .filter(|a| !a.is_empty())
            .take(MAX_ENTRY_ARTISTS)
            .collect(),
        duration_ms: track.duration_ms.filter(|d| *d <= MAX_DURATION_MS),
    })
}

/// Dışa aktarma kurulamadı; `omitted`: o ana kadar elenen şarkı sayısı (kullanıcıya gösterilir).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportError {
    pub error: ShareError,
    pub omitted: usize,
}

/// Dosyayı kurar. `resolved`: başka sağlayıcıdan eşleşenler ([`resolve_with`]). Sıra ve tekrarlar
/// korunur. Şarkı türü tek şarkıysa tek giriş gerekir. Giriş sınırı (1000) dönüştürme sırasında
/// uygulanır (fazlası işlenmeden sayılır); serileştirilmiş boyut 1 MiB'ı aşarsa sondan kırpılır.
/// Kırpılanlar hata vermez, `over_limit` ile bildirilir.
pub fn build(
    kind: ShareKind,
    title: &str,
    tracks: &[Track],
    resolved: &HashMap<usize, Track>,
) -> Result<ExportOutcome, ExportError> {
    let cap = if kind == ShareKind::Track {
        1
    } else {
        MAX_ENTRIES
    };
    let mut entries = Vec::new();
    let mut omitted = 0;
    let mut over_limit = 0;
    for (i, track) in tracks.iter().enumerate() {
        if entries.len() >= cap {
            over_limit = tracks.len() - i;
            break;
        }
        let source = if track.provider == flowy_ytmusic::PROVIDER_ID {
            Some(track)
        } else {
            resolved
                .get(&i)
                .filter(|t| t.provider == flowy_ytmusic::PROVIDER_ID)
        };
        match source.and_then(entry_from) {
            Some(e) => entries.push(e),
            None => omitted += 1,
        }
    }
    let fail = |error| ExportError { error, omitted };
    if entries.is_empty() {
        return Err(fail(ShareError::NothingToShare));
    }
    let mut file = ShareFile {
        format: FORMAT.into(),
        schema_version: SCHEMA_VERSION,
        kind,
        title: clean(title),
        entries,
    };
    file.validate().map_err(fail)?;
    // Boyut sınırı: 1 MiB'a sığan EN ÇOK girişi tutar (ikili arama; boyut girişle artar).
    let fits = |file: &ShareFile, n: usize| -> Result<bool, ExportError> {
        let mut probe = file.clone();
        probe.entries.truncate(n);
        let bytes = serde_json::to_vec_pretty(&probe).map_err(|_| fail(ShareError::Malformed))?;
        Ok(bytes.len() as u64 <= MAX_FILE_BYTES)
    };
    let total = file.entries.len();
    if !fits(&file, total)? {
        if !fits(&file, 1)? {
            return Err(fail(ShareError::TooLarge));
        }
        let (mut lo, mut hi) = (1, total - 1);
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if fits(&file, mid)? {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        file.entries.truncate(lo);
        over_limit += total - lo;
    }
    Ok(ExportOutcome {
        file,
        omitted,
        over_limit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str, title: &str, artists: &[&str]) -> Track {
        Track {
            provider: flowy_ytmusic::PROVIDER_ID.into(),
            id: id.into(),
            title: title.into(),
            artists: artists
                .iter()
                .map(|a| ArtistRef {
                    id: Some("UCprivateChannelId".into()),
                    name: (*a).into(),
                })
                .collect(),
            album: Some(flowy_plugin_api::AlbumRef {
                id: "MPREb_x".into(),
                name: "Albüm".into(),
            }),
            duration_ms: Some(215_000),
            thumbnails: vec![flowy_plugin_api::Thumbnail {
                url: "https://i.ytimg.com/x.jpg".into(),
                width: 1,
                height: 1,
            }],
            explicit: false,
            view_count: Some(5),
        }
    }

    fn sample() -> Vec<Track> {
        vec![
            track("aaaaaaaaaaa", "Bir", &["Ayşe"]),
            track("bbbbbbbbbbb", "İki", &["Can", "Efe"]),
            track("aaaaaaaaaaa", "Bir", &["Ayşe"]),
        ]
    }

    #[test]
    fn round_trip_keeps_order_and_duplicates() {
        let out = build(
            ShareKind::Playlist,
            "Yol listesi",
            &sample(),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!((out.omitted, out.over_limit), (0, 0));
        let bytes = out.file.encode().unwrap();
        let back = ShareFile::decode(&bytes).unwrap();
        assert_eq!(back, out.file);
        let ids: Vec<_> = back.entries.iter().map(|e| e.video_id.as_str()).collect();
        assert_eq!(ids, ["aaaaaaaaaaa", "bbbbbbbbbbb", "aaaaaaaaaaa"]);
        assert_eq!(back.entries[1].artists, ["Can", "Efe"]);
        assert_eq!(back.entries[0].duration_ms, Some(215_000));
        let result = back.to_import_result();
        assert_eq!(result.items.len(), 3);
        assert_eq!(result.kind, SourceKind::ShareFile);
        let t = result.items[1].outcome.track().unwrap();
        assert_eq!(t.id, "bbbbbbbbbbb");
        // Önizleme kapak adresi taşımaz: ağ isteği doğurmaz.
        assert!(t.thumbnails.is_empty());
    }

    #[test]
    fn single_track_file() {
        let out = build(ShareKind::Track, "Bir", &sample()[..1], &HashMap::new()).unwrap();
        assert_eq!(out.file.kind, ShareKind::Track);
        assert_eq!(
            ShareFile::decode(&out.file.encode().unwrap())
                .unwrap()
                .entries
                .len(),
            1
        );
        // Tek şarkı dosyası birden çok girişle okunmaz.
        let mut two = out.file.clone();
        two.entries.push(two.entries[0].clone());
        assert_eq!(two.validate(), Err(ShareError::TooManyEntries));
    }

    #[test]
    fn written_file_carries_only_allowed_fields() {
        let out = build(ShareKind::Playlist, "Liste", &sample(), &HashMap::new()).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.file.encode().unwrap()).unwrap();
        let keys = |v: &serde_json::Value| {
            let mut k: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
            k.sort();
            k
        };
        assert_eq!(
            keys(&v),
            ["entries", "format", "kind", "schema_version", "title"]
        );
        for e in v["entries"].as_array().unwrap() {
            assert_eq!(keys(e), ["artists", "duration_ms", "title", "video_id"]);
        }
        let text = String::from_utf8(out.file.encode().unwrap()).unwrap();
        for private in ["UCprivateChannelId", "MPREb_x", "ytimg", "Albüm", "ytmusic"] {
            assert!(!text.contains(private), "{private}");
        }
        assert_eq!(v["format"], "flowy-share");
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["kind"], "playlist");
    }

    #[test]
    fn rejects_malformed_unknown_and_wrong_files() {
        let ok = br#"{"format":"flowy-share","schema_version":1,"kind":"track","title":"x","entries":[{"video_id":"aaaaaaaaaaa","title":"t","artists":["a"]}]}"#;
        assert!(ShareFile::decode(ok).is_ok());
        for bad in [
            &b""[..],
            b"{}",
            b"not json",
            b"[]",
            br#"{"format":"other","schema_version":1,"kind":"track","entries":[{"video_id":"aaaaaaaaaaa"}]}"#,
            // Bilinmeyen alan (üst düzey ve giriş).
            br#"{"format":"flowy-share","schema_version":1,"kind":"track","path":"C:\\x","entries":[{"video_id":"aaaaaaaaaaa"}]}"#,
            br#"{"format":"flowy-share","schema_version":1,"kind":"track","entries":[{"video_id":"aaaaaaaaaaa","url":"http://x"}]}"#,
            // Bilinmeyen tür.
            br#"{"format":"flowy-share","schema_version":1,"kind":"album","entries":[{"video_id":"aaaaaaaaaaa"}]}"#,
        ] {
            assert!(ShareFile::decode(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
        let newer = br#"{"format":"flowy-share","schema_version":2,"kind":"track","entries":[{"video_id":"aaaaaaaaaaa"}]}"#;
        assert_eq!(
            ShareFile::decode(newer),
            Err(ShareError::UnsupportedVersion)
        );
        let empty =
            br#"{"format":"flowy-share","schema_version":1,"kind":"playlist","entries":[]}"#;
        assert_eq!(ShareFile::decode(empty), Err(ShareError::Empty));
    }

    #[test]
    fn rejects_invalid_ids() {
        for id in [
            "",
            "short",
            "aaaaaaaaaaaa",
            "aaaaaaaaaa!",
            "aaaaaaaaaa ",
            "aaaaaaaa/..",
            "ааааааааааа",
        ] {
            let json = format!(
                r#"{{"format":"flowy-share","schema_version":1,"kind":"track","entries":[{{"video_id":"{id}"}}]}}"#
            );
            assert_eq!(
                ShareFile::decode(json.as_bytes()),
                Err(ShareError::InvalidId),
                "{id:?}"
            );
        }
        assert!(is_video_id("a-_Z09abcde"));
    }

    #[test]
    fn rejects_oversized_input() {
        // Dosya sınırı.
        let big = vec![b' '; (MAX_FILE_BYTES + 1) as usize];
        assert_eq!(ShareFile::decode(&big), Err(ShareError::TooLarge));
        // Giriş sayısı sınırı.
        let entry = r#"{"video_id":"aaaaaaaaaaa"}"#;
        let many = vec![entry; MAX_ENTRIES + 1].join(",");
        let json = format!(
            r#"{{"format":"flowy-share","schema_version":1,"kind":"playlist","entries":[{many}]}}"#
        );
        assert_eq!(
            ShareFile::decode(json.as_bytes()),
            Err(ShareError::TooManyEntries)
        );
        let exact = vec![entry; MAX_ENTRIES].join(",");
        let json = format!(
            r#"{{"format":"flowy-share","schema_version":1,"kind":"playlist","entries":[{exact}]}}"#
        );
        assert!(ShareFile::decode(json.as_bytes()).is_ok());
        // Metin sınırı (karakter sayısı: çok baytlı harfler de sayılır).
        let long = "ş".repeat(MAX_STRING_CHARS + 1);
        let json = format!(
            r#"{{"format":"flowy-share","schema_version":1,"kind":"track","entries":[{{"video_id":"aaaaaaaaaaa","title":"{long}"}}]}}"#
        );
        assert_eq!(
            ShareFile::decode(json.as_bytes()),
            Err(ShareError::InvalidText)
        );
        let at_limit = "ş".repeat(MAX_STRING_CHARS);
        let json = format!(
            r#"{{"format":"flowy-share","schema_version":1,"kind":"track","entries":[{{"video_id":"aaaaaaaaaaa","title":"{at_limit}"}}]}}"#
        );
        assert!(ShareFile::decode(json.as_bytes()).is_ok());
        // Çok sanatçı, kontrol karakteri, saçma süre.
        let artists = [r#""a""#; MAX_ENTRY_ARTISTS + 1].join(",");
        let json = format!(
            r#"{{"format":"flowy-share","schema_version":1,"kind":"track","entries":[{{"video_id":"aaaaaaaaaaa","artists":[{artists}]}}]}}"#
        );
        assert_eq!(
            ShareFile::decode(json.as_bytes()),
            Err(ShareError::InvalidText)
        );
        let json = r#"{"format":"flowy-share","schema_version":1,"kind":"track","entries":[{"video_id":"aaaaaaaaaaa","title":"a\u202Eb"}]}"#;
        assert_eq!(
            ShareFile::decode(json.as_bytes()),
            Err(ShareError::InvalidText)
        );
        let json = r#"{"format":"flowy-share","schema_version":1,"kind":"track","entries":[{"video_id":"aaaaaaaaaaa","duration_ms":99999999999999}]}"#;
        assert_eq!(
            ShareFile::decode(json.as_bytes()),
            Err(ShareError::InvalidText)
        );
    }

    #[test]
    fn rejects_deep_nesting_without_overflow() {
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        assert_eq!(
            ShareFile::decode(deep.as_bytes()),
            Err(ShareError::Malformed)
        );
        let nested = r#"{"format":"flowy-share","schema_version":1,"kind":"track","title":[[[[[[[[1]]]]]]]],"entries":[]}"#;
        assert_eq!(
            ShareFile::decode(nested.as_bytes()),
            Err(ShareError::Malformed)
        );
    }

    #[test]
    fn export_cleans_text_and_reports_omissions() {
        let mut odd = track("ccccccccccc", "  Gizli\u{202E}Başlık\n", &["\u{200B}Ayşe"]);
        odd.title.push_str(&"x".repeat(400));
        let mut bad_id = track("bad id!", "Bozuk", &[]);
        bad_id.id = "kısa".into();
        let mut local = track("aaaaaaaaaaa", "Yerel", &[]);
        local.provider = "local".into();
        let tracks = vec![odd, bad_id, local];
        let out = build(ShareKind::Playlist, "Liste", &tracks, &HashMap::new()).unwrap();
        assert_eq!(out.omitted, 2);
        assert_eq!(out.file.entries.len(), 1);
        let e = &out.file.entries[0];
        assert_eq!(e.title.chars().count(), MAX_STRING_CHARS);
        assert!(!e.title.contains('\u{202E}') && !e.title.contains('\n'));
        assert_eq!(e.artists, ["Ayşe"]);
        // Dosya kendi sınırlarından geçer.
        assert!(ShareFile::decode(&out.file.encode().unwrap()).is_ok());
    }

    #[test]
    fn nothing_to_share_when_all_are_omitted_and_cap_is_reported() {
        let mut local = track("aaaaaaaaaaa", "Yerel", &[]);
        local.provider = "local".into();
        assert_eq!(
            build(ShareKind::Playlist, "L", &[local.clone()], &HashMap::new()),
            Err(ExportError {
                error: ShareError::NothingToShare,
                omitted: 1
            })
        );
        let many: Vec<Track> = (0..MAX_ENTRIES + 5)
            .map(|i| track(&format!("{i:011}"), "t", &[]))
            .collect();
        let out = build(ShareKind::Playlist, "L", &many, &HashMap::new()).unwrap();
        assert_eq!(out.file.entries.len(), MAX_ENTRIES);
        assert_eq!(out.over_limit, 5);
        // Başka sağlayıcıdan eşleşen şarkı sırasını korur.
        let matched = HashMap::from([(0, track("ddddddddddd", "Eşleşti", &[]))]);
        let out = build(
            ShareKind::Playlist,
            "L",
            &[local, track("eeeeeeeeeee", "Son", &[])],
            &matched,
        )
        .unwrap();
        let ids: Vec<_> = out
            .file
            .entries
            .iter()
            .map(|e| e.video_id.as_str())
            .collect();
        assert_eq!(ids, ["ddddddddddd", "eeeeeeeeeee"]);
        assert_eq!(out.omitted, 0);
    }

    #[test]
    fn only_non_youtube_tracks_go_through_matching() {
        let mut local = track("aaaaaaaaaaa", "Yerel", &["Ayşe"]);
        local.provider = "local".into();
        let tracks = vec![track("bbbbbbbbbbb", "YT", &[]), local];
        let todo = needs_matching(&tracks);
        assert_eq!(todo.len(), 1);
        assert_eq!(todo[0].0, 1);
        assert_eq!(todo[0].1.title, "Yerel");
        assert!(needs_matching(&sample()).is_empty());
    }

    #[test]
    fn read_checks_size_and_kind_of_file() {
        let dir = tempfile::tempdir().unwrap();
        let ok = dir.path().join("a.flowy-share");
        let out = build(ShareKind::Playlist, "L", &sample(), &HashMap::new()).unwrap();
        std::fs::write(&ok, out.file.encode().unwrap()).unwrap();
        assert_eq!(ShareFile::read(&ok).unwrap(), out.file);
        let big = dir.path().join("big.flowy-share");
        std::fs::write(&big, vec![b'x'; (MAX_FILE_BYTES + 1) as usize]).unwrap();
        assert_eq!(ShareFile::read(&big), Err(ShareError::TooLarge));
        assert_eq!(ShareFile::read(dir.path()), Err(ShareError::Unreadable));
        assert_eq!(
            ShareFile::read(&dir.path().join("yok.flowy-share")),
            Err(ShareError::Unreadable)
        );
    }

    #[test]
    fn cover_is_added_only_for_valid_youtube_ids() {
        let mut t = track("aaaaaaaaaaa", "x", &[]);
        t.thumbnails.clear();
        add_cover(&mut t);
        assert_eq!(
            t.thumbnails[0].url,
            "https://i.ytimg.com/vi/aaaaaaaaaaa/mqdefault.jpg"
        );
        let mut bad = track("../evil", "x", &[]);
        bad.thumbnails.clear();
        add_cover(&mut bad);
        assert!(bad.thumbnails.is_empty());
    }

    #[test]
    fn oversized_export_is_trimmed_and_counted_instead_of_failing() {
        let many: Vec<Track> = (0..MAX_ENTRIES + 20)
            .map(|i| {
                let mut t = track(&format!("{i:011}"), &"ş".repeat(MAX_STRING_CHARS), &[]);
                t.artists = (0..MAX_ENTRY_ARTISTS)
                    .map(|a| ArtistRef {
                        id: None,
                        name: format!("{a}{}", "k".repeat(MAX_STRING_CHARS - 2)),
                    })
                    .collect();
                t
            })
            .collect();
        let out = build(ShareKind::Playlist, "L", &many, &HashMap::new()).unwrap();
        assert!(out.file.entries.len() < MAX_ENTRIES);
        // En çok giriş tutulur: bir tane daha eklense 1 MiB aşılırdı.
        let size = |n: usize| {
            let mut f = out.file.clone();
            let extra = many[f.entries.len()..n].iter().filter_map(entry_from);
            f.entries.extend(extra);
            serde_json::to_vec_pretty(&f).unwrap().len() as u64
        };
        assert!(size(out.file.entries.len()) <= MAX_FILE_BYTES);
        assert!(size(out.file.entries.len() + 1) > MAX_FILE_BYTES);
        assert_eq!(out.file.entries.len() + out.over_limit, many.len());
        // Kalan başı korur ve kendi sınırlarından geçer.
        assert_eq!(out.file.entries[0].video_id, "00000000000");
        assert!(out.file.encode().is_ok());
    }

    #[test]
    fn nothing_to_share_keeps_the_omitted_count() {
        let mut a = track("aaaaaaaaaaa", "Yerel", &[]);
        a.provider = "local".into();
        let err = build(ShareKind::Playlist, "L", &[a.clone(), a], &HashMap::new()).unwrap_err();
        assert_eq!(err.error, ShareError::NothingToShare);
        assert_eq!(err.omitted, 2);
    }
}
