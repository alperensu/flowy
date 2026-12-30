//! Otomatik listeler ve önerilerden çıkarılan şarkılar.
use std::collections::HashSet;

use flowy_core::{ListEngine, ListView, track_key};
use flowy_store::Store;
use slint::ComponentHandle;

use super::{PagesCtl, SettingsState, post_pages, warn};
use crate::meta::Automatic;

#[derive(Default)]
pub(super) struct State {
    private: bool,
    enabled: bool,
    revision: u64,
    views: Vec<ListView>,
    pub excluded: HashSet<String>,
}

pub(super) fn exclusions(st: &Store, engine: Option<&ListEngine>) -> HashSet<String> {
    let result = match engine {
        Some(engine) => engine.recommendation_exclusions(),
        None => st.excluded_from_recommendations(),
    };
    result.map(|e| e.keys).unwrap_or_else(|e| {
        warn(format!("öneri süzgeci okunamadı: {e:#}"));
        HashSet::new()
    })
}

impl PagesCtl {
    pub fn set_lists(&mut self, lists: Option<Automatic>) {
        if let Some(meta) = self.meta.as_mut() {
            meta.lists = lists;
        }
        self.sync_automatic();
    }

    pub(super) fn list_engine(&self) -> Option<ListEngine> {
        self.meta.as_ref()?.lists.as_ref().map(|a| a.engine.clone())
    }

    pub(super) fn set_automatic_enabled(&mut self, on: bool) {
        if let Some(ui) = self.ui() {
            ui.global::<SettingsState>().set_automatic_lists(on);
        }
        self.persist(flowy_core::LISTS_ENABLED_KEY, on);
        self.sync_automatic();
    }

    pub(super) fn sync_automatic(&mut self) {
        let Some(ui) = self.ui() else { return };
        let settings = ui.global::<SettingsState>();
        let private = settings.get_private_session();
        let enabled = settings.get_automatic_lists();
        let Some(lists) = self.meta.as_ref().and_then(|m| m.lists.as_ref()) else {
            return;
        };
        lists.set_active(enabled && !private);
        if self.automatic.private == private && self.automatic.enabled == enabled {
            return;
        }
        if self.automatic.private && !private {
            lists.engine.end_private_session();
        }
        self.automatic.private = private;
        self.automatic.enabled = enabled;
        self.automatic_changed();
    }

    pub fn automatic_changed(&mut self) {
        self.load_automatic();
        self.load_exclusions();
    }

    pub(super) fn load_automatic(&mut self) {
        self.automatic.revision += 1;
        let revision = self.automatic.revision;
        let Some(engine) = self.list_engine().filter(|_| self.automatic.enabled) else {
            self.automatic.views.clear();
            return;
        };
        let private = self.automatic.private;
        self.store(move |_| {
            let result = if private {
                engine.cached_lists()
            } else {
                engine.lists()
            };
            let views = result.unwrap_or_else(|e| {
                warn(format!("otomatik listeler okunamadı: {e:#}"));
                Vec::new()
            });
            post_pages(move |p| {
                if p.automatic.revision == revision {
                    p.automatic.views = views;
                }
            });
        });
    }

    pub(super) fn load_exclusions(&self) {
        let engine = self.list_engine();
        self.store(move |st| {
            let keys = exclusions(st, engine.as_ref());
            post_pages(move |p| {
                if p.automatic.excluded == keys {
                    return;
                }
                p.automatic.excluded = keys;
                p.filter_enrichment();
                p.refresh_related_filter();
                p.rerender_home();
            });
        });
    }

    pub(super) fn recommendable(&self, track: &flowy_plugin_api::Track) -> bool {
        !self.automatic.excluded.contains(&track_key(track))
    }
}
