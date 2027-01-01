//! Sürükle-bırak eylemleri: sürükleme başlarken yükü hazırlar, bırakınca hedefe uygular.
//! Kip makinesi ve sıralama hesabı `crate::drag`ta; bu dosya sayfa durumuna dokunur.
//!
//! Kural (controller.rs): burada `with_shell` yalnız arayüz geri çağrılarından çağrılır.

use crate::i18n::{t, tf, tn};
use flowy_core::{AppCommand, CollectionKind, QueueSource, track_key};
use flowy_plugin_api::{MetadataProvider, Track};
use flowy_store::PinKind;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::dl_ctl::DlTarget;
use super::{DialogCtx, PagesCtl, post_pages, toast, toast_owned, with_pages};
use crate::bridge::with_shell;
use crate::drag::{added_text, is_noop, moved_order};
use crate::meta::guarded;
use crate::pages::downloads::{LibEntry, LibKind};
use crate::pages::playlist::SortField;
use crate::pages::{LanView, PlaylistRoute};
use crate::{AppState, CardItem, DetailState, Drag, TrackRow, warn};

/// Sürüklenen şey (başlarken anlık görüntü: kaynak satır sanal listede yok olsa da kalır).
pub(super) enum DragPayload {
    /// Şarkı listesi satırları (`rows`: görünen sıradaki dizinler, sıralı).
    Rows {
        list: String,
        rows: Vec<usize>,
        tracks: Vec<Track>,
        /// Yerel listede: satırlar (konum + satır kimliği, görünen sırada), başlarken.
        positions: Option<Vec<flowy_store::EntryRef>>,
    },
    /// Kuyruk satırları (`from` tutulan satır).
    Queue {
        rows: Vec<usize>,
        from: usize,
        tracks: Vec<Track>,
    },
    Card(CardItem),
    /// İndirilenler satırı: basıştaki kayıt (liste yenilense de aynı şarkı ya da koleksiyon).
    Download(Box<LibEntry>),
    /// Kenar çubuğundaki sabitlenmiş satır (tür ve anahtar; dizin yenilemede kayar).
    Sidebar(PinKind, String),
}

/// Bırakmanın ne yapacağı.
pub(super) enum Add {
    /// Liste; `Some` satır: onun önüne (sürükleyip araya bırakma), yoksa sona.
    Playlist(i64, String, Option<flowy_store::EntryRef>),
    /// Sıradaki listede `gap` aralığına (bırakma anındaki sıra sürümüyle).
    QueueAt {
        revision: u64,
        gap: usize,
    },
    Liked,
    /// Klasörde, bırakılan şarkılardan yeni liste (klasör kimliği, liste adı).
    FolderList(i64, String),
    Queue,
    Player,
    /// Bağlam menüsü: koleksiyonu çal (`shuffle`: karıştırarak, rastgele şarkıdan başla).
    Play {
        shuffle: bool,
        source: QueueSource,
        /// `begin_play` sırası: şarkılar gelene kadar başka bir şey seçildiyse çalınmaz.
        ticket: u64,
        /// Kaynağın adı ve kapağı (`record_played`).
        meta: Option<crate::pages::library::PinMeta>,
    },
    /// Bağlam menüsü: koleksiyonu indir / indirmeyi kaldır / sürdür.
    Download(DlTarget),
    DlRemove(DlTarget),
    DlResume,
    /// Bağlam menüsü: şarkılarla yeni çalma listesi (ad sorulur).
    NewList,
}

impl Add {
    /// Çok şarkı eklenirken önce onay istenen (kuyruğa/listeye yazan) eylemler.
    fn confirms_big(&self) -> bool {
        matches!(
            self,
            Add::Queue
                | Add::QueueAt { .. }
                | Add::Player
                | Add::Playlist(..)
                | Add::Liked
                | Add::FolderList(..)
        )
    }
}

impl PagesCtl {
    /// `Drag.started`: yükü hazırlar; `Drag.count`/`multi` yazılır. Sürüklenecek bir şey
    /// yoksa `false` (sürükleme başlamaz).
    pub(super) fn drag_started(&mut self) -> bool {
        let Some(ui) = self.ui() else { return false };
        let d = ui.global::<Drag>();
        let kind = d.get_kind();
        let list = d.get_list();
        let Ok(index) = usize::try_from(d.get_index()) else {
            self.drag = match kind.as_str() {
                // Alt çubuktan sürüklenen çalan şarkı şimdi saklanır: bırakmadan önce sıradakine
                // geçilirse yine tutulan şarkı eklenir.
                "card" if d.get_card().kind.as_str() == "now" => {
                    self.now_track.clone().map(|t| DragPayload::Rows {
                        list: "now".into(),
                        rows: Vec::new(),
                        tracks: vec![t],
                        positions: None,
                    })
                }
                "card" => Some(DragPayload::Card(d.get_card())),
                _ => None,
            };
            d.set_count(0);
            d.set_multi(false);
            return self.drag.is_some();
        };
        let (payload, count, multi) = match kind.as_str() {
            "track" => {
                let Some(all) = self.lists.get(list.as_str()) else {
                    return false;
                };
                if index >= all.len() {
                    return false;
                }
                let selected = list.as_str() == "detail"
                    && d.get_index() >= 0
                    && self.playlist_selection.rows().contains(&index);
                let rows: Vec<usize> = if selected {
                    self.playlist_selection
                        .rows()
                        .iter()
                        .copied()
                        .filter(|&i| i < all.len())
                        .collect()
                } else {
                    vec![index]
                };
                let tracks: Vec<Track> = rows.iter().map(|&i| all[i].clone()).collect();
                let positions = (list.as_str() == "detail")
                    .then(|| self.local_view.as_ref().map(|v| v.rows.clone()))
                    .flatten();
                let n = tracks.len();
                (
                    DragPayload::Rows {
                        list: list.to_string(),
                        rows,
                        tracks,
                        positions,
                    },
                    n,
                    selected && n > 1,
                )
            }
            "queue" => {
                let mut got = None;
                with_shell(|sh| got = sh.queue_drag_rows(index));
                let Some((rows, tracks)) = got else {
                    return false;
                };
                let n = rows.len();
                (
                    DragPayload::Queue {
                        rows,
                        from: index,
                        tracks,
                    },
                    n,
                    n > 1,
                )
            }
            "download" => {
                // Basıştaki satır hâlâ aynı mı (liste araya öğe eklenerek yenilenmiş olabilir)?
                let source = d.get_source_id();
                let Some(e) = self
                    .dl
                    .lib
                    .get(index)
                    .filter(|e| e.id.as_str() == source.as_str())
                else {
                    return false;
                };
                let n = if e.kind == LibKind::Track {
                    1
                } else {
                    e.members.len()
                };
                (DragPayload::Download(Box::new(e.clone())), n, false)
            }
            "sidebar" => {
                let source = d.get_source_id();
                // `index` sıralanan bölümdeki sıra: model satırı sabit duran satırlardan sonra gelir.
                let app = ui.global::<AppState>();
                let fixed = usize::try_from(app.get_library_fixed()).unwrap_or(0);
                let row = app.get_library().row_data(fixed + index);
                let key = row
                    .filter(|it| it.id.as_str() == source.as_str())
                    .and_then(|it| sidebar_pin_key(&it));
                let Some((kind, key)) = key else {
                    return false;
                };
                (DragPayload::Sidebar(kind, key), 1, false)
            }
            _ => return false,
        };
        self.drag = Some(payload);
        d.set_count(count as i32);
        d.set_multi(multi);
        true
    }

