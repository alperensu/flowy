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

fn emit_rerun_if_changed(dir: &Path) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            emit_rerun_if_changed(&path);
        } else {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

fn default_plural_rule(lang: &str) -> (usize, &'static str) {
    match lang {
        "tr" | "ja" => (1, "0"),
        "fr" | "pt-BR" => (2, "n > 1"),
        "ru" => (
            3,
            "n%10==1 && n%100!=11 ? 0 : n%10>=2 && n%10<=4 && (n%100<12 || n%100>14) ? 1 : 2",
        ),
        _ => (2, "n != 1"),
    }
}

fn is_safe_plural_expr(expr: &str) -> bool {
    if expr.is_empty() || expr.len() > 128 {
        return false;
    }
    let mut depth = 0usize;
    for b in expr.bytes() {
        match b {
            b'0'..=b'9'
            | b'n'
            | b' '
            | b'\t'
            | b'!'
            | b'='
            | b'<'
            | b'>'
            | b'&'
            | b'|'
            | b'?'
            | b':'
            | b'%'
            | b'+'
            | b'-' => {}
            b'(' => {
                depth += 1;
                if depth > 8 {
                    return false;
                }
            }
            b')' => {
                let Some(d) = depth.checked_sub(1) else {
                    return false;
                };
                depth = d;
            }
            _ => return false,
        }
    }
    depth == 0
}

fn parse_plural_forms(lang: &str, catalog: &POFile) -> (usize, String, bool) {
    let (default_count, default_rule) = default_plural_rule(lang);
    let Some(forms) = catalog
        .metadata
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Plural-Forms"))
        .map(|(_, v)| v.as_str())
    else {
        println!(
            "cargo:warning={lang}: Plural-Forms başlığı eksik, güvenli varsayılan kural kullanılıyor (nplurals={default_count}; plural={default_rule})"
        );
        return (default_count, default_rule.to_string(), true);
    };

    let mut nplurals: Option<usize> = None;
    let mut plural_rule: Option<&str> = None;
    for part in forms.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let v = v.trim();
        if k.eq_ignore_ascii_case("nplurals") {
            match v.parse::<usize>() {
                Ok(n) if (1..=3).contains(&n) => nplurals = Some(n),
                _ => {
                    println!(
                        "cargo:warning={lang}: geçersiz nplurals değeri ({v:?}), güvenli varsayılan kural kullanılıyor"
                    );
                }
            }
        } else if k.eq_ignore_ascii_case("plural") && !v.is_empty() {
            plural_rule = Some(v);
        }
    }

    match (nplurals, plural_rule) {
        (Some(count), Some(rule)) if count == default_count && rule == default_rule => {
            (count, rule.to_string(), false)
        }
        (Some(_), Some(rule)) if is_safe_plural_expr(rule) => {
            println!(
                "cargo:warning={lang}: Plural-Forms beklenen kuralla eşleşmiyor ({forms:?}), güvenli varsayılan kural kullanılıyor"
            );
            (default_count, default_rule.to_string(), true)
        }
        _ => {
            println!(
                "cargo:warning={lang}: eksik veya geçersiz Plural-Forms ({forms:?}), güvenli varsayılan kural kullanılıyor"
            );
            (default_count, default_rule.to_string(), true)
        }
    }
}

/// `rspolib` yazarken çevirinin sonundaki boşluğu siler; "Kalan: " + değer gibi metinler
/// bitişik görünürdü. Son boşluk yazılana kadar bu imle korunur.
const KEPT_SPACE: char = '\u{E000}';

fn keep_last_space(entry: &mut POEntry) {
    for text in entry.msgstr.iter_mut().chain(&mut entry.msgstr_plural) {
        if text.ends_with(' ') {
            text.pop();
            text.push(KEPT_SPACE);
        }
    }
}

fn write_if_changed(path: &Path, contents: &str) {
    if !std::fs::read_to_string(path).is_ok_and(|existing| existing == contents) {
        std::fs::write(path, contents).expect("Çeviri çıktısı yazılamadı");
    }
}

