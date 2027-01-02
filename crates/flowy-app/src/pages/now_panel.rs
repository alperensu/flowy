//! "Şimdi çalan" paneli ve konum çubuğu dalga biçimi için saf yardımcılar (test edilir).

use flowy_core::QueueSource;
use flowy_plugin_api::Track;

use crate::i18n::{t, tf};
use crate::pages::{SmartPlaylist, detail::compact_audience};

/// Panelin üstündeki bağlam başlığı: "<liste adı> çalınıyor". Ad boşsa boş döner (panel
/// "Şimdi çalıyor" der).
pub fn context_title(name: &str) -> String {
    if name.is_empty() {
        return String::new();
    }
    tf("{name} çalınıyor", &[("name", &name)])
}

/// Çalan sıranın adı (liste, albüm, sanatçı). Tek şarkı çalarken ya da kaynak bilinmiyorsa boş.
/// `library_title`: kenar çubuğundaki liste kimliğinden ad bulur (yerel listeler, sabitlenenler).
pub fn context_name(
    source: Option<&QueueSource>,
    track: Option<&Track>,
    library_title: impl Fn(&str) -> Option<String>,
) -> String {
    // Albüm ve sanatçı adı dış veridir: denetim ve yön karakterleri atılır, uzunluk sınırlanır.
    let named = |name: &str| crate::pages::ui_text(name).to_string();
    match source {
        None | Some(QueueSource::Single) => String::new(),
        Some(QueueSource::Liked) => named(t("Beğenilenler")),
        Some(QueueSource::History) => named(t("Geçmiş")),
        Some(QueueSource::Search) => named(t("Arama sonuçları")),
        Some(QueueSource::Radio) => named(t("Radyo")),
        Some(QueueSource::Automatic(id)) => {
            named(&library_title(id).unwrap_or_else(|| t("Otomatik listeler").to_string()))
        }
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
                SmartPlaylist::OfflineReady,
                SmartPlaylist::RecentFavorites,
                SmartPlaylist::ForgottenLikes,
                SmartPlaylist::NewDiscoveries,
            ]
            .into_iter()
            .find(|p| p.route_id() == key)
            .map(|p| t(p.title()).to_string());
            let local_library =
                (key == crate::pages::LOCAL_LIBRARY_ROUTE).then(|| t("Yerel müzik").to_string());
            let name = smart.or(local_library).or_else(|| library_title(key));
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

/// Dalga biçimi için üretilen örnek sayısı. Slint çubuk sayısını çubuğun gerçek genişliğinden
/// hesaplar ve bu örneklerden en yakınını seçer.
pub const WAVE_POINTS: usize = 240;

/// Tepe vektörünü konum çubuğunun çubuk yüksekliklerine (0..1) çevirir. Örnekler `WAVE_POINTS`
/// değerine en yüksek tepeyle indirilir (zirveler korunur), en yüksek değer 1'e ölçeklenir
/// (sessiz parçalar da görünür), karekök benzeri bir eğriyle kısık bölümler yükseltilir ve
/// komşularla hafifçe yumuşatılır. Boş girdide boş vektör (dalga çizilmez).
pub fn wave_bars(peaks: &[u8]) -> Vec<f32> {
    if peaks.is_empty() {
        return Vec::new();
    }
    let n = peaks.len().min(WAVE_POINTS);
    let mut raw: Vec<f32> = (0..n)
        .map(|i| {
            let lo = i * peaks.len() / n;
            let hi = ((i + 1) * peaks.len() / n).max(lo + 1);
            f32::from(peaks[lo..hi].iter().copied().max().unwrap_or(0)) / 255.0
        })
        .collect();
    let top = raw.iter().copied().fold(0.0_f32, f32::max);
    if top <= 0.0 {
        return vec![0.0; n];
    }
    for v in &mut raw {
        *v = (*v / top).powf(0.7);
    }
    (0..n)
        .map(|i| {
            let prev = raw[i.saturating_sub(1)];
            let next = raw[(i + 1).min(n - 1)];
            (prev * 0.25 + raw[i] * 0.5 + next * 0.25).clamp(0.0, 1.0)
        })
        .collect()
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
    fn baglam_adi_temizlenir_ve_sinirlanir() {
        let uzun = format!("Ad\u{202E}\u{7}{}", "ş".repeat(5000));
        let ad = context_name(
            Some(&QueueSource::Playlist("PL1".into())),
            None,
            |_: &str| Some(uzun.clone()),
        );
        assert!(ad.starts_with("Adş"), "{ad}");
        assert!(ad.chars().count() <= crate::pages::DISPLAY_MAX_CHARS + 1);
    }

    #[test]
    fn titles_follow_the_queue_source() {
        let none = |_: &str| None;
        assert_eq!(context_name(None, Some(&track()), none), "");
        assert_eq!(
            context_name(Some(&QueueSource::Single), Some(&track()), none),
            ""
        );
        assert_eq!(
            context_name(Some(&QueueSource::Liked), None, none),
            "Beğenilenler"
        );
        assert_eq!(
            context_name(
                Some(&QueueSource::Album("MPREb_1".into())),
                Some(&track()),
                none
            ),
            "Albümüm"
        );
        assert_eq!(
            context_name(
                Some(&QueueSource::Album("baska".into())),
                Some(&track()),
                none
            ),
            "Albüm"
        );
        assert_eq!(
            context_name(
                Some(&QueueSource::Artist("UC1".into())),
                Some(&track()),
                none
            ),
            "Ana"
        );
        assert_eq!(
            context_name(
                Some(&QueueSource::Playlist("smart:forgotten-likes".into())),
                None,
                none
            ),
            "Unutulan beğeniler"
        );
        let lib = |id: &str| (id == "local:3").then(|| "Yol listesi".to_string());
        assert_eq!(
            context_name(Some(&QueueSource::Playlist("local:3".into())), None, lib),
            "Yol listesi"
        );
        assert_eq!(
            context_name(Some(&QueueSource::Playlist("local:9".into())), None, lib),
            "Çalma listesi"
        );
        assert_eq!(context_title("Gece"), "Gece çalınıyor");
        assert_eq!(context_title(""), "");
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
    fn peaks_become_normalized_bar_heights() {
        assert!(wave_bars(&[]).is_empty());
        let bars = wave_bars(&[0, 40, 255, 40, 0]);
        assert_eq!(bars.len(), 5);
        assert!(bars.iter().all(|v| (0.0..=1.0).contains(v)), "{bars:?}");
        let max = bars.iter().copied().fold(0.0, f32::max);
        assert_eq!(max, bars[2]);
        let quiet = wave_bars(&vec![20; 400]);
        assert_eq!(quiet.len(), WAVE_POINTS);
        assert!(quiet.iter().all(|v| *v > 0.95), "{:?}", &quiet[..3]);
        assert_eq!(wave_bars(&[0, 0, 0]), vec![0.0; 3]);
        let mut long = vec![10u8; 4000];
        long[1234] = 255;
        let g = wave_bars(&long);
        assert_eq!(g.len(), WAVE_POINTS);
        assert!(g.iter().any(|v| *v > 0.5));
    }
}
