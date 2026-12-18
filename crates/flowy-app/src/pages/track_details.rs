//! "Şarkı ayrıntıları" paneli: uygulamanın zaten bildiği verilerden satırlar üretir (çözülmüş
//! akış, ses önbelleği, dosya başlığı, seçilen başka kayıt, içe aktarma eşleşmesi). Ağa çıkılmaz.

use flowy_core::stream_info::{TrackDetails, itag_info};
use flowy_plugin_api::Track;

use crate::i18n::{mark, t, tf};

/// Sağlayıcı kimliğinin kullanıcıya gösterilen adı.
pub fn provider_name(id: &str) -> String {
    match id {
        "ytmusic" | "youtube" | "yt" => "YouTube Music".to_string(),
        other => other.to_string(),
    }
}

/// 44100 → "44,1 kHz".
pub fn khz(rate: u32) -> String {
    let k = f64::from(rate) / 1000.0;
    let text = if rate.is_multiple_of(1000) {
        format!("{k:.0}")
    } else {
        format!("{k:.1}")
    };
    format!("{} kHz", text.replace('.', ","))
}

pub fn channels_label(n: u16) -> String {
    match n {
        1 => t("Mono").to_string(),
        2 => t("Stereo").to_string(),
        n => tf("{n} kanal", &[("n", &n)]),
    }
}

/// Normalleştirme düzeltmesi (dB, ≤ 0): motor yalnız kısar. 0 ya da kapalıysa `None`.
pub fn gain_db(loudness_db: Option<f32>) -> Option<f32> {
    let g = flowy_audio::gain::normalization_gain(loudness_db);
    (g < 1.0).then(|| 20.0 * g.log10())
}

fn db(v: f32) -> String {
    format!("{v:.1} dB").replace('.', ",")
}

/// Panel satırları: (etiket, değer). `normalize`: ses düzeyi eşitleme ayarı açık mı.
pub fn rows(
    track: &Track,
    d: &TrackDetails,
    normalize: bool,
    duration_ms: Option<u64>,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut add = |k: &str, v: String| out.push((t(k).to_string(), v));

    add(mark("Sağlayıcı"), provider_name(&track.provider));
    add(mark("Video kimliği"), track.id.clone());
    if let Some(alt) = &d.alternative {
        let kind = match alt.kind.as_str() {
            "live" => t("canlı"),
            "video" => t("video"),
            _ => t("şarkı"),
        };
        add(
            mark("Seçilen kayıt"),
            format!("{} ({kind}, {})", alt.title, alt.id),
        );
    }

    // Kaynak: ağdan mı, ses önbelleğinden mi, indirilmiş mi.
    let source = match (&d.cache, &d.stream) {
        (Some(c), _) if c.pinned => t("İndirilmiş").to_string(),
        (Some(_), Some(s)) if s.from_cache => t("Ses önbelleğinden (ağ kullanılmadı)").to_string(),
        (Some(_), _) => t("Ses önbelleğinde var").to_string(),
        (None, Some(_)) => t("Ağdan akıtılıyor").to_string(),
        (None, None) => t("Henüz çalınmadı, önbellekte yok").to_string(),
    };
    add(mark("Kaynak"), source);

    // Kodlayıcı ve veri hızı.
    let itag = d.cache.as_ref().map(|c| c.itag.as_str());
    let nominal = itag.and_then(itag_info);
    let codec = d
        .stream
        .as_ref()
        .map(|s| s.codec.clone())
        .or_else(|| d.cache.as_ref().map(|_| "AAC".to_string()));
    if let Some(codec) = codec {
        add(mark("Kodek"), codec);
    }
    let announced = d.stream.as_ref().map(|s| s.bitrate_kbps).filter(|b| *b > 0);
    let from_file = d
        .cache
        .as_ref()
        .zip(duration_ms.filter(|ms| *ms > 0))
        .map(|(c, ms)| (c.bytes as f64 * 8.0 / ms as f64) as u32);
    match (announced, from_file, nominal) {
        (Some(b), _, _) => add(mark("Veri hızı"), tf("{n} kb/sn", &[("n", &b)])),
        (None, Some(b), _) => add(
            mark("Veri hızı"),
            tf("≈ {n} kb/sn (dosya boyundan)", &[("n", &b)]),
        ),
        (None, None, Some((_, b))) => add(
            mark("Veri hızı"),
            tf("≈ {n} kb/sn (biçime göre)", &[("n", &b)]),
        ),
        _ => {}
    }
    match &d.audio {
        Some(a) => {
            add(mark("Örnekleme hızı"), khz(a.sample_rate));
            add(mark("Kanal"), channels_label(a.channels));
            add(mark("Kapsayıcı"), format!("MP4 ({})", a.brand));
        }
        None => {
            if let Some((container, _)) = nominal {
                add(mark("Kapsayıcı"), container.to_string());
            }
            add(
                mark("Örnekleme hızı"),
                t("Önbelleğe alınınca görünür").to_string(),
            );
        }
    }
    if let Some(c) = &d.cache {
        add(
            mark("Önbellek boyutu"),
            super::settings::format_bytes(c.bytes),
        );
    }

    // Ses düzeyi ve eşitleme.
    let loudness = d
        .stream
        .as_ref()
        .and_then(|s| s.loudness_db)
        .or_else(|| d.cache.as_ref().and_then(|c| c.loudness_db));
    match loudness {
        Some(l) => add(mark("Ses düzeyi"), db(l)),
        None => add(mark("Ses düzeyi"), t("Bilinmiyor").to_string()),
    }
    add(
        mark("Ses eşitleme"),
        match (normalize, gain_db(loudness)) {
            (false, _) => t("Kapalı").to_string(),
            (true, Some(g)) => tf("Açık, {db} uygulanıyor", &[("db", &db(g))]),
            (true, None) => t("Açık, bu şarkıya düzeltme gerekmiyor").to_string(),
        },
    );

    if let Some(m) = &d.import {
        let gap = m
            .duration_gap_ms
            .map(|g| tf("{n} sn süre farkı", &[("n", &(g / 1000))]))
            .unwrap_or_default();
        let pct = (m.score * 100.0).round() as u32;
        let mut v = format!(
            "“{} – {}”, {}",
            m.source_title,
            m.source_artists,
            tf("%{n} eşleşme", &[("n", &pct)])
        );
        if !gap.is_empty() {
            v.push_str(", ");
            v.push_str(&gap);
        }
        add(mark("İçe aktarma eşleşmesi"), v);
    }
    out
}

