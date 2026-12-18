//! Şarkıya kişisel veri (puan, not, etiket): menü girişleri, satır alanları ve öneriler.
//! Saf işlevler; bağlam menüsü ve iletişim kutuları `controller/personal_ctl.rs`te bağlanır.

use flowy_store::{TagCount, TrackPersonal, tag_key};

use crate::MenuEntry;
use crate::i18n::{t, tf};

/// Puan alt menüsü eylemleri: `RATE_BASE + n` (0: puanı kaldır, 1..=5 yıldız).
pub const RATE_BASE: i32 = 100;
/// Etiket alt menüsü: yeni etiket yaz.
pub const TAG_NEW: i32 = 200;
/// Etiket alt menüsü: `TAG_BASE + sıra` var olan etiketi aç / kapat.
pub const TAG_BASE: i32 = 1000;
/// Etiket alt menüsünde gösterilen en çok etiket (fazlası "yeni etiket" ile yine eklenebilir).
pub const TAG_MENU_MAX: usize = 400;
/// Satırdaki not ipucunun en çok uzunluğu.
const NOTE_TIP_CHARS: usize = 160;
/// Yazarken önerilen en çok etiket.
pub const SUGGESTION_MAX: usize = 4;

/// Bir şarkının bağlam menüsü için gereken kişisel olgular.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PersonalFacts {
    pub rating: u8,
    pub has_note: bool,
    /// Şarkının kendi etiketleri.
    pub own_tags: Vec<String>,
    /// Kitaplıktaki bütün etiketler (alfabetik).
    pub all_tags: Vec<TagCount>,
}

impl PersonalFacts {
    pub fn new(p: Option<&TrackPersonal>, all_tags: &[TagCount]) -> Self {
        Self {
            rating: p.map_or(0, |p| p.rating),
            has_note: p.is_some_and(|p| !p.note.is_empty()),
            own_tags: p.map(|p| p.tags.clone()).unwrap_or_default(),
            all_tags: all_tags.to_vec(),
        }
    }
}

fn entry(label: &str, action: i32, icon: &str, group: i32) -> MenuEntry {
    MenuEntry {
        label: label.into(),
        action,
        enabled: true,
        icon: icon.into(),
        group,
        ..Default::default()
    }
}

/// "Puan ver" alt menüsü: 1-5 yıldız (geçerli puan işaretli) ve puanı kaldır.
pub fn rate_entries(current: u8) -> Vec<MenuEntry> {
    let mut v: Vec<MenuEntry> = (1..=5u8)
        .map(|n| {
            let mut e = entry(
                &tf("{n} / 5", &[("n", &n)]),
                RATE_BASE + i32::from(n),
                if n <= current { "star-fill" } else { "star" },
                0,
            );
            e.active = n == current;
            e
        })
        .collect();
    if current > 0 {
        v.push(entry(t("Puanı kaldır"), RATE_BASE, "x", 1));
    }
    v
}

/// "Etiketler" alt menüsü: yeni etiket yaz, ardından var olan etiketler (şarkıda olanlar
/// işaretli; basınca açılır / kapanır).
pub fn tag_entries(own: &[String], all: &[TagCount]) -> Vec<MenuEntry> {
    let own_keys: Vec<String> = own.iter().map(|t| tag_key(t)).collect();
    let mut v = vec![entry(t("Yeni etiket…"), TAG_NEW, "plus", 0)];
    v.extend(all.iter().take(TAG_MENU_MAX).enumerate().map(|(i, tag)| {
        let on = own_keys.contains(&tag_key(&tag.label));
        let mut e = entry(
            &tag.label,
            TAG_BASE + i as i32,
            if on { "check" } else { "tag" },
            1,
        );
        e.active = on;
        e
    }));
    v
}

/// Menüdeki üç kişisel giriş (Puan ver, Not, Etiketler) ve alt menüleri; alt menüsü olmayan
/// girişte boş liste.
pub fn menu_group(
    f: &PersonalFacts,
    rate_action: i32,
    note_action: i32,
    tags_action: i32,
    group: i32,
) -> (Vec<MenuEntry>, Vec<Vec<MenuEntry>>) {
    let mut rate = entry(t("Puan ver"), rate_action, "star", group);
    rate.submenu = true;
    rate.active = f.rating > 0;
    let note = entry(
        if f.has_note {
            t("Notu düzenle")
        } else {
            t("Not ekle")
        },
        note_action,
        "sticky-note",
        group,
    );
    let mut tags = entry(t("Etiketler"), tags_action, "tag", group);
    tags.submenu = true;
    tags.active = !f.own_tags.is_empty();
    (
        vec![rate, note, tags],
        vec![
            rate_entries(f.rating),
            Vec::new(),
            tag_entries(&f.own_tags, &f.all_tags),
        ],
    )
}

/// Satırda gösterilen alanlar: puan (0..5) ve notun ilk satırı (kısaltılmış; not yoksa boş).
pub fn row_fields(p: Option<&TrackPersonal>) -> (i32, String) {
    let Some(p) = p else {
        return (0, String::new());
    };
    (i32::from(p.rating), note_tip(&p.note))
}

/// Notun ilk dolu satırı, ipucuna sığacak kadar.
pub fn note_tip(note: &str) -> String {
    let line = note
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let mut out: String = line.chars().take(NOTE_TIP_CHARS).collect();
    if line.chars().count() > NOTE_TIP_CHARS {
        out.push('…');
    }
    out
}

