//! İndirme arayüzünün saf mantığı (test edilir): arka uç durumundan düğme/satır durumuna
//! eşleme, çevrimdışı çalınabilirlik, arayüz güncellemelerinin birleştirilmesi (~4/sn) ve
//! "İndirilenler" listesi görünümleri. Slint'e dokunmaz; `controller.rs` sonuçları yazar.

use crate::i18n::{t, tf, tn};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use flowy_core::{
    CollectionKind, DownloadCollection, DownloadRow, DownloadState, DownloadUpdate, track_key,
};
use flowy_plugin_api::Track;

/// `TrackRow.dl` kodları (Slint ile aynı sıra).
pub const DL_NONE: i32 = 0;
/// Sırada ya da iniyor.
pub const DL_ACTIVE: i32 = 1;
pub const DL_DONE: i32 = 2;
pub const DL_PAUSED: i32 = 3;
pub const DL_FAILED: i32 = 4;

/// Satır simgesi için kod: kuyrukta ve inen şarkı aynı ilerleme simgesini gösterir.
pub fn row_code(state: Option<DownloadState>) -> i32 {
    match state {
        None => DL_NONE,
        Some(DownloadState::Queued | DownloadState::Downloading) => DL_ACTIVE,
        Some(DownloadState::Done) => DL_DONE,
        Some(DownloadState::Paused) => DL_PAUSED,
        Some(DownloadState::Failed) => DL_FAILED,
    }
}

/// Bir şarkının indirme durumu (arka uç olaylarından).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DlInfo {
    pub state: DownloadState,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
}

impl DlInfo {
    /// 0..=1; boyut bilinmiyorsa 0 (halka belirsiz dönüş gösterir).
    pub fn fraction(&self) -> f32 {
        if self.state == DownloadState::Done {
            return 1.0;
        }
        match self.bytes_total {
            Some(t) if t > 0 => (self.bytes_done as f64 / t as f64).clamp(0.0, 1.0) as f32,
            _ => 0.0,
        }
    }
}

impl From<&DownloadUpdate> for DlInfo {
    fn from(u: &DownloadUpdate) -> DlInfo {
        DlInfo {
            state: u.state,
            bytes_done: u.bytes_done,
            bytes_total: u.bytes_total,
        }
    }
}

/// Başlıktaki "İndir" düğmesinin durumu (Slint `dl-state` sırası).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonState {
    Idle,
    Active,
    Done,
    Paused,
    Failed,
}