    /// `Drag.dropped`: son karede vurgulanan hedefe uygular.
    pub(super) fn drag_dropped(&mut self) {
        let Some(ui) = self.ui() else { return };
        let Some(payload) = self.drag.take() else {
            return;
        };
        let d = ui.global::<Drag>();
        let target = d.get_target();
        let target_id = d.get_target_id().to_string();
        if !ui.global::<crate::Phone>().get_active()
            && !crate::drag::valid_target(
                &d.get_kind(),
                &d.get_list(),
                &target,
                target_id == d.get_list().as_str(),
            )
        {
            return;
        }

        let name = d.get_target_name().to_string();
        let gap = usize::try_from(d.get_gap()).ok();
        let add = match target.as_str() {
            "gap" => {
                if let Some(gap) = gap {
                    self.drop_in_gap(&target_id, payload, gap);
                }
                return;
            }
            "readonly" => {
                toast(t("Bu liste düzenlenemez"));
                return;
            }
            "insert" if target_id == "queue" => {
                let mut revision = None;
                with_shell(|sh| revision = Some(sh.queue_revision()));
                match (revision, gap) {
                    (Some(revision), Some(gap)) => Add::QueueAt { revision, gap },
                    _ => Add::Queue,
                }
            }
            "insert" => {
                let Some(id) = self.local_playlist_id() else {
                    return;
                };
                let Some(view) = &self.local_view else { return };
                let before = gap.and_then(|g| view.rows.get(g).cloned());
                Add::Playlist(id, view.name.clone(), before)
            }
            "playlist" => match PlaylistRoute::parse(&target_id) {
                Some(PlaylistRoute::Local(n)) => Add::Playlist(n, name, None),
                _ => return,
            },
            "liked" => Add::Liked,
            "folder" => {
                let Ok(folder) = target_id.parse::<i64>() else {
                    return;
                };
                match &payload {
                    DragPayload::Card(card) if card.kind.as_str() == "local" => {
                        if let Ok(list) = card.id.parse::<i64>() {
                            self.drop_list_in_folder(list, folder, name);
                        }
                        return;
                    }
                    DragPayload::Card(card) => Add::FolderList(folder, card.title.to_string()),
                    DragPayload::Rows { tracks, .. } | DragPayload::Queue { tracks, .. } => {
                        let Some(first) = tracks.first() else { return };
                        Add::FolderList(folder, first.title.clone())
                    }
                    DragPayload::Download(e) => Add::FolderList(folder, e.title.clone()),
                    DragPayload::Sidebar(..) => return,
                }
            }
            "queue" => Add::Queue,
            "player" => Add::Player,
            _ => return,
        };
        // Bir liste kendine bırakılmaz (kart ya da kenar çubuğu).
        if let (Add::Playlist(n, ..), DragPayload::Card(card)) = (&add, &payload)
            && card.kind.as_str() == "local"
            && card.id.as_str().parse::<i64>().ok() == Some(*n)
        {
            toast(t("Liste kendine eklenemez"));
            return;
        }
        // Beğenilenler kendi üstüne bırakılmaz: Android'de kartın/indirme girdisinin listesi
        // bilgisayar beğenilerini de içerir, bunlar telefonun beğeni tablosuna yazılmamalı.
        if is_liked_self_drop(&add, &payload) {
            toast(t("Liste kendine eklenemez"));
            return;
        }
        match payload {
            DragPayload::Rows { tracks, .. } | DragPayload::Queue { tracks, .. } => {
                self.apply_add(add, tracks);
            }
            DragPayload::Card(card) => self.resolve_card(card, add),
            DragPayload::Download(entry) => self.resolve_download(*entry, add),
            DragPayload::Sidebar(..) => {}
        }
    }

    /// Liste kartı klasöre bırakıldı: taşınır, geri al eski yerine koyar.
    fn drop_list_in_folder(&mut self, list: i64, folder: i64, name: String) {
        self.store(move |st| {
            let old = st
                .playlists()
                .unwrap_or_default()
                .into_iter()
                .find(|p| p.id == list)
                .map(|p| p.folder);
            let Some(old) = old else { return };
            if old == Some(folder) {
                return;
            }
            match st.move_playlist(list, Some(folder)) {
                Ok(()) => post_pages(move |p| {
                    p.reload_library_and_sidebar();
                    let text = tf("Liste “{name}” klasörüne taşındı", &[("name", &name)]);
                    with_shell(|sh| {
                        sh.show_undo_toast(&text, move || {
                            post_pages(move |p| {
                                p.store(move |st| {
                                    if let Err(e) = st.move_playlist(list, old) {
                                        warn(format!("liste taşınamadı: {e:#}"));
                                        toast(t("Liste taşınamadı"));
                                    }
                                    post_pages(|p| p.reload_library_and_sidebar());
                                });
                            });
                        })
                    });
                }),
                Err(e) => {
                    warn(format!("liste taşınamadı: {e:#}"));
                    toast(t("Liste taşınamadı"));
                }
            }
        });
    }

    /// Aralık kipi: aynı listede yeniden sıralama.
    fn drop_in_gap(&mut self, list: &str, payload: DragPayload, gap: usize) {
        match (list, payload) {
            (
                "detail",
                DragPayload::Rows {
                    list: from_list,
                    rows,
                    positions: Some(positions),
                    ..
                },
            ) if from_list == "detail" => {
                self.reorder_local_playlist(rows, positions, gap);
            }
            ("queue", DragPayload::Queue { rows, from, .. }) => {
                with_shell(|sh| sh.drop_queue_rows(rows, from, gap));
            }
            ("sidebar", DragPayload::Sidebar(kind, key)) => self.reorder_sidebar((kind, key), gap),
            _ => {}
        }
    }

    /// Klavyeyle taşıma: satır (seçiliyse seçimle birlikte) bir yukarı ya da aşağı.
    pub(super) fn move_row(&mut self, index: usize, delta: i32) {
        let Some(positions) = self.local_view.as_ref().map(|v| v.rows.clone()) else {
            return;
        };
        let rows: Vec<usize> = if self.playlist_selection.rows().contains(&index) {
            self.playlist_selection.rows().iter().copied().collect()
        } else {
            vec![index]
        };
        let (Some(&first), Some(&last)) = (rows.first(), rows.last()) else {
            return;
        };
        let gap = if delta < 0 {
            first.checked_sub(1)
        } else {
            Some(last + 2).filter(|&g| g <= positions.len())
        };
        let Some(gap) = gap else { return };
        let selected = self.playlist_selection.rows().contains(&index);
        let new = moved_order(positions.len(), &rows, gap);
        if self.reorder_local_playlist(rows.clone(), positions, gap) && selected {
            // Blok seçili kalır: sonraki basış yine hepsini taşır.
            let now = |old: usize| new.iter().position(|&i| i == old);
            self.playlist_selection
                .restore(rows.iter().filter_map(|&i| now(i)).collect(), now(index));
            self.publish_playlist_selection();
        }
    }

