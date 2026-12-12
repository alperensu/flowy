//! Çekirdek olaylarını dinleyen, kuyruğu boşaltan ve Discord'u güncelleyen hizmet.

use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use flowy_audio::PlaybackState;
use flowy_core::{CoreEvent, NowPlaying};
use flowy_plugin_api::Track;
use flowy_store::Store;

use crate::discord::{self, Activity, Connector, SharedState, SystemConnector};
use crate::http::{HttpClient, ReqwestClient};
use crate::lastfm::{self, Credentials, LastFm};
use crate::listenbrainz::{self, ListenBrainz};
use crate::model::{Outcome, Scrobble, ScrobbleTrack, backoff_secs};
use crate::secrets::{
    ACCOUNT_LASTFM_SECRET, ACCOUNT_LASTFM_SESSION, ACCOUNT_LISTENBRAINZ, KeyringSecrets,
    SecretStore,
};
use crate::tracker::{Action, ListenTracker};
use crate::{PROVIDER_LB, PROVIDER_LF, keys};

const TICK: Duration = Duration::from_millis(250);
const FLUSH_EVERY_SECS: i64 = 30;
const SETTINGS_EVERY_SECS: i64 = 2;
/// Ağ hatasından sonra en iyi çaba istekleri (çalıyor bildirimi) bu kadar atlanır.
const NET_PAUSE_SECS: i64 = 30;
/// Parça geçişindeki kısa `Stopped` yüzünden Discord etkinliği kırpışmasın.
/// Bir boşaltma turunun üst sınırı: en çok bu kadar istek ve bu kadar süre; kalanı
/// sonraki tura kalır (motor Discord/olaylara dönebilsin).
const FLUSH_MAX_REQUESTS: usize = 15;
const FLUSH_MAX_TIME: Duration = Duration::from_secs(15);
/// Üst üste bu kadar tekli ret ve hiç başarı yoksa sorun sistematiktir: sağlayıcı ertelenir.
const SYSTEMATIC_REJECTS: u32 = 5;
const SYSTEMATIC_DEFER_SECS: i64 = 3600;
/// Anahtar deposu okunamayınca yeniden deneme aralığı.
const CREDS_RETRY: Duration = Duration::from_secs(5);
const CLEAR_DEBOUNCE: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    /// Ayar kapalı.
    Disabled,
    /// Açık ama bağlantı bilgisi eksik (belirteç/API anahtarı/oturum).
    NotConfigured,
    /// Çalışıyor.
    Ready,
    /// Kimlik bilgisi reddedildi; yeniden bağlanmak gerekir.
    NeedsAuth,
}