impl ButtonState {
    pub fn index(self) -> i32 {
        match self {
            ButtonState::Idle => 0,
            ButtonState::Active => 1,
            ButtonState::Done => 2,
            ButtonState::Paused => 3,
            ButtonState::Failed => 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ButtonVm {
    pub state: ButtonState,
    pub label: String,
    /// 0..=1 (yalnız `Active`; tamamlanmış şarkılar + inenlerin kesri).
    pub progress: f32,
    pub done: usize,
    pub total: usize,
}

/// Bir koleksiyonun şarkı durumlarından düğme durumu.
///
/// Öncelik: hepsi tamam → İndirildi; sonra etkin (kuyruk/iniyor) → İndiriliyor N/M; sonra hata;
/// sonra duraklatılmış; yoksa İndir. Bir şarkı hata verirken diğerleri sürüyorsa düğme
/// ilerlemeyi gösterir, iş bitince hata görünür.
pub fn collection_button<'a>(infos: impl IntoIterator<Item = Option<&'a DlInfo>>) -> ButtonVm {
    let (mut total, mut done, mut active, mut paused, mut failed) = (0, 0, 0, 0, 0);
    let mut partial = 0.0f32;
    for i in infos {
        total += 1;
        match i.map(|i| i.state) {
            Some(DownloadState::Done) => done += 1,
            Some(DownloadState::Queued) => active += 1,
            Some(DownloadState::Downloading) => {
                active += 1;
                partial += i.map(DlInfo::fraction).unwrap_or(0.0);
            }
            Some(DownloadState::Paused) => paused += 1,
            Some(DownloadState::Failed) => failed += 1,
            None => {}
        }
    }
    let (state, label) = if total > 0 && done == total {
        (ButtonState::Done, t("İndirildi").to_string())
    } else if active > 0 {
        (
            ButtonState::Active,
            tf(
                "İndiriliyor {done}/{total}",
                &[("done", &done), ("total", &total)],
            ),
        )
    } else if failed > 0 {
        (ButtonState::Failed, t("Hata — tekrar dene").to_string())
    } else if paused > 0 {
        (ButtonState::Paused, t("Duraklatıldı").to_string())
    } else {
        (ButtonState::Idle, t("İndir").to_string())
    };
    let progress = if total == 0 {
        0.0
    } else if state == ButtonState::Done {
        1.0
    } else {
        ((done as f32 + partial) / total as f32).clamp(0.0, 1.0)
    };
    ButtonVm {
        state,
        label,
        progress,
        done,
        total,
    }
}

/// Düğmeye basınca ne olur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonClick {
    /// Koleksiyonu indir.
    Download,
    /// Küçük menü: Duraklat / İptal / İndirilenlerden kaldır.
    Menu,
    /// Duraklatılmışları sürdür.
    Resume,
    /// Hata verenleri yeniden dene.
    Retry,
}

pub fn click_action(state: ButtonState) -> ButtonClick {
    match state {
        ButtonState::Idle => ButtonClick::Download,
        ButtonState::Active | ButtonState::Done => ButtonClick::Menu,
        ButtonState::Paused => ButtonClick::Resume,
        ButtonState::Failed => ButtonClick::Retry,
    }
}

/// Çevrimdışıyken şarkı çalınabilir mi: yalnız indirilmiş olanlar. Çevrimiçiyken hepsi.
pub fn offline_playable(offline: bool, state: Option<DownloadState>) -> bool {
    !offline || state == Some(DownloadState::Done)
}

/// Çevrimdışıyken soluk gösterilecek satır (tooltip: "Çevrimdışı — indirilmedi").
pub fn row_dimmed(offline: bool, state: Option<DownloadState>) -> bool {
    !offline_playable(offline, state)
}

pub const OFFLINE_TIP: &str = "Çevrimdışı — indirilmedi";

/// Arayüze yazılan güncellemelerin en sık aralığı (~4/sn).
pub const FLUSH_INTERVAL: Duration = Duration::from_millis(250);

/// İndirme olaylarını birleştirir: olaylar her zaman izleyiciye hemen işlenir, arayüz
/// yazımı ise en çok `FLUSH_INTERVAL`'da bir, değişen anahtarlar için tek geçişte yapılır.
/// Toplu işlemler (bir listeyi indir, hepsini duraklat) şarkı başına bir olay yollar;
/// bu sayede model taramaları O(N²) olmaz. Durum değişiklikleri düşmez: yalnız gecikir.
#[derive(Debug, Default)]
pub struct UiBatch {
    dirty: Vec<String>,
    seen: HashSet<String>,
    last_flush: Option<Instant>,
    armed: bool,
}

impl UiBatch {
    /// `key` değişti. Zamanlayıcı kurulmalıysa kaç ms sonra çalacağını döner (kuruluysa `None`).
    pub fn mark(&mut self, key: &str, now: Instant) -> Option<Duration> {
        if self.seen.insert(key.to_string()) {
            self.dirty.push(key.to_string());
        }
        if self.armed {
            return None;
        }
        self.armed = true;
        Some(match self.last_flush {
            Some(t) => FLUSH_INTERVAL.saturating_sub(now.saturating_duration_since(t)),
            None => Duration::ZERO,
        })
    }