pub fn bundle() -> PathBuf {
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR yok"));
    let bundle_dir = out_dir.join("lang");
    emit_rerun_if_changed(Path::new("lang"));
    let tr_idx = LANGUAGES
        .iter()
        .position(|&lang| lang == "tr")
        .expect("LANGUAGES içinde 'tr' yok");
    let en_idx = LANGUAGES
        .iter()
        .position(|&lang| lang == "en")
        .expect("LANGUAGES içinde 'en' yok");
    let catalogs: Vec<_> = LANGUAGES
        .iter()
        .map(|lang| {
            let file = format!("lang/{lang}/LC_MESSAGES/flowy-app.po");
            read_catalog(Path::new(&file))
        })
        .collect();
    let catalog_maps: Vec<BTreeMap<(&str, &str), &POEntry>> = LANGUAGES
        .iter()
        .zip(&catalogs)
        .map(|(lang, catalog)| {
            let mut entries = BTreeMap::new();
            for entry in catalog.entries.iter().filter(|entry| !entry.obsolete) {
                let id = key(entry);
                if entries.insert(id, entry).is_some() {
                    panic!("{lang} kataloğunda yinelenen ileti anahtarı: {id:?}");
                }
            }
            entries
        })
        .collect();
    let english = &catalog_maps[en_idx];
    let template = read_catalog(Path::new("lang/flowy.pot"));
    let mut template_entries = BTreeMap::new();
    for entry in &template.entries {
        let id = key(entry);
        if template_entries.insert(id, entry).is_some() {
            panic!("lang/flowy.pot içinde yinelenen ileti anahtarı: {id:?}");
        }
    }
    let mut rust = format!(
        "const TR_INDEX: usize = {tr_idx};\nconst EN_INDEX: usize = {en_idx};\nstatic CATALOGS: &[Catalog] = &[\n"
    );
    let mut plurals = String::from("static PLURALS: &[Plurals] = &[\n");
    for ((lang, catalog), entries) in LANGUAGES.into_iter().zip(&catalogs).zip(&catalog_maps) {
        let mut resolved = catalog.clone();
        resolved.entries.clear();
        let fallback_plurals = !matches!(lang, "en" | "tr");
        let (plural_count, rule, used_fallback) = parse_plural_forms(lang, catalog);
        if fallback_plurals {
            // Slint'in gettext kural ayrıştırıcısı karşılaştırma ve koşul destekler.
            // n=1 bütün bu dillerde ilk yerel biçimdir. Diğer tüm sayılar için
            // yerel biçimin ikinci, İngilizce çoğul karşılığı kullanılır.
            let slint_rule = match plural_count {
                1 => "n != 1".to_string(),
                2 => format!("n == 1 ? 0 : ({rule}) ? 3 : 1"),
                3 => format!("n == 1 ? 0 : ({rule}) == 0 ? 1 : ({rule}) == 1 ? 3 : 5"),
                _ => unreachable!("parse_plural_forms yalnızca 1..=3 döndürür"),
            };
            resolved
                .metadata
                .retain(|k, _| !k.eq_ignore_ascii_case("Plural-Forms"));
            resolved.metadata.insert(
                "Plural-Forms".into(),
                format!("nplurals={}; plural={slint_rule};", plural_count * 2),
            );
        } else if used_fallback {
            resolved
                .metadata
                .retain(|k, _| !k.eq_ignore_ascii_case("Plural-Forms"));
            resolved.metadata.insert(
                "Plural-Forms".into(),
                format!("nplurals={plural_count}; plural={rule};"),
            );
        }
        let _ = writeln!(rust, "({lang:?}, &[");
        plurals.push_str("&[\n");
        for (&id, &source) in &template_entries {
            let local = entries
                .get(&id)
                .unwrap_or_else(|| panic!("{lang} kataloğunda eksik ileti: {id:?}"));
            assert_eq!(local.msgid_plural, source.msgid_plural, "{lang}: {id:?}");
            if local.translated() {
                let mut entry = (*local).clone();
                if entry.msgid_plural.is_some() {
                    assert_eq!(entry.msgstr_plural.len(), plural_count, "{lang}: {id:?}");
                    if fallback_plurals {
                        entry.msgstr_plural = entry
                            .msgstr_plural
                            .into_iter()
                            .flat_map(|form| [form.clone(), form])
                            .collect();
                    }
                }
                resolved.entries.push(entry);
                if lang != "tr" && id.0.is_empty() && local.msgid_plural.is_none() {
                    if let Some(msgstr) = local.msgstr.as_deref() {
                        let _ = writeln!(rust, "({:?}, {:?}),", id.1, msgstr);
                    } else {
                        println!("cargo:warning={lang}: tekil kayıtta msgstr eksik ({id:?})");
                    }
                }
                if lang != "tr" && id.0.is_empty() && local.msgid_plural.is_some() {
                    let _ = writeln!(plurals, "({:?}, &{:?}),", id.1, local.msgstr_plural);
                }
            } else if fallback_plurals {
                // Slint'in boş çeviri için varsayılanı Türkçe. İngilizce ara katmanı ekle.
                if let Some(fallback) = english.get(&id).filter(|entry| entry.translated()) {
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
        let _ = writeln!(rust, "]),");
        plurals.push_str("],\n");
        let directory = bundle_dir.join(lang).join("LC_MESSAGES");
        std::fs::create_dir_all(&directory).expect("Çeviri dizini oluşturulamadı");
        resolved.entries.iter_mut().for_each(keep_last_space);
        let text = resolved.to_string().replace(KEPT_SPACE, " ");
        write_if_changed(&directory.join("flowy-app.po"), &text);
    }
    rust.push_str("];\n");
    plurals.push_str("];\n");
    rust.push_str(&plurals);
    write_if_changed(&out_dir.join("i18n_catalogs.rs"), &rust);
    bundle_dir
}