    pub(super) fn reorder_local_playlist(
        &mut self,
        rows: Vec<usize>,
        positions: Vec<flowy_store::EntryRef>,
        gap: usize,
    ) -> bool {
        let Some(id) = self.local_playlist_id() else {
            return false;
        };
        let Some(view) = &mut self.local_view else {
            return false;
        };
        if !matches!(view.sort.field, SortField::Added) {
            return false;
        }
        // Sürüklerken liste değiştiyse (başka bir düzenleme) eski dizinlerle yazılmaz.
        if view.rows != positions {
            toast(t("Liste değişti, yeniden sürükle"));
            return false;
        }
        let len = positions.len();
        if is_noop(len, &rows, gap) {
            return false;
        }
        let new = moved_order(len, &rows, gap);
        let (visible, order) = drag_plan(&positions, &new, view.sort.descending);
        // Satır referansları görünen modelle aynı permütasyonla taşınır ve deponun yazacağı
        // konumları alır (aynı konum kümesi yeni sırayla dağıtılır): depo yanıtı gelmeden
        // yapılan sonraki taşıma ya da silme ekranda görülen satırı bulur. Yazım reddedilirse
        // konumlar tutmaz ve depo onları da reddeder; başka bir satıra dokunulmaz.
        view.rows = renumbered(visible, &positions, view.sort.descending);
        // Yolda olan eski bir yükleme bu sırayı ezmesin.
        self.route_gen += 1;
        // Hemen görünsün: model satırları yeni sırada (depo yanıtıyla yeniden yüklenir).
        if let Some(ui) = self.ui() {
            let model = ui.global::<DetailState>().get_tracks();
            if ui.global::<crate::Phone>().get_active() {
                place_rows(&model, &new);
            } else {
                reorder_rows(&model, &new, true);
            }
        }
        if let Some(tracks) = self.lists.get_mut("detail") {
            let old = std::mem::take(tracks);
            *tracks = new.iter().filter_map(|&i| old.get(i).cloned()).collect();
        }
        self.playlist_selection.clear();
        self.publish_playlist_selection();
        let n = rows.len();
        // Satırlar kimlikleriyle: sürükleme sırasında telefon satır taşıdıysa sıra yazılmaz.
        self.store(move |st| match st.reorder_playlist_rows(id, &order) {
            Ok(change) => post_pages(move |p| {
                p.refresh_playlist_after_edit(id);
                let text = if n == 1 {
                    t("Şarkı taşındı").to_string()
                } else {
                    tn("{n} şarkı taşındı", n)
                };
                let undo = undo_rows(&change.before, &change.after);
                with_shell(|sh| {
                    sh.show_undo_toast(&text, move || {
                        post_pages(move |p| {
                            p.store(move |st| match st.reorder_playlist_rows(id, &undo) {
                                Ok(_) => post_pages(move |p| p.refresh_playlist_after_edit(id)),
                                Err(e) => {
                                    warn(format!("sıra geri alınamadı: {e:#}"));
                                    super::list_edit_toast(&e, t("Sıra geri alınamadı"));
                                    post_pages(move |p| p.refresh_playlist_after_edit(id));
                                }
                            });
                        });
                    })
                });
            }),
            Err(e) => {
                warn(format!("liste sıralanamadı: {e:#}"));
                super::list_edit_toast(&e, t("Liste sıralanamadı"));
                post_pages(move |p| p.refresh_playlist_after_edit(id));
            }
        });
        true
    }

    /// Sabitlenmiş satırı kendi aralarında taşır; yeni sıra `pins.pin_order`a yazılır.
    fn reorder_sidebar(&mut self, moved: (PinKind, String), gap: usize) {
        let Some(ui) = self.ui() else { return };
        let app = ui.global::<AppState>();
        let model = app.get_library();
        let fixed = usize::try_from(app.get_library_fixed()).unwrap_or(0);
        let pinned = usize::try_from(app.get_library_pinned()).unwrap_or(0);
        let rows: Vec<Option<(PinKind, String)>> = model
            .iter()
            .enumerate()
            .map(|(i, it)| {
                (i >= fixed && i < pinned)
                    .then(|| sidebar_pin_key(&it))
                    .flatten()
            })
            .collect();
        let Some(plan) = sidebar_reorder_plan(&rows, fixed, pinned, &moved, gap) else {
            return;
        };
        let SidebarPlan { rows: new, next } = plan;
        reorder_rows(&model, &new, false);
        // Gizli kalan sabitlenenler (engelli sanatçı) kayıtlı sırada yerinde durur; geri alma
        // önceki tam sırayı yazar.
        self.store(move |st| {
            let before = st.pinned().unwrap_or_default();
            let merged = merge_pin_order(&before, &next);
            match st.set_pin_order(&merged) {
                Ok(()) => post_pages(move |p| {
                    p.reload_library_and_sidebar();
                    with_shell(|sh| {
                        sh.show_undo_toast(t("Liste sırası değişti"), move || {
                            post_pages(move |p| {
                                p.store(move |st| {
                                    if let Err(e) = st.set_pin_order(&before) {
                                        warn(format!("liste sırası geri alınamadı: {e:#}"));
                                        toast(t("Liste sırası geri alınamadı"));
                                    }
                                    post_pages(|p| p.reload_library_and_sidebar());
                                });
                            });
                        })
                    });
                }),
                Err(e) => {
                    warn(format!("liste sırası kaydedilemedi: {e:#}"));
                    toast(t("Liste sırası kaydedilemedi"));
                    post_pages(|p| p.reload_library_and_sidebar());
                }
            }
        });
    }

    /// Kartın şarkıları (yerel kayıt ya da ağ), sonra eklenir.
    pub(super) fn resolve_card(&mut self, card: CardItem, add: Add) {
        let id = card.id.to_string();
        match card.kind.as_str() {
            "track" => {
                if let Some((tracks, i)) = self.card_tracks.get(&id)
                    && let Some(t) = tracks.get(*i)
                {
                    self.apply_add(add, vec![t.clone()]);
                }
            }
            "local" => {
                let Ok(n) = id.parse::<i64>() else { return };
                self.store(move |st| {
                    let res = st.playlist_tracks(n);
                    post_pages(move |p| match res {
                        Ok(t) => p.apply_add(add, t),
                        Err(e) => {
                            warn(format!("liste okunamadı: {e:#}"));
                            toast(t("Liste okunamadı"));
                        }
                    });
                });
            }
            "liked" => self.store(move |st| {
                // Android'de kartın saydığı birleşik liste (bilgisayar beğenileriyle).
                let res = crate::pages::library::liked_for_ui(st);
                post_pages(move |p| match res {
                    Ok(t) => p.apply_add(add, t),
                    Err(e) => {
                        warn(format!("beğenilenler okunamadı: {e:#}"));
                        toast(t("Beğenilenler okunamadı"));
                    }
                });
            }),
            "automatic" => {
                if let Some(view) = self.automatic_view(&id) {
                    self.apply_add(add, view.content.tracks.clone());
                }
            }
            "smart" => {
                let Some(PlaylistRoute::Smart(playlist)) = PlaylistRoute::parse(&id) else {
                    return;
                };
                self.store(move |st| {
                    let res = playlist.tracks(st);
                    post_pages(move |p| match res {
                        Ok(t) => p.apply_add(add, t),
                        Err(e) => {
                            warn(format!("akıllı liste okunamadı: {e:#}"));
                            toast(t("Liste okunamadı"));
                        }
                    });
                });
            }
            "lanlist" | "lanlikes" => {
                let Some(PlaylistRoute::Lan { host, view }) = PlaylistRoute::parse(&id) else {
                    return;
                };
                let Some(service) = crate::pages::devices::service() else {
                    toast(t("Liste okunamadı"));
                    return;
                };
                std::thread::spawn(move || {
                    let rx = service.receiver();
                    let res = match &view {
                        LanView::Playlist(pid) => rx.playlist_tracks(&host, pid),
                        LanView::Likes => rx.liked_tracks(&host),
                        LanView::All => Ok(Vec::new()),
                    };
                    post_pages(move |p| match res {
                        Ok(t) => p.apply_add(add, t),
                        Err(e) => {
                            warn(format!("liste okunamadı: {e:#}"));
                            toast(t("Liste okunamadı"));
                        }
                    });
                });
            }
            "album" | "playlist" => {
                let album = card.kind.as_str() == "album";
                let kind = if album {
                    CollectionKind::Album
                } else {
                    CollectionKind::Playlist
                };
                // İndirilmişse yerel kayıt (çevrimdışı da çalışır), değilse ağ.
                self.store(move |st| {
                    let local = st.download_collection_detail(kind, &id);
                    post_pages(move |p| match local {
                        Some((_, t)) if !t.is_empty() => p.apply_add(add, t),
                        _ => p.fetch_collection(album, id, add),
                    });
                });
            }
            _ => {}
        }
    }

    fn fetch_collection(&mut self, album: bool, id: String, add: Add) {
        let Some(meta) = self.meta.clone() else {
            toast(t("Müzik servisine bağlanılamadı"));
            return;
        };
        meta.clone().spawn(async move {
            let yt = meta.yt.clone();
            let res = guarded(async move {
                if album {
                    yt.album(&id).await.map(|a| a.tracks)
                } else {
                    yt.playlist(&id).await.map(|x| x.tracks)
                }
            })
            .await;
            post_pages(move |p| match res {
                Ok(t) => p.apply_add(add, t),
                Err(e) => {
                    warn(format!("şarkılar alınamadı: {e}"));
                    toast(t("Şarkılar alınamadı"));
                }
            });
        });
    }