    /// Zamanlayıcı çaldı: değişen anahtarlar (ilk değişim sırasıyla) ve sıfırlanmış durum.
    pub fn flush(&mut self, now: Instant) -> Vec<String> {
        self.armed = false;
        self.last_flush = Some(now);
        self.seen.clear();
        std::mem::take(&mut self.dirty)
    }
}

/// `anahtar → durum`: açılışta `downloads_list()` ile doldurulur, sonra yalnız olaylarla güncellenir.
#[derive(Debug, Default)]
pub struct DlTracker {
    map: HashMap<String, DlInfo>,
}

impl DlTracker {
    /// Açılış yüklemesi: bu arada gelmiş (daha yeni) olayların üzerine yazmaz.
    pub fn seed(&mut self, rows: impl IntoIterator<Item = (String, DlInfo)>) {
        for (k, i) in rows {
            self.map.entry(k).or_insert(i);
        }
    }

    pub fn update(&mut self, u: &DownloadUpdate) {
        self.map.insert(u.key.clone(), DlInfo::from(u));
    }

    pub fn remove(&mut self, key: &str) -> bool {
        self.map.remove(key).is_some()
    }

    pub fn get(&self, key: &str) -> Option<&DlInfo> {
        self.map.get(key)
    }

    pub fn state(&self, key: &str) -> Option<DownloadState> {
        self.map.get(key).map(|i| i.state)
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Tamamlanmış indirmelerin sayısı ve toplam boyutu (diskte kapladığı yer).
    pub fn done_totals(&self) -> (usize, u64) {
        self.map
            .values()
            .filter(|i| i.state == DownloadState::Done)
            .fold((0, 0), |(n, b), i| (n + 1, b + i.bytes_done))
    }

    pub fn button<'a>(&self, keys: impl IntoIterator<Item = &'a str>) -> ButtonVm {
        collection_button(keys.into_iter().map(|k| self.map.get(k)))
    }

    /// "Tümünü duraklat/sürdür" düğmesi.
    pub fn bulk(&self) -> Bulk {
        let mut any_paused = false;
        for i in self.map.values() {
            match i.state {
                DownloadState::Queued | DownloadState::Downloading => return Bulk::Pause,
                DownloadState::Paused | DownloadState::Failed => any_paused = true,
                DownloadState::Done => {}
            }
        }
        if any_paused { Bulk::Resume } else { Bulk::None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bulk {
    None,
    Pause,
    Resume,
}

impl Bulk {
    pub fn label(self) -> &'static str {
        match self {
            Bulk::None => "",
            Bulk::Pause => t("Tümünü duraklat"),
            Bulk::Resume => t("Tümünü sürdür"),
        }
    }
}

/// "İndirilenler" listesi satırının görünümü: alt satır metni ve durum.
#[derive(Debug, Clone, PartialEq)]
pub struct LibRowVm {
    pub state: ButtonState,
    pub subtitle: String,
    pub progress: f32,
}

fn state_suffix(s: ButtonState) -> &'static str {
    match s {
        ButtonState::Active => t(" · iniyor"),
        ButtonState::Paused => t(" · duraklatıldı"),
        ButtonState::Failed => t(" · hata"),
        _ => "",
    }
}

/// Koleksiyon satırı: "5/12 şarkı · iniyor".
pub fn collection_row_vm(kind_label: &str, b: &ButtonVm) -> LibRowVm {
    LibRowVm {
        state: b.state,
        subtitle: tf(
            "{kind} · {done}/{total} şarkı{status}",
            &[
                ("kind", &kind_label),
                ("done", &b.done),
                ("total", &b.total),
                ("status", &state_suffix(b.state)),
            ],
        ),
        progress: b.progress,
    }
}

/// Tek şarkı satırı: "Sanatçı · duraklatıldı".
pub fn track_row_vm(artist: &str, info: Option<&DlInfo>) -> LibRowVm {
    let b = collection_button([info]);
    LibRowVm {
        state: b.state,
        subtitle: format!("{artist}{}", state_suffix(b.state)),
        progress: b.progress,
    }
}

/// "İndirilenler" listesindeki bir satırın kaynağı.
#[derive(Debug, Clone, PartialEq)]
pub enum LibKind {
    Collection(CollectionKind),
    Track,
}

/// "İndirilenler" listesi öğesi: koleksiyon ya da tek başına indirilmiş şarkı.
#[derive(Debug, Clone, PartialEq)]
pub struct LibEntry {
    pub kind: LibKind,
    /// Koleksiyon kimliği (şarkıda anahtar).
    pub id: String,
    pub title: String,
    /// Şarkı: sanatçılar. Koleksiyon: boş.
    pub artist: String,
    /// Üyelerin şarkı anahtarları.
    pub members: Vec<String>,
    /// Kapak için örnek şarkı (koleksiyonda ilk üye).
    pub cover: Option<Track>,
    /// Tek başına şarkı: çalmak için.
    pub track: Option<Track>,
}

impl LibEntry {
    /// Slint `DownloadItem.kind`.
    pub fn kind_name(&self) -> &'static str {
        match &self.kind {
            LibKind::Collection(CollectionKind::Album) => "album",
            LibKind::Collection(CollectionKind::Playlist) => "playlist",
            LibKind::Collection(CollectionKind::Automatic) => "automatic",
            LibKind::Collection(CollectionKind::Liked) => "liked",
            LibKind::Track => "track",
        }
    }

