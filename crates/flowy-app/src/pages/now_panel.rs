//! "Şimdi çalan" paneli ve konum çubuğu dalga biçimi için saf yardımcılar (test edilir).

use flowy_core::QueueSource;
use flowy_plugin_api::Track;

use crate::i18n::{t, tf};
use crate::pages::{SmartPlaylist, detail::compact_audience};

/// Panelin üstündeki bağlam başlığı: "<liste adı> çalınıyor". Tek şarkı çalarken ya da kaynak
/// bilinmiyorsa boş döner (panel "Şimdi çalıyor" der). `library_title`: kenar çubuğundaki
/// liste kimliğinden ad bulur (yerel listeler, sabitlenenler).
pub fn context_title(
    source: Option<&QueueSource>,
    track: Option<&Track>,
    library_title: impl Fn(&str) -> Option<String>,
) -> String {
    let named = |name: &str| tf("{name} çalınıyor", &[("name", &name)]);
    match source {
        None | Some(QueueSource::Single) => String::new(),
        Some(QueueSource::Liked) => named(t("Beğenilenler")),
        Some(QueueSource::History) => named(t("Geçmiş")),
        Some(QueueSource::Search) => named(t("Arama sonuçları")),
        Some(QueueSource::Radio) => named(t("Radyo")),
        Some(QueueSource::Album(id)) => {
            let name = track
                .and_then(|t| t.album.as_ref())
                .filter(|a| a.id == *id)
                .map(|a| a.name.clone())
                .filter(|n| !n.trim().is_empty())
                .or_else(|| library_title(id));
            named(&name.unwrap_or_else(|| t("Albüm").to_string()))
        }
        Some(QueueSource::Artist(id)) => {
            let name = track
                .and_then(|t| t.artists.iter().find(|a| a.id.as_deref() == Some(id)))
                .map(|a| a.name.clone())
                .or_else(|| library_title(id));
            named(&name.unwrap_or_else(|| t("Sanatçı").to_string()))
        }
        Some(QueueSource::Playlist(key)) => {
            let smart = [
                SmartPlaylist::RecentFavorites,
                SmartPlaylist::ForgottenLikes,
                SmartPlaylist::NewDiscoveries,
            ]
            .into_iter()
            .find(|p| p.route_id() == key)
            .map(|p| t(p.title()).to_string());
            let name = smart.or_else(|| library_title(key));
            named(&name.unwrap_or_else(|| t("Çalma listesi").to_string()))
        }
    }
}

/// Sanatçı kartının hedefi: şarkının kimliği olan ilk sanatçısı `(kimlik, ad)`.
pub fn about_target(track: &Track) -> Option<(String, String)> {
    track.artists.iter().find_map(|a| {
        a.id.clone()
            .filter(|id| !id.is_empty())
            .map(|id| (id, a.name.clone()))
    })
}

/// "1,2 Mn abone · 5 albüm" gibi kısa satır; bilinen parça yoksa boş.
pub fn about_line(subscribers: Option<u64>, albums: usize) -> String {
    let mut parts = Vec::new();
    if let Some(n) = subscribers.filter(|n| *n > 0) {
        parts.push(tf("{n} abone", &[("n", &compact_audience(n))]));
    }
    if albums > 0 {
        parts.push(tf("{n} albüm", &[("n", &albums)]));
    }
    parts.join(" · ")
}

const MAX_BARS: usize = 100;