    fn resolve_download(&mut self, e: LibEntry, add: Add) {
        match e.kind {
            LibKind::Track => {
                if let Some(t) = e.track {
                    self.apply_add(add, vec![t]);
                }
            }
            LibKind::Collection(CollectionKind::Liked) => self.store(move |st| {
                let t = crate::pages::library::liked_for_ui(st).unwrap_or_default();
                post_pages(move |p| p.apply_add(add, t));
            }),
            LibKind::Collection(kind) => self.store(move |st| {
                let t = st
                    .download_collection_detail(kind, &e.id)
                    .map(|(_, t)| t)
                    .unwrap_or_default();
                post_pages(move |p| p.apply_add(add, t));
            }),
        }
    }

    /// Bu sayıdan fazla şarkı tek bırakmayla eklenecekse önce onay istenir (yanlışlıkla
    /// bırakılan koleksiyon kuyruğu, listeyi ya da arayüzü şişirmesin).
    pub(super) const BIG_ADD: usize = 500;

    pub(super) fn apply_add(&mut self, add: Add, tracks: Vec<Track>) {
        // İndirmede kapsam (Android/bağlı bilgisayar): yalnız geçerli YouTube Music şarkıları,
        // tekrarsız; onay sayısı da bu süzülmüş sayıdır.
        let tracks = match &add {
            Add::Download(target) => super::dl_ctl::dl_scope_tracks(Some(target), &tracks),
            _ => tracks,
        };
        if let Add::Download(target) = &add {
            match super::dl_ctl::download_plan(target, tracks.len()) {
                super::dl_ctl::DownloadPlan::TooLarge => {
                    // Çekirdek de reddederdi; onay penceresi hiç açılmadan doğru neden söylenir.
                    toast(t("Koleksiyon çok büyük; en çok 5000 şarkı indirilebilir"));
                    return;
                }
                super::dl_ctl::DownloadPlan::Confirm => {
                    let body = tn(
                        "{n} şarkı indirilecek ve cihazında yer kaplayacak. Devam edilsin mi?",
                        tracks.len(),
                    );
                    self.open_dialog(
                        DialogCtx::BigAdd { add, tracks },
                        t("Çok sayıda şarkı"),
                        &body,
                        false,
                        "",
                        t("İndir"),
                        false,
                    );
                    return;
                }
                super::dl_ctl::DownloadPlan::Go => {}
            }
        }
        if tracks.len() > Self::BIG_ADD && add.confirms_big() {
            let n = tracks.len();
            let body = match &add {
                Add::Queue => tn("{n} şarkı sıranın sonuna eklenecek. Devam edilsin mi?", n),
                Add::Player => tn(
                    "{n} şarkı sıradakiler olarak eklenecek. Devam edilsin mi?",
                    n,
                ),
                Add::QueueAt { .. } => tn("{n} şarkı sıraya eklenecek. Devam edilsin mi?", n),
                Add::Playlist(_, name, _) => tf(
                    "{n} şarkı “{name}” listesine eklenecek. Devam edilsin mi?",
                    &[("n", &n), ("name", name)],
                ),
                Add::Liked => tn("{n} şarkı beğenilenlere eklenecek. Devam edilsin mi?", n),
                Add::FolderList(_, name) => tf(
                    "{n} şarkı “{name}” listesine eklenecek. Devam edilsin mi?",
                    &[("n", &n), ("name", name)],
                ),
                _ => unreachable!("yalnız ekleme eylemleri onay ister"),
            };
            self.open_dialog(
                DialogCtx::BigAdd { add, tracks },
                t("Çok sayıda şarkı"),
                &body,
                false,
                "",
                t("Ekle"),
                false,
            );
            return;
        }
        self.apply_add_confirmed(add, tracks);
    }

    pub(super) fn apply_add_confirmed(&mut self, add: Add, tracks: Vec<Track>) {
        if tracks.is_empty() {
            toast(t("Eklenecek şarkı yok"));
            return;
        }
        let n = tracks.len();
        match add {
            Add::Play {
                shuffle,
                source,
                ticket,
                meta,
            } => {
                // "Bu sanatçıyı çalma": engelli sanatçıların şarkıları başlangıçta da yer almaz.
                self.store(move |st| {
                    let hidden = crate::pages::sidebar_artists::hidden_set(st);
                    let tracks: Vec<Track> = if hidden.is_empty() {
                        tracks
                    } else {
                        tracks
                            .into_iter()
                            .filter(|t| !flowy_core::artist_hidden(t, &hidden))
                            .collect()
                    };
                    post_pages(move |p| {
                        if p.still_wanted(ticket) {
                            p.play_collection(tracks, shuffle, source, meta.as_ref());
                        }
                    });
                });
            }
            Add::Download(target) => {
                // Komut gerçekten gönderilmediyse (konuk engeli, çekirdek yok) başladı denmez.
                if self.try_send(AppCommand::DownloadCollection {
                    kind: target.kind,
                    id: target.id,
                    title: target.title,
                    tracks,
                }) {
                    toast(t("İndirme başladı"));
                }
            }
            Add::DlRemove(t) => self.remove_download_of(t, tracks),
            Add::DlResume => self.resume_downloads_of(&tracks),
            Add::NewList => self.new_playlist_dialog(tracks),
            Add::FolderList(folder, name) => {
                self.store(move |st| {
                    match st.create_playlist_with_tracks(&name, Some(folder), &tracks) {
                        Ok(id) => post_pages(move |p| {
                            p.reload_library_and_sidebar();
                            let text = tf("“{name}” klasörde oluşturuldu", &[("name", &name)]);
                            with_shell(|sh| {
                                sh.show_undo_toast(&text, move || {
                                    post_pages(move |p| {
                                        p.store(move |st| {
                                            if let Err(e) = st.delete_playlist(id) {
                                                warn(format!("yeni liste geri alınamadı: {e:#}"));
                                                toast(t("Ekleme geri alınamadı"));
                                            }
                                            post_pages(|p| p.reload_library_and_sidebar());
                                        });
                                    });
                                })
                            });
                        }),
                        Err(e) => {
                            warn(format!("klasörde liste oluşturulamadı: {e:#}"));
                            toast(t("Listeye eklenemedi"));
                        }
                    }
                });
            }
            Add::Queue => {
                // Tek komut: kuyruk bir kez güncellenir ve yayınlanır.
                if self.try_send(AppCommand::AddLastMany(tracks)) {
                    toast_owned(tn("{n} şarkı sıraya eklendi", n));
                }
            }
            Add::QueueAt { revision, gap } => {
                if self.try_send(AppCommand::AddAt {
                    revision,
                    gap,
                    tracks,
                }) {
                    toast_owned(tn("{n} şarkı sıraya eklendi", n));
                }
            }
            Add::Player => {
                if self.try_send(AppCommand::AddNextMany(tracks)) {
                    toast_owned(tn("{n} şarkı sıradaki olarak eklendi", n));
                }
            }
            Add::Playlist(id, name, before) => {
                // Listede zaten olan şarkı varsa seçicideki soru sorulur.
                self.store(move |st| match st.playlist_tracks(id) {
                    Ok(existing) => {
                        let fresh = super::save_ctl::new_tracks(&existing, &tracks).len();
                        post_pages(move |p| {
                            let phone = p
                                .ui()
                                .is_some_and(|ui| ui.global::<crate::Phone>().get_active());
                            if fresh == tracks.len() {
                                p.append_dropped(id, name, tracks, before, false);
                            } else if phone {
                                // Soru penceresi yalnız bilgisayarda çizilir (telefonun kendi
                                // sayfası var); kart menüsünden eklerken olanlar atlanır.
                                if fresh == 0 {
                                    toast(t("Şarkılar zaten bu listede"));
                                } else {
                                    p.append_dropped(id, name, tracks, before, true);
                                }
                            } else {
                                p.ask_duplicate_drop(id, name, tracks, before, fresh > 0);
                            }
                        });
                    }
                    Err(e) => {
                        warn(format!("liste okunamadı: {e:#}"));
                        toast(t("Listeye eklenemedi"));
                    }
                });
            }
            Add::Liked => {
                // Telefonun kendi beğenisi VE bilgisayarın beğenisi olanlar yazılmaz: bilgisayar
                // beğenileri yalnız aynada kalır, telefonun `liked` tablosuna kopyalanmaz.
                let fresh = fresh_for_phone_likes(tracks, &self.liked, &self.liked_mirror);
                if fresh.is_empty() {
                    toast(t("Şarkılar zaten beğenilenlerde"));
                    return;
                }
                self.store(move |st| {
                    // Yalnız bu işlemin gerçekten eklediği şarkılar: geri alma başkasının
                    // beğenisini silmez, sayı tekrarlı yükle şişmez.
                    let added = st.like_new(&fresh);
                    post_pages(move |p| {
                        p.likes_changed();
                        let liked = match added {
                            Ok(liked) if liked.is_empty() => {
                                toast(t("Şarkılar zaten beğenilenlerde"));
                                return;
                            }
                            Ok(liked) => liked,
                            Err(e) => {
                                warn(format!("beğenilenlere eklenemedi: {e:#}"));
                                toast(t("Beğenilenlere eklenemedi"));
                                return;
                            }
                        };
                        let text = tn("{n} şarkı beğenilenlere eklendi", liked.len());
                        with_shell(|sh| {
                            sh.show_undo_toast(&text, move || {
                                post_pages(move |p| {
                                    p.store(move |st| {
                                        if let Err(e) = st.unlike_many(&liked) {
                                            warn(format!("beğeni geri alınamadı: {e:#}"));
                                            toast(t("Beğeni geri alınamadı"));
                                        }
                                        post_pages(|p| p.likes_changed());
                                    });
                                });
                            })
                        });
                    });
                });
            }
        }
    }

