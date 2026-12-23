//! Telefondaki kalp istekleri (yalnız Android): uygulamadaki kalp, bildirim, kilit ekranı, araba
//! ve widget aynı yoldan geçer. İstek süreç ömürlü depo işçisine gider; etkinlik (arayüz)
//! kapalıyken, yalnız ön plan hizmeti çalarken de yazılır ve bildirimin kalbi yenilenir.
//!
//! Kalp dokunulduğu anda istenen durumu gösterir ([`crate::pages::library::LikeTaps`]).
//! Yazılamayan istek kendiliğinden geri döner: her istek bir [`Pending`] taşır ve o, iş hiç
//! çalışmadan ya da yarıda (panik) düşerse kalbi geri alıp kullanıcıya söyler.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crossbeam_channel::Sender;
use flowy_core::{AppCommand, ControllerHandle, track_key};
use flowy_plugin_api::Track;
use flowy_store::Store;

use crate::StoreJob;
use crate::pages::controller::post_pages;
use crate::pages::library::{hearts_set, like_taps, mirror_like_keys};

static WORKER: Mutex<Option<Sender<StoreJob>>> = Mutex::new(None);

/// Depo işçisi (yeni etkinlik kendininkini verir; etkinlik kapanınca sonuncusu yaşamayı sürdürür).
pub fn set_worker(tx: Sender<StoreJob>) {
    *WORKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
}

/// İşi işçiye verir; işçi yoksa iş çalışmadan düşer.
fn submit(job: StoreJob) {
    let tx = WORKER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(tx) = tx {
        let _ = tx.send(job);
    }
}

/// Sonucu beklenen istek.
struct Pending {
    key: String,
    id: u64,
    failed: fn(&str),
}

impl Pending {
    fn new(key: &str, want: bool, failed: fn(&str)) -> Pending {
        Pending {
            key: key.to_string(),
            id: like_taps().tap(key, want),
            failed,
        }
    }

    /// Yazım bitti (ya da deponun kararıyla yazılmadı): gerçek durum yeniden okununca geçerli olur.
    fn finish(mut self) -> String {
        like_taps().written(&self.key, self.id);
        std::mem::take(&mut self.key)
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.key.is_empty() {
            like_taps().forget(&[self.id]);
            (self.failed)(&self.key);
        }
    }
}

fn write_failed(key: &str) {
    crate::android_media::refresh_heart();
    let key = key.to_string();
    post_pages(move |p| p.like_failed(&key));
}

/// Şarkıyı `want` durumuna getirir. Hangi iş parçacığından çağrılırsa çağrılsın depoya burada
/// dokunulmaz; istekler geliş sırasıyla işlenir.
pub fn request(core: Option<ControllerHandle>, track: &Track, want: bool) {
    let (track, key) = (track.clone(), track_key(track));
    let pending = Pending::new(&key, want, write_failed);
    crate::android_media::refresh_heart();
    submit(Box::new(move |st: &Store| {
        let r = crate::account_edit::like_on_phone(st, &track, want);
        if let Some(h) = core {
            if r.local_changed {
                h.send(AppCommand::RefreshLiked);
            }
            // "Beğenilenleri otomatik indir" ve indirilmiş Beğenilenler listesi: hesaba yazılan
            // beğeni de sayılır.
            h.send(AppCommand::ReconcileAutoDownloads);
        }
        let key = pending.finish();
        if !crate::android_media::ui_alive() {
            reread(st);
        }
        post_pages(move |p| p.like_written(&key, r.message));
    }));
}

/// Kalp kümelerini depodan yeniden kurar ve bildirimin kalbini yeniler (arayüz yokken; arayüz
/// varken bunu `load_liked` yapar).
fn reread(st: &Store) {
    let settled = like_taps().settled();
    let own: HashSet<String> = st
        .liked()
        .unwrap_or_default()
        .iter()
        .map(track_key)
        .collect();
    hearts_set(&own, Arc::new(mirror_like_keys(st)));
    like_taps().forget(&settled);
    crate::android_media::refresh_heart();
}

