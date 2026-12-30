//! Kulaklık seçimi ve OPRA dizini. Disk ve ağ işleri yalnız seçici açıldığında
//! veya indirme düğmesine basıldığında başlar.

use std::cell::RefCell;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use flowy_audio::{
    FilterKind, HeadphoneProfile, MAX_PARAMETRIC_TXT_BYTES, ParametricBand, ParametricParams,
};
use flowy_core::{AppCommand, AudioSettings};
use flowy_store::{HttpOpraFetcher, OpraCache, OpraFilterKind, OpraIndex, OpraProfile};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::bridge::with_shell;
use crate::i18n::t;
use crate::{AppWindow, HeadphoneResult, HeadphoneState};

#[derive(Default)]
struct Catalog {
    index: Option<OpraIndex>,
    results: Vec<OpraProfile>,
}

thread_local! {
    static CATALOG: RefCell<Catalog> = RefCell::new(Catalog::default());
}

impl Catalog {
    // Yenileme başarısızsa ekrandaki sonuçlar da eski dizin de kullanılabilir kalır.
    fn update(&mut self, result: anyhow::Result<Option<OpraIndex>>) -> bool {
        let Ok(index) = result else { return false };
        self.index = index.filter(|index| !index.profiles.is_empty());
        true
    }

    fn search(&mut self, query: &str) -> Vec<HeadphoneResult> {
        self.results.clear();
        if let Some(index) = &self.index {
            if query.trim().is_empty() {
                self.results.extend(index.profiles.iter().cloned());
            } else {
                self.results
                    .extend(index.search(query, usize::MAX).into_iter().cloned());
            }
        }
        self.results
            .iter()
            .map(|profile| HeadphoneResult {
                name: format!("{} {}", profile.vendor, profile.product).into(),
                variant: profile.details.as_str().into(),
                has_link: profile.link.is_some(),
            })
            .collect()
    }
}

fn to_profile(profile: &OpraProfile) -> HeadphoneProfile {
    HeadphoneProfile {
        id: profile.id.clone(),
        vendor: profile.vendor.clone(),
        product: profile.product.clone(),
        details: profile.details.clone(),
        author: profile.author.clone(),
        link: profile.link.clone(),
        params: ParametricParams {
            preamp_db: profile.preamp_db,
            bands: profile
                .bands
                .iter()
                .map(|band| ParametricBand {
                    kind: match band.kind {
                        OpraFilterKind::Peaking => FilterKind::Peaking,
                        OpraFilterKind::LowShelf => FilterKind::LowShelf,
                        OpraFilterKind::HighShelf => FilterKind::HighShelf,
                    },
                    frequency_hz: band.frequency_hz,
                    gain_db: band.gain_db,
                    q: band.q,
                })
                .collect(),
        },
    }
}

pub(crate) fn apply_event(ui: &AppWindow, settings: &AudioSettings) {
    let state = ui.global::<HeadphoneState>();
    state.set_device(settings.headphone_device.as_str().into());
    state.set_enabled(settings.headphone.enabled);
    let profile = settings.headphone.profile.as_ref();
    state.set_name(
        profile
            .map_or_else(String::new, |p| {
                if p.vendor.is_empty() {
                    p.product.clone()
                } else {
                    format!("{} {}", p.vendor, p.product)
                }
            })
            .into(),
    );
    state.set_variant(profile.map_or("", |p| p.details.as_str()).into());
}

fn show_results(ui: &AppWindow) {
    let state = ui.global::<HeadphoneState>();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let (has_list, stale, rows) = CATALOG.with_borrow_mut(|catalog| {
        let has_list = catalog.index.is_some();
        let stale = catalog.index.as_ref().is_some_and(|i| i.is_stale(now));
        (has_list, stale, catalog.search(&state.get_query()))
    });
    state.set_has_list(has_list);
    state.set_stale(stale);
    state.set_results(ModelRc::new(VecModel::from(rows)));
}

fn load(ui: &AppWindow, cache: Arc<OpraCache>, download: bool) {
    let state = ui.global::<HeadphoneState>();
    if state.get_loading() || state.get_downloading() {
        return;
    }
    if !download && CATALOG.with_borrow(|catalog| catalog.index.is_some()) {
        show_results(ui);
        return;
    }
    state.set_loading(!download);
    state.set_downloading(download);
    state.set_failed(false);
    let weak = ui.as_weak();
    let started = std::thread::Builder::new()
        .name("flowy-headphones".into())
        .spawn(move || {
            let result = if download {
                cache
                    .refresh(&HttpOpraFetcher::new(), true)
                    .map(|outcome| Some(outcome.into_index()))
            } else {
                cache.load()
            };
            let _ = weak.upgrade_in_event_loop(move |ui| finish_load(&ui, result));
        });
    if let Err(error) = started {
        finish_load(ui, Err(error.into()));
    }
}

fn finish_load(ui: &AppWindow, result: anyhow::Result<Option<OpraIndex>>) {
    let state = ui.global::<HeadphoneState>();
    let failed = !CATALOG.with_borrow_mut(|catalog| catalog.update(result));
    state.set_failed(failed);
    state.set_loading(false);
    state.set_downloading(false);
    show_results(ui);
}

fn read_profile(path: &Path) -> Result<String, &'static str> {
    let mut text = String::new();
    File::open(path)
        .and_then(|file| {
            file.take(MAX_PARAMETRIC_TXT_BYTES as u64 + 1)
                .read_to_string(&mut text)
        })
        .map_err(|_| t("Dosya okunamadı. UTF-8 biçiminde bir metin dosyası seç."))?;
    if text.len() > MAX_PARAMETRIC_TXT_BYTES {
        return Err(t("Profil dosyası 64 KB sınırını aşıyor."));
    }
    Ok(text)
}