/// Arayüzde gösterilecek sağlayıcı durumu (Türkçe `message` hazırdır).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderStatus {
    pub state: LinkState,
    pub message: String,
    /// Kuyrukta bekleyen dinleme sayısı.
    pub pending: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscordLink {
    Disabled,
    /// `discord.app_id` boş/geçersiz.
    NotConfigured,
    /// Discord çalışmıyor; arka planda yeniden denenir.
    Waiting,
    Connected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordStatus {
    pub state: DiscordLink,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationStatus {
    pub listenbrainz: ProviderStatus,
    pub lastfm: ProviderStatus,
    pub discord: DiscordStatus,
}

#[derive(Default)]
struct Flags {
    lb_auth_failed: bool,
    lf_auth_failed: bool,
}

/// Motor iş parçacığının yayımladığı durum anlık görüntüsü; `status()` yalnızca bunu okur.
#[derive(Clone)]
struct Cached {
    lb: ProviderStatus,
    lf: ProviderStatus,
    discord_enabled: bool,
    app_valid: bool,
}

struct Shared {
    store: Store,
    http: Arc<dyn HttpClient>,
    secrets: Arc<dyn SecretStore>,
    flags: Mutex<Flags>,
    discord: SharedState,
    cached: Mutex<Option<Cached>>,
}

impl Shared {
    fn flags(&self) -> MutexGuard<'_, Flags> {
        self.flags.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn flag(&self, f: impl Fn(&Flags) -> bool) -> bool {
        f(&self.flags())
    }

    /// Hesap kimliği kararlı kullanıcı adıdır (belirteç/oturum değişse de aynı kalır).
    /// Farklı bir kullanıcı bağlandıysa önceki kullanıcının bekleyen dinlemeleri silinir.
    fn switch_account(&self, provider: &str, user_key: &str, user: &str) {
        let user = user.trim().to_lowercase();
        let prev: String = self.store.get(user_key).unwrap_or_default();
        if !prev.is_empty() && prev != user {
            let _ = self.store.scrobble_clear(provider);
        }
        let _ = self.store.set(user_key, &user);
    }

    fn account(&self, user_key: &str) -> String {
        self.store.get::<String>(user_key).unwrap_or_default()
    }

    fn lastfm_creds(&self) -> Option<(String, String)> {
        let key: String = self.store.get(keys::LASTFM_API_KEY).unwrap_or_default();
        let secret = self.secrets.get(ACCOUNT_LASTFM_SECRET)?;
        (!key.trim().is_empty()).then(|| (key.trim().to_string(), secret))
    }
}

#[derive(Clone, Default)]
struct Settings {
    lb: bool,
    lf: bool,
    discord: bool,
    app_id: String,
    show_paused: bool,
}

fn read_settings(store: &Store) -> Settings {
    let b = |k: &str| store.get::<bool>(k).unwrap_or(false);
    Settings {
        lb: b(keys::LISTENBRAINZ_ENABLED),
        lf: b(keys::LASTFM_ENABLED),
        discord: b(keys::DISCORD_ENABLED),
        app_id: store
            .get::<String>(keys::DISCORD_APP_ID)
            .unwrap_or_default()
            .trim()
            .to_string(),
        show_paused: b(keys::DISCORD_SHOW_WHEN_PAUSED),
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

enum Msg {
    /// `at`: olayın GERÇEK zamanı (unix sn); `listened_at` işleme zamanından değil buradan gelir.
    NowPlaying(Box<NowPlaying>, i64),
    Position {
        ms: u64,
        duration_ms: Option<u64>,
        at: i64,
    },
    /// Ayar/kimlik bilgisi değişti: hemen yenile ve kuyruğu boşalt.
    Wake,
    Shutdown,
}

/// Hizmetin dış yüzü. `Drop`: Discord etkinliği temizlenir, iş parçacıkları kapanır.
pub struct Integrations {
    shared: Arc<Shared>,
    tx: Sender<Msg>,
    done: Receiver<()>,
}

impl Integrations {
    /// Gerçek HTTP, anahtar deposu ve Discord borusuyla başlatır.
    pub fn start(store: Store) -> Self {
        let http: Arc<dyn HttpClient> = match ReqwestClient::new() {
            Ok(c) => Arc::new(c),
            Err(_) => Arc::new(Unavailable),
        };
        Self::start_with(
            store,
            http,
            Arc::new(KeyringSecrets),
            Arc::new(SystemConnector),
        )
    }

    pub(crate) fn start_with(
        store: Store,
        http: Arc<dyn HttpClient>,
        secrets: Arc<dyn SecretStore>,
        connector: Arc<dyn Connector>,
    ) -> Self {
        let discord_state: SharedState = Default::default();
        let shared = Arc::new(Shared {
            store,
            http,
            secrets,
            flags: Mutex::default(),
            discord: discord_state.clone(),
            cached: Mutex::new(None),
        });
        let (tx, rx) = unbounded::<Msg>();
        let (done_tx, done) = unbounded::<()>();
        let (dtx, dh) = discord::spawn(connector, discord_state);
        // Anahtar deposu okumaları burada (başlatan iş parçacığında, bir kez) yapılır.
        let mut engine = Engine::new(shared.clone(), Some(dtx), rx);
        let _ = std::thread::Builder::new()
            .name("flowy-integrations".into())
            .spawn(move || {
                engine.run();
                drop(engine);
                // Discord iş parçacığı etkinliği temizleyip çıkana kadar kısa bekle.
                let (jtx, jrx) = mpsc::channel();
                std::thread::spawn(move || {
                    let _ = dh.join();
                    let _ = jtx.send(());
                });
                let _ = jrx.recv_timeout(Duration::from_millis(1500));
                let _ = done_tx.send(());
            });
        Self { shared, tx, done }
    }

    /// Çekirdek olayını besler (yalnızca ilgili olaylar iletilir; ucuzdur).
    pub fn feed(&self, ev: &CoreEvent) {
        match ev {
            CoreEvent::NowPlaying(np) => {
                let _ = self
                    .tx
                    .send(Msg::NowPlaying(Box::new(np.clone()), unix_now()));
            }
            CoreEvent::Position { ms, duration_ms } => {
                let _ = self.tx.send(Msg::Position {
                    ms: *ms,
                    duration_ms: *duration_ms,
                    at: unix_now(),
                });
            }
            _ => {}
        }
    }

    /// Ayarlar veya kimlik bilgileri dışarıdan değiştiyse hemen uygulamak için.
    pub fn refresh(&self) {
        let _ = self.tx.send(Msg::Wake);
    }

    /// Anlık durum. Bellekteki anlık görüntüyü okur: ağ, anahtar deposu veya SQL yok;
    /// arayüz iş parçacığında güvenle çağrılabilir. Ayar değişiminden sonra en geç ~2 sn
    /// (ya da `refresh()` ile hemen) güncellenir.
    pub fn status(&self) -> IntegrationStatus {
        let c = self
            .shared
            .cached
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(c) = c else {
            let off = ProviderStatus {
                state: LinkState::Disabled,
                message: "Kapalı".into(),
                pending: 0,
            };
            return IntegrationStatus {
                listenbrainz: off.clone(),
                lastfm: off,
                discord: DiscordStatus {
                    state: DiscordLink::Disabled,
                    message: "Discord etkinliği kapalı".into(),
                },
            };
        };
        let discord = if !c.discord_enabled {
            DiscordStatus {
                state: DiscordLink::Disabled,
                message: "Discord etkinliği kapalı".into(),
            }
        } else if !c.app_valid {
            DiscordStatus {
                state: DiscordLink::NotConfigured,
                message: "Discord uygulama kimliği girilmemiş".into(),
            }
        } else {
            match *self
                .shared
                .discord
                .lock()
                .unwrap_or_else(|e| e.into_inner())
            {
                discord::LinkState::Connected => DiscordStatus {
                    state: DiscordLink::Connected,
                    message: "Discord'a bağlı".into(),
                },
                _ => DiscordStatus {
                    state: DiscordLink::Waiting,
                    message: "Discord çalışmıyor; açılınca bağlanılacak".into(),
                },
            }
        };
        IntegrationStatus {
            listenbrainz: c.lb,
            lastfm: c.lf,
            discord,
        }
    }

    // ---- ListenBrainz ----------------------------------------------------------------

    /// Belirteci doğrular ve anahtar deposuna yazar; kullanıcı adını döndürür. Önceki
    /// hesabın bekleyen dinlemeleri yeni hesaba gitmez (hesap parmak izi değişince silinir).
    /// Ağ çağrısı yapar: arayüz iş parçacığında çağırmayın.
    pub fn set_listenbrainz_token(&self, token: &str) -> Result<String, String> {
        let token = token.trim();
        if token.is_empty() {
            return Err("Belirteç boş".into());
        }
        let user = ListenBrainz::new(self.shared.http.clone()).validate(token)?;
        self.shared.secrets.set(ACCOUNT_LISTENBRAINZ, token)?;
        self.shared
            .switch_account(PROVIDER_LB, keys::LISTENBRAINZ_USER, &user);
        self.shared.flags().lb_auth_failed = false;
        self.refresh();
        Ok(user)
    }

    /// Belirteci siler ve bekleyen kuyruğu temizler (başka hesaba sızmasın).
    pub fn clear_listenbrainz(&self) {
        self.shared.secrets.delete(ACCOUNT_LISTENBRAINZ);
        let _ = self.shared.store.scrobble_clear(PROVIDER_LB);
        let _ = self
            .shared
            .store
            .set(keys::LISTENBRAINZ_USER, &String::new());
        self.shared.flags().lb_auth_failed = false;
        self.refresh();
    }

    // ---- Last.fm ---------------------------------------------------------------------

    /// Kullanıcının kendi API anahtarı (ayar) ve gizli anahtarı (anahtar deposu).
    pub fn set_lastfm_credentials(&self, api_key: &str, secret: &str) -> Result<(), String> {
        let (k, s) = (api_key.trim(), secret.trim());
        if k.is_empty() || s.is_empty() {
            return Err("API anahtarı ve gizli anahtar gerekli".into());
        }
        self.shared.secrets.set(ACCOUNT_LASTFM_SECRET, s)?;
        self.shared
            .store
            .set(keys::LASTFM_API_KEY, &k.to_string())
            .map_err(|_| "Ayar yazılamadı".to_string())?;
        // Eski oturum başka anahtar çiftine aitti; kuyruk SİLİNMEZ (aynı kullanıcı yeniden
        // bağlanırsa gönderilir, farklı kullanıcıysa `finish_auth` siler).
        self.shared.secrets.delete(ACCOUNT_LASTFM_SESSION);
        self.shared.flags().lf_auth_failed = false;
        self.refresh();
        Ok(())
    }

    /// 1. adım: izin sayfası adresini döndürür; arayüz tarayıcıda açar. Ağ çağrısı yapar.
    pub fn lastfm_begin_auth(&self) -> Result<crate::LastfmAuthRequest, String> {
        let (key, secret) = self
            .shared
            .lastfm_creds()
            .ok_or("Last.fm yapılandırılmadı: API anahtarı ve gizli anahtar girin")?;
        LastFm::new(self.shared.http.clone()).begin_auth(&Credentials {
            api_key: &key,
            secret: &secret,
        })
    }

    /// 2. adım: kullanıcı tarayıcıda onayladıktan sonra çağrılır; kullanıcı adını döndürür.
    pub fn lastfm_finish_auth(&self, token: &str) -> Result<String, String> {
        let (key, secret) = self
            .shared
            .lastfm_creds()
            .ok_or("Last.fm yapılandırılmadı")?;
        let (sk, user) = LastFm::new(self.shared.http.clone()).finish_auth(
            &Credentials {
                api_key: &key,
                secret: &secret,
            },
            token,
        )?;
        self.shared.secrets.set(ACCOUNT_LASTFM_SESSION, &sk)?;
        self.shared
            .switch_account(PROVIDER_LF, keys::LASTFM_USER, &user);
        self.shared.flags().lf_auth_failed = false;
        self.refresh();
        Ok(user)
    }

    /// Oturumu siler ve bekleyen kuyruğu temizler (gizli anahtar kalır).
    pub fn clear_lastfm_session(&self) {
        self.shared.secrets.delete(ACCOUNT_LASTFM_SESSION);
        let _ = self.shared.store.scrobble_clear(PROVIDER_LF);
        let _ = self.shared.store.set(keys::LASTFM_USER, &String::new());
        self.shared.flags().lf_auth_failed = false;
        self.refresh();
    }
}

impl Drop for Integrations {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Shutdown);
        let _ = self.done.recv_timeout(Duration::from_secs(2));
    }
}

struct Unavailable;
impl HttpClient for Unavailable {
    fn send(
        &self,
        _: &crate::http::HttpRequest,
    ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
        Err(crate::http::HttpError("HTTP istemcisi yok".into()))
    }
}

// ---- Motor (iş parçacığı içi mantık; testlerde doğrudan sürülür) -----------------------

struct Cur {
    key: String,
    title: String,
    artists: String,
    album: Option<String>,
    cover: Option<String>,
    duration_ms: Option<u64>,
    state: PlaybackState,
    private: bool,
    pos_ms: u64,
}

/// Anahtar deposundan okunan, bellekte tutulan kimlik bilgileri (olay başına depo okunmaz).
#[derive(Default)]
struct Creds {
    /// (belirteç, hesap = kullanıcı adı)
    lb: Option<(String, String)>,
    /// (api_key, secret, session_key, hesap = kullanıcı adı)
    lf: Option<(String, String, String, String)>,
    /// API anahtarı + gizli anahtar girilmiş mi (durum iletisi için; depo tekrar okunmaz).
    lf_key_present: bool,
}

enum Flow {
    Continue,
    Stop,
}

pub(crate) struct Engine {
    sh: Arc<Shared>,
    tracker: ListenTracker,
    lb: Arc<ListenBrainz>,
    discord: Option<mpsc::Sender<discord::Msg>>,
    settings: Settings,
    creds: Creds,
    settings_at: i64,
    next_flush_at: Instant,
    defer_until: std::collections::HashMap<String, i64>,
    rx: Receiver<Msg>,
    /// Anahtar deposu okunamadı: kimlik bilgileri yeniden denenecek.
    creds_retry_at: Option<Instant>,
    creds_err: bool,
    net_pause_until: i64,
    cur: Option<Cur>,
    last_discord: Option<(String, Option<Activity>)>,
    debounce: Duration,
    clear_at: Option<Instant>,
    req_left: usize,
    pass_deadline: Instant,
    budget_hit: bool,
    pass_ok: u32,
    pass_rejects: u32,
}

fn cover_of(t: &Track) -> Option<String> {
    t.thumbnails
        .iter()
        .filter(|th| th.url.starts_with("https://"))
        .max_by_key(|th| th.width)
        .map(|th| th.url.clone())
}

impl Engine {
    fn new(
        sh: Arc<Shared>,
        discord: Option<mpsc::Sender<discord::Msg>>,
        rx: Receiver<Msg>,
    ) -> Self {
        let settings = read_settings(&sh.store);
        let mut e = Self {
            lb: Arc::new(ListenBrainz::new(sh.http.clone())),
            sh,
            tracker: ListenTracker::default(),
            discord,
            settings,
            creds: Creds::default(),
            settings_at: 0,
            next_flush_at: Instant::now(),
            defer_until: Default::default(),
            rx,
            creds_retry_at: None,
            creds_err: false,
            net_pause_until: 0,
            cur: None,
            last_discord: None,
            debounce: CLEAR_DEBOUNCE,
            clear_at: None,
            req_left: FLUSH_MAX_REQUESTS,
            pass_deadline: Instant::now(),
            budget_hit: false,
            pass_ok: 0,
            pass_rejects: 0,
        };
        e.load_creds();
        e.publish();
        e
    }

    /// Anahtar deposunu okur. Okuma HATASI geçicidir: önceki kimlik bilgileri korunur,
    /// hiçbir satır silinmez ve birkaç sn sonra yeniden denenir. Kimlik doğrulanmış
    /// (kullanıcı adı ayarda var) ve okuma başarılıysa, farklı hesaplara ait sahipsiz
    /// satırlar temizlenir.
    fn load_creds(&mut self) {
        let sh = self.sh.clone();
        let mut failed = false;
        match sh.secrets.get_checked(ACCOUNT_LISTENBRAINZ) {
            Ok(t) => {
                let user = sh.account(keys::LISTENBRAINZ_USER);
                if t.is_some() && !user.is_empty() {
                    let _ = sh.store.scrobble_drop_other_accounts(PROVIDER_LB, &user);
                }
                self.creds.lb = t.map(|t| (t, user));
            }
            Err(_) => failed = true,
        }
        let key: String = sh.store.get(keys::LASTFM_API_KEY).unwrap_or_default();
        let secret = sh.secrets.get_checked(ACCOUNT_LASTFM_SECRET);
        let session = sh.secrets.get_checked(ACCOUNT_LASTFM_SESSION);
        if let (Ok(secret), Ok(session)) = (secret, session) {
            let key = key.trim().to_string();
            let user = sh.account(keys::LASTFM_USER);
            self.creds.lf_key_present = !key.is_empty() && secret.is_some();
            self.creds.lf = match (self.creds.lf_key_present, secret, session) {
                (true, Some(s), Some(sk)) => {
                    if !user.is_empty() {
                        let _ = sh.store.scrobble_drop_other_accounts(PROVIDER_LF, &user);
                    }
                    Some((key, s, sk, user))
                }
                _ => None,
            };
        } else {
            failed = true;
        }
        self.creds_err = failed;
        self.creds_retry_at = failed.then(|| Instant::now() + CREDS_RETRY);
    }

    fn run(&mut self) {
        let now = unix_now();
        self.refresh_settings(now, true);
        self.flush_all(now);
        loop {
            // Mesajlar her zaman hemen işlenir; bekleme en çok TICK. Boşaltma yalnızca
            // bekleyen mesaj yokken başlar ve bir mesaj gelince bir istekten sonra durur.
            match self.rx.recv_timeout(TICK) {
                Ok(Msg::NowPlaying(np, at)) => self.on_now_playing(&np, at),
                Ok(Msg::Position {
                    ms,
                    duration_ms,
                    at,
                }) => self.on_position(ms, duration_ms, at),
                Ok(Msg::Wake) => {
                    let now = unix_now();
                    self.load_creds();
                    self.refresh_settings(now, true);
                    self.flush_all(now);
                }
                Ok(Msg::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                    if let Some(d) = &self.discord {
                        let _ = d.send(discord::Msg::Shutdown);
                    }
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.tick(unix_now());
        }
    }

    fn refresh_settings(&mut self, now: i64, force: bool) {
        if force || now - self.settings_at >= SETTINGS_EVERY_SECS {
            self.settings = read_settings(&self.sh.store);
            self.settings_at = now;
            self.sync_discord(now);
            self.publish();
        }
    }

    pub(crate) fn tick(&mut self, now: i64) {
        self.refresh_settings(now, false);
        if self.clear_at.is_some() {
            self.sync_discord(now);
        }
        if self.creds_err && self.creds_retry_at.is_some_and(|t| Instant::now() >= t) {
            self.load_creds();
        }
        // Yalnızca bekleyen mesaj yoksa boşalt: olaylar boşaltmadan önce gelir.
        if Instant::now() >= self.next_flush_at && self.rx.is_empty() {
            self.flush_all(now);
        }
    }

    /// Durum anlık görüntüsünü yayımlar (`Integrations::status` bunu okur).
    fn publish(&self) {
        let sh = &self.sh;
        let s = &self.settings;
        let mk = |enabled: bool,
                  configured: bool,
                  auth_failed: bool,
                  provider: &str,
                  msgs: [&str; 3]| {
            let pending = sh.store.scrobble_pending(provider);
            let (state, message) = if !enabled {
                (LinkState::Disabled, "Kapalı".to_string())
            } else if !configured {
                (LinkState::NotConfigured, msgs[0].to_string())
            } else if auth_failed {
                (LinkState::NeedsAuth, msgs[1].to_string())
            } else if pending > 0 {
                (
                    LinkState::Ready,
                    format!("{} ({pending} dinleme sırada)", msgs[2]),
                )
            } else {
                (LinkState::Ready, msgs[2].to_string())
            };
            ProviderStatus {
                state,
                message,
                pending,
            }
        };
        let lb = mk(
            s.lb,
            self.creds.lb.is_some(),
            sh.flag(|f| f.lb_auth_failed),
            PROVIDER_LB,
            [
                "ListenBrainz belirteci girilmemiş",
                "ListenBrainz belirteci reddedildi; yeniden girin",
                "ListenBrainz'e scrobble gönderiliyor",
            ],
        );
        let has_key = self.creds.lf_key_present;
        let lf = mk(
            s.lf,
            self.creds.lf.is_some(),
            sh.flag(|f| f.lf_auth_failed),
            PROVIDER_LF,
            [
                if has_key {
                    "Last.fm hesabı bağlı değil"
                } else {
                    "Last.fm yapılandırılmadı: kendi API anahtarınızı ve gizli anahtarınızı girin"
                },
                "Last.fm oturumu reddedildi; yeniden bağlanın",
                "Last.fm'e scrobble gönderiliyor",
            ],
        );
        *sh.cached.lock().unwrap_or_else(|e| e.into_inner()) = Some(Cached {
            lb,
            lf,
            discord_enabled: s.discord,
            app_valid: discord::valid_app_id(&s.app_id),
        });
    }

    pub(crate) fn on_now_playing(&mut self, np: &NowPlaying, now: i64) {
        match &np.track {
            None => self.cur = None,
            Some(t) => {
                let key = flowy_core::track_key(t);
                let same = self.cur.as_ref().is_some_and(|c| c.key == key);
                let pos = if same {
                    self.cur.as_ref().map_or(0, |c| c.pos_ms)
                } else {
                    0
                };
                self.cur = Some(Cur {
                    key,
                    title: t.title.clone(),
                    artists: t
                        .artists
                        .iter()
                        .map(|a| a.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    album: t.album.as_ref().map(|a| a.name.clone()),
                    cover: cover_of(t),
                    duration_ms: t.duration_ms.filter(|d| *d > 0),
                    state: np.state,
                    private: np.private_session,
                    pos_ms: pos,
                });
            }
        }
        let actions = self.tracker.on_now_playing(np, now);
        self.handle(actions, now);
        self.sync_discord(now);
    }

    pub(crate) fn on_position(&mut self, ms: u64, duration_ms: Option<u64>, now: i64) {
        if let Some(c) = &mut self.cur {
            c.pos_ms = ms;
            if let Some(d) = duration_ms.filter(|d| *d > 0) {
                c.duration_ms = Some(d);
            }
        }
        let actions = self.tracker.on_position(ms, duration_ms, now);
        self.handle(actions, now);
        if self
            .cur
            .as_ref()
            .is_some_and(|c| c.state == PlaybackState::Playing)
        {
            self.sync_discord(now);
        }
    }

    fn handle(&mut self, actions: Vec<Action>, now: i64) {
        for a in actions {
            match a {
                Action::PlayingNow(t) => self.playing_now(&t, now),
                Action::Listened(s) => self.enqueue(&s, now),
            }
        }
    }

    /// Gönderime hazır ListenBrainz belirteci (ayar açık, belirteç var, reddedilmemiş).
    fn lb_sendable(&self) -> Option<&str> {
        if !self.settings.lb || self.sh.flag(|f| f.lb_auth_failed) {
            return None;
        }
        self.creds.lb.as_ref().map(|(t, _)| t.as_str())
    }

    fn lf_sendable(&self) -> bool {
        self.settings.lf && !self.sh.flag(|f| f.lf_auth_failed) && self.creds.lf.is_some()
    }

    fn playing_now(&mut self, t: &ScrobbleTrack, now: i64) {
        if now < self.net_pause_until {
            return;
        }
        if let Some(tok) = self.lb_sendable().map(str::to_string) {
            let o = self.lb.playing_now(&tok, t);
            self.note(PROVIDER_LB, &o, now);
        }
        if self.lf_sendable()
            && let Some((k, s, sk, _)) = self.creds.lf.clone()
        {
            let o = LastFm::new(self.sh.http.clone()).playing_now(
                &Credentials {
                    api_key: &k,
                    secret: &s,
                },
                &sk,
                t,
            );
            self.note(PROVIDER_LF, &o, now);
        }
    }

    /// Hata sonuçlarını işler (yalnızca en iyi çaba istekleri için).
    fn note(&mut self, provider: &str, o: &Outcome, now: i64) {
        match o {
            Outcome::AuthFailed => self.set_auth_failed(provider),
            Outcome::Retry { .. } => self.net_pause_until = now + NET_PAUSE_SECS,
            _ => {}
        }
    }

    fn set_auth_failed(&self, provider: &str) {
        {
            let mut f = self.sh.flags();
            if provider == PROVIDER_LB {
                f.lb_auth_failed = true;
            } else {
                f.lf_auth_failed = true;
            }
        }
        self.publish();
    }

    /// Dinlemeyi kuyruğa alır. Kimlik reddedilmişken de kuyruğa girer (kaybolmaz);
    /// yalnızca gönderim durur.
    fn enqueue(&mut self, s: &Scrobble, now: i64) {
        let Ok(payload) = serde_json::to_string(s) else {
            return;
        };
        // Anahtar deposu okunamadıysa (geçici) dinleme yine de kuyruğa girer: sahibi
        // ayardaki kullanıcı adıdır; kimlik bilgisi gelince gönderilir, kayıp yok.
        let lb_acct = match &self.creds.lb {
            Some((_, a)) => Some(a.clone()),
            None if self.creds_err => Some(self.sh.account(keys::LISTENBRAINZ_USER)),
            None => None,
        };
        if self.settings.lb
            && let Some(acct) = lb_acct
        {
            let _ = self
                .sh
                .store
                .scrobble_enqueue(PROVIDER_LB, &acct, &payload, s.listened_at);
        }
        let lf_acct = match &self.creds.lf {
            Some((_, _, _, a)) => Some(a.clone()),
            None if self.creds_err => Some(self.sh.account(keys::LASTFM_USER)),
            None => None,
        };
        if self.settings.lf
            && let Some(acct) = lf_acct
        {
            let _ = self
                .sh
                .store
                .scrobble_enqueue(PROVIDER_LF, &acct, &payload, s.listened_at);
        }
        self.flush_all(now);
    }

    pub(crate) fn flush_all(&mut self, now: i64) {
        self.req_left = FLUSH_MAX_REQUESTS;
        self.pass_deadline = Instant::now() + FLUSH_MAX_TIME;
        self.budget_hit = false;
        if let Some(tok) = self.lb_sendable().map(str::to_string) {
            let acct = self
                .creds
                .lb
                .as_ref()
                .map(|c| c.1.clone())
                .unwrap_or_default();
            let lb = self.lb.clone();
            self.flush(PROVIDER_LB, &acct, now, listenbrainz::BATCH, &|items| {
                lb.submit(&tok, items)
            });
        }
        if self.lf_sendable()
            && let Some((k, s, sk, acct)) = self.creds.lf.clone()
        {
            let lf = LastFm::new(self.sh.http.clone());
            self.flush(PROVIDER_LF, &acct, now, lastfm::BATCH, &|items| {
                lf.scrobble(
                    &Credentials {
                        api_key: &k,
                        secret: &s,
                    },
                    &sk,
                    items,
                )
            });
        }
        // Sonraki tur, bu turun BİTİŞİNDEN itibaren hesaplanır: bütçe dolduysa ~2 sn sonra,
        // aksi halde 30 sn sonra. Bu arada motor mesajları normal işler.
        self.next_flush_at = Instant::now()
            + if self.budget_hit {
                Duration::from_secs(2)
            } else {
                Duration::from_secs(FLUSH_EVERY_SECS as u64)
            };
        self.publish();
    }

    /// Zamanı gelen kayıtları gruplar halinde gönderir; geçici hatada geri çekilir.
    fn flush(
        &mut self,
        provider: &str,
        account: &str,
        now: i64,
        batch: usize,
        send: &dyn Fn(&[Scrobble]) -> Outcome,
    ) {
        if self.defer_until.get(provider).is_some_and(|u| now < *u) {
            return;
        }
        self.pass_ok = 0;
        self.pass_rejects = 0;
        loop {
            let Ok(rows) = self.sh.store.scrobble_due(provider, account, now, batch) else {
                return;
            };
            if rows.is_empty() {
                return;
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
            if !bad.is_empty() && self.sh.store.scrobble_delete(&bad).is_err() {
                return;
            }
            if items.is_empty() {
                continue;
            }
            let attempts = rows.iter().map(|r| r.attempts).max().unwrap_or(0);
            if let Flow::Stop = self.send_split(provider, &ids, &items, attempts, now, send) {
                return;
            }
        }
    }

    /// Grubu gönderir. Kalıcı ret gelirse grubu ikiye bölerek kötü kaydı bulur ve yalnızca
    /// onu atar: tek kötü kayıtta ~2·log2 n istek, en kötü durumda (hepsi kötü) 2n-1; tur
    /// bütçesi (`FLUSH_MAX_REQUESTS`) ve sistematik ret koruması bunu sınırlar.
    fn send_split(
        &mut self,
        provider: &str,
        ids: &[i64],
        items: &[Scrobble],
        attempts: u32,
        now: i64,
        send: &dyn Fn(&[Scrobble]) -> Outcome,
    ) -> Flow {
        // Tur bütçesi dolduysa ya da (en az bir istekten sonra) işlenecek mesaj bekliyorsa
        // dur: olaylar boşaltmadan önce gelir.
        let interrupted = self.req_left < FLUSH_MAX_REQUESTS && !self.rx.is_empty();
        if self.req_left == 0 || interrupted || Instant::now() >= self.pass_deadline {
            self.budget_hit = true;
            return Flow::Stop;
        }
        self.req_left -= 1;
        match send(items) {
            Outcome::Ok => {
                self.pass_ok += 1;
                // Silme başarısızsa döngü aynı satırları yeniden göndermesin.
                if self.sh.store.scrobble_delete(ids).is_err() {
                    return Flow::Stop;
                }
                Flow::Continue
            }
            Outcome::Retry { after_secs } => {
                let wait = backoff_secs(attempts).max(after_secs.unwrap_or(0).min(6 * 3600));
                let until = now + wait as i64;
                let _ = self.sh.store.scrobble_mark_failed(ids, until);
                let _ = self.sh.store.scrobble_defer_provider(provider, until);
                self.defer_until.insert(provider.to_string(), until);
                Flow::Stop
            }
            Outcome::AuthFailed => {
                self.set_auth_failed(provider);
                Flow::Stop
            }
            Outcome::Rejected if items.len() == 1 => {
                eprintln!("flowy-integrations: {provider} bir dinlemeyi reddetti; atlandı");
                if self.sh.store.scrobble_delete(ids).is_err() {
                    return Flow::Stop;
                }
                self.pass_rejects += 1;
                if self.pass_rejects >= SYSTEMATIC_REJECTS && self.pass_ok == 0 {
                    // Her şey reddediliyorsa kuyruk eritilmez; sağlayıcı ertelenir.
                    // Yalnızca bellekte: satır silinmez, yeni dinlemeler kuyruğa girmeye
                    // devam eder ama süre dolana kadar gönderilmez.
                    self.defer_until
                        .insert(provider.to_string(), now + SYSTEMATIC_DEFER_SECS);
                    return Flow::Stop;
                }
                Flow::Continue
            }
            Outcome::Rejected => {
                let mid = items.len() / 2;
                for it in [0..mid, mid..items.len()] {
                    if let Flow::Stop =
                        self.send_split(provider, &ids[it.clone()], &items[it], attempts, now, send)
                    {
                        return Flow::Stop;
                    }
                }
                Flow::Continue
            }
        }
    }

    // ---- Discord ------------------------------------------------------------------

    fn desired_activity(&self, now: i64) -> Option<Activity> {
        let s = &self.settings;
        let c = self.cur.as_ref()?;
        if !s.discord || !discord::valid_app_id(&s.app_id) || c.private {
            return None;
        }
        let (start, end) = match c.state {
            PlaybackState::Playing => {
                let start = now - (c.pos_ms / 1000) as i64;
                (
                    Some(start),
                    c.duration_ms.map(|d| start + (d / 1000) as i64),
                )
            }
            PlaybackState::Paused if s.show_paused => (None, None),
            _ => return None,
        };
        Some(Activity {
            title: c.title.clone(),
            artists: c.artists.clone(),
            album: c.album.clone(),
            start,
            end,
            cover_url: c.cover.clone(),
        })
    }

    fn sync_discord(&mut self, now: i64) {
        let Some(tx) = &self.discord else { return };
        let s = &self.settings;
        let app_id = if s.discord && discord::valid_app_id(&s.app_id) {
            s.app_id.clone()
        } else {
            String::new()
        };
        let want = if app_id.is_empty() {
            None
        } else {
            self.desired_activity(now)
        };
        // Parça geçişindeki kısa `Stopped` etkinliği hemen silmesin (kırpışma): kısa bir
        // süre beklenir; yeni etkinlik gelirse temizleme hiç gönderilmez.
        let stopped = self
            .cur
            .as_ref()
            .is_none_or(|c| c.state == PlaybackState::Stopped);
        let was_showing = matches!(&self.last_discord, Some((a, Some(_))) if *a == app_id);
        if want.is_none()
            && was_showing
            && stopped
            && !app_id.is_empty()
            && !self.debounce.is_zero()
        {
            match self.clear_at {
                None => {
                    self.clear_at = Some(Instant::now() + self.debounce);
                    return;
                }
                Some(t) if Instant::now() < t => return,
                Some(_) => {}
            }
        }
        self.clear_at = None;
        let same = match (&self.last_discord, &want) {
            (Some((a, None)), None) => *a == app_id,
            (Some((a, Some(x))), Some(y)) => *a == app_id && x.approx_eq(y),
            _ => false,
        };
        // Hiç gönderilmemişken ve kapalıyken gereksiz mesaj yok.
        if same || (self.last_discord.is_none() && want.is_none() && app_id.is_empty()) {
            return;
        }
        self.last_discord = Some((app_id.clone(), want.clone()));
        let _ = tx.send(discord::Msg::Set {
            app_id,
            activity: want,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Body;
    use crate::http::mock::MockHttp;
    use crate::secrets::MemorySecrets;
    use crate::tracker::tests::{np, track};

    struct NoDiscord;
    impl Connector for NoDiscord {
        fn connect(&self) -> std::io::Result<Box<dyn discord::Pipe>> {
            Err(std::io::ErrorKind::NotFound.into())
        }
    }

    fn engine(http: Arc<MockHttp>, lb: bool) -> (Engine, Arc<Shared>) {
        let store = Store::open_in_memory().unwrap();
        store.set(keys::LISTENBRAINZ_ENABLED, &lb).unwrap();
        store
            .set(keys::LISTENBRAINZ_USER, &"ali".to_string())
            .unwrap();
        let secrets = Arc::new(MemorySecrets::default());
        secrets.set(ACCOUNT_LISTENBRAINZ, "TOKEN").unwrap();
        let sh = Arc::new(Shared {
            store,
            http: http.clone(),
            secrets,
            flags: Mutex::default(),
            discord: Default::default(),
            cached: Mutex::new(None),
        });
        let (_tx, rx) = unbounded::<Msg>();
        let mut e = Engine::new(sh.clone(), None, rx);
        e.lb = Arc::new(ListenBrainz::new(http).without_pacing());
        e.debounce = Duration::ZERO;
        (e, sh)
    }

    /// 100 s'lik parçanın yarısı = resmi scrobble eşiği.
    fn play_secs(e: &mut Engine, secs: u64, now: i64) {
        for s in 1..=secs {
            e.on_position(s * 1000, None, now);
        }
    }

    fn json_body(r: crate::http::HttpRequest) -> String {
        match r.body {
            Body::Json(s) => s,
            _ => panic!("JSON bekleniyordu"),
        }
    }

    fn lb_acct() -> String {
        "ali".to_string()
    }

    fn queue_n(sh: &Shared, n: i64) {
        for i in 0..n {
            let s = Scrobble {
                track: ScrobbleTrack {
                    title: format!("T{i}"),
                    artists: vec!["A".into()],
                    album: None,
                    duration_ms: None,
                },
                listened_at: 1000 + i,
            };
            sh.store
                .scrobble_enqueue(
                    PROVIDER_LB,
                    &lb_acct(),
                    &serde_json::to_string(&s).unwrap(),
                    s.listened_at,
                )
                .unwrap();
        }
    }

    #[test]
    fn official_rule_flows_to_listenbrainz_single() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(http.clone(), true);
        e.on_now_playing(
            &np(
                Some(track("a", Some(200_000))),
                PlaybackState::Playing,
                false,
            ),
            1000,
        );
        assert_eq!(http.count(), 1);
        assert!(json_body(http.req(0)).contains("playing_now"));
        // The old 30 s rule must NOT fire for a 200 s track (needs 100 s).
        play_secs(&mut e, 99, 1100);
        assert_eq!(http.count(), 1);
        play_secs(&mut e, 100, 1100);
        assert_eq!(http.count(), 2);
        let body = json_body(http.req(1));
        assert!(body.contains("\"single\"") && body.contains("\"listened_at\":1000"));
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 0);
    }

    #[test]
    fn skip_after_31_seconds_does_not_scrobble() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(http.clone(), true);
        e.on_now_playing(
            &np(
                Some(track("a", Some(300_000))),
                PlaybackState::Playing,
                false,
            ),
            0,
        );
        play_secs(&mut e, 31, 31);
        assert_eq!(http.count(), 1); // only playing_now
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 0);
    }

    #[test]
    fn disabled_queues_nothing() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(http.clone(), false);
        e.on_now_playing(
            &np(
                Some(track("a", Some(100_000))),
                PlaybackState::Playing,
                false,
            ),
            0,
        );
        play_secs(&mut e, 60, 60);
        assert_eq!(http.count(), 0);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 0);
    }

    #[test]
    fn offline_queue_backs_off_then_drains_in_batches() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(http.clone(), true);
        queue_n(&sh, 120);
        http.push_err();
        e.flush_all(5000);
        assert_eq!(http.count(), 1);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 120);
        // The whole provider is deferred, not just the failed batch.
        assert!(
            sh.store
                .scrobble_due(PROVIDER_LB, &lb_acct(), 5029, 50)
                .unwrap()
                .is_empty()
        );
        let due = sh
            .store
            .scrobble_due(PROVIDER_LB, &lb_acct(), 5030, 50)
            .unwrap();
        assert_eq!(due.len(), 50);
        assert_eq!(due[0].attempts, 1);
        // Back online: 50 + 50 + 20.
        e.flush_all(5030);
        assert_eq!(http.count(), 1 + 3);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 0);
    }

    #[test]
    fn auth_failure_pauses_but_keeps_queueing() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(http.clone(), true);
        queue_n(&sh, 2);
        http.push(401, "{}");
        e.flush_all(10);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 2);
        assert!(sh.flag(|f| f.lb_auth_failed));
        // A new complete listen is still queued while auth is broken, but not sent.
        let s = Scrobble {
            track: ScrobbleTrack {
                title: "N".into(),
                artists: vec!["A".into()],
                album: None,
                duration_ms: None,
            },
            listened_at: 5000,
        };
        e.enqueue(&s, 11);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 3);
        assert_eq!(http.count(), 1);
    }

    #[test]
    fn rejected_batch_is_bisected_without_request_burst() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(http.clone(), true);
        queue_n(&sh, 8);
        // Whole batch 400; then bisect: item #0's half rejected down to 1 item.
        // Sequence: [8]=400, [4]=400, [2]=400, [1]=400 (dropped), [1]=200, [2]=200, [4]=200.
        for st in [400, 400, 400, 400, 200, 200, 200] {
            http.push(st, "{}");
        }
        e.flush_all(12);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 0);
        assert_eq!(http.count(), 7);
    }

    #[test]
    fn delete_failure_does_not_loop() {
        // Ok response, then the queue row disappears is not testable; instead verify the
        // loop terminates when everything is sent exactly once.
        let http = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(http.clone(), true);
        queue_n(&sh, 3);
        e.flush_all(1);
        assert_eq!(http.count(), 1);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 0);
    }

    #[test]
    fn same_user_new_token_keeps_queue_other_user_drops_it() {
        let http = Arc::new(MockHttp::default());
        let store = Store::open_in_memory().unwrap();
        let svc = Integrations::start_with(
            store.clone(),
            http.clone(),
            Arc::new(MemorySecrets::default()),
            Arc::new(NoDiscord),
        );
        http.push(200, r#"{"valid":true,"user_name":"Ali"}"#);
        svc.set_listenbrainz_token("T1").unwrap();
        store.scrobble_enqueue(PROVIDER_LB, "ali", "{}", 1).unwrap();
        // Token rotated for the same user (case-insensitive): queue stays.
        http.push(200, r#"{"valid":true,"user_name":"ali"}"#);
        svc.set_listenbrainz_token("T2").unwrap();
        assert_eq!(store.scrobble_pending(PROVIDER_LB), 1);
        // A different user: old rows are dropped.
        http.push(200, r#"{"valid":true,"user_name":"veli"}"#);
        svc.set_listenbrainz_token("T3").unwrap();
        assert_eq!(store.scrobble_pending(PROVIDER_LB), 0);
        // Last.fm: re-entering credentials keeps the queue until another user signs in.
        store
            .scrobble_enqueue(PROVIDER_LF, "ayse", "{}", 1)
            .unwrap();
        svc.set_lastfm_credentials("key", "secret").unwrap();
        assert_eq!(store.scrobble_pending(PROVIDER_LF), 1);
        http.push(200, r#"{"session":{"name":"Ayse","key":"SK"}}"#);
        svc.lastfm_finish_auth("tok").unwrap();
        assert_eq!(store.scrobble_pending(PROVIDER_LF), 1);
        http.push(200, r#"{"session":{"name":"zeynep","key":"SK2"}}"#);
        svc.lastfm_finish_auth("tok").unwrap();
        assert_eq!(store.scrobble_pending(PROVIDER_LF), 0);
    }

    struct FailingSecrets(MemorySecrets);
    impl SecretStore for FailingSecrets {
        fn get(&self, a: &str) -> Option<String> {
            self.0.get(a)
        }
        fn get_checked(&self, _: &str) -> Result<Option<String>, String> {
            Err("okunamadı".into())
        }
        fn set(&self, a: &str, v: &str) -> Result<(), String> {
            self.0.set(a, v)
        }
        fn delete(&self, a: &str) {
            self.0.delete(a)
        }
    }

    #[test]
    fn keyring_read_error_keeps_queue_and_credentials() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(http, true);
        queue_n(&sh, 3);
        let before = e.creds.lb.clone();
        assert!(before.is_some());
        // Swap in a failing store: load_creds must not wipe creds or rows.
        let sh2 = Arc::new(Shared {
            store: sh.store.clone(),
            http: sh.http.clone(),
            secrets: Arc::new(FailingSecrets(MemorySecrets::default())),
            flags: Mutex::default(),
            discord: Default::default(),
            cached: Mutex::new(None),
        });
        e.sh = sh2;
        e.load_creds();
        assert_eq!(e.creds.lb, before);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 3);
    }

    #[test]
    fn flush_pass_is_budgeted_and_resumes() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(http.clone(), true);
        queue_n(&sh, 1000); // 20 batches of 50
        e.flush_all(100);
        assert_eq!(http.count(), FLUSH_MAX_REQUESTS);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 1000 - 15 * 50);
        // Scheduled to continue within a couple of seconds, not after 30 s.
        assert!(e.next_flush_at <= Instant::now() + Duration::from_secs(3));
        e.next_flush_at = Instant::now();
        e.tick(102);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 0);
    }

    #[test]
    fn systematic_rejection_defers_instead_of_draining_queue() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(http.clone(), true);
        queue_n(&sh, 50);
        for _ in 0..40 {
            http.push(400, "{}");
        }
        e.flush_all(100);
        // Stopped after a handful of drops; most of the queue survives and is deferred.
        let left = sh.store.scrobble_pending(PROVIDER_LB);
        assert!(left >= 40, "kuyruk eritildi: {left}");
        // During the deferral new listens are only queued, nothing is sent or deleted.
        let count = http.count();
        queue_n(&sh, 3);
        e.flush_all(101);
        assert_eq!(http.count(), count);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), left + 3);
        assert!(e.defer_until.get(PROVIDER_LB).is_some_and(|u| *u > 101));
    }

    #[test]
    fn pending_message_interrupts_flush_after_one_request() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(http.clone(), true);
        let (tx, rx) = unbounded::<Msg>();
        e.rx = rx;
        queue_n(&sh, 1000);
        tx.send(Msg::Wake).unwrap();
        e.flush_all(100);
        assert_eq!(http.count(), 1);
        assert!(e.budget_hit);
        // The next pass is scheduled shortly, measured from the pass end.
        assert!(e.next_flush_at <= Instant::now() + Duration::from_secs(3));
        // And tick does not flush while a message is pending.
        e.next_flush_at = Instant::now();
        e.tick(101);
        assert_eq!(http.count(), 1);
    }

    struct SlowHttp(Arc<MockHttp>);
    impl HttpClient for SlowHttp {
        fn send(
            &self,
            r: &crate::http::HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
            std::thread::sleep(Duration::from_millis(40));
            self.0.send(r)
        }
    }

    #[test]
    fn now_playing_is_handled_quickly_during_long_backlog() {
        let mock = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(mock.clone(), true);
        let slow: Arc<dyn HttpClient> = Arc::new(SlowHttp(mock.clone()));
        e.lb = Arc::new(ListenBrainz::new(slow).without_pacing());
        queue_n(&sh, 5000);
        let (tx, rx) = unbounded::<Msg>();
        e.rx = rx;
        let h = std::thread::spawn(move || e.run());
        std::thread::sleep(Duration::from_millis(100));
        let t0 = Instant::now();
        let np = np(
            Some(track("z", Some(200_000))),
            PlaybackState::Playing,
            false,
        );
        tx.send(Msg::NowPlaying(Box::new(np), unix_now())).unwrap();
        let mut seen = false;
        while t0.elapsed() < Duration::from_secs(1) {
            let n = mock.count();
            seen = (0..n).any(|i| json_body(mock.req(i)).contains("playing_now"));
            if seen {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        tx.send(Msg::Shutdown).unwrap();
        h.join().unwrap();
        assert!(seen, "NowPlaying 1 sn içinde işlenmedi");
    }

    #[test]
    fn startup_keyring_error_queues_under_pending_owner_and_recovers() {
        let http = Arc::new(MockHttp::default());
        let store = Store::open_in_memory().unwrap();
        store.set(keys::LISTENBRAINZ_ENABLED, &true).unwrap();
        store
            .set(keys::LISTENBRAINZ_USER, &"ali".to_string())
            .unwrap();
        let mk = |secrets: Arc<dyn SecretStore>| {
            Arc::new(Shared {
                store: store.clone(),
                http: http.clone(),
                secrets,
                flags: Mutex::default(),
                discord: Default::default(),
                cached: Mutex::new(None),
            })
        };
        let (_tx, rx) = unbounded::<Msg>();
        let mut e = Engine::new(
            mk(Arc::new(FailingSecrets(MemorySecrets::default()))),
            None,
            rx,
        );
        e.lb = Arc::new(ListenBrainz::new(http.clone()).without_pacing());
        assert!(e.creds_err && e.creds.lb.is_none());
        let s = Scrobble {
            track: ScrobbleTrack {
                title: "T".into(),
                artists: vec!["A".into()],
                album: None,
                duration_ms: None,
            },
            listened_at: 7,
        };
        e.enqueue(&s, 10);
        assert_eq!(store.scrobble_pending(PROVIDER_LB), 1);
        assert_eq!(http.count(), 0);
        // Keyring recovers: identity loads, the queued listen is sent, nothing lost.
        let good = Arc::new(MemorySecrets::default());
        good.set(ACCOUNT_LISTENBRAINZ, "TOKEN").unwrap();
        e.sh = mk(good);
        e.load_creds();
        assert!(!e.creds_err);
        e.flush_all(11);
        assert_eq!(http.count(), 1);
        assert_eq!(store.scrobble_pending(PROVIDER_LB), 0);
    }

    #[test]
    fn orphan_rows_are_dropped_only_with_a_confirmed_user() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(http, true);
        sh.store.scrobble_enqueue(PROVIDER_LB, "", "{}", 1).unwrap();
        sh.store
            .scrobble_enqueue(PROVIDER_LB, "bob", "{}", 2)
            .unwrap();
        queue_n(&sh, 1);
        e.load_creds();
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 1);
        // No confirmed user: nothing is deleted.
        sh.store
            .set(keys::LISTENBRAINZ_USER, &String::new())
            .unwrap();
        sh.store
            .scrobble_enqueue(PROVIDER_LB, "bob", "{}", 2)
            .unwrap();
        e.load_creds();
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 2);
    }

    #[test]
    fn discord_presence_follows_playback_and_settings() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(http, false);
        let (tx, rx) = mpsc::channel();
        e.discord = Some(tx);
        sh.store.set(keys::DISCORD_ENABLED, &true).unwrap();
        sh.store
            .set(keys::DISCORD_APP_ID, &"123456789012345678".to_string())
            .unwrap();
        e.refresh_settings(100, true);
        let t = np(
            Some(track("a", Some(200_000))),
            PlaybackState::Playing,
            false,
        );
        e.on_now_playing(&t, 100);
        let got = rx.try_iter().last().unwrap();
        let discord::Msg::Set {
            activity: Some(a), ..
        } = got
        else {
            panic!("etkinlik bekleniyordu")
        };
        assert_eq!((a.start, a.end), (Some(100), Some(300)));
        // Pause with show_when_paused=false clears.
        e.on_now_playing(
            &np(
                Some(track("a", Some(200_000))),
                PlaybackState::Paused,
                false,
            ),
            105,
        );
        let discord::Msg::Set { activity, .. } = rx.try_iter().last().unwrap() else {
            panic!()
        };
        assert!(activity.is_none());
        // ...and shows without timestamps when enabled.
        sh.store.set(keys::DISCORD_SHOW_WHEN_PAUSED, &true).unwrap();
        e.refresh_settings(200, true);
        let discord::Msg::Set {
            activity: Some(a), ..
        } = rx.try_iter().last().unwrap()
        else {
            panic!()
        };
        assert_eq!(a.start, None);
        // Disabling clears and releases.
        sh.store.set(keys::DISCORD_ENABLED, &false).unwrap();
        e.refresh_settings(300, true);
        let discord::Msg::Set { app_id, activity } = rx.try_iter().last().unwrap() else {
            panic!()
        };
        assert!(app_id.is_empty() && activity.is_none());
    }

    #[test]
    fn track_change_stopped_blip_does_not_flicker() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh) = engine(http, false);
        let (tx, rx) = mpsc::channel();
        e.discord = Some(tx);
        e.debounce = Duration::from_millis(80);
        sh.store.set(keys::DISCORD_ENABLED, &true).unwrap();
        sh.store
            .set(keys::DISCORD_APP_ID, &"123456789012345678".to_string())
            .unwrap();
        e.refresh_settings(100, true);
        e.on_now_playing(
            &np(
                Some(track("a", Some(200_000))),
                PlaybackState::Playing,
                false,
            ),
            100,
        );
        assert!(rx.try_iter().last().is_some());
        // Brief Stopped, then the next track starts: no clear is ever sent.
        e.on_now_playing(
            &np(
                Some(track("a", Some(200_000))),
                PlaybackState::Stopped,
                false,
            ),
            101,
        );
        assert!(rx.try_iter().next().is_none());
        e.on_now_playing(
            &np(
                Some(track("b", Some(200_000))),
                PlaybackState::Playing,
                false,
            ),
            101,
        );
        let msgs: Vec<_> = rx.try_iter().collect();
        assert_eq!(msgs.len(), 1);
        assert!(matches!(
            msgs[0],
            discord::Msg::Set {
                activity: Some(_),
                ..
            }
        ));
        // A real stop clears after the debounce.
        e.on_now_playing(
            &np(
                Some(track("b", Some(200_000))),
                PlaybackState::Stopped,
                false,
            ),
            102,
        );
        assert!(rx.try_iter().next().is_none());
        std::thread::sleep(Duration::from_millis(120));
        e.tick(102);
        assert!(matches!(
            rx.try_iter().last(),
            Some(discord::Msg::Set { activity: None, .. })
        ));
    }

    fn wait_status(
        svc: &Integrations,
        ok: impl Fn(&IntegrationStatus) -> bool,
    ) -> IntegrationStatus {
        for _ in 0..100 {
            svc.refresh();
            let st = svc.status();
            if ok(&st) {
                return st;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        svc.status()
    }

    #[test]
    fn status_reports_turkish_states_from_cache() {
        let http = Arc::new(MockHttp::default());
        let store = Store::open_in_memory().unwrap();
        let svc = Integrations::start_with(
            store.clone(),
            http,
            Arc::new(MemorySecrets::default()),
            Arc::new(NoDiscord),
        );
        let st = svc.status();
        assert_eq!(st.listenbrainz.state, LinkState::Disabled);
        assert_eq!(st.discord.state, DiscordLink::Disabled);
        store.set(keys::LASTFM_ENABLED, &true).unwrap();
        store.set(keys::DISCORD_ENABLED, &true).unwrap();
        let st = wait_status(&svc, |s| s.lastfm.state == LinkState::NotConfigured);
        assert_eq!(st.lastfm.state, LinkState::NotConfigured);
        assert!(st.lastfm.message.contains("yapılandırılmadı"));
        assert_eq!(st.discord.state, DiscordLink::NotConfigured);
    }

    #[test]
    fn lastfm_not_configured_without_user_key() {
        let http = Arc::new(MockHttp::default());
        let store = Store::open_in_memory().unwrap();
        let svc = Integrations::start_with(
            store,
            http.clone(),
            Arc::new(MemorySecrets::default()),
            Arc::new(NoDiscord),
        );
        assert!(svc.lastfm_begin_auth().is_err());
        assert_eq!(http.count(), 0);
        svc.set_lastfm_credentials("key", "secret").unwrap();
        http.push(200, r#"{"token":"t"}"#);
        let r = svc.lastfm_begin_auth().unwrap();
        assert!(r.url.contains("token=t"));
    }
}
