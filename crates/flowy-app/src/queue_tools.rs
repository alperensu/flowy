//! Kuyruk araçları: canlı süzme (kuyruğa dokunmadan) ve kuyruğu liste olarak kaydetme.
//! Saf işlevler; arayüz bağlantısı `bridge.rs`te.

use flowy_plugin_api::Track;
use flowy_store::normalize_name;

/// Sorgunun her sözcüğü başlıkta ya da sanatçıda geçiyorsa eşleşir. Büyük/küçük harf ve
/// Türkçe harfler katlanır ("ISPARTA" == "ısparta" == "Isparta"); boş sorgu her şeyi eşler.
pub fn matches(query: &str, title: &str, artist: &str) -> bool {
    matches_normalized(&normalize_name(query), title, artist)
}

/// [`matches`] için sorgusu önceden katlanmış hâl (satır başına yeniden katlamamak için).
fn matches_normalized(q: &str, title: &str, artist: &str) -> bool {
    if q.is_empty() {
        return true;
    }
    let hay = normalize_name(&format!("{title} {artist}"));
    q.split(' ').all(|word| hay.contains(word))
}

/// Satır satır "gizli mi": süzgeç boşsa hiçbiri gizli değil.
pub fn hidden_mask(query: &str, tracks: &[Track]) -> Vec<bool> {
    let q = normalize_name(query);
    if q.is_empty() {
        return vec![false; tracks.len()];
    }
    tracks
        .iter()
        .map(|t| !matches_normalized(&q, &t.title, &t.artist_line()))
        .collect()
}

/// Süzgeç etkin mi (boşluktan başka bir şey yazıldı).
pub fn is_active(query: &str) -> bool {
    !normalize_name(query).is_empty()
}

/// "Kuyruk – 18.12.2026".
pub fn list_name(day: u32, month: u32, year: i32) -> String {
    format!("Kuyruk – {day:02}.{month:02}.{year}")
}

/// Listeye kaydedilecek şarkılar: çalan şarkı, ardından sıradakiler. Akıllı karıştırma
/// önerileri kullanıcının seçtiği şarkılar olmadığı için kaydedilmez.
pub fn list_tracks(
    current: Option<&Track>,
    upcoming: &[Track],
    recommended: &[bool],
) -> Vec<Track> {
    current
        .into_iter()
        .chain(
            upcoming
                .iter()
                .enumerate()
                .filter(|(i, _)| !recommended.get(*i).copied().unwrap_or(false))
                .map(|(_, t)| t),
        )
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use flowy_plugin_api::ArtistRef;

    use super::*;

    fn track(id: &str, title: &str, artist: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: title.into(),
            artists: vec![ArtistRef {
                id: None,
                name: artist.into(),
            }],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn filter_folds_turkish_letters_and_case() {
        assert!(matches("ısparta", "Isparta Gülü", "Ezginin Günlüğü"));
        assert!(matches("ISPARTA", "ısparta gülü", "x"));
        assert!(matches("İstanbul", "istanbul", "y"));
        assert!(matches("gunlugu", "x", "Ezginin Günlüğü"));
        assert!(matches("şeker", "SEKER", "z"));
    }

    #[test]
    fn filter_needs_every_word_in_title_or_artist() {
        assert!(matches("ezginin gül", "Isparta Gülü", "Ezginin Günlüğü"));
        assert!(!matches("ezginin kar", "Isparta Gülü", "Ezginin Günlüğü"));
        assert!(matches("   ", "a", "b"));
        assert!(matches("", "a", "b"));
    }

    #[test]
    fn mask_marks_non_matching_rows_hidden_without_touching_the_queue() {
        let queue = vec![
            track("1", "Gül", "Sanatçı A"),
            track("2", "Kar", "Sanatçı B"),
            track("3", "Gülümse", "Sanatçı B"),
        ];
        let before = queue.clone();
        assert_eq!(hidden_mask("gül", &queue), [false, true, false]);
        assert_eq!(hidden_mask("sanatçı b", &queue), [true, false, false]);
        assert_eq!(hidden_mask("", &queue), [false, false, false]);
        assert_eq!(queue, before);
        assert!(is_active("x") && !is_active("  "));
    }

    #[test]
    fn saved_list_is_current_plus_upcoming_without_recommendations() {
        let cur = track("c", "Şimdi", "S");
        let up = vec![
            track("1", "a", "s"),
            track("2", "b", "s"),
            track("3", "c", "s"),
        ];
        let saved = list_tracks(Some(&cur), &up, &[false, true, false]);
        let ids: Vec<&str> = saved.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["c", "1", "3"]);
        assert_eq!(list_tracks(None, &up, &[]).len(), 3);
        assert!(list_tracks(None, &[], &[]).is_empty());
    }

    #[test]
    fn default_name_has_the_date() {
        assert_eq!(list_name(5, 1, 2027), "Kuyruk – 05.01.2027");
    }
}
