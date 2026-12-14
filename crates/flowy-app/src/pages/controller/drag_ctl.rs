//! Sürükle-bırak eylemleri: sürükleme başlarken yükü hazırlar, bırakınca hedefe uygular.
//! Kip makinesi ve sıralama hesabı `crate::drag`ta; bu dosya sayfa durumuna dokunur.
//!
//! Kural (controller.rs): burada `with_shell` yalnız arayüz geri çağrılarından çağrılır.

use crate::i18n::{t, tf, tn};
use flowy_core::{AppCommand, CollectionKind, QueueSource, track_key};
use flowy_plugin_api::{MetadataProvider, Track};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::dl_ctl::DlTarget;
use super::{DialogCtx, PagesCtl, post_pages, toast, toast_owned, with_pages};
use crate::bridge::with_shell;
use crate::drag::{added_text, is_noop, moved_order, undo_order};
use crate::meta::guarded;
use crate::pages::downloads::{LibEntry, LibKind};
use crate::pages::playlist::SortField;
use crate::pages::{LOCAL_PREFIX, PlaylistRoute};
use crate::{AppState, CardItem, DetailState, Drag, TrackRow, warn};

/// Sürüklenen şey (başlarken anlık görüntü: kaynak satır sanal listede yok olsa da kalır).
pub(super) enum DragPayload {
    /// Şarkı listesi satırları (`rows`: görünen sıradaki dizinler, sıralı).
    Rows {
        list: String,
        rows: Vec<usize>,
        tracks: Vec<Track>,
        /// Yerel listede: satırların konum anahtarları (görünen sırada), başlarken.
        positions: Option<Vec<i64>>,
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
    /// Kenar çubuğundaki yerel liste (kimlik; dizin yenilemede kayar).
    Sidebar(i64),
}

/// Bırakmanın ne yapacağı.
pub(super) enum Add {
    Playlist(i64, String),
    Liked,
    Queue,
    Player,
    /// Bağlam menüsü: koleksiyonu çal (`shuffle`: karıştırarak, rastgele şarkıdan başla).
    Play {
        shuffle: bool,
        source: QueueSource,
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
            Add::Queue | Add::Player | Add::Playlist(..) | Add::Liked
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
                    .then(|| self.local_view.as_ref().map(|v| v.positions.clone()))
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
                // `index` sıralanan bölümdeki sıra: model satırı sabitlenenlerden sonra gelir.
                let app = ui.global::<AppState>();
                let pinned = usize::try_from(app.get_library_pinned()).unwrap_or(0);
                let row = app.get_library().row_data(pinned + index);
                let id = row
                    .filter(|it| it.id.as_str() == source.as_str())
                    .and_then(|it| it.id.as_str().strip_prefix(LOCAL_PREFIX)?.parse().ok());
                let Some(id) = id else { return false };
                (DragPayload::Sidebar(id), 1, false)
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
        let name = d.get_target_name().to_string();
        let gap = usize::try_from(d.get_gap()).ok();
        let add = match target.as_str() {
            "gap" => {
                if let Some(gap) = gap {
                    self.drop_in_gap(&target_id, payload, gap);
                }
                return;
            }
            "playlist" => match PlaylistRoute::parse(&target_id) {
                Some(PlaylistRoute::Local(n)) => Add::Playlist(n, name),
                _ => return,
            },
            "liked" => Add::Liked,
            "queue" => Add::Queue,
            "player" => Add::Player,
            _ => return,
        };
        // Bir liste kendine bırakılmaz (kart ya da kenar çubuğu).
        if let (Add::Playlist(n, _), DragPayload::Card(card)) = (&add, &payload)
            && card.kind.as_str() == "local"
            && card.id.as_str().parse::<i64>().ok() == Some(*n)
        {
            toast(t("Liste kendine eklenemez"));
            return;
        }
        match payload {
            DragPayload::Rows { tracks, .. } | DragPayload::Queue { tracks, .. } => {
                self.apply_add(add, tracks);
            }
            DragPayload::Card(card) => self.resolve_card(card, add),
            DragPayload::Download(entry) => self.resolve_download(*entry, add),
            DragPayload::Sidebar(_) => {}
        }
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
            ) if from_list == "detail" => self.reorder_local_playlist(rows, positions, gap),
            ("queue", DragPayload::Queue { rows, from, .. }) => {
                with_shell(|sh| sh.drop_queue_rows(rows, from, gap));
            }
            ("sidebar", DragPayload::Sidebar(id)) => self.reorder_sidebar(id, gap),
            _ => {}
        }
    }

    fn reorder_local_playlist(&mut self, rows: Vec<usize>, positions: Vec<i64>, gap: usize) {
        let Some(id) = self.local_playlist_id() else {
            return;
        };
        let Some(view) = &self.local_view else { return };
        if !matches!(view.sort.field, SortField::Added) {
            return;
        }
        // Sürüklerken liste değiştiyse (başka bir düzenleme) eski dizinlerle yazılmaz.
        if view.positions != positions {
            toast(t("Liste değişti, yeniden sürükle"));
            return;
        }
        let len = positions.len();
        if is_noop(len, &rows, gap) {
            return;
        }
        let new = moved_order(len, &rows, gap);
        let mut order: Vec<i64> = new.iter().map(|&i| positions[i]).collect();
        if view.sort.descending {
            order.reverse();
        }
        // Hemen görünsün: model satırları yeni sırada (depo yanıtıyla yeniden yüklenir).
        if let Some(ui) = self.ui() {
            reorder_rows(&ui.global::<DetailState>().get_tracks(), &new, true);
        }
        if let Some(tracks) = self.lists.get_mut("detail") {
            let old = std::mem::take(tracks);
            *tracks = new.iter().filter_map(|&i| old.get(i).cloned()).collect();
        }
        self.playlist_selection.clear();
        self.publish_playlist_selection();
        let n = rows.len();
        self.store(move |st| match st.reorder_playlist(id, &order) {
            Ok(()) => post_pages(move |p| {
                p.refresh_playlist_after_edit(id);
                let text = if n == 1 {
                    t("Şarkı taşındı").to_string()
                } else {
                    tn("{n} şarkı taşındı", n)
                };
                let undo = undo_order(&order);
                with_shell(|sh| {
                    sh.show_undo_toast(&text, move || {
                        post_pages(move |p| {
                            p.store(move |st| match st.reorder_playlist(id, &undo) {
                                Ok(()) => post_pages(move |p| p.refresh_playlist_after_edit(id)),
                                Err(e) => {
                                    warn(format!("sıra geri alınamadı: {e:#}"));
                                    toast(t("Sıra geri alınamadı"));
                                }
                            });
                        });
                    })
                });
            }),
            Err(e) => {
                warn(format!("liste sıralanamadı: {e:#}"));
                toast(t("Liste sıralanamadı"));
                post_pages(move |p| p.refresh_playlist_after_edit(id));
            }
        });
    }

    fn reorder_sidebar(&mut self, moved: i64, gap: usize) {
        let Some(ui) = self.ui() else { return };
        let app = ui.global::<AppState>();
        let model = app.get_library();
        let pinned = usize::try_from(app.get_library_pinned()).unwrap_or(0);
        let rows: Vec<Option<i64>> = model.iter().map(|it| sidebar_local_id(&it)).collect();
        let Some(plan) = sidebar_reorder_plan(&rows, pinned, moved, gap) else {
            return;
        };
        let SidebarPlan { rows: new, next } = plan;
        reorder_rows(&model, &new, false);
        // Sabitlenmiş listeler kayıtlı sıradaki yerinde kalır (sabitleme kalkınca oraya döner);
        // geri alma önceki tam sırayı yazar.
        self.store(move |st| match st.reorder_sidebar_section(&next) {
            Ok(before) => post_pages(move |p| {
                p.reload_library_and_sidebar();
                with_shell(|sh| {
                    sh.show_undo_toast(t("Liste sırası değişti"), move || {
                        post_pages(move |p| {
                            p.store(move |st| {
                                if let Err(e) = st.set_sidebar_order(&before) {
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
                let res = st.liked();
                post_pages(move |p| match res {
                    Ok(t) => p.apply_add(add, t),
                    Err(e) => {
                        warn(format!("beğenilenler okunamadı: {e:#}"));
                        toast(t("Beğenilenler okunamadı"));
                    }
                });
            }),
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
                let t = st.liked().unwrap_or_default();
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

    fn apply_add(&mut self, add: Add, tracks: Vec<Track>) {
        if tracks.len() > Self::BIG_ADD && add.confirms_big() {
            let n = tracks.len();
            let body = match &add {
                Add::Queue => tn("{n} şarkı sıranın sonuna eklenecek. Devam edilsin mi?", n),
                Add::Player => tn(
                    "{n} şarkı sıradakiler olarak eklenecek. Devam edilsin mi?",
                    n,
                ),
                Add::Playlist(_, name) => tf(
                    "{n} şarkı “{name}” listesine eklenecek. Devam edilsin mi?",
                    &[("n", &n), ("name", name)],
                ),
                Add::Liked => tn("{n} şarkı beğenilenlere eklenecek. Devam edilsin mi?", n),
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
            Add::Play { shuffle, source } => {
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
                    post_pages(move |p| p.play_collection(tracks, shuffle, source));
                });
            }
            Add::Download(t) => {
                self.send(AppCommand::DownloadCollection {
                    kind: t.kind,
                    id: t.id,
                    title: t.title,
                    tracks,
                });
                toast("İndirme başladı");
            }
            Add::DlRemove(t) => self.remove_download_of(t, tracks),
            Add::DlResume => self.resume_downloads_of(&tracks),
            Add::NewList => self.new_playlist_dialog(tracks),
            Add::Queue => {
                // Tek komut: kuyruk bir kez güncellenir ve yayınlanır.
                if self.try_send(AppCommand::AddLastMany(tracks)) {
                    toast_owned(tn("{n} şarkı sıraya eklendi", n));
                }
            }
            Add::Player => {
                if self.try_send(AppCommand::AddNextMany(tracks)) {
                    toast_owned(tn("{n} şarkı sıradaki olarak eklendi", n));
                }
            }
            Add::Playlist(id, name) => {
                self.store(move |st| match st.append_to_playlist(id, &tracks) {
                    Ok(positions) => post_pages(move |p| {
                        p.refresh_playlist_after_edit(id);
                        let text = added_text(n, &name);
                        with_shell(|sh| {
                            sh.show_undo_toast(&text, move || {
                                post_pages(move |p| p.undo_append(id, positions));
                            })
                        });
                    }),
                    Err(e) => {
                        warn(format!("listeye eklenemedi: {e:#}"));
                        toast(t("Listeye eklenemedi"));
                    }
                });
            }
            Add::Liked => {
                let fresh: Vec<Track> = tracks
                    .into_iter()
                    .filter(|t| !self.liked.contains(&track_key(t)))
                    .collect();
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

    /// Koleksiyonu çalar: "Karıştır" rastgele şarkıdan başlar, "Oynat" baştan.
    fn play_collection(&mut self, tracks: Vec<Track>, shuffle: bool, source: QueueSource) {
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
        for cmd in super::play_context_commands(tracks, start, source, shuffle.then_some(true)) {
            self.send(cmd);
        }
    }

    fn undo_append(&self, id: i64, positions: Vec<i64>) {
        self.store(
            move |st| match st.remove_playlist_entries(id, &positions, None) {
                Ok(_) => post_pages(move |p| p.refresh_playlist_after_edit(id)),
                Err(e) => {
                    warn(format!("ekleme geri alınamadı: {e:#}"));
                    toast(t("Ekleme geri alınamadı"));
                }
            },
        );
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

/// Kenar çubuğu satırının yerel liste kimliği (`local:N`); başka tür satırda `None`.
fn sidebar_local_id(it: &crate::SidebarItem) -> Option<i64> {
    if it.kind.as_str() != "playlist" {
        return None;
    }
    it.id.as_str().strip_prefix(LOCAL_PREFIX)?.parse().ok()
}

/// Kenar çubuğu sürüklemesinin sonucu.
#[derive(Debug, PartialEq)]
struct SidebarPlan {
    /// Bütün modelin yeni sırası (eski dizinler; sabitlenenler yerinde kalır).
    rows: Vec<usize>,
    /// Sıralanan bölümün (sabitlenmemiş listeler) yeni sırası, yukarıdan aşağı.
    next: Vec<i64>,
}

/// `rows`: kenar çubuğu modelindeki satırların yerel liste kimliği (sabitlenenler dahil, baştaki
/// `pinned` satır). Sıralanan bölüm sabitlenenlerden sonraki satırlardır; içlerinde liste
/// olmayan satır varsa (model beklenen biçimde değil) ya da sürüklenen liste bulunamazsa ya da
/// sıra değişmiyorsa `None`. `gap` sıralanan bölümdeki aralık.
fn sidebar_reorder_plan(
    rows: &[Option<i64>],
    pinned: usize,
    moved: i64,
    gap: usize,
) -> Option<SidebarPlan> {
    let section = rows.get(pinned..)?;
    let ids: Vec<i64> = section.iter().copied().collect::<Option<_>>()?;
    // Sürüklenen liste kimlikle bulunur: yenileme araya liste eklediyse dizin kaymış olur.
    let index = ids.iter().position(|&id| id == moved)?;
    if is_noop(ids.len(), &[index], gap) {
        return None;
    }
    let new = moved_order(ids.len(), &[index], gap);
    let next: Vec<i64> = new.iter().map(|&i| ids[i]).collect();
    let rows = (0..pinned).chain(new.iter().map(|&i| i + pinned)).collect();
    Some(SidebarPlan { rows, next })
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
mod sidebar_order_tests {
    use super::*;
    use crate::bridge::{SidebarEntry, load_sidebar};
    use flowy_store::{PinKind, Store};

    fn rows(pinned: &[SidebarEntry], lists: &[SidebarEntry]) -> Vec<Option<i64>> {
        pinned
            .iter()
            .chain(lists)
            .map(|e| sidebar_local_id(&crate::SidebarItem::from(e.clone())))
            .collect()
    }

    fn titles(entries: &[SidebarEntry]) -> Vec<String> {
        entries.iter().map(|e| e.title.clone()).collect()
    }

    #[test]
    fn plan_skips_pinned_rows_and_rejects_unexpected_models() {
        // Beğenilenler (kimliksiz) ve sabitlenmiş 9 üstte; sıralanan bölüm 1, 2, 3.
        let model = [None, Some(9), Some(1), Some(2), Some(3)];
        let plan = sidebar_reorder_plan(&model, 2, 3, 0).unwrap();
        assert_eq!(plan.next, [3, 1, 2]);
        assert_eq!(plan.rows, [0, 1, 4, 2, 3]);
        // Yerinde bırakma, bilinmeyen liste, bölümde liste olmayan satır: değişiklik yok.
        assert!(sidebar_reorder_plan(&model, 2, 1, 0).is_none());
        assert!(sidebar_reorder_plan(&model, 2, 42, 0).is_none());
        assert!(sidebar_reorder_plan(&model, 0, 3, 0).is_none());
        assert!(sidebar_reorder_plan(&model, 9, 3, 0).is_none());
    }

    #[test]
    fn reordered_sidebar_keeps_its_order_after_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        let (expected, pinned_before);
        {
            let s = Store::open(&path).unwrap();
            for name in ["A", "B", "C", "D"] {
                s.create_playlist(name, None).unwrap();
            }
            let c = s
                .playlists()
                .unwrap()
                .into_iter()
                .find(|p| p.name == "C")
                .unwrap()
                .id;
            s.set_pinned(PinKind::Liked, "", true).unwrap();
            s.set_pinned(PinKind::Playlist, &c.to_string(), true)
                .unwrap();
            let (default_pinned, _) = load_sidebar(&s);
            assert_eq!(default_pinned.len(), 2);
            assert!(
                titles(&default_pinned)
                    .iter()
                    .all(|title| !title.contains("favorileri")
                        && title != "Unutulan beğeniler"
                        && title != "Yeni keşifler")
            );
            s.set(crate::keys::SHOW_SMART_PLAYLISTS, &true).unwrap();
            let (pinned, lists) = load_sidebar(&s);
            // Beğenilenler ve akıllı listeler sabit üstte; sabitlenmiş liste yalnız bir kez görünür.
            assert_eq!(pinned.len(), 5);
            assert!(titles(&pinned).contains(&"Son 30 günün favorileri".to_string()));
            assert!(titles(&pinned).contains(&"Unutulan beğeniler".to_string()));
            assert!(titles(&pinned).contains(&"Yeni keşifler".to_string()));
            assert!(titles(&pinned).contains(&"C".to_string()));
            assert_eq!(titles(&lists).len(), 3);
            assert!(!titles(&lists).contains(&"C".to_string()));
            // En alttaki liste en üste sürüklenir (sıralanan bölümde aralık 0).
            let model = rows(&pinned, &lists);
            let moved = model.last().copied().flatten().unwrap();
            let plan = sidebar_reorder_plan(&model, pinned.len(), moved, 0).unwrap();
            assert_eq!(plan.rows[..pinned.len()], [0, 1, 2, 3, 4]);
            assert_eq!(plan.next[0], moved);
            s.reorder_sidebar_section(&plan.next).unwrap();
            expected = plan.rows.iter().map(|&i| model[i]).collect::<Vec<_>>();
            pinned_before = titles(&pinned);
            let (p2, l2) = load_sidebar(&s);
            assert_eq!(rows(&p2, &l2), expected);
        }
        // Veritabanı yeniden açılınca birleşik model aynı sırada: sabitlenenler üstte, sonra
        // sürüklenen sıra.
        let s = Store::open(&path).unwrap();
        let (pinned, lists) = load_sidebar(&s);
        assert_eq!(titles(&pinned), pinned_before);
        assert_eq!(rows(&pinned, &lists), expected);
    }
}
