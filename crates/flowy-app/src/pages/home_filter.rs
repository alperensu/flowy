//! Kişisel olmayan ana sayfa rafları (ülke rafı, "Yeni çıkanlar"ın dolgusu, bölge
//! listeleri, ilk açılış rafı) için öneri süzgeci: siyasi, taraftar/kulüp ve
//! dini-siyasi vaaz içerikleri ile düşük emekli ("music lab", "AI music", "sped up")
//! kanallar önerilmez. Bu içerikler aramada ve kullanıcının kendi geçmişinin götürdüğü
//! yerde görünmeye devam eder: süzgeç yalnız `home.rs` öneri raflarında çağrılır, aramada,
//! kitaplıkta ve geçmişten türeyen raflarda hiç çağrılmaz; geçmişteki sanatçılar muaf.
//!
//! Dil ya da etnik köken süzülmez: Kürtçe, Arapça ya da herhangi bir dildeki şarkı aynı
//! kurallara tabidir; yalnız aşağıdaki konular dışarıda kalır.
//!
//! Eşleşme büyük/küçük harf ve aksan duyarsızdır (Türkçe ve Kürtçe harfler katlanır) ve
//! tam kelime ya da kelime öbeği üzerindendir. Listeleri genişletmek için
//! yalnız aşağıdaki sabitlere öbek eklemek yeter (katlanmış biçimde yazılır).

use flowy_plugin_api::MediaItem;
use flowy_store::normalize_name;

/// Siyasi partiler, örgütler, liderler, sloganlar, seçim ve propaganda içerikleri.
pub const POLITICAL: &[&str] = &[
    // Partiler ve örgütler
    "akp",
    "ak parti",
    "chp",
    "mhp",
    "hdp",
    "dem parti",
    "iyi parti",
    "huda par",
    "pkk",
    "ypg",
    "pyd",
    "hamas",
    "hizbullah",
    "ulkucu",
    "ulku ocaklari",
    // Liderler. Ad ve soyadları yalnız birlikte eşleştir.
    "tayyip erdogan",
    "kemal kilicdaroglu",
    "devlet bahceli",
    "abdullah ocalan",
    "serok apo",
    "ekrem imamoglu",
    "selahattin demirtas",
    "meral aksener",
    // Slogan, seçim ve propaganda
    "secim sarkisi",
    "secim muzigi",
    "kampanya sarkisi",
    "siyasi propaganda",
    "secim propagandasi",
    "istiklal marsi",
    "biji serok",
    "gerila",
    "geriller",
    "serhildan",
    "sehid namirin",
    "sehitler olmez",
];

/// Kulüp ve taraftar içerikleri (kulüp marşları, tribün besteleri).
pub const SPORTS: &[&str] = &[
    "taraftar",
    "tribun",
    "ultras",
    "ultraslan",
    "kulup marsi",
    "trabzonspor",
    "amedspor",
    "bursaspor",
    "ankaragucu",
    "kocaelispor",
    "samsunspor",
    "sakaryaspor",
    "eskisehirspor",
    "adana demirspor",
    "amed spor",
    "spor marsi",
    "spor kulubu",
    "spor taraftar",
    "spor taraftarlari",
];

/// Aynı zamanda semt ya da mekân adı olan kulüpler ("Canlı Kayıtlar Beşiktaş 2019" bir
/// konser kaydı): yalnız aynı metinde [`CLUB_CONTEXT`] sözcüklerinden biri de varsa sayılır.
pub const CLUB_PLACES: &[&str] = &[
    "galatasaray",
    "fenerbahce",
    "besiktas",
    "goztepe",
    "karsiyaka",
    "basaksehir",
];

/// Semt adını kulüp olarak okutan sözcükler.
pub const CLUB_CONTEXT: &[&str] = &[
    "marsi",
    "marslari",
    "bestesi",
    "besteleri",
    "taraftar",
    "taraftari",
    "taraftarlari",
    "tribun",
    "sampiyon",
    "sampiyonluk",
    "sampiyonluk sarkisi",
    "sk",
    "jk",
    "fk",
    "forza",
];

