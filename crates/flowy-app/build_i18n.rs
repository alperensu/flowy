use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rspolib::{POEntry, POFile, TranslatedEntry as _, pofile};

const LANGUAGES: [&str; 8] = ["tr", "en", "es", "de", "pt-BR", "fr", "ru", "ja"];

fn read_catalog(path: &Path) -> POFile {
    pofile(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn key(entry: &POEntry) -> (&str, &str) {
    (entry.msgctxt.as_deref().unwrap_or_default(), &entry.msgid)
}

fn write_if_changed(path: &Path, contents: &str) {
    if !std::fs::read_to_string(path).is_ok_and(|existing| existing == contents) {
        std::fs::write(path, contents).expect("Çeviri çıktısı yazılamadı");
    }
}

pub fn bundle() -> PathBuf {
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR yok"));
    let bundle_dir = out_dir.join("lang");
    println!("cargo:rerun-if-changed=lang");
    let catalogs: Vec<_> = LANGUAGES
        .iter()
        .map(|lang| {
            let file = format!("lang/{lang}/LC_MESSAGES/flowy-app.po");
            read_catalog(Path::new(&file))
        })
        .collect();
    let english: BTreeMap<_, _> = catalogs[1]
        .entries
        .iter()
        .filter(|entry| entry.translated())
        .map(|entry| (key(entry), entry))
        .collect();
    let template = read_catalog(Path::new("lang/flowy.pot"));
    let mut rust = String::from("static CATALOGS: &[Catalog] = &[\n");
    let mut plurals = String::from("static PLURALS: &[Plurals] = &[\n");
    for (lang, catalog) in LANGUAGES.into_iter().zip(&catalogs) {
        let entries: BTreeMap<_, _> = catalog
            .entries
            .iter()
            .filter(|entry| !entry.obsolete)
            .map(|entry| (key(entry), entry))
            .collect();
        let mut resolved = catalog.clone();
        resolved.entries.clear();
        let fallback_plurals = !matches!(lang, "en" | "tr");
        let mut plural_count = 0;
        if fallback_plurals {
            let forms = &catalog.metadata["Plural-Forms"];
            let parts: Vec<_> = forms.split(';').filter_map(|s| s.split_once('=')).collect();
            plural_count = parts[0]
                .1
                .trim()
                .parse::<usize>()
                .expect("Geçersiz nplurals");
            let rule = parts[1].1.trim();
            // Slint'in gettext kural ayrıştırıcısı karşılaştırma ve koşul destekler.
            // n=1 bütün bu dillerde ilk yerel biçimdir. Diğer tüm sayılar için
            // yerel biçimin ikinci, İngilizce çoğul karşılığı kullanılır.
            let rule = match plural_count {
                1 => "n != 1".to_string(),
                2 => format!("n == 1 ? 0 : ({rule}) ? 3 : 1"),
                3 => format!("n == 1 ? 0 : ({rule}) == 0 ? 1 : ({rule}) == 1 ? 3 : 5"),
                _ => panic!("{lang}: desteklenmeyen çoğul biçimi sayısı"),
            };
            resolved.metadata.insert(
                "Plural-Forms".into(),
                format!("nplurals={}; plural={rule};", plural_count * 2),
            );
        }
        writeln!(rust, "({lang:?}, &[").unwrap();
        plurals.push_str("&[\n");
        let mut sources: Vec<_> = template.entries.iter().collect();
        sources.sort_by_key(|entry| key(entry));
        for source in sources {
            let id = key(source);
            let local = entries
                .get(&id)
                .unwrap_or_else(|| panic!("{lang} kataloğunda eksik ileti: {id:?}"));
            assert_eq!(local.msgid_plural, source.msgid_plural, "{lang}: {id:?}");
            if local.translated() {
                let mut entry = (*local).clone();
                if fallback_plurals && entry.msgid_plural.is_some() {
                    assert_eq!(entry.msgstr_plural.len(), plural_count, "{lang}: {id:?}");
                    entry.msgstr_plural = entry
                        .msgstr_plural
                        .into_iter()
                        .flat_map(|form| [form.clone(), form])
                        .collect();
                }
                resolved.entries.push(entry);
                if id.0.is_empty() && local.msgid_plural.is_none() {
                    writeln!(
                        rust,
                        "({:?}, {:?}),",
                        id.1,
                        local.msgstr.as_deref().unwrap()
                    )
                    .unwrap();
                }
                if id.0.is_empty() && local.msgid_plural.is_some() {
                    writeln!(plurals, "({:?}, &{:?}),", id.1, local.msgstr_plural).unwrap();
                }
            } else if fallback_plurals {
                // Slint'in boş çeviri için varsayılanı Türkçe. İngilizce ara katmanı ekle.
                if let Some(fallback) = english.get(&id) {
                    let mut fallback = (*fallback).clone();
                    if fallback.msgid_plural.is_some() {
                        assert_eq!(fallback.msgstr_plural.len(), 2, "{id:?}");
                        fallback.msgstr_plural = fallback
                            .msgstr_plural
                            .into_iter()
                            .cycle()
                            .take(plural_count * 2)
                            .collect();
                    }
                    resolved.entries.push(fallback);
                }
            }
        }
        writeln!(rust, "]),").unwrap();
        plurals.push_str("],\n");
        let directory = bundle_dir.join(lang).join("LC_MESSAGES");
        std::fs::create_dir_all(&directory).expect("Çeviri dizini oluşturulamadı");
        write_if_changed(&directory.join("flowy-app.po"), &resolved.to_string());
    }
    rust.push_str("];\n");
    plurals.push_str("];\n");
    rust.push_str(&plurals);
    write_if_changed(&out_dir.join("i18n_catalogs.rs"), &rust);
    bundle_dir
}
