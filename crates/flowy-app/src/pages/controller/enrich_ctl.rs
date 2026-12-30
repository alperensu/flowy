//! Yerel liste sayfasında öneriler: boş/yeni listede satır içi öneriler (tek dokunuşla ekle) ve
//! dolu listede "Listeyi zenginleştir" (öneriler tutulur/atılır, seçilenler birlikte eklenir).
//! Seçim mantığı `pages::enrich`'tedir; burada yalnız depo/ağ okuması ve arayüz vardır. Ekleme,
//! sürükle-bırak ile aynı `append_to_playlist` yolundan geçer (geri alınabilir).

use std::collections::HashSet;

use flowy_plugin_api::{MetadataProvider, Track};
use slint::ComponentHandle;

use super::{PagesCtl, post_pages, toast, vec_model};
use crate::i18n::{t, tf, tn};
use crate::meta::guarded;
use crate::pages::enrich::{MAX_SEEDS, Mode, Proposal, propose, seeds};
use crate::{EnrichRow, EnrichState, warn};

/// Boş listenin tohumları: beğenilenlerden ve son çalınanlardan bu kadarı.
const TASTE_SEEDS: usize = 20;

#[derive(Default)]
pub(super) struct EnrichSlot {
    /// Her istek (ve sayfa değişimi) artar: eski yanıt yeni sayfayı ezmez.
    request: u64,
    proposal: Option<Proposal>,
    /// Öneri istenen son liste: boş liste için öneri bu listede kendiliğinden bir kez istenir
    /// ve aynı liste yeniden okunurken bekleyen istek düşmez.
    auto_for: Option<i64>,
}

/// Arayüz durumu: 0 gizli, 1 yükleniyor, 2 hazır, 3 öneri yok, 4 hata.
fn set_status(ui: &crate::AppWindow, status: i32, mode: Mode, message: &str) {
    let e = ui.global::<EnrichState>();
    e.set_status(status);
    e.set_enrich(mode == Mode::Enrich);
    e.set_message(message.into());
    if status != 2 {
        e.set_rows(vec_model(Vec::new()));
        e.set_kept_count(0);
    }
}