fn import_file(ui: &AppWindow) {
    let state = ui.global::<HeadphoneState>();
    if state.get_importing() {
        return;
    }
    state.set_importing(true);
    let device = state.get_device().to_string();
    let weak = ui.as_weak();
    let started = crate::window::pick_file(
        ui.window(),
        t("Profil dosyasını seç"),
        "ParametricEQ.txt (*.txt)",
        "*.txt",
        move |path| {
            let Some(path) = path else {
                let _ = weak
                    .upgrade_in_event_loop(|ui| ui.global::<HeadphoneState>().set_importing(false));
                return;
            };
            let result = read_profile(&path);
            // Android belge seçicisi kendi geçici kopyasını verir.
            #[cfg(target_os = "android")]
            if path != Path::new("/nonexistent/flowy-doc-import") {
                let _ = std::fs::remove_file(path);
            }
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let state = ui.global::<HeadphoneState>();
                state.set_importing(false);
                state.set_open(false);
                with_shell(|shell| match result {
                    Ok(text) => shell.send(AppCommand::ImportHeadphoneEq { device, text }),
                    Err(message) => shell.show_toast(message),
                });
            });
        },
    );
    if !started {
        state.set_importing(false);
        with_shell(|shell| shell.show_toast(t("Dosya seçici açılamadı.")));
    }
}

fn open_link(index: i32) {
    let url = CATALOG.with_borrow(|catalog| {
        catalog
            .results
            .get(usize::try_from(index).ok()?)?
            .link
            .clone()
    });
    if let Some(url) = url
        && url.starts_with("https://")
        && crate::android_platform::is_safe_http_url(&url)
        && !crate::pages::account_library::launch_browser(&url)
    {
        with_shell(|shell| shell.show_toast(t("Bağlantı açılamadı.")));
    }
}

pub fn install(ui: &AppWindow, cache_dir: PathBuf) {
    let cache = Arc::new(OpraCache::in_dir(&cache_dir));
    let state = ui.global::<HeadphoneState>();
    state.on_toggle(|on| with_shell(|shell| shell.send(AppCommand::SetHeadphoneEqEnabled(on))));
    state.on_remove(|| with_shell(|shell| shell.send(AppCommand::RemoveHeadphoneProfile)));
    let weak = ui.as_weak();
    let local_cache = cache.clone();
    state.on_load(move || {
        if let Some(ui) = weak.upgrade() {
            load(&ui, local_cache.clone(), false);
        }
    });
    let weak = ui.as_weak();
    state.on_download(move || {
        if let Some(ui) = weak.upgrade() {
            load(&ui, cache.clone(), true);
        }
    });
    let weak = ui.as_weak();
    state.on_search(move |_| {
        if let Some(ui) = weak.upgrade() {
            show_results(&ui);
        }
    });
    let weak = ui.as_weak();
    state.on_select(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let profile = CATALOG.with_borrow(|catalog| {
            catalog
                .results
                .get(usize::try_from(index).ok()?)
                .map(to_profile)
        });
        if let Some(profile) = profile {
            ui.global::<HeadphoneState>().set_open(false);
            with_shell(|shell| shell.send(AppCommand::SelectHeadphoneProfile(profile)));
        }
    });
    state.on_link(open_link);
    let weak = ui.as_weak();
    state.on_import_file(move || {
        if let Some(ui) = weak.upgrade() {
            import_file(&ui);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_store::{FetchCondition, FetchOutcome, OPRA_INDEX_VERSION, OpraBand, OpraFetcher};

    #[test]
    fn failed_refresh_keeps_searchable_variants_and_the_previous_file() {
        struct Offline;
        impl OpraFetcher for Offline {
            fn fetch(&self, _: &FetchCondition) -> anyhow::Result<FetchOutcome> {
                anyhow::bail!("offline")
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let cache = OpraCache::in_dir(dir.path());
        let profiles = ["ANC", "Passive"]
            .into_iter()
            .map(|variant| OpraProfile {
                id: variant.into(),
                vendor: "Sony".into(),
                product: "WH-1000XM5".into(),
                details: variant.into(),
                author: "oratory1990".into(),
                link: None,
                preamp_db: -2.0,
                bands: vec![OpraBand {
                    kind: OpraFilterKind::Peaking,
                    frequency_hz: 100.0,
                    gain_db: 1.0,
                    q: 1.0,
                }],
            })
            .collect();
        let index = OpraIndex {
            version: OPRA_INDEX_VERSION,
            profiles,
            fetched_at: 1,
            etag: None,
            last_modified: None,
        };
        index.save(cache.path()).unwrap();
        let before = std::fs::read(cache.path()).unwrap();
        let mut catalog = Catalog::default();
        assert!(catalog.update(cache.load()));
        let result = cache
            .refresh(&Offline, true)
            .map(|outcome| Some(outcome.into_index()));
        assert!(!catalog.update(result));
        assert_eq!(catalog.search("sony wh1000xm5").len(), 2);
        assert_eq!(catalog.search("passive").len(), 1);
        assert_eq!(to_profile(&catalog.results[0]).details, "Passive");
        assert_eq!(std::fs::read(cache.path()).unwrap(), before);
    }

    #[test]
    fn invalid_profile_files_are_bounded_and_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ParametricEQ.txt");
        std::fs::write(&path, [0xff]).unwrap();
        assert!(read_profile(&path).is_err());
        std::fs::write(&path, vec![b'a'; MAX_PARAMETRIC_TXT_BYTES + 1]).unwrap();
        assert!(read_profile(&path).is_err());
    }
}