    pub fn kind_label(&self) -> &'static str {
        match &self.kind {
            LibKind::Collection(CollectionKind::Album) => t("Albüm"),
            LibKind::Collection(CollectionKind::Playlist) => t("Liste"),
            LibKind::Collection(CollectionKind::Automatic) => t("Otomatik liste"),
            LibKind::Collection(CollectionKind::Liked) => t("Beğenilenler"),
            LibKind::Track => t("Şarkı"),
        }
    }
}

/// Mağaza kayıtlarından liste: önce koleksiyonlar (yeni önce), sonra hiçbir koleksiyona ait
/// olmayan şarkılar. Koleksiyon üyeleri şarkı satırı olarak yinelenmez.
pub fn build_library(
    rows: &[DownloadRow],
    colls: &[DownloadCollection],
    members: &[(CollectionKind, String, String, String)],
) -> Vec<LibEntry> {
    let by_key: HashMap<String, &Track> = rows
        .iter()
        .map(|r| (track_key(&r.track), &r.track))
        .collect();
    let mut in_collection: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for c in colls {
        let keys: Vec<String> = members
            .iter()
            .filter(|(k, id, ..)| *k == c.kind && *id == c.id)
            .map(|(_, _, p, t)| format!("{p}:{t}"))
            .collect();
        in_collection.extend(keys.iter().cloned());
        let cover = keys
            .iter()
            .find_map(|k| by_key.get(k).map(|t| (*t).clone()));
        out.push(LibEntry {
            kind: LibKind::Collection(c.kind),
            id: c.id.clone(),
            title: c.title.clone(),
            artist: String::new(),
            members: keys,
            cover,
            track: None,
        });
    }
    for r in rows {
        let key = track_key(&r.track);
        if in_collection.contains(&key) {
            continue;
        }
        out.push(LibEntry {
            kind: LibKind::Track,
            id: key.clone(),
            title: r.track.title.clone(),
            artist: r.track.artist_line(),
            members: vec![key],
            cover: Some(r.track.clone()),
            track: Some(r.track.clone()),
        });
    }
    out
}

/// Satırın görünümü (izleyicideki canlı duruma göre).
pub fn entry_vm(e: &LibEntry, t: &DlTracker) -> LibRowVm {
    match &e.kind {
        LibKind::Collection(_) => {
            let b = t.button(e.members.iter().map(String::as_str));
            collection_row_vm(e.kind_label(), &b)
        }
        LibKind::Track => track_row_vm(&e.artist, e.members.first().and_then(|k| t.get(k))),
    }
}