fn artists(t: &Track) -> String {
    t.artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

impl PagesCtl {
    /// Ayrıntı sayfası (yeniden) yüklenecek: başka bir sayfaya geçildiyse öneri ve bekleyen istek
    /// bırakılır; aynı liste yeniden okunuyorsa (ör. öneri eklendikten sonra) öneri kalır.
    pub(super) fn enrich_reset(&mut self) {
        let here = self.local_playlist_id();
        if here.is_some()
            && (self.enrich.proposal.as_ref().map(|p| p.playlist) == here
                || self.enrich.auto_for == here)
        {
            return;
        }
        self.enrich.request += 1;
        self.enrich.proposal = None;
        self.enrich.auto_for = None;
        if let Some(ui) = self.ui() {
            set_status(&ui, 0, Mode::Suggest, "");
        }
    }

    /// Yerel liste gösterildi: boşsa (bu listede bir kez) öneriler kendiliğinden gelir.
    pub(super) fn enrich_on_show(&mut self, n: i64, empty: bool) {
        if empty && self.enrich.auto_for != Some(n) && self.enrich.proposal.is_none() {
            self.enrich.auto_for = Some(n);
            self.enrich_start(Mode::Suggest);
        }
    }

    fn enrich_current(&self, n: i64, request: u64) -> bool {
        self.enrich.request == request && self.local_playlist_id() == Some(n)
    }

    pub(super) fn enrich_start(&mut self, mode: Mode) {
        let Some(n) = self.local_playlist_id() else {
            return;
        };
        self.enrich.request += 1;
        self.enrich.proposal = None;
        // Bu listede öneri istendi: liste yeniden okunurken (eşitleme, ekleme) istek düşmez.
        self.enrich.auto_for = Some(n);
        let request = self.enrich.request;
        let Some(ui) = self.ui() else { return };
        if self.meta.is_none() {
            set_status(
                &ui,
                4,
                mode,
                t("Öneriler için müzik servisine ulaşılamadı."),
            );
            return;
        }
        set_status(&ui, 1, mode, "");
        let engine = self.list_engine();
        self.store(move |st| {
            let existing = st.playlist_tracks(n).unwrap_or_default();
            // Boş listenin yönü yok: zevk (beğeniler + son çalınanlar) tohum olur.
            let base = if existing.is_empty() {
                let mut v: Vec<Track> = st
                    .liked()
                    .unwrap_or_default()
                    .into_iter()
                    .take(TASTE_SEEDS)
                    .collect();
                v.extend(
                    st.recent_plays(TASTE_SEEDS)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(t, _)| t),
                );
                v.reverse();
                v
            } else {
                existing.clone()
            };
            let seeds = seeds(&base, MAX_SEEDS);
            let blocked = super::automatic_ctl::exclusions(st, engine.as_ref());
            let hidden: HashSet<String> = st
                .hidden_artists()
                .unwrap_or_default()
                .into_iter()
                .map(|h| h.key)
                .collect();
            post_pages(move |p| p.enrich_fetch(n, request, mode, existing, seeds, blocked, hidden));
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn enrich_fetch(
        &mut self,
        n: i64,
        request: u64,
        mode: Mode,
        existing: Vec<Track>,
        seeds: Vec<Track>,
        blocked: HashSet<String>,
        hidden: HashSet<String>,
    ) {
        if !self.enrich_current(n, request) {
            return;
        }
        let Some(ui) = self.ui() else { return };
        if seeds.is_empty() {
            set_status(
                &ui,
                3,
                mode,
                t("Öneri için önce birkaç şarkı dinle ya da beğen."),
            );
            return;
        }
        let Some(meta) = self.meta.clone() else {
            return;
        };
        let yt = meta.yt.clone();
        meta.spawn(async move {
            let mut pools = Vec::new();
            for seed in seeds {
                let (yt, id) = (yt.clone(), seed.id.clone());
                match guarded(async move { yt.radio(&id).await }).await {
                    Ok(v) => pools.push(v),
                    Err(e) => warn(format!("öneri radyosu alınamadı: {e}")),
                }
            }
            post_pages(move |p| {
                p.enrich_loaded(n, request, mode, existing, pools, blocked, hidden)
            });
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn enrich_loaded(
        &mut self,
        n: i64,
        request: u64,
        mode: Mode,
        existing: Vec<Track>,
        pools: Vec<Vec<Track>>,
        blocked: HashSet<String>,
        hidden: HashSet<String>,
    ) {
        if !self.enrich_current(n, request) {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let failed = pools.is_empty();
        let mut blocked = blocked;
        blocked.extend(self.automatic.excluded.iter().cloned());
        let items = propose(&existing, pools, &blocked, &hidden, mode.count());
        if items.is_empty() {
            if failed {
                set_status(
                    &ui,
                    4,
                    mode,
                    t("Öneriler alınamadı. Bağlantını kontrol edip yeniden dene."),
                );
            } else {
                set_status(&ui, 3, mode, t("Şu an önerecek yeni şarkı bulunamadı."));
            }
            return;
        }
        self.enrich.proposal = Some(Proposal::new(n, request, mode, items));
        self.enrich_publish();
    }

    fn enrich_publish(&self) {
        let (Some(ui), Some(p)) = (self.ui(), self.enrich.proposal.as_ref()) else {
            return;
        };
        if p.items.is_empty() {
            set_status(&ui, 0, p.mode, "");
            return;
        }
        let e = ui.global::<EnrichState>();
        e.set_rows(vec_model(
            p.items
                .iter()
                .zip(&p.kept)
                .map(|(t, k)| EnrichRow {
                    title: t.title.as_str().into(),
                    artist: artists(t).into(),
                    kept: *k,
                })
                .collect(),
        ));
        e.set_kept_count(p.kept_count() as i32);
        set_status(&ui, 2, p.mode, "");
    }

    /// Satır içi öneri: tek şarkı hemen eklenir.
    pub(super) fn enrich_add(&mut self, i: usize) {
        let n = self.local_playlist_id();
        let request = self.enrich.request;
        let Some(p) = self.enrich.proposal.as_mut() else {
            return;
        };
        if !p.current(n, request) {
            return;
        }
        let id = p.playlist;
        let Some(track) = p.take(i) else { return };
        self.enrich_publish();
        self.enrich_append(id, vec![track]);
    }

    pub(super) fn enrich_toggle(&mut self, i: usize) {
        let n = self.local_playlist_id();
        let request = self.enrich.request;
        if let Some(p) = self.enrich.proposal.as_mut()
            && p.current(n, request)
        {
            p.toggle(i);
            self.enrich_publish();
        }
    }

    /// Zenginleştirme: tutulanlar birlikte eklenir, öneri kapanır.
    pub(super) fn enrich_apply(&mut self) {
        let n = self.local_playlist_id();
        let request = self.enrich.request;
        let Some(p) = self.enrich.proposal.take() else {
            return;
        };
        if !p.current(n, request) || p.mode != Mode::Enrich {
            return;
        }
        let tracks = p.kept_tracks();
        self.enrich_reset_view();
        if tracks.is_empty() {
            return;
        }
        self.enrich_append(p.playlist, tracks);
    }

    pub(super) fn enrich_dismiss(&mut self) {
        self.enrich.request += 1;
        self.enrich.proposal = None;
        self.enrich_reset_view();
    }

    pub(super) fn filter_enrichment(&mut self) {
        let Some(proposal) = self.enrich.proposal.as_mut() else {
            return;
        };
        let mut kept = proposal.kept.iter().copied();
        let mut flags = Vec::new();
        proposal.items.retain(|track| {
            let flag = kept.next().unwrap_or(false);
            if self
                .automatic
                .excluded
                .contains(&flowy_core::track_key(track))
            {
                return false;
            }
            flags.push(flag);
            true
        });
        proposal.kept = flags;
        if proposal.items.is_empty() {
            self.enrich_dismiss();
        } else {
            self.enrich_publish();
        }
    }

    /// Boş listeye başlama önerisi bırakılır (Ekle yaprağı açıldı ya da sayfadan çıkıldı): yoksa
    /// yeni eklenen şarkıların üstünde durup onları aşağı iter. İstenen zenginleştirme kalır.
    /// `left`: sayfadan çıkıldı; liste hâlâ boşsa dönüşte yeniden önerilir.
    pub(super) fn enrich_drop_suggestions(&mut self, left: bool) {
        let Some(ui) = self.ui() else { return };
        let e = ui.global::<EnrichState>();
        if e.get_status() != 0 && !e.get_enrich() {
            self.enrich_dismiss();
            if left {
                self.enrich.auto_for = None;
            }
        }
    }

    fn enrich_reset_view(&self) {
        if let Some(ui) = self.ui() {
            set_status(&ui, 0, Mode::Suggest, "");
        }
    }

    fn enrich_append(&self, id: i64, tracks: Vec<Track>) {
        let count = tracks.len();
        let first = tracks.first().map(|t| t.title.clone()).unwrap_or_default();
        self.store(move |st| match st.append_to_playlist(id, &tracks) {
            Ok(added) => post_pages(move |p| {
                p.refresh_playlist_after_edit(id);
                let text = if count == 1 {
                    tf("“{name}” listeye eklendi", &[("name", &first)])
                } else {
                    tn("{n} şarkı listeye eklendi", count)
                };
                crate::bridge::with_shell(|sh| {
                    sh.show_undo_toast(&text, move || {
                        post_pages(move |p| p.enrich_undo(id, added));
                    })
                });
            }),
            Err(e) => {
                warn(format!("listeye eklenemedi: {e:#}"));
                toast(t("Listeye eklenemedi"));
            }
        });
    }

    /// Eklenen satırları kimlik + şarkı anahtarıyla kaldırır: telefon arada satır taşıdıysa
    /// konumlar başka satırlara geçmiştir, kimlikler eklenenlerde kalır.
    fn enrich_undo(&self, id: i64, added: Vec<flowy_store::AddedEntry>) {
        self.store(move |st| match st.remove_added_entries(id, &added) {
            Ok(_) => post_pages(move |p| p.refresh_playlist_after_edit(id)),
            Err(e) => {
                warn(format!("ekleme geri alınamadı: {e:#}"));
                toast(t("Ekleme geri alınamadı"));
            }
        });
    }
}

/// Arayüz geri çağrıları.
pub(super) fn wire(ui: &crate::AppWindow) {
    use super::with_pages;
    let e = ui.global::<EnrichState>();
    // "Listeyi zenginleştir" çipi ve "Yeniden dene": boş listede satır içi öneri, doluda
    // zenginleştirme.
    e.on_start(|| {
        with_pages(|p| {
            let empty = p.local_view.as_ref().is_some_and(|v| v.entries.is_empty());
            p.enrich_start(if empty { Mode::Suggest } else { Mode::Enrich });
        })
    });
    e.on_add(|i| {
        if let Ok(i) = usize::try_from(i) {
            with_pages(|p| p.enrich_add(i));
        }
    });
    e.on_toggle(|i| {
        if let Ok(i) = usize::try_from(i) {
            with_pages(|p| p.enrich_toggle(i));
        }
    });
    e.on_apply(|| with_pages(|p| p.enrich_apply()));
    e.on_dismiss(|| with_pages(|p| p.enrich_dismiss()));
}