    /// Bırakılan şarkıları listenin sonuna ekler; `only_new` listede olanları atlar.
    /// Geri al yalnız bu işlemin eklediği satırları siler.
    pub(super) fn append_dropped(
        &mut self,
        id: i64,
        name: String,
        tracks: Vec<Track>,
        before: Option<flowy_store::EntryRef>,
        only_new: bool,
    ) {
        self.store(move |st| {
            let result = (|| {
                let tracks = if only_new {
                    super::save_ctl::new_tracks(&st.playlist_tracks(id)?, &tracks)
                } else {
                    tracks
                };
                st.insert_into_playlist(id, &tracks, before.as_ref())
            })();
            match result {
                Ok(added) => post_pages(move |p| {
                    p.refresh_playlist_after_edit(id);
                    let text = added_text(added.len(), &name);
                    with_shell(|sh| {
                        sh.show_undo_toast(&text, move || {
                            post_pages(move |p| p.undo_append(id, added));
                        })
                    });
                }),
                Err(e) => {
                    warn(format!("listeye eklenemedi: {e:#}"));
                    toast(t("Listeye eklenemedi"));
                }
            }
        });
    }

    pub(super) fn begin_play(&self) -> u64 {
        self.handle.as_ref().map_or(0, |h| h.begin_play_request())
    }

    fn still_wanted(&self, ticket: u64) -> bool {
        self.handle
            .as_ref()
            .is_none_or(|h| h.play_requests() == ticket)
    }

    /// Koleksiyonu çalar: "Karıştır" rastgele şarkıdan başlar, "Oynat" baştan.
    /// Aktarma penceresinden gelen listeyi (paylaşım dosyası) kaydetmeden çalar.
    pub fn play_imported(&mut self, tracks: Vec<Track>) {
        self.play_collection(tracks, false, QueueSource::Search, None);
    }

    fn play_collection(
        &mut self,
        tracks: Vec<Track>,
        shuffle: bool,
        source: QueueSource,
        meta: Option<&crate::pages::library::PinMeta>,
    ) {
        let n = tracks.len();
        if n == 0 {
            toast("Çalınacak şarkı yok");
            return;
        }
        // "Karıştır" karıştırmayı açar ve rastgele şarkıdan başlar; "Oynat" kuyruk
        // karıştırma kipine dokunmaz.
        let start = if shuffle {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos() as usize)
                .unwrap_or(0);
            nanos % n
        } else {
            0
        };
        // Ad ve kapak, bağlamın hemen önünden gider.
        self.record_played(&source, meta);
        for cmd in super::play_context_commands(tracks, start, source, shuffle.then_some(true)) {
            self.send(cmd);
        }
    }

    /// Eklenen satırları kimlik + şarkı anahtarıyla geri alır (telefon arada taşıdıysa da
    /// doğru satırlar; kimliği başka şarkıya geçmiş satır silinmez).
    fn undo_append(&self, id: i64, added: Vec<flowy_store::AddedEntry>) {
        self.store(move |st| match st.remove_added_entries(id, &added) {
            Ok(_) => post_pages(move |p| p.refresh_playlist_after_edit(id)),
            Err(e) => {
                warn(format!("ekleme geri alınamadı: {e:#}"));
                toast(t("Ekleme geri alınamadı"));
            }
        });
    }

    /// Beğeniler depoda doğrudan değişti: kalpler, çekirdek ve açık beğenilenler sayfası.
    fn likes_changed(&mut self) {
        self.load_liked();
        self.send(AppCommand::RefreshLiked);
        if self.route == (crate::Page::Playlist, crate::pages::LIKED_ROUTE.to_string()) {
            self.reload_detail();
        }
        self.reload_library_and_sidebar();
    }
}

/// Beğenilenler kartı ya da indirilenlerdeki Beğenilenler girdisi Beğenilenler hedefine mi
/// bırakıldı (kendi üstüne bırakma)?
fn is_liked_self_drop(add: &Add, payload: &DragPayload) -> bool {
    matches!(add, Add::Liked)
        && match payload {
            DragPayload::Card(card) => card.kind.as_str() == "liked",
            DragPayload::Download(e) => {
                matches!(e.kind, LibKind::Collection(CollectionKind::Liked))
            }
            _ => false,
        }
}

/// Telefonun beğenilerine yazılacak şarkılar: telefonun kendi beğenisi (`local`) ya da bağlı
/// bilgisayarın beğenisi (`mirror`) olanlar elenir, kalanlar da tekrarsızdır.
fn fresh_for_phone_likes(
    tracks: Vec<Track>,
    local: &std::collections::HashSet<String>,
    mirror: &std::collections::HashSet<String>,
) -> Vec<Track> {
    let mut seen = std::collections::HashSet::new();
    tracks
        .into_iter()
        .filter(|t| {
            let key = track_key(t);
            !local.contains(&key) && !mirror.contains(&key) && seen.insert(key)
        })
        .collect()
}

/// Kenar çubuğu satırının sabitleme kaydı (tür, anahtar); sabitlenebilir türde değilse `None`.
fn sidebar_pin_key(it: &crate::SidebarItem) -> Option<(PinKind, String)> {
    if !it.pinned || it.menu_id.is_empty() {
        return None;
    }
    let kind = match it.kind.as_str() {
        "playlist" => PinKind::Playlist,
        "automatic" => PinKind::Automatic,
        "album" => PinKind::Album,
        "artist" => PinKind::Artist,
        _ => return None,
    };
    Some((kind, it.menu_id.to_string()))
}

/// Kenar çubuğu sürüklemesinin sonucu.
#[derive(Debug, PartialEq)]
struct SidebarPlan {
    /// Bütün modelin yeni sırası (eski dizinler; sıralanan bölümün dışı yerinde kalır).
    rows: Vec<usize>,
    /// Sıralanan bölümün (sabitlenenler) yeni sırası, yukarıdan aşağı.
    next: Vec<(PinKind, String)>,
}