/// "12 şarkı · 34,5 MB".
pub fn usage_text(tracks: usize, bytes: u64) -> String {
    format!(
        "{} · {}",
        tn("{n} şarkı", tracks),
        crate::pages::settings::format_bytes(bytes)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(state: DownloadState, done: u64, total: Option<u64>) -> DlInfo {
        DlInfo {
            state,
            bytes_done: done,
            bytes_total: total,
        }
    }

    fn done() -> DlInfo {
        info(DownloadState::Done, 10, Some(10))
    }

    #[test]
    fn row_codes_follow_the_backend_state() {
        assert_eq!(row_code(None), DL_NONE);
        assert_eq!(row_code(Some(DownloadState::Queued)), DL_ACTIVE);
        assert_eq!(row_code(Some(DownloadState::Downloading)), DL_ACTIVE);
        assert_eq!(row_code(Some(DownloadState::Done)), DL_DONE);
        assert_eq!(row_code(Some(DownloadState::Paused)), DL_PAUSED);
        assert_eq!(row_code(Some(DownloadState::Failed)), DL_FAILED);
    }

    #[test]
    fn button_states_and_labels() {
        let none = collection_button([None, None, None]);
        assert_eq!(
            (none.state, none.label.as_str()),
            (ButtonState::Idle, "İndir")
        );
        assert_eq!(collection_button([]).state, ButtonState::Idle);

        let all = done();
        let b = collection_button([Some(&all), Some(&all)]);
        assert_eq!(
            (b.state, b.label.as_str()),
            (ButtonState::Done, "İndirildi")
        );
        assert_eq!(b.progress, 1.0);

        let q = info(DownloadState::Queued, 0, None);
        let b = collection_button([Some(&all), Some(&q), None]);
        assert_eq!(
            (b.state, b.label.as_str()),
            (ButtonState::Active, "İndiriliyor 1/3")
        );

        let p = info(DownloadState::Paused, 3, Some(10));
        let b = collection_button([Some(&all), Some(&p)]);
        assert_eq!(
            (b.state, b.label.as_str()),
            (ButtonState::Paused, "Duraklatıldı")
        );

        let f = info(DownloadState::Failed, 0, None);
        let b = collection_button([Some(&all), Some(&f)]);
        assert_eq!(
            (b.state, b.label.as_str()),
            (ButtonState::Failed, "Hata — tekrar dene")
        );
    }

    #[test]
    fn button_priority_active_over_failed_over_paused() {
        let (q, f, p) = (
            info(DownloadState::Downloading, 5, Some(10)),
            info(DownloadState::Failed, 0, None),
            info(DownloadState::Paused, 0, None),
        );
        assert_eq!(
            collection_button([Some(&q), Some(&f), Some(&p)]).state,
            ButtonState::Active
        );
        assert_eq!(
            collection_button([Some(&f), Some(&p)]).state,
            ButtonState::Failed
        );
        assert_eq!(
            collection_button([Some(&p), None]).state,
            ButtonState::Paused
        );
        // Bazıları inmiş, kalanı hiç denenmemiş (iptal sonrası): yeniden indirilebilir.
        let d = done();
        assert_eq!(collection_button([Some(&d), None]).state, ButtonState::Idle);
    }

    #[test]
    fn button_progress_counts_finished_and_partial_tracks() {
        let d = done();
        let half = info(DownloadState::Downloading, 5, Some(10));
        let b = collection_button([Some(&d), Some(&half), None, None]);
        assert!((b.progress - 0.375).abs() < 1e-6, "{}", b.progress);
        assert_eq!((b.done, b.total), (1, 4));
        // Boyut bilinmiyorsa kesir 0 (belirsiz halka).
        let unknown = info(DownloadState::Downloading, 5, None);
        assert_eq!(collection_button([Some(&unknown)]).progress, 0.0);
    }

    #[test]
    fn click_actions_per_state() {
        assert_eq!(click_action(ButtonState::Idle), ButtonClick::Download);
        assert_eq!(click_action(ButtonState::Active), ButtonClick::Menu);
        assert_eq!(click_action(ButtonState::Done), ButtonClick::Menu);
        assert_eq!(click_action(ButtonState::Paused), ButtonClick::Resume);
        assert_eq!(click_action(ButtonState::Failed), ButtonClick::Retry);
    }

    #[test]
    fn offline_playable_only_for_finished_downloads() {
        assert!(offline_playable(false, None));
        assert!(offline_playable(false, Some(DownloadState::Failed)));
        assert!(offline_playable(true, Some(DownloadState::Done)));
        for s in [
            None,
            Some(DownloadState::Queued),
            Some(DownloadState::Downloading),
            Some(DownloadState::Paused),
            Some(DownloadState::Failed),
        ] {
            assert!(!offline_playable(true, s), "{s:?}");
            assert!(row_dimmed(true, s));
            assert!(!row_dimmed(false, s));
        }
        assert!(!row_dimmed(true, Some(DownloadState::Done)));
    }

    #[test]
    fn batch_coalesces_a_burst_into_one_timer_and_one_flush() {
        let t0 = Instant::now();
        let mut b = UiBatch::default();
        // İlk değişim: hemen.
        assert_eq!(b.mark("a", t0), Some(Duration::ZERO));
        // Aynı patlamadaki bin olay yeni zamanlayıcı kurmaz, yinelenenler tek sayılır.
        for i in 0..1000 {
            assert_eq!(b.mark(&format!("k{}", i % 500), t0), None);
        }
        let keys = b.flush(t0);
        assert_eq!(keys.len(), 501);
        assert_eq!(keys[0], "a");
        assert!(b.flush(t0).is_empty());
    }

    #[test]
    fn batch_limits_ui_writes_to_four_per_second() {
        let t0 = Instant::now();
        let mut b = UiBatch::default();
        assert_eq!(b.mark("a", t0), Some(Duration::ZERO));
        b.flush(t0);
        // 100 ms sonra gelen olay, aralığın kalanı kadar bekler.
        let t1 = t0 + Duration::from_millis(100);
        assert_eq!(b.mark("a", t1), Some(Duration::from_millis(150)));
        assert_eq!(b.flush(t0 + FLUSH_INTERVAL), vec!["a".to_string()]);
        // Aralıktan sonra gelen olay hemen yazılır.
        let t2 = t0 + Duration::from_millis(900);
        assert_eq!(b.mark("a", t2), Some(Duration::ZERO));
        // 1 sn'de 250 ms aralıkla en çok 4 yazım: 40 olaylık akış 4 flush üretir.
        let mut b = UiBatch::default();
        let mut now = t0;
        let mut flushes = 0;
        let mut due: Option<Instant> = None;
        for step in 0..100 {
            now = t0 + Duration::from_millis(step * 10);
            if let Some(d) = due
                && now >= d
            {
                b.flush(now);
                flushes += 1;
                due = None;
            }
            if let Some(delay) = b.mark("a", now) {
                due = Some(now + delay);
            }
        }
        let _ = now;
        assert!((3..=5).contains(&flushes), "{flushes}");
    }

    #[test]
    fn tracker_seed_does_not_overwrite_newer_events() {
        let mut t = DlTracker::default();
        let track = flowy_plugin_api::Track {
            provider: "ytmusic".into(),
            id: "a".into(),
            title: "A".into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        };
        t.update(&DownloadUpdate {
            key: "ytmusic:a".into(),
            track,
            state: DownloadState::Done,
            bytes_done: 10,
            bytes_total: Some(10),
            error: None,
        });
        t.seed([
            ("ytmusic:a".into(), info(DownloadState::Queued, 0, None)),
            ("ytmusic:b".into(), info(DownloadState::Paused, 1, Some(2))),
        ]);
        assert_eq!(t.state("ytmusic:a"), Some(DownloadState::Done));
        assert_eq!(t.state("ytmusic:b"), Some(DownloadState::Paused));
        assert!(t.remove("ytmusic:a"));
        assert!(!t.remove("ytmusic:a"));
        let b = t.button(["ytmusic:b", "ytmusic:zzz"]);
        assert_eq!(b.state, ButtonState::Paused);
    }

    #[test]
    fn bulk_button_follows_what_is_pending() {
        let mut t = DlTracker::default();
        assert_eq!(t.bulk(), Bulk::None);
        t.seed([("a".into(), done())]);
        assert_eq!(t.bulk(), Bulk::None);
        t.seed([("b".into(), info(DownloadState::Failed, 0, None))]);
        assert_eq!(t.bulk(), Bulk::Resume);
        assert_eq!(t.bulk().label(), "Tümünü sürdür");
        t.seed([("c".into(), info(DownloadState::Queued, 0, None))]);
        assert_eq!(t.bulk(), Bulk::Pause);
        assert_eq!(t.bulk().label(), "Tümünü duraklat");
    }

    #[test]
    fn library_rows_describe_progress() {
        let d = done();
        let p = info(DownloadState::Paused, 0, None);
        let b = collection_button([Some(&d), Some(&p)]);
        let vm = collection_row_vm("Albüm", &b);
        assert_eq!(vm.subtitle, "Albüm · 1/2 şarkı · duraklatıldı");
        assert_eq!(vm.state, ButtonState::Paused);
        let vm = track_row_vm("Sanatçı", Some(&d));
        assert_eq!(
            (vm.state, vm.subtitle.as_str()),
            (ButtonState::Done, "Sanatçı")
        );
    }

    #[test]
    fn sizes_are_formatted_in_turkish() {
        use crate::pages::settings::format_bytes;
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1536), "1,5 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5,0 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3,0 GB");
        // GB'den büyük değerler GB kalır.
        assert_eq!(format_bytes(2048 * 1024 * 1024 * 1024), "2048,0 GB");
        assert_eq!(usage_text(12, 36_175_872), "12 şarkı · 34,5 MB");
        assert_eq!(usage_text(0, 0), "0 şarkı · 0 B");
    }

    fn track(id: &str) -> flowy_plugin_api::Track {
        flowy_plugin_api::Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: format!("Şarkı {id}"),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn row(id: &str, state: DownloadState, bytes: u64) -> DownloadRow {
        DownloadRow {
            track: track(id),
            state,
            bytes_done: bytes,
            bytes_total: Some(bytes),
            error: None,
            stem: None,
            added_at: 0,
            automatic: false,
            followed: false,
        }
    }

    #[test]
    fn library_lists_collections_first_and_hides_their_tracks_as_songs() {
        let rows = [
            row("a", DownloadState::Done, 10),
            row("b", DownloadState::Downloading, 4),
            row("solo", DownloadState::Done, 7),
        ];
        let colls = [DownloadCollection {
            kind: CollectionKind::Album,
            id: "alb".into(),
            title: "Albüm".into(),
            track_count: 2,
            done_count: 1,
        }];
        let members = [
            (
                CollectionKind::Album,
                "alb".to_string(),
                "ytmusic".to_string(),
                "a".to_string(),
            ),
            (
                CollectionKind::Album,
                "alb".to_string(),
                "ytmusic".to_string(),
                "b".to_string(),
            ),
        ];
        let lib = build_library(&rows, &colls, &members);
        assert_eq!(lib.len(), 2);
        assert_eq!(lib[0].kind_name(), "album");
        assert_eq!(lib[0].members, ["ytmusic:a", "ytmusic:b"]);
        assert_eq!(lib[1].kind_name(), "track");
        assert_eq!(lib[1].id, "ytmusic:solo");

        let mut t = DlTracker::default();
        t.seed(rows.iter().map(|r| {
            (
                track_key(&r.track),
                DlInfo {
                    state: r.state,
                    bytes_done: r.bytes_done,
                    bytes_total: r.bytes_total,
                },
            )
        }));
        let vm = entry_vm(&lib[0], &t);
        assert_eq!(vm.state, ButtonState::Active);
        assert_eq!(vm.subtitle, "Albüm · 1/2 şarkı · iniyor");
        assert_eq!(entry_vm(&lib[1], &t).state, ButtonState::Done);
        assert_eq!(t.done_totals(), (2, 17));
    }
}
