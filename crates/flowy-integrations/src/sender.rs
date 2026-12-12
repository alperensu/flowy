//! Sağlayıcı başına gönderici iş parçacığı. HTTP istemcisinin ve kuyruk gönderiminin
//! sahibi budur: kuyruğu SQLite'tan (kendi bağlantısıyla) okur, kendi hızıyla (istekler
//! arası en az `pace`, hız sınırı başlıkları, geri çekilme) gönderir. Motor iş parçacığı
//! yalnızca satır ekler ve buraya kısa denetim mesajları yollar; HTTP beklemez. Bu yüzden
//! 100 ms'lik konum olayları gönderimi aç bırakamaz ya da kesemez.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, TryRecvError};
use flowy_store::Store;

use crate::PROVIDER_LB;
use crate::http::HttpClient;
use crate::lastfm::{self, Credentials, LastFm};
use crate::listenbrainz::{self, ListenBrainz};
use crate::model::{Outcome, Scrobble, ScrobbleTrack, backoff_secs};

/// Gerçek kullanımda istekler arası en az bekleme (ListenBrainz: saniyede bir çağrı).
pub(crate) const PACE: Duration = Duration::from_secs(1);
/// Kuyruk boşken (ya da bir şey beklenirken) yeniden bakma aralığı; `Wake` bunu kısaltır.
const IDLE_POLL: Duration = Duration::from_secs(30);
/// Ağ hatasından sonra "çalıyor" bildirimleri bu kadar atlanır.
const NET_PAUSE_SECS: i64 = 30;
/// Bu süreden eski "çalıyor" bildirimi gönderilmez.
const NOW_PLAYING_MAX_AGE: i64 = 60;
/// Üst üste bu kadar tekli ret ve arada hiç başarı yoksa sorun sistematiktir.
pub(crate) const SYSTEMATIC_REJECTS: u32 = 5;
pub(crate) const SYSTEMATIC_DEFER_SECS: i64 = 3600;
/// Bir turda işlenecek en çok denetim mesajı (sonra sıra gelmişse istek yine gider).
const MAX_MSGS_PER_TURN: usize = 64;

/// Gönderim kimlik bilgisi (yalnızca bellekte; günlüğe yazılmaz, `Debug` yok).
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Cred {
    Lb {
        token: String,
    },
    Lf {
        api_key: String,
        secret: String,
        session: String,
    },
}

/// Gönderim hedefi: hesap (kararlı kullanıcı adı) ve kimlik bilgisi tek anlık görüntüdür;
/// aynı adımda aynı hesabın satırları aynı kimlikle gönderilir.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub account: String,
    pub cred: Cred,
}

pub(crate) enum Ctl {
    /// `None`: sağlayıcı kapalı ya da kimlik bilgisi yok.
    Target(Option<Target>),
    /// "Çalıyor" bildirimi (en sonuncusu geçerli); `at` olayın unix zamanı.
    NowPlaying(ScrobbleTrack, i64),
    /// Kuyruğa yeni satır girdi ya da ayar değişti: hemen bak.
    Wake,
    Shutdown,
}