/// Yazılan metne uyan var olan etiketler: önce öneki eşleşenler, sonra içinde geçenler;
/// şarkıda zaten olanlar ve tam eşleşenler çıkmaz. Boş metinde en çok kullanılanlar.
pub fn tag_suggestions(all: &[TagCount], typed: &str, own: &[String]) -> Vec<String> {
    let typed_key = tag_key(typed.trim());
    let own_keys: Vec<String> = own.iter().map(|t| tag_key(t)).collect();
    let candidates = all
        .iter()
        .filter(|t| !own_keys.contains(&tag_key(&t.label)))
        .filter(|t| tag_key(&t.label) != typed_key);
    let mut starts: Vec<&TagCount> = Vec::new();
    let mut inside: Vec<&TagCount> = Vec::new();
    for t in candidates {
        let k = tag_key(&t.label);
        if k.starts_with(&typed_key) {
            starts.push(t);
        } else if k.contains(&typed_key) {
            inside.push(t);
        }
    }
    if typed_key.is_empty() {
        starts.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.label.cmp(&b.label)));
    }
    starts
        .into_iter()
        .chain(inside)
        .take(SUGGESTION_MAX)
        .map(|t| t.label.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(label: &str, count: usize) -> TagCount {
        TagCount {
            label: label.into(),
            count,
        }
    }

    #[test]
    fn rating_menu_marks_the_current_stars_and_offers_removal_only_when_rated() {
        let unrated = rate_entries(0);
        assert_eq!(unrated.len(), 5);
        assert!(unrated.iter().all(|e| !e.active && e.icon == "star"));
        let three = rate_entries(3);
        assert_eq!(three.len(), 6);
        assert_eq!(
            three.iter().filter(|e| e.active).count(),
            1,
            "yalnız geçerli puan işaretli"
        );
        assert_eq!(three[0].icon, "star-fill");
        assert_eq!(three[2].icon, "star-fill");
        assert_eq!(three[3].icon, "star");
        assert_eq!(three[5].action, RATE_BASE);
        let actions: Vec<i32> = three.iter().map(|e| e.action).collect();
        assert_eq!(
            actions,
            [
                RATE_BASE + 1,
                RATE_BASE + 2,
                RATE_BASE + 3,
                RATE_BASE + 4,
                RATE_BASE + 5,
                RATE_BASE
            ]
        );
    }

    #[test]
    fn tag_menu_lists_existing_tags_and_ticks_the_tracks_own() {
        let all = [tag("gece", 3), tag("Rock", 1)];
        let v = tag_entries(&["ROCK".to_string()], &all);
        assert_eq!(v[0].action, TAG_NEW);
        assert_eq!(v[1].label.as_str(), "gece");
        assert!(!v[1].active);
        assert!(v[2].active, "büyük küçük harf ayrımsız");
        assert_eq!(v[2].action, TAG_BASE + 1);
    }

    #[test]
    fn menu_group_has_three_entries_with_matching_submenus() {
        let f = PersonalFacts {
            rating: 2,
            has_note: true,
            own_tags: vec!["a".into()],
            all_tags: vec![tag("a", 1)],
        };
        let (entries, subs) = menu_group(&f, 11, 12, 13, 3);
        assert_eq!(entries.len(), 3);
        assert_eq!(subs.len(), 3);
        assert!(entries[0].submenu && !subs[0].is_empty());
        assert!(!entries[1].submenu && subs[1].is_empty());
        assert!(entries[2].submenu && !subs[2].is_empty());
        assert_eq!(entries[1].label.as_str(), "Notu düzenle");
        let none = PersonalFacts::default();
        let (entries, _) = menu_group(&none, 11, 12, 13, 3);
        assert_eq!(entries[1].label.as_str(), "Not ekle");
        assert!(!entries[0].active && !entries[2].active);
    }

    #[test]
    fn note_tip_keeps_the_first_line_and_caps_it() {
        assert_eq!(note_tip("\n  ilk satır \nikinci"), "ilk satır");
        assert_eq!(note_tip(""), "");
        let long = "a".repeat(NOTE_TIP_CHARS + 20);
        let tip = note_tip(&long);
        assert_eq!(tip.chars().count(), NOTE_TIP_CHARS + 1);
        assert!(tip.ends_with('…'));
        assert_eq!(row_fields(None), (0, String::new()));
        let p = TrackPersonal {
            rating: 4,
            note: "x".into(),
            tags: vec![],
        };
        assert_eq!(row_fields(Some(&p)), (4, "x".to_string()));
    }

    #[test]
    fn suggestions_prefer_prefixes_skip_owned_and_exact_and_cap() {
        let all = [
            tag("gece", 5),
            tag("geceyarısı", 1),
            tag("yol gecesi", 2),
            tag("rock", 9),
            tag("gem", 1),
            tag("gen", 1),
            tag("gel", 1),
        ];
        let s = tag_suggestions(&all, "GEC", &[]);
        assert_eq!(s, ["gece", "geceyarısı", "yol gecesi"]);
        // Şarkıda olan ve tam yazılan öneri dışı.
        let s = tag_suggestions(&all, "gece", &["geceyarısı".to_string()]);
        assert_eq!(s, ["yol gecesi"]);
        // Boş metin: en çok kullanılanlar, en çok 4.
        let s = tag_suggestions(&all, "  ", &[]);
        assert_eq!(s.len(), SUGGESTION_MAX);
        assert_eq!(s[0], "rock");
        assert!(tag_suggestions(&all, "zzz", &[]).is_empty());
    }
}