/// `rows`: kenar çubuğu modelindeki satırların sabitleme kaydı. Sıralanan bölüm `fixed..end`
/// satırlarıdır (baştaki Beğenilenler ve akıllı listeler ile alttaki karışık liste yerinde
/// kalır). Bölümde sabitleme kaydı olmayan satır varsa (model beklenen biçimde değil), sürüklenen
/// satır bulunamazsa ya da sıra değişmiyorsa `None`. `gap` sıralanan bölümdeki aralık.
fn sidebar_reorder_plan(
    rows: &[Option<(PinKind, String)>],
    fixed: usize,
    end: usize,
    moved: &(PinKind, String),
    gap: usize,
) -> Option<SidebarPlan> {
    let section = rows.get(fixed..end)?;
    let keys: Vec<&(PinKind, String)> =
        section.iter().map(Option::as_ref).collect::<Option<_>>()?;
    // Sürüklenen satır anahtarla bulunur: yenileme araya satır eklediyse dizin kaymış olur.
    let index = keys.iter().position(|k| *k == moved)?;
    if is_noop(keys.len(), &[index], gap) {
        return None;
    }
    let new = moved_order(keys.len(), &[index], gap);
    let next = new.iter().map(|&i| keys[i].clone()).collect();
    let total = rows.len();
    let rows = (0..fixed)
        .chain(new.iter().map(|&i| i + fixed))
        .chain(end..total)
        .collect();
    Some(SidebarPlan { rows, next })
}

/// `full` (kayıtlı sabitleme sırası) içinde `section` anahtarlarının yerleri `section` sırasıyla
/// yeniden doldurulur; `section` dışındaki (gizli) kayıtlar yerinde kalır.
fn merge_pin_order(
    full: &[(PinKind, String)],
    section: &[(PinKind, String)],
) -> Vec<(PinKind, String)> {
    let mut refill = section
        .iter()
        .filter(|k| full.contains(k))
        .cloned()
        .collect::<Vec<_>>()
        .into_iter();
    full.iter()
        .map(|k| {
            if section.contains(k) {
                refill.next().unwrap_or_else(|| k.clone())
            } else {
                k.clone()
            }
        })
        .collect()
}

/// Modeli `order` sırasına dizer (eski dizinler). Şarkı satırlarında sıra numarası yenilenir.
fn reorder_rows<T: Clone + Renumber + 'static>(
    model: &ModelRc<T>,
    order: &[usize],
    renumber: bool,
) {
    let old: Vec<T> = model.iter().collect();
    if old.len() != order.len() {
        return;
    }
    let mut rows: Vec<T> = order.iter().map(|&i| old[i].clone()).collect();
    if renumber {
        for (i, r) in rows.iter_mut().enumerate() {
            r.renumber(i);
        }
    }
    if let Some(vec) = model.as_any().downcast_ref::<VecModel<T>>() {
        vec.set_vec(rows);
    }
}

/// Telefon: satırlar yeniden kurulmadan yeni sıraya yazılır, kaydırma konumu oynamaz.
pub(super) fn place_rows(model: &ModelRc<TrackRow>, order: &[usize]) {
    let old: Vec<TrackRow> = model.iter().collect();
    if old.len() != order.len() {
        return;
    }
    for (i, &from) in order.iter().enumerate() {
        if i != from {
            let mut row = old[from].clone();
            row.renumber(i);
            model.set_row_data(i, row);
        }
    }
}

trait Renumber {
    fn renumber(&mut self, _i: usize) {}
}

impl Renumber for TrackRow {
    fn renumber(&mut self, i: usize) {
        if self.number.as_str().parse::<usize>().is_ok() {
            self.number = SharedString::from((i + 1).to_string());
        }
    }
}

impl Renumber for crate::SidebarItem {}

/// Drag geri çağrılarını bağlar (controller.rs `wire`).
pub(super) fn wire(ui: &crate::AppWindow) {
    let d = ui.global::<Drag>();
    d.on_started(|| {
        let mut ok = false;
        with_pages(|p| ok = p.drag_started());
        ok
    });
    // Sürücü bu çağrıdan hemen sonra hedefi temizler: hedef burada, eşzamanlı okunur.
    d.on_dropped(|| with_pages(|p| p.drag_dropped()));
}

#[cfg(test)]
mod liked_drop_tests {
    use super::*;
    use std::collections::HashSet;

    fn track(provider: &str, id: &str) -> Track {
        Track {
            provider: provider.into(),
            id: id.into(),
            title: id.into(),
            thumbnails: vec![],
            artists: vec![],
            album: None,
            duration_ms: None,
            explicit: false,
            view_count: None,
        }
    }

    fn card(kind: &str) -> CardItem {
        CardItem {
            kind: kind.into(),
            id: "x".into(),
            title: "".into(),
            subtitle: "".into(),
            round: false,
            art: Default::default(),
            art_url: "".into(),
            pinned: false,
        }
    }

    fn entry(kind: LibKind) -> Box<LibEntry> {
        Box::new(LibEntry {
            kind,
            id: "liked".into(),
            title: String::new(),
            artist: String::new(),
            members: vec![],
            cover: None,
            track: None,
        })
    }

    #[test]
    fn the_liked_card_and_download_entry_cannot_be_dropped_on_liked() {
        assert!(is_liked_self_drop(
            &Add::Liked,
            &DragPayload::Card(card("liked"))
        ));
        assert!(is_liked_self_drop(
            &Add::Liked,
            &DragPayload::Download(entry(LibKind::Collection(CollectionKind::Liked)))
        ));
        // Başka kartlar/girdiler ve başka hedefler etkilenmez.
        assert!(!is_liked_self_drop(
            &Add::Liked,
            &DragPayload::Card(card("local"))
        ));
        assert!(!is_liked_self_drop(
            &Add::Liked,
            &DragPayload::Download(entry(LibKind::Collection(CollectionKind::Album)))
        ));
        assert!(!is_liked_self_drop(
            &Add::Queue,
            &DragPayload::Card(card("liked"))
        ));
        assert!(!is_liked_self_drop(
            &Add::Playlist(1, "x".into(), None),
            &DragPayload::Download(entry(LibKind::Collection(CollectionKind::Liked)))
        ));
    }

    #[test]
    fn computer_likes_and_own_likes_are_never_written_to_the_phone_table() {
        let set = |k: &[&str]| k.iter().map(|s| s.to_string()).collect::<HashSet<String>>();
        let tracks = vec![
            track("ytmusic", "own00000001"),
            track("ytmusic", "pc000000001"),
            track("ytmusic", "new00000001"),
            track("ytmusic", "new00000001"),
            track("lan", "host_trk"),
        ];
        let fresh = fresh_for_phone_likes(
            tracks,
            &set(&["ytmusic:own00000001"]),
            &set(&["ytmusic:pc000000001", "lan:host_trk"]),
        );
        let keys: Vec<String> = fresh.iter().map(track_key).collect();
        assert_eq!(keys, ["ytmusic:new00000001"]);
        // Hepsi bilgisayarın beğenisiyse (kendi üstüne bırakmanın sonucu) yazılacak şey kalmaz.
        let all = vec![track("ytmusic", "pc000000001")];
        assert!(
            fresh_for_phone_likes(all, &HashSet::new(), &set(&["ytmusic:pc000000001"])).is_empty()
        );
    }
}

#[cfg(test)]
mod sidebar_order_tests {
    use super::*;
    use crate::bridge::{SidebarEntry, load_sidebar};
    use flowy_store::Store;

    fn k(kind: PinKind, key: &str) -> (PinKind, String) {
        (kind, key.to_string())
    }

    fn titles(entries: &[SidebarEntry]) -> Vec<String> {
        entries.iter().map(|e| e.title.clone()).collect()
    }