pub(crate) struct Sender {
    provider: &'static str,
    store: Store,
    http: Arc<dyn HttpClient>,
    lb: ListenBrainz,
    auth_failed: Arc<AtomicBool>,
    rx: Receiver<Ctl>,
    target: Option<Target>,
    pace: Duration,
    batch: usize,
    next_req_at: Instant,
    idle_until: Option<Instant>,
    /// Bu unix zamanına kadar kuyruk gönderilmez (satırlara da yazılır).
    pub(crate) defer_until: i64,
    /// İkiye bölme durumu: sonraki istekte gönderilecek en çok satır. Ret alan grup
    /// yarıya indirilir, tek satıra inince o satır atılır. Durum bu iş parçacığındadır ve
    /// hiçbir olay onu kesmez; her ret grubu küçültür, her başarı satır siler: ilerleme
    /// kesindir (tek kötü kayıtta ~2·log2 n istek).
    limit: usize,
    /// Bölmede kötü kaydı içerdiği bilinen, sıranın başındaki satır sayısı (0 = bölme yok).
    suspect: usize,
    /// Arada başarı olmadan üst üste tekli ret sayısı (gruplar arası korunur).
    rejects: u32,
    now_playing: Option<(ScrobbleTrack, i64)>,
    net_pause_until: i64,
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Sender {
    pub(crate) fn new(
        provider: &'static str,
        store: Store,
        http: Arc<dyn HttpClient>,
        auth_failed: Arc<AtomicBool>,
        rx: Receiver<Ctl>,
        pace: Duration,
    ) -> Self {
        let batch = if provider == PROVIDER_LB {
            listenbrainz::BATCH
        } else {
            lastfm::BATCH
        };
        Self {
            provider,
            store,
            lb: ListenBrainz::new(http.clone()).with_min_gap(pace),
            http,
            auth_failed,
            rx,
            target: None,
            pace,
            batch,
            next_req_at: Instant::now(),
            idle_until: None,
            defer_until: 0,
            limit: batch,
            suspect: 0,
            rejects: 0,
            now_playing: None,
            net_pause_until: 0,
        }
    }

    /// İş parçacığı döngüsü. Asla `sleep` etmez: beklemeler `recv_timeout` ile yapılır,
    /// böylece `Shutdown` ve `Wake` hemen işlenir. İstek zamanı mutlak bir son tarihtir;
    /// mesaj seli onu ileri itemez.
    pub(crate) fn run(mut self) {
        loop {
            for _ in 0..MAX_MSGS_PER_TURN {
                match self.rx.try_recv() {
                    Ok(m) => {
                        if !self.handle(m) {
                            return;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            let wait = self.next_wait(unix_now());
            if wait.is_zero() {
                self.step(unix_now());
                continue;
            }
            match self.rx.recv_timeout(wait) {
                Ok(m) => {
                    if !self.handle(m) {
                        return;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Denetim mesajını uygular; `false`: kapan.
    pub(crate) fn handle(&mut self, m: Ctl) -> bool {
        match m {
            Ctl::Target(t) => {
                if t != self.target {
                    let account_changed =
                        t.as_ref().map(|x| &x.account) != self.target.as_ref().map(|x| &x.account);
                    if account_changed {
                        // Başka hesabın bölme/erteleme durumu yeni hesaba taşınmaz. Gerçek bir
                        // hesap değişiminde (A -> B) B'nin satırlarındaki kalıcı erteleme de
                        // kaldırılır; açılıştaki ilk hedefte (yok -> B) korunur, yeniden
                        // başlatma sistematik ertelemeyi atlatmasın. Uçuştaki A isteğinin
                        // sonucu yalnızca A'nın satırlarına yazılır (adımdaki anlık görüntü).
                        if self.target.is_some()
                            && let Some(new) = &t
                        {
                            let _ = self
                                .store
                                .scrobble_clear_deferral(self.provider, &new.account);
                        }
                        self.reset_bisect();
                        self.rejects = 0;
                        self.defer_until = 0;
                    }
                    if t.is_none() {
                        self.now_playing = None;
                    }
                    self.target = t;
                }
                self.idle_until = None;
            }
            Ctl::NowPlaying(t, at) => self.now_playing = Some((t, at)),
            Ctl::Wake => self.idle_until = None,
            Ctl::Shutdown => return false,
        }
        true
    }

    fn active(&self) -> bool {
        self.target.is_some() && !self.auth_failed.load(Ordering::SeqCst)
    }

    /// Sonraki adıma kadar beklenecek süre (0 = şimdi).
    pub(crate) fn next_wait(&self, now: i64) -> Duration {
        if !self.active() {
            return IDLE_POLL;
        }
        let t = Instant::now();
        let mut at = self.next_req_at;
        if self.provider == PROVIDER_LB {
            at = at.max(t + self.lb.ready_in());
        }
        if self.now_playing.is_none() {
            if now < self.defer_until {
                let left = Duration::from_secs((self.defer_until - now) as u64);
                at = at.max(t + left.min(IDLE_POLL));
            }
            if let Some(i) = self.idle_until {
                at = at.max(i);
            }
        }
        at.saturating_duration_since(t)
    }

    fn reset_bisect(&mut self) {
        self.limit = self.batch;
        self.suspect = 0;
    }

    /// Testler: bekleyen denetim mesajlarını uygular.
    #[cfg(test)]
    pub(crate) fn drain(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            self.handle(m);
        }
    }

    fn sent(&mut self) {
        self.next_req_at = Instant::now() + self.pace;
    }

    fn idle(&mut self) {
        self.idle_until = Some(Instant::now() + IDLE_POLL);
    }

    fn send_now(&self, cred: &Cred, t: &ScrobbleTrack) -> Outcome {
        match cred {
            Cred::Lb { token } => self.lb.playing_now(token, t),
            Cred::Lf {
                api_key,
                secret,
                session,
            } => LastFm::new(self.http.clone()).playing_now(
                &Credentials { api_key, secret },
                session,
                t,
            ),
        }
    }

    fn submit(&self, cred: &Cred, items: &[Scrobble]) -> Outcome {
        match cred {
            Cred::Lb { token } => self.lb.submit(token, items),
            Cred::Lf {
                api_key,
                secret,
                session,
            } => LastFm::new(self.http.clone()).scrobble(
                &Credentials { api_key, secret },
                session,
                items,
            ),
        }
    }

    /// En çok BİR istek yapar. `true`: istek yapıldı ya da satır silindi (hemen yeniden
    /// denenebilir); `false`: yapacak iş yok (bekleme `next_wait` ile belirlenir).
    pub(crate) fn step(&mut self, now: i64) -> bool {
        if !self.active() {
            return false;
        }
        let Some(target) = self.target.clone() else {
            return false;
        };
        if let Some((t, at)) = self.now_playing.take()
            && now >= self.net_pause_until
            && now - at <= NOW_PLAYING_MAX_AGE
        {
            let o = self.send_now(&target.cred, &t);
            self.sent();
            match o {
                Outcome::AuthFailed => self.auth_failed.store(true, Ordering::SeqCst),
                Outcome::Retry { .. } => self.net_pause_until = now + NET_PAUSE_SECS,
                _ => {}
            }
            return true;
        }
        if now < self.defer_until {
            return false;
        }
        let rows = match self
            .store
            .scrobble_due(self.provider, &target.account, now, self.limit)
        {
            Ok(r) => r,
            Err(_) => {
                self.idle();
                return false;
            }
        };
        if rows.is_empty() {
            self.reset_bisect();
            self.idle();
            return false;
        }
        let mut ids = vec![];
        let mut items = vec![];
        let mut bad = vec![];
        for r in &rows {
            match serde_json::from_str::<Scrobble>(&r.payload) {
                Ok(s) => {
                    ids.push(r.id);
                    items.push(s);
                }
                Err(_) => bad.push(r.id),
            }
        }
        if !bad.is_empty() {
            // Okunamayan satırlar atılır; silinemezse aynı satırlarla döngüye girilmez.
            if self.store.scrobble_delete(&bad).is_err() {
                self.idle();
                return false;
            }
            return true;
        }
        let attempts = rows.iter().map(|r| r.attempts).max().unwrap_or(0);
        let o = self.submit(&target.cred, &items);
        self.sent();
        match o {
            Outcome::Ok => {
                self.rejects = 0;
                if self.store.scrobble_delete(&ids).is_err() {
                    self.idle();
                    return true;
                }
                if self.suspect > 0 {
                    // Kötü kayıt şüpheli aralığın kalanında: kalanı yarıla. Kalan yoksa
                    // sunucu tutarsızdır (az önce reddedilenler geçti): baştan başla.
                    self.suspect = self.suspect.saturating_sub(ids.len());
                    if self.suspect == 0 {
                        self.reset_bisect();
                    } else {
                        self.limit = (self.suspect / 2).max(1);
                    }
                }
            }
            Outcome::Retry { after_secs } => {
                let wait = backoff_secs(attempts).max(after_secs.unwrap_or(0).min(6 * 3600));
                let until = now + wait as i64;
                let _ = self.store.scrobble_mark_failed(&ids, until);
                let _ = self
                    .store
                    .scrobble_defer_provider(self.provider, &target.account, until);
                self.defer_until = until;
            }
            Outcome::AuthFailed => self.auth_failed.store(true, Ordering::SeqCst),
            Outcome::Rejected if items.len() == 1 => {
                eprintln!(
                    "flowy-integrations: {} bir dinlemeyi reddetti; atlandı",
                    self.provider
                );
                if self.store.scrobble_delete(&ids).is_err() {
                    self.idle();
                    return true;
                }
                self.reset_bisect();
                self.rejects += 1;
                if self.rejects >= SYSTEMATIC_REJECTS {
                    // Her şey reddediliyorsa kuyruk eritilmez: sağlayıcı ertelenir. Erteleme
                    // satırlara da yazılır, yeniden başlatma onu atlatmaz.
                    let until = now + SYSTEMATIC_DEFER_SECS;
                    let _ =
                        self.store
                            .scrobble_defer_provider(self.provider, &target.account, until);
                    self.defer_until = until;
                    self.rejects = 0;
                }
            }
            Outcome::Rejected => {
                self.suspect = items.len();
                self.limit = (items.len() / 2).max(1);
            }
        }
        true
    }
}