/// Müzik diye etiketlenmiş dini-siyasi vaaz ve sohbetler.
pub const SERMON: &[&str] = &[
    "vaaz",
    "vaazi",
    "hutbe",
    "hutbesi",
    "cuma sohbeti",
    "dini sohbet",
    "cihad",
    "cihat",
    "jihad",
    "hilafet",
    "seriat",
];

/// Yapay zekâ üretimi ya da emeksiz görünen kanal ve yüklemeler.
pub const LOW_EFFORT: &[&str] = &[
    "music lab",
    "musiclab",
    "ai music",
    "ai cover",
    "ai song",
    "suno ai",
    "made with suno",
    "suno ile uretildi",
    "lofi generator",
    "sped up",
    "speed up",
    "slowed",
    "slowed reverb",
    "nightcore",
    "8d audio",
    "bass boosted",
];

/// Dışarıda bırakma nedeni.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Political,
    Sports,
    Sermon,
    LowEffort,
}

/// Türkçe ve Kürtçe harfleri katlar, küçük harfe çevirir, kelimeleri tek boşlukla ayırır.
pub fn fold(s: &str) -> String {
    let pre: String = s
        .chars()
        .map(|c| match c {
            'â' | 'Â' | 'à' | 'á' | 'ä' => 'a',
            'ê' | 'Ê' | 'é' | 'è' | 'ë' => 'e',
            'î' | 'Î' | 'í' | 'ì' | 'ï' => 'i',
            'û' | 'Û' | 'ú' | 'ù' => 'u',
            'ô' | 'ó' | 'ò' => 'o',
            c => c,
        })
        .collect();
    normalize_name(&pre)
}

/// Bitişik yazılan kulüp adları ("Amedspor", "Sivasspor"). Ayrı yazılan "spor"
/// yalnız yukarıdaki kulüp öbekleriyle eşleşir.
fn has_club_token(text: &str) -> bool {
    text.split(' ')
        .any(|w| w.len() > 5 && w.ends_with("spor") && w != "motorspor")
}

/// Metnin (başlık, sanatçı ya da kanal adı) dışarıda bırakılma nedeni.
pub fn classify_text(s: &str) -> Option<Reason> {
    let t = fold(s);
    if t.is_empty() {
        return None;
    }
    // Metni bir kez çevrele: bu boşluklar tam sözcük eşleşmesini sağlar.
    let padded = format!(" {t} ");
    let any = |list: &[&str]| list.iter().any(|p| padded.contains(&format!(" {p} ")));
    let club_place = any(CLUB_PLACES) && any(CLUB_CONTEXT);
    if any(SPORTS) || club_place || has_club_token(&t) {
        Some(Reason::Sports)
    } else if any(POLITICAL) {
        Some(Reason::Political)
    } else if any(SERMON) {
        Some(Reason::Sermon)
    } else if any(LOW_EFFORT) {
        Some(Reason::LowEffort)
    } else {
        None
    }
}

/// Öğenin metinleri: başlık, sanatçılar, albüm ya da liste sahibi.
fn texts(m: &MediaItem) -> Vec<&str> {
    match m {
        MediaItem::Track(t) => {
            let mut v = vec![t.title.as_str()];
            v.extend(t.artists.iter().map(|a| a.name.as_str()));
            v.extend(t.album.as_ref().map(|a| a.name.as_str()));
            v
        }
        MediaItem::Album(a) => {
            let mut v = vec![a.title.as_str()];
            v.extend(a.artists.iter().map(|x| x.name.as_str()));
            v
        }
        MediaItem::Artist(a) => vec![a.name.as_str()],
        MediaItem::Playlist(p) => {
            let mut v = vec![p.title.as_str()];
            v.extend(p.owner.as_deref());
            v
        }
    }
}

/// Öğe önerilmemeli mi; nedeniyle.
pub fn classify(m: &MediaItem) -> Option<Reason> {
    texts(m).into_iter().find_map(classify_text)
}

