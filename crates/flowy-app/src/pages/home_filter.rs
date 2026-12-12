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
//! tam kelime ya da kelime öbeği üzerindendir ("mars" yalnız başına listede yok: Bruno
//! Mars'ı yakalamasın diye yalnız "marşı" biçimi var). Listeleri genişletmek için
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
    // Liderler. Yaygın soyadları yalnız tam adla: "Ayaz Erdoğan" gibi sanatçılar geçer.
    "tayyip",
    "kilicdaroglu",
    "devlet bahceli",
    "ocalan",
    "serok apo",
    "ekrem imamoglu",
    "selahattin demirtas",
    "meral aksener",
    // Slogan, seçim ve propaganda
    "secim sarkisi",
    "secim muzigi",
    "kampanya sarkisi",
    "propaganda",
    "marsi",
    "marslari",
    "biji serok",
    "gerila",
    "geriller",
    "serhildan",
    "sehid namirin",
    "sehitler olmez",
    "sehit",
    "sehid",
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
    "suno",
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

fn has_phrase(text: &str, phrase: &str) -> bool {
    // Her iki taraf da boşlukla çevrili: yalnız tam kelime ya da öbek eşleşir.
    let t = format!(" {text} ");
    t.contains(&format!(" {phrase} "))
}

/// Kulüp adları çoğunlukla "-spor" ile biter ("Amedspor", "Sivasspor") ya da ayrı yazılır
/// ("Amed Spor"). Ayrı "spor" yalnız bir addan sonra ve öbeğin sonunda ya da kulüp
/// sözcüklerinden önce sayılır; "Spor Salonu" gibi başlıklar geçer.
fn has_club_token(text: &str) -> bool {
    let w: Vec<&str> = text.split(' ').collect();
    w.iter().enumerate().any(|(i, x)| {
        if x.len() > 5 && x.ends_with("spor") && *x != "motorspor" {
            return true;
        }
        if *x != "spor" || i == 0 {
            return false;
        }
        match w.get(i + 1) {
            None => true,
            Some(next) => matches!(*next, "marsi" | "kulubu" | "taraftar" | "taraftarlari"),
        }
    })
}

/// Metnin (başlık, sanatçı ya da kanal adı) dışarıda bırakılma nedeni.
pub fn classify_text(s: &str) -> Option<Reason> {
    let t = fold(s);
    if t.is_empty() {
        return None;
    }
    let any = |list: &[&str]| list.iter().any(|p| has_phrase(&t, p));
    // Kulüp marşı önce: "marşı" siyasi listede de var.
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
}