    fn pin_keys(entries: &[SidebarEntry]) -> Vec<Option<(PinKind, String)>> {
        entries
            .iter()
            .map(|e| sidebar_pin_key(&crate::SidebarItem::from(e.clone())))
            .collect()
    }

    #[test]
    fn plan_reorders_only_the_pinned_section() {
        // Beğenilenler (sabit) ve üç sabitlenmiş; altında karışık liste (anahtarsız satırlar).
        let al = k(PinKind::Album, "al");
        let ar = k(PinKind::Artist, "ar");
        let pl = k(PinKind::Playlist, "7");
        let model = [
            None,
            Some(al.clone()),
            Some(ar.clone()),
            Some(pl.clone()),
            None,
            None,
        ];
        // Playlist en üste (sıralanan bölümde aralık 0).
        let plan = sidebar_reorder_plan(&model, 1, 4, &pl, 0).unwrap();
        assert_eq!(plan.next, [pl.clone(), al.clone(), ar.clone()]);
        assert_eq!(plan.rows, [0, 3, 1, 2, 4, 5]);
        // Sona taşıma.
        let plan = sidebar_reorder_plan(&model, 1, 4, &al, 3).unwrap();
        assert_eq!(plan.next, [ar.clone(), pl.clone(), al.clone()]);
        // Yerinde bırakma, bilinmeyen satır, bölümde anahtarsız satır: değişiklik yok.
        assert!(sidebar_reorder_plan(&model, 1, 4, &al, 0).is_none());
        assert!(sidebar_reorder_plan(&model, 1, 4, &al, 1).is_none());
        assert!(sidebar_reorder_plan(&model, 1, 4, &k(PinKind::Album, "yok"), 0).is_none());
        assert!(sidebar_reorder_plan(&model, 0, 4, &pl, 0).is_none());
        assert!(sidebar_reorder_plan(&model, 1, 9, &pl, 0).is_none());
    }

    #[test]
    fn merge_keeps_hidden_pins_in_their_slots() {
        let a = k(PinKind::Album, "a");
        let hidden = k(PinKind::Artist, "gizli");
        let c = k(PinKind::Playlist, "3");
        let full = [a.clone(), hidden.clone(), c.clone()];
        // Görünenler (a, c) ters sırada: gizli olan ortada kalır.
        assert_eq!(
            merge_pin_order(&full, &[c.clone(), a.clone()]),
            [c.clone(), hidden.clone(), a.clone()]
        );
        // Kayıtta olmayan anahtar yok sayılır.
        assert_eq!(
            merge_pin_order(&full, &[k(PinKind::Album, "yok"), c.clone(), a.clone()]),
            [c, hidden, a]
        );
    }

    #[test]
    fn pinned_reorder_persists_and_unpinned_rows_follow_play_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        let expected_pinned;
        {
            let s = Store::open(&path).unwrap();
            for name in ["A", "B", "C", "D"] {
                s.create_playlist(name, None).unwrap();
            }
            let id = |name: &str| {
                s.playlists()
                    .unwrap()
                    .into_iter()
                    .find(|p| p.name == name)
                    .unwrap()
                    .id
            };
            let (a, b, c) = (id("A"), id("B"), id("C"));
            s.set_pinned(PinKind::Playlist, &a.to_string(), true)
                .unwrap();
            s.set_pinned(PinKind::Playlist, &b.to_string(), true)
                .unwrap();
            s.set_pinned(PinKind::Playlist, &c.to_string(), true)
                .unwrap();
            let (pinned, lists) = load_sidebar(&s);
            // Beğenilenler hep ilk; sabitlenenler sabitleme sırasında.
            assert_eq!(titles(&pinned), ["Beğenilen şarkılar", "A", "B", "C"]);
            // Sürükleme: C üste (Beğenilenlerden sonra).
            let model = pin_keys(&pinned);
            let moved = k(PinKind::Playlist, &c.to_string());
            let plan = sidebar_reorder_plan(&model, 1, pinned.len(), &moved, 0).unwrap();
            let merged = merge_pin_order(&s.pinned().unwrap(), &plan.next);
            s.set_pin_order(&merged).unwrap();
            let (pinned, _) = load_sidebar(&s);
            expected_pinned = titles(&pinned);
            assert_eq!(expected_pinned, ["Beğenilen şarkılar", "C", "A", "B"]);
            assert_eq!(titles(&lists), ["D"]);
        }
        // Yeniden açılınca sıra korunur.
        let s = Store::open(&path).unwrap();
        let (pinned, _) = load_sidebar(&s);
        assert_eq!(titles(&pinned), expected_pinned);
    }

    #[test]
    fn mixed_list_is_ordered_by_last_play_with_unplayed_after() {
        let s = Store::open_in_memory().unwrap();
        for name in ["A", "B", "C"] {
            s.create_playlist(name, None).unwrap();
        }
        let id = |name: &str| {
            s.playlists()
                .unwrap()
                .into_iter()
                .find(|p| p.name == name)
                .unwrap()
                .id
        };
        let (_, lists) = load_sidebar(&s);
        let unplayed = titles(&lists);
        assert_eq!(unplayed.len(), 3);
        // Hiç oynatılmayanlar: tek liste, eski sırada (yeni liste üstte).
        assert!(lists.iter().all(|e| e.section == 1));
        // Çalınanlar öne geçer: B, sonra uzak albüm, sonra uzak liste, sonra C.
        s.touch_played_source("local", &id("C").to_string(), "", "", "")
            .unwrap();
        s.touch_played_source("playlist", "PL9", "Uzak liste", "", "")
            .unwrap();
        s.touch_played_source("album", "MPREb_x", "Albüm Adı", "Sanatçı X", "")
            .unwrap();
        s.touch_played_source("local", &id("B").to_string(), "", "", "")
            .unwrap();
        // Başlığı olmayan kayıt (adı bilinmiyor) satır olmaz.
        s.touch_played_source("album", "bos", "", "", "").unwrap();
        // Sıra yenilenene kadar eski satırlar yerinde kalır, yeni satırlar sona girer.
        let (_, lists) = load_sidebar(&s);
        assert_eq!(titles(&lists)[..3], unplayed[..]);
        s.refresh_source_stats().unwrap();
        let (_, lists) = load_sidebar(&s);
        assert_eq!(titles(&lists), ["B", "Albüm Adı", "Uzak liste", "C", "A"]);
        let album = &lists[1];
        assert_eq!(
            (album.kind.as_str(), album.id.as_str()),
            ("album", "MPREb_x")
        );
        assert_eq!(album.subtitle, "Albüm • Sanatçı X");
        let remote = &lists[2];
        assert_eq!(
            (
                remote.kind.as_str(),
                remote.id.as_str(),
                remote.subtitle.as_str()
            ),
            ("rplaylist", "PL9", "Çalma listesi")
        );
        // Sabitlenen albüm karışık listede ikinci kez görünmez.
        s.set_pinned(PinKind::Album, "MPREb_x", true).unwrap();
        let (pinned, lists) = load_sidebar(&s);
        assert!(!titles(&lists).contains(&"Albüm Adı".to_string()));
        assert_eq!(pinned.len(), 2);
        // Üst sınır: en fazla 30 uzak öğe.
        for i in 0..40 {
            s.touch_played_source("playlist", &format!("PL{i}"), &format!("L{i}"), "", "")
                .unwrap();
        }
        s.refresh_source_stats().unwrap();
        let (_, lists) = load_sidebar(&s);
        let remote_rows = lists.iter().filter(|e| e.kind == "rplaylist").count();
        assert_eq!(remote_rows, 30);
        assert_eq!(lists[0].title, "L39");
    }

    #[test]
    fn new_plays_neither_reorder_nor_evict_rows_until_the_order_is_refreshed() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicI64, Ordering};
        let now = Arc::new(AtomicI64::new(1));
        let clock = now.clone();
        let s = Store::open_in_memory()
            .unwrap()
            .with_clock(Arc::new(move || clock.fetch_add(1, Ordering::SeqCst)));
        let play = |key: String| {
            s.touch_played_source("playlist", &key, &key, "", "")
                .unwrap();
        };
        for i in 0..30 {
            play(format!("PL{i}"));
        }
        s.refresh_source_stats().unwrap();
        let before = titles(&load_sidebar(&s).1);
        assert_eq!(before.len(), 30);
        for i in 30..35 {
            play(format!("PL{i}"));
        }
        let after = titles(&load_sidebar(&s).1);
        assert_eq!(after[..30], before[..]);
        assert_eq!(after.len(), 35);
        s.refresh_source_stats().unwrap();
        let (_, lists) = load_sidebar(&s);
        assert_eq!(lists.len(), 30);
        assert_eq!(lists[0].title, "PL34");
    }

    #[test]
    fn the_most_played_five_are_ranked_across_kinds_and_survive_the_remote_limit() {
        let s = Store::open_in_memory().unwrap();
        let list = s.create_playlist("Yerel", None).unwrap().to_string();
        let play = |kind: &str, key: &str, title: &str, times: usize| {
            s.touch_played_source(kind, key, title, "", "").unwrap();
            for _ in 0..times {
                s.count_source_play(kind, key).unwrap();
            }
        };
        play("playlist", "PLeski", "Uzak", 5);
        play("album", "MPREb_1", "Albüm", 4);
        play("artist", "UC1", "Sanatçı", 6);
        play("local", &list, "", 3);
        play("album", "MPREb_2", "Az", 2);
        play("album", "MPREb_3", "Daha az", 1);
        for i in 0..40 {
            play("playlist", &format!("PL{i}"), &format!("L{i}"), 0);
        }
        s.refresh_source_stats().unwrap();
        let (_, lists) = load_sidebar(&s);
        assert_eq!(
            titles(&lists)[..7],
            ["Sanatçı", "Uzak", "Albüm", "Yerel", "Az", "L39", "L38"]
        );
        // Takip edilmeyen ama profilinden çalınmış sanatçı kaldırılabilir bir satırdır.
        assert!(lists[0].auto && lists[0].kind == "artist");
        assert_eq!(lists.iter().filter(|e| e.title == "Sanatçı").count(), 1);
    }

    #[test]
    fn a_played_artist_who_was_hidden_or_removed_does_not_come_back() {
        let s = Store::open_in_memory().unwrap();
        for (key, name) in [("UC1", "Gizli"), ("UC2", "Kaldırılan"), ("UC3", "Kalan")] {
            s.touch_played_source("artist", key, name, "", "").unwrap();
            s.count_source_play("artist", key).unwrap();
        }
        s.hide_artist(Some("UC1"), "Gizli").unwrap();
        crate::pages::sidebar_artists::remove_auto(&s, "UC2").unwrap();
        let (_, lists) = load_sidebar(&s);
        assert_eq!(titles(&lists), ["Kalan"]);
        // Ayar kapalıyken çalınan sanatçı da gösterilmez.
        s.set(crate::pages::sidebar_artists::SHOW_KEY, &false)
            .unwrap();
        assert!(load_sidebar(&s).1.is_empty());
    }
}