/// Öğenin ana sanatçısı resmî bir sanatçı sayfasına (kimlikli) bağlı mı. Kimliksiz
/// künyeler çoğunlukla genel yükleyici kanallarıdır.
pub fn has_official_artist(m: &MediaItem) -> bool {
    match m {
        MediaItem::Track(t) => t
            .artists
            .first()
            .is_some_and(|a| a.id.as_deref().is_some_and(|i| !i.trim().is_empty())),
        MediaItem::Album(a) => a
            .artists
            .first()
            .is_some_and(|x| x.id.as_deref().is_some_and(|i| !i.trim().is_empty())),
        MediaItem::Artist(_) => true,
        MediaItem::Playlist(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn political_sports_sermon_and_low_effort_are_caught() {
        for (s, r) in [
            ("Lêxa Amed Spor", Reason::Sports),
            ("AMEDSPOR Marşı", Reason::Sports),
            ("Galatasaray Tribün Bestesi", Reason::Sports),
            ("Sivasspor", Reason::Sports),
            ("Fenerbahçe Taraftar Şarkısı", Reason::Sports),
            ("Erdoğan Seçim Şarkısı", Reason::Political),
            ("Recep Tayyip Erdoğan Şarkısı", Reason::Political),
            ("Kemal Kılıçdaroğlu", Reason::Political),
            ("Abdullah Öcalan", Reason::Political),
            ("İstiklal Marşı", Reason::Political),
            ("Siyasi Propaganda", Reason::Political),
            ("Beşiktaş Marşı", Reason::Sports),
            ("Karşıyaka Şampiyonluk Şarkısı", Reason::Sports),
            ("Bijî Serok Apo", Reason::Political),
            ("Şehîd Namirin", Reason::Political),
            ("Ülkücü Marşı", Reason::Political),
            ("CHP Kampanya Şarkısı 2028", Reason::Political),
            ("Cuma Sohbeti - Hutbe", Reason::Sermon),
            ("Alya Music Lab", Reason::LowEffort),
            ("Umrumdışı (Sped Up)", Reason::LowEffort),
            ("Kırgınım - slowed + reverb", Reason::LowEffort),
            ("AI Music Türkiye", Reason::LowEffort),
            ("Suno AI ile yapıldı", Reason::LowEffort),
        ] {
            assert_eq!(classify_text(s), Some(r), "{s}");
        }
    }

    #[test]
    fn normal_music_in_any_language_passes() {
        for s in [
            // Kürtçe aşk şarkıları
            "Ez Te Hez Dikim",
            "Dilê Min",
            "Şivan Perwer - Delalê",
            "Aynur Doğan - Rewend",
            // Arapça, Türkçe ve diğerleri
            "Habibi",
            "Bruno Mars - Uptown Funk",
            "Mars'ta Yaşam",
            "Sezen Aksu - Gidiyorum",
            "Spor Salonu Playlist",
            "Taraf",
            "Ezhel - Felaket",
            "Kapalıçarşı",
            "Sohbet",
            "Blok3 - Kırgınım",
            // Canlı ana sayfa denemesinde yanlış yakalananlar: soyadı ve konser mekânı.
            "Ayaz Erdoğan",
            "Canlı Kayıtlar Beşiktaş 2019",
            "Galatasaray Lisesi Mezunlar Korosu",
        ] {
            assert_eq!(classify_text(s), None, "{s}");
        }
    }

    #[test]
    fn ambiguous_titles_and_artist_names_pass() {
        for s in [
            "Düğün Marşı",
            "Cenaze Marşı",
            "Mezuniyet Marşı",
            "Mehter Marşı",
            "Propaganda",
            "Şehit Ağıdı",
            "Şehîd",
            "Suno",
            "Antrenman İçin Spor",
            "Çağdaş Öcalan",
            "Birsen Kılıçdaroğlu",
            "Tayyip Oğuz",
        ] {
            assert_eq!(classify_text(s), None, "{s}");
        }
    }

    #[test]
    fn long_titles_keep_whole_phrase_matching_at_the_end() {
        let prefix = "Konser kaydı ".repeat(1024);
        assert_eq!(classify_text(&format!("{prefix}ak partileri")), None);
        assert_eq!(
            classify_text(&format!("{prefix}AK Parti")),
            Some(Reason::Political)
        );
    }
}