/// "+0:07" / "-0:12" / "aynı süre" (1 sn altı).
pub fn diff_label(diff_ms: Option<i64>) -> String {
    match diff_ms {
        None => t("süre bilinmiyor").to_string(),
        Some(d) if d.abs() < 1000 => t("aynı süre").to_string(),
        Some(d) => {
            let s = d.abs() / 1000;
            format!("{}{}:{:02}", if d < 0 { '-' } else { '+' }, s / 60, s % 60)
        }
    }
}

/// "Başlık · Şarkı · +0:07 (varsayılan)": "Başka kayıt seç" menü satırı.
pub fn candidate_label(c: &flowy_core::Candidate) -> String {
    let kind = match c.kind {
        flowy_core::CandidateKind::Song => t("Şarkı"),
        flowy_core::CandidateKind::Video => t("Video"),
        flowy_core::CandidateKind::Live => t("Canlı"),
    };
    let artist = c.track.artist_line();
    let head = if artist.is_empty() {
        c.track.title.clone()
    } else {
        format!("{} — {}", c.track.title, artist)
    };
    let mut s = format!("{} · {} · {}", head, kind, diff_label(c.duration_diff_ms));
    if c.is_default {
        s.push_str(" · ");
        s.push_str(t("varsayılan"));
    }
    s
}

