//! Otomatik listeler ve önerilerden çıkarılan şarkılar.
use std::collections::HashSet;

use flowy_core::{ListEngine, ListId, ListState, ListView, Refreshed, track_key};
use flowy_plugin_api::Track;
use flowy_store::Store;
use slint::ComponentHandle;

use super::{DetailState, Page, PagesCtl, SettingsState, local_vm, post_pages, t, toast, warn};
use crate::meta::Automatic;
use crate::pages::automatic::{self, Route};

#[derive(Default)]
pub(super) struct State {
    pub(super) private: bool,
    enabled: bool,
    revision: u64,
    pub(super) views: Vec<ListView>,
    pub earlier: Vec<ListView>,
    refreshing: Option<ListId>,
    refresh: Option<tokio::task::AbortHandle>,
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
        let switched = self.automatic.enabled != enabled;
        self.automatic.enabled = enabled;
        if (!enabled || private)
            && let Some(task) = self.automatic.refresh.take()
        {
            task.abort();
            self.automatic.refreshing = None;
        }
        self.automatic_changed();
        if switched {
            self.reload_library_and_sidebar();
        }
    }

    pub fn automatic_changed(&mut self) {
        self.load_automatic();
        self.load_exclusions();
    }

    pub(super) fn load_automatic(&mut self) {
        self.automatic.revision += 1;
        let revision = self.automatic.revision;
        let Some(engine) = self.list_engine().filter(|_| self.automatic.enabled) else {
            if !self.automatic.views.is_empty()
                || !self.automatic.earlier.is_empty()
                || self.route.0 == Page::Playlist && Route::parse(&self.route.1).is_some()
            {
                self.automatic.views.clear();
                self.automatic.earlier.clear();
                self.automatic_render();
            }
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
            let earlier = engine.previous_discoveries().unwrap_or_default();
            post_pages(move |p| {
                if p.automatic.revision == revision {
                    let changed = p.automatic.views != views || p.automatic.earlier != earlier;
                    p.automatic.views = views;
                    p.automatic.earlier = earlier;
                    if changed || p.route.0 == Page::Playlist && Route::parse(&p.route.1).is_some()
                    {
                        p.automatic_render();
                    }
                }
            });
        });
    }

    fn automatic_render(&mut self) {
        self.home_dirty = true;
        if self.route.0 == Page::Home && !self.home_loading && !self.home_picker {
            self.render_home(self.home_recent.clone(), false);
        }
        if self.route.0 == Page::Playlist && Route::parse(&self.route.1).is_some() {
            self.show_automatic();
        }
        if self.route.0 == Page::Library {
            self.load_library(&self.route.1.clone());
        }
    }

    pub(super) fn automatic_view(&self, key: &str) -> Option<&ListView> {
        let route = Route::parse(key)?;
        let views = if route.period.is_some() {
            &self.automatic.earlier
        } else {
            &self.automatic.views
        };
        views
            .iter()
            .find(|v| v.id == route.id && route.period.is_none_or(|period| period == v.period))
    }

    pub(super) fn automatic_shelf(&self) -> Option<(super::ShelfVm, String)> {
        automatic::shelf(&self.automatic.views)
    }

    pub(super) fn automatic_cards(
        &self,
        pins: &[(flowy_store::PinKind, String)],
    ) -> Vec<crate::CardItem> {
        pins.iter()
            .filter_map(|(kind, key)| {
                if *kind != flowy_store::PinKind::Automatic {
                    return None;
                }
                let view = self.automatic_view(key)?;
                let mut card = automatic::card(view);
                card.id = key.as_str().into();
                card.pinned = true;
                Some(card)
            })
            .collect()
    }

    pub(super) fn show_automatic(&mut self) {
        let key = self.route.1.clone();
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<DetailState>();
        let Some(view) = self
            .automatic_view(&key)
            .filter(|v| v.state == ListState::Ready)
        else {
            self.reset_detail(Page::Playlist, &key);
            d.set_status(3);
            return;
        };
        let mut vm = local_vm(
            "",
            &automatic::view_title(view),
            view.content.tracks.clone(),
        );
        vm.art_url = crate::images::automatic::key(view);
        vm.subtitle = automatic::description(view).to_string();
        vm.meta = view
            .refreshed_at_ms
            .map(|at| {
                automatic::updated(
                    at,
                    flowy_store::unix_now_ms(),
                    flowy_store::local_utc_offset_min(),
                )
            })
            .unwrap_or_default();
        let status = automatic::status(view, self.automatic.refreshing == Some(view.id));
        d.set_automatic_status(status.into());
        self.show_detail(Page::Playlist, &key, vm);
    }

    pub(super) fn refresh_automatic(&mut self, key: &str) {
        let Some(route) = Route::parse(key) else {
            return;
        };
        if route.period.is_some()
            || self.automatic.private
            || !self.automatic.enabled
            || self.automatic.refreshing.is_some()
        {
            return;
        }
        let (Some(meta), Some(engine), Some(handle)) =
            (self.meta.as_ref(), self.list_engine(), self.handle.clone())
        else {
            return;
        };
        let id = route.id;
        self.automatic.refreshing = Some(id);
        self.automatic.refresh = Some(meta.spawn_abortable(async move {
            let result = engine
                .refresh_now(id, crate::meta::automatic::conditions(&handle))
                .await;
            post_pages(move |p| {
                if p.automatic.refreshing != Some(id) {
                    return;
                }
                p.automatic.refreshing = None;
                p.automatic.refresh = None;
                if !matches!(result, Ok(Refreshed::Updated)) {
                    if let Some(view) = p.automatic.views.iter_mut().find(|v| v.id == id) {
                        view.refresh_failed = true;
                    }
                    toast(t("Yenilenemedi. Önceki liste gösteriliyor."));
                    p.automatic_render();
                    if !matches!(result, Ok(Refreshed::Failed)) {
                        return;
                    }
                }
                p.load_automatic();
            });
        }));
        if self.route.1 == key
            && let Some(ui) = self.ui()
        {
            ui.global::<DetailState>()
                .set_automatic_status(t("Yenileniyor").into());
        }
    }

    pub(super) fn can_refresh_automatic(&self) -> bool {
        !self.automatic.private && self.automatic.enabled && self.automatic.refreshing.is_none()
    }

    pub(super) fn save_automatic(&self, key: &str) {
        let (Some(view), Some(engine)) = (self.automatic_view(key), self.list_engine()) else {
            return;
        };
        let name = automatic::view_title(view);
        let (id, period) = (view.id, view.period);
        self.store(move |_| {
            if engine.save_copy(id, Some(period), &name).is_ok() {
                post_pages(|p| p.reload_library_and_sidebar());
                toast(t("Listelerine kaydedildi"));
            } else {
                toast(t("Liste kaydedilemedi"));
            }
        });
    }

    pub(super) fn snooze_automatic(&mut self, track: Track, undo: bool) {
        let Some(engine) = self.list_engine() else {
            return;
        };
        let private = self.automatic.private;
        if private {
            let _ = if undo {
                engine.unsnooze(&track, true)
            } else {
                engine.snooze(&track, true)
            };
            self.snoozed(track, undo, true);
            return;
        }
        self.store(move |_| {
            let result = if undo {
                engine.unsnooze(&track, false)
            } else {
                engine.snooze(&track, false)
            };
            if result.is_ok() {
                post_pages(move |p| p.snoozed(track, undo, false));
            } else {
                toast(t("Öneri ayarı kaydedilemedi"));
            }
        });
    }

    fn snoozed(&mut self, track: Track, undo: bool, private: bool) {
        self.automatic_changed();
        if !undo {
            let message = if private {
                t("Bu oturumda önerilmeyecek")
            } else {
                t("30 gün önerilmeyecek")
            };
            super::with_shell(|sh| {
                sh.show_undo_toast(message, move || {
                    post_pages(move |p| {
                        if p.automatic.private == private {
                            p.snooze_automatic(track, true);
                        }
                    })
                })
            });
        }
    }

    pub(crate) fn undo_rejection(&self, track: Track) {
        self.store(move |st| {
            if st
                .unblock_recommendation(&track.provider, &track.id)
                .is_ok()
            {
                post_pages(|p| p.automatic_changed());
            } else {
                toast(t("Öneri ayarı kaydedilemedi"));
            }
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

#[cfg(test)]
mod tests {
    use crate::pages::controller::detail_refresh_tests::{Rig, songs};

    #[test]
    fn a_saved_rejection_invalidates_open_automatic_views_immediately() {
        let mut r = Rig::open(songs(2));
        slint::select_bundled_translation("tr").unwrap();
        let revision = r.p.automatic.revision;
        r.p.on_core_event(&flowy_core::CoreEvent::RecommendationRejected(
            songs(1).remove(0),
        ));
        assert_eq!(r.p.automatic.revision, revision + 1);
    }

    #[test]
    fn a_provider_that_cannot_start_does_not_hold_the_first_setup() {
        use slint::ComponentHandle;
        let mut r = Rig::open(songs(1));
        let setup = r.ui.global::<crate::SetupState>();
        let started = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = started.clone();
        setup.on_ready(move || seen.set(true));
        setup.set_waiting(true);
        r.p.set_meta_failed();
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1));
        assert!(started.get());
    }
}