/// Tepe vektörünü Slint `Path` komutlarına çevirir: 400x100 görünüm kutusunda, orta çizgi
/// etrafında simetrik ince çubuklar. Boş girdide boş metin (çizilmez). En küçük çubuk
/// görünür kalır (sessiz bölümler de çizgi olarak okunur).
pub fn peaks_path(peaks: &[u8]) -> String {
    use std::fmt::Write as _;
    if peaks.is_empty() {
        return String::new();
    }
    // En çok `MAX_BARS` çubuk: 400 tepe ~390 px'e sıkışınca çubuklar birbirine karışıp bulanıyordu.
    // Gruplar en yüksek tepeyle birleşir (zirveler korunur).
    let per = peaks.len().div_ceil(MAX_BARS);
    let grouped: Vec<u8> = peaks
        .chunks(per)
        .map(|c| c.iter().copied().max().unwrap_or(0))
        .collect();
    let peaks = &grouped[..];
    let n = peaks.len();
    let width = 400.0 / n as f32;
    let bar = (width * 0.62).max(0.4);
    let mut out = String::with_capacity(n * 40);
    for (i, &p) in peaks.iter().enumerate() {
        let half = (f32::from(p) / 255.0 * 46.0).max(4.0);
        let x0 = i as f32 * width + (width - bar) / 2.0;
        let x1 = x0 + bar;
        let (y0, y1) = (50.0 - half, 50.0 + half);
        let _ = write!(
            out,
            "M{x0:.2} {y0:.1} L{x1:.2} {y0:.1} L{x1:.2} {y1:.1} L{x0:.2} {y1:.1} Z "
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_plugin_api::{AlbumRef, ArtistRef};

    fn track() -> Track {
        Track {
            provider: "yt".into(),
            id: "v1".into(),
            title: "Şarkı".into(),
            artists: vec![
                ArtistRef {
                    id: None,
                    name: "Konuk".into(),
                },
                ArtistRef {
                    id: Some("UC1".into()),
                    name: "Ana".into(),
                },
            ],
            album: Some(AlbumRef {
                id: "MPREb_1".into(),
                name: "Albümüm".into(),
            }),
            duration_ms: None,
            thumbnails: vec![],
            view_count: None,
            explicit: false,
        }
    }

    #[test]
    fn titles_follow_the_queue_source() {
        let none = |_: &str| None;
        assert_eq!(context_title(None, Some(&track()), none), "");
        assert_eq!(
            context_title(Some(&QueueSource::Single), Some(&track()), none),
            ""
        );
        assert_eq!(
            context_title(Some(&QueueSource::Liked), None, none),
            "Beğenilenler çalınıyor"
        );
        assert_eq!(
            context_title(
                Some(&QueueSource::Album("MPREb_1".into())),
                Some(&track()),
                none
            ),
            "Albümüm çalınıyor"
        );
        assert_eq!(
            context_title(
                Some(&QueueSource::Album("baska".into())),
                Some(&track()),
                none
            ),
            "Albüm çalınıyor"
        );
        assert_eq!(
            context_title(
                Some(&QueueSource::Artist("UC1".into())),
                Some(&track()),
                none
            ),
            "Ana çalınıyor"
        );
        assert_eq!(
            context_title(
                Some(&QueueSource::Playlist("smart:forgotten-likes".into())),
                None,
                none
            ),
            "Unutulan beğeniler çalınıyor"
        );
        let lib = |id: &str| (id == "local:3").then(|| "Yol listesi".to_string());
        assert_eq!(
            context_title(Some(&QueueSource::Playlist("local:3".into())), None, lib),
            "Yol listesi çalınıyor"
        );
        assert_eq!(
            context_title(Some(&QueueSource::Playlist("local:9".into())), None, lib),
            "Çalma listesi çalınıyor"
        );
    }

    #[test]
    fn about_target_skips_artists_without_an_id() {
        assert_eq!(
            about_target(&track()),
            Some(("UC1".to_string(), "Ana".to_string()))
        );
        let mut t = track();
        t.artists.truncate(1);
        assert_eq!(about_target(&t), None);
    }

    #[test]
    fn about_line_joins_known_parts() {
        assert_eq!(about_line(None, 0), "");
        assert_eq!(about_line(Some(0), 0), "");
        assert_eq!(about_line(Some(1_250_000), 5), "1,3 Mn abone · 5 albüm");
        assert_eq!(about_line(None, 2), "2 albüm");
    }

    #[test]
    fn peaks_become_symmetric_bars_inside_the_viewbox() {
        assert_eq!(peaks_path(&[]), "");
        let path = peaks_path(&[0, 255]);
        assert_eq!(path.matches('M').count(), 2);
        assert_eq!(path.matches('Z').count(), 2);
        // En sessiz çubuk bile görünür (4 birim yarı yükseklik), en yüksek kutuya sığar.
        assert!(path.contains("M"), "{path}");
        let nums: Vec<f32> = path
            .split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .filter(|s| !s.is_empty())
            .map(|s| s.parse().unwrap())
            .collect();
        assert!(nums.iter().all(|n| (0.0..=400.0).contains(n)), "{nums:?}");
        let full = peaks_path(&vec![200; 400]);
        assert_eq!(full.matches('M').count(), MAX_BARS);
        assert!(full.len() < 40_000);
        // Sınırlar: tüm koordinatlar 400x100 kutuda, ilk çubuk sola, son çubuk sağa yakın.
        let mut xs = Vec::new();
        let mut it = full.split_whitespace();
        while let Some(tok) = it.next() {
            if tok == "Z" {
                continue;
            }
            let x: f32 = tok[1..].parse().unwrap();
            let y: f32 = it.next().unwrap().parse().unwrap();
            assert!(
                (0.0..=400.0).contains(&x) && (0.0..=100.0).contains(&y),
                "{x} {y}"
            );
            xs.push(x);
        }
        let (min, max) = xs
            .iter()
            .fold((f32::MAX, f32::MIN), |(a, b), &x| (a.min(x), b.max(x)));
        assert!(min < 1.0 && max > 399.0, "{min} {max}");
    }
}