/// Satırları iletişim kutusu metnine çevirir ("Etiket: değer", satır satır).
pub fn text(rows: &[(String, String)]) -> String {
    rows.iter()
        .map(|(k, v)| format!("{k}: {v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use flowy_core::stream_info::{CacheDetails, Mp4Audio, StreamInfo};
    use flowy_plugin_api::ArtistRef;
    use flowy_store::{Alternative, ImportMatch};

    use super::*;

    fn track() -> Track {
        Track {
            provider: "ytmusic".into(),
            id: "abc123".into(),
            title: "Şarkı".into(),
            artists: vec![ArtistRef {
                id: None,
                name: "Sanatçı".into(),
            }],
            album: None,
            duration_ms: Some(200_000),
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn base() -> TrackDetails {
        TrackDetails {
            key: "ytmusic:abc123".into(),
            stream: None,
            cache: None,
            audio: None,
            alternative: None,
            import: None,
        }
    }

    fn get<'a>(rows: &'a [(String, String)], key: &str) -> Option<&'a str> {
        rows.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    #[test]
    fn unplayed_track_shows_ids_and_no_invented_stream_facts() {
        let r = rows(&track(), &base(), true, Some(200_000));
        assert_eq!(get(&r, "Sağlayıcı"), Some("YouTube Music"));
        assert_eq!(get(&r, "Video kimliği"), Some("abc123"));
        assert_eq!(get(&r, "Kaynak"), Some("Henüz çalınmadı, önbellekte yok"));
        assert_eq!(get(&r, "Kodek"), None);
        assert_eq!(get(&r, "Veri hızı"), None);
        assert_eq!(
            get(&r, "Örnekleme hızı"),
            Some("Önbelleğe alınınca görünür")
        );
        assert_eq!(get(&r, "Ses düzeyi"), Some("Bilinmiyor"));
    }

    #[test]
    fn cached_playback_reports_codec_rate_channels_gain_and_source() {
        let mut d = base();
        d.stream = Some(StreamInfo {
            key: d.key.clone(),
            codec: "AAC".into(),
            bitrate_kbps: 129,
            content_length: Some(3_000_000),
            loudness_db: Some(3.4),
            from_cache: true,
        });
        d.cache = Some(CacheDetails {
            bytes: 3_200_000,
            pinned: false,
            itag: "140".into(),
            loudness_db: Some(3.4),
        });
        d.audio = Some(Mp4Audio {
            brand: "M4A".into(),
            sample_rate: 44_100,
            channels: 2,
        });
        let r = rows(&track(), &d, true, Some(200_000));
        assert_eq!(
            get(&r, "Kaynak"),
            Some("Ses önbelleğinden (ağ kullanılmadı)")
        );
        assert_eq!(get(&r, "Kodek"), Some("AAC"));
        assert_eq!(get(&r, "Veri hızı"), Some("129 kb/sn"));
        assert_eq!(get(&r, "Örnekleme hızı"), Some("44,1 kHz"));
        assert_eq!(get(&r, "Kanal"), Some("Stereo"));
        assert_eq!(get(&r, "Kapsayıcı"), Some("MP4 (M4A)"));
        assert_eq!(get(&r, "Ses düzeyi"), Some("3,4 dB"));
        assert_eq!(get(&r, "Ses eşitleme"), Some("Açık, -3,4 dB uygulanıyor"));
        let off = rows(&track(), &d, false, Some(200_000));
        assert_eq!(get(&off, "Ses eşitleme"), Some("Kapalı"));
    }

    #[test]
    fn quiet_tracks_need_no_gain_and_downloads_are_labelled() {
        let mut d = base();
        d.cache = Some(CacheDetails {
            bytes: 3_200_000,
            pinned: true,
            itag: "140".into(),
            loudness_db: Some(-2.0),
        });
        let r = rows(&track(), &d, true, Some(200_000));
        assert_eq!(get(&r, "Kaynak"), Some("İndirilmiş"));
        assert_eq!(
            get(&r, "Ses eşitleme"),
            Some("Açık, bu şarkıya düzeltme gerekmiyor")
        );
        // Bitrate falls back to size / duration, then to the format table.
        assert_eq!(get(&r, "Veri hızı"), Some("≈ 128 kb/sn (dosya boyundan)"));
        let r2 = rows(&track(), &d, true, None);
        assert_eq!(get(&r2, "Veri hızı"), Some("≈ 128 kb/sn (biçime göre)"));
        assert_eq!(get(&r2, "Kapsayıcı"), Some("MP4 (M4A)"));
    }

    #[test]
    fn import_match_and_alternative_are_listed() {
        let mut d = base();
        d.import = Some(ImportMatch {
            source_title: "Kaynak şarkı".into(),
            source_artists: "A, B".into(),
            score: 0.93,
            duration_gap_ms: Some(2_400),
        });
        d.alternative = Some(Alternative {
            provider: "ytmusic".into(),
            id: "live9".into(),
            title: "Canlı kayıt".into(),
            kind: "live".into(),
            duration_ms: None,
        });
        let r = rows(&track(), &d, false, None);
        assert_eq!(
            get(&r, "İçe aktarma eşleşmesi"),
            Some("“Kaynak şarkı – A, B”, %93 eşleşme, 2 sn süre farkı")
        );
        assert_eq!(get(&r, "Seçilen kayıt"), Some("Canlı kayıt (canlı, live9)"));
        let txt = text(&r);
        assert!(txt.starts_with("Sağlayıcı: YouTube Music\nVideo kimliği: abc123"));
    }

    #[test]
    fn candidate_rows_show_kind_and_duration_difference() {
        use flowy_core::{Candidate, CandidateKind};
        let mk = |title: &str, kind, diff, is_default| Candidate {
            track: Track {
                title: title.into(),
                artists: vec![],
                ..track()
            },
            kind,
            duration_diff_ms: diff,
            is_default,
        };
        assert_eq!(
            candidate_label(&mk("A", CandidateKind::Song, Some(0), true)),
            "A · Şarkı · aynı süre · varsayılan"
        );
        assert_eq!(
            candidate_label(&mk("B", CandidateKind::Live, Some(67_000), false)),
            "B · Canlı · +1:07"
        );
        assert_eq!(
            candidate_label(&mk("C", CandidateKind::Video, Some(-12_500), false)),
            "C · Video · -0:12"
        );
        assert_eq!(
            candidate_label(&mk("D", CandidateKind::Video, None, false)),
            "D · Video · süre bilinmiyor"
        );
        // The artist is shown so a cover or another upload of the same title can be told apart.
        let mut with_artist = mk("E", CandidateKind::Song, Some(0), false);
        with_artist.track.artists = vec![ArtistRef {
            id: None,
            name: "Sanatçı".into(),
        }];
        assert_eq!(
            candidate_label(&with_artist),
            "E — Sanatçı · Şarkı · aynı süre"
        );
    }

    #[test]
    fn khz_formats_with_a_decimal_comma() {
        assert_eq!(khz(44_100), "44,1 kHz");
        assert_eq!(khz(48_000), "48 kHz");
        assert_eq!(gain_db(Some(-1.0)), None);
        assert_eq!(gain_db(None), None);
    }
}