/// Bilgisayarın beğenileri ya da listeleri değişti: arayüz varsa o yenilenir (ve otomatik
/// indirmelere bakılır), yoksa yalnız bildirimin kalbi ve otomatik indirmeler.
pub fn lan_changed() {
    post_pages(|p| p.lan_changed());
    if cfg!(target_os = "android") && !crate::android_media::ui_alive() {
        crate::android_media::send(AppCommand::ReconcileAutoDownloads);
    }
    refresh_without_ui();
}

/// Arayüz yoksa kalpleri depodan yeniden okutur (bekleyen bir okuma varsa ikincisi eklenmez).
pub fn refresh_without_ui() {
    static QUEUED: AtomicBool = AtomicBool::new(false);
    if !cfg!(target_os = "android")
        || crate::android_media::ui_alive()
        || QUEUED.swap(true, Ordering::SeqCst)
    {
        return;
    }
    /// İş düşse de bir sonraki istek engellenmez.
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            QUEUED.store(false, Ordering::SeqCst);
        }
    }
    let release = Release;
    submit(Box::new(move |st: &Store| {
        drop(release);
        reread(st);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::library::hearted;

    static FAILED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn note(key: &str) {
        FAILED.lock().unwrap().push(key.to_string());
    }

    /// O-4: işçi hiç yoksa, iş paniklerse ya da kuyruk kapanmışsa kalp kendiliğinden geri döner ve
    /// hata bildirilir; yazılan istekte bildirilmez.
    #[test]
    fn a_heart_that_was_not_written_reverts_by_itself() {
        // Kuyruk kapalı: iş çalışmadan düşer.
        let (tx, rx) = crossbeam_channel::unbounded::<StoreJob>();
        drop(rx);
        let p = Pending::new("t:kapali", true, note);
        assert!(hearted("t:kapali"));
        let _ = tx.send(Box::new(move |_: &Store| drop(p.finish())));
        assert!(!hearted("t:kapali"));
        // İş yarıda paniklendi.
        let st = Store::open_in_memory().unwrap();
        let p = Pending::new("t:panik", true, note);
        let job: StoreJob = Box::new(move |_| {
            let _p = p;
            panic!("deneme");
        });
        let run = std::panic::AssertUnwindSafe(|| job(&st));
        assert!(std::panic::catch_unwind(run).is_err());
        assert!(!hearted("t:panik"));
        // Yazıldı: kümeler okunana dek istenen durum görünür.
        let p = Pending::new("t:yazildi", true, note);
        p.finish();
        assert!(hearted("t:yazildi"));
        let read = like_taps().settled();
        like_taps().forget(&read);
        assert_eq!(*FAILED.lock().unwrap(), ["t:kapali", "t:panik"]);
        // Yeni bir dokunuş varken eskisinin düşmesi yenisini silmez.
        let old = Pending::new("t:iki", true, |_| {});
        let new = Pending::new("t:iki", true, |_| {});
        drop(old);
        assert!(hearted("t:iki"));
        drop(new);
        assert!(!hearted("t:iki"));
    }

    /// O-1: arayüz yokken istek yazılır ve kalp kümeleri depodan yeniden kurulur.
    #[test]
    fn a_heart_is_written_and_read_back_without_any_ui() {
        let st = Store::open_in_memory().unwrap();
        let (tx, rx) = crossbeam_channel::unbounded::<StoreJob>();
        set_worker(tx);
        let track = Track {
            provider: "ytmusic".into(),
            id: "arayuzsuz01".into(),
            title: "t".into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        };
        for want in [true, false] {
            request(None, &track, want);
            assert_eq!(hearted(&track_key(&track)), want, "kalp hemen değişir");
            rx.recv().unwrap()(&st);
            assert_eq!(st.is_liked("ytmusic", "arayuzsuz01").unwrap(), want);
            assert_eq!(like_taps().wanted(&track_key(&track)), None);
            assert_eq!(hearted(&track_key(&track)), want);
        }
    }
}