/// Sürükleyerek sıralamanın geri alma sırası: satırlar eski sıralarında (`before`), her biri
/// şimdiki konumuyla (`after`). Geri alma da satırların hâlâ böyle olmasını şart koşar.
fn undo_rows(
    before: &[flowy_store::PlaylistEntry],
    after: &[flowy_store::PlaylistEntry],
) -> Vec<flowy_store::EntryRef> {
    let now: std::collections::HashMap<&str, i64> = after
        .iter()
        .filter_map(|e| Some((e.entry_uid.as_deref()?, e.position)))
        .collect();
    before
        .iter()
        .filter_map(|e| {
            let uid = e.entry_uid.as_deref()?;
            Some(flowy_store::EntryRef {
                position: *now.get(uid)?,
                entry_uid: uid.to_string(),
            })
        })
        .collect()
}

/// Sürükleyerek sıralamanın planı: `new` permütasyonuyla görünen satırların yeni referans sırası
/// (görünüm modeliyle aynı) ve depoya gidecek eklenme sırası (azalan görünümde ters).
/// Görünen sıradaki `rows`, deponun bu sırayı yazınca vereceği konumlarla.
fn renumbered(
    mut rows: Vec<flowy_store::EntryRef>,
    before: &[flowy_store::EntryRef],
    descending: bool,
) -> Vec<flowy_store::EntryRef> {
    let mut slots: Vec<i64> = before.iter().map(|r| r.position).collect();
    slots.sort_unstable();
    if descending {
        slots.reverse();
    }
    for (row, position) in rows.iter_mut().zip(slots) {
        row.position = position;
    }
    rows
}

pub(super) fn drag_plan(
    view_rows: &[flowy_store::EntryRef],
    new: &[usize],
    descending: bool,
) -> (Vec<flowy_store::EntryRef>, Vec<flowy_store::EntryRef>) {
    let visible: Vec<flowy_store::EntryRef> = new
        .iter()
        .filter_map(|&i| view_rows.get(i).cloned())
        .collect();
    let mut order = visible.clone();
    if descending {
        order.reverse();
    }
    (visible, order)
}

#[cfg(test)]
mod tests {
    use flowy_plugin_api::Track;
    use flowy_store::{EntryRef, ListChanged, PlaylistEntry, Store};

    use super::drag_plan;
    use crate::drag::moved_order;

    fn track(id: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: id.into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn ids(s: &Store, id: i64) -> Vec<String> {
        s.playlist_tracks(id)
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect()
    }

    /// Masaüstü A,B gösteriyor; kullanıcı B'yi başa sürüklüyor ve depo yanıtından önce ilk
    /// satırı (ekranda B) siliyor. Depo işleri sırayla: önce sıralama, sonra silme.
    fn drag_b_to_top_then_delete_first_row(concurrent_append: bool) -> (Store, i64) {
        let s = Store::open_in_memory().unwrap();
        let id = s
            .create_playlist_with_tracks("Yol", None, &[track("A"), track("B")])
            .unwrap();
        let view: Vec<EntryRef> = s
            .playlist_entries(id)
            .unwrap()
            .iter()
            .filter_map(PlaylistEntry::entry_ref)
            .collect();
        let new = moved_order(view.len(), &[1], 0);
        let (visible, order) = drag_plan(&view, &new, false);
        // Ekranda ilk satır B: silme isteği B'nin referansını taşır (A'nınkini değil).
        let first = visible[0].clone();
        assert_eq!(first, view[1]);
        if concurrent_append {
            // Telefon bu arada sona C ekler: sıralama tam liste denetiminde reddedilir.
            s.add_to_playlist(id, &[track("C")]).unwrap();
            let err = s.reorder_playlist_rows(id, &order).unwrap_err();
            assert!(err.downcast_ref::<ListChanged>().is_some());
        } else {
            s.reorder_playlist_rows(id, &order).unwrap();
        }
        match s.remove_playlist_rows(id, &[first]) {
            Ok(change) => assert_eq!(change.value[0].track.id, "B"),
            Err(e) => assert!(e.downcast_ref::<ListChanged>().is_some(), "{e:#}"),
        }
        (s, id)
    }

    #[test]
    fn delete_after_an_unsaved_drag_never_removes_a_when_the_reorder_succeeds() {
        let (s, id) = drag_b_to_top_then_delete_first_row(false);
        // Sıralama oldu, B'nin eski konumu artık A'nın: silme reddedildi, A duruyor.
        assert_eq!(ids(&s, id), ["B", "A"]);
    }

    #[test]
    fn delete_after_an_unsaved_drag_never_removes_a_when_the_reorder_is_refused() {
        let (s, id) = drag_b_to_top_then_delete_first_row(true);
        // Sıralama reddedildi, B yerinde kaldı: ekrandaki B silindi, A ve C duruyor.
        assert_eq!(ids(&s, id), ["A", "C"]);
    }
}
