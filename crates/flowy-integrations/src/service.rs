//! Çekirdek olaylarını dinleyen, kuyruğu boşaltan ve Discord'u güncelleyen hizmet.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use flowy_audio::PlaybackState;
use flowy_core::{CoreEvent, NowPlaying};
use flowy_plugin_api::Track;
use flowy_store::Store;

use crate::deep_link::Kind;
use crate::discord::{self, Activity, Connector, SharedState, SystemConnector};
use crate::http::{HttpClient, ReqwestClient};
use crate::lastfm::{Credentials, LastFm};
use crate::listenbrainz::ListenBrainz;
use crate::model::{Scrobble, ScrobbleTrack};
use crate::secrets::{
    ACCOUNT_LASTFM_SECRET, ACCOUNT_LASTFM_SESSION, ACCOUNT_LISTENBRAINZ, KeyringSecrets,
    SecretError, SecretStore,
};
use crate::sender::{self, Cred, Ctl, Target};
use crate::tracker::{Action, ListenTracker};
use crate::{PROVIDER_LB, PROVIDER_LF, keys};

const TICK: Duration = Duration::from_millis(250);
const SETTINGS_EVERY_SECS: i64 = 2;
/// Anahtar deposu geçici olarak okunamayınca ilk yeniden deneme; her başarısızlıkta
/// ikiye katlanır, en çok `CREDS_RETRY_MAX`.
const CREDS_RETRY: Duration = Duration::from_secs(5);
const CREDS_RETRY_MAX: Duration = Duration::from_secs(600);
/// Parça geçişindeki kısa `Stopped` yüzünden Discord etkinliği kırpışmasın.
const CLEAR_DEBOUNCE: Duration = Duration::from_millis(300);
/// Kapanışta Discord ve gönderici iş parçacıkları için toplam bekleme.
const JOIN_TIMEOUT: Duration = Duration::from_millis(1500);

/// Geçici anahtar deposu hatasından sonraki bekleme (5 sn, 10, 20 ... en çok 10 dk).
fn next_creds_backoff(d: Duration) -> Duration {
    (d * 2).min(CREDS_RETRY_MAX)
}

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
    /// Anahtar deposunda oturum/belirteç var (ayar kapalı olsa da doğru).
    pub linked: bool,
    /// Gerekli anahtarlar tamam (Last.fm: API anahtarı + gizli anahtar; ListenBrainz: her zaman).
    pub keys_ok: bool,
    /// Sunucu kimlik bilgisini reddetti; yeniden bağlanmak gerekir.
    pub reauth: bool,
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
    /// Şu an bir şarkı etkinliği gönderilmiş durumda (gizli oturum, duraklatma vb. yoksa).
    pub showing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationStatus {
    pub listenbrainz: ProviderStatus,
    pub lastfm: ProviderStatus,
    pub discord: DiscordStatus,
    /// Motor ilk durumu yayımladı; `false` iken `linked`/`keys_ok` henüz bilinmiyor.
    pub published: bool,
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
    /// Kimlik reddedildi (gönderici yazar, yeniden bağlanma temizler).
    lb_auth_failed: Arc<AtomicBool>,
    lf_auth_failed: Arc<AtomicBool>,
    /// Belirteç/oturum ile kullanıcı adı birlikte yazılır ve birlikte okunur (yarış yok).
    cred_lock: Mutex<()>,
    discord: SharedState,
    discord_events: discord::SharedEvents,
    cached: Mutex<Option<Cached>>,
    /// Son gönderilen Discord isteği bir etkinlik içeriyor mu.
    discord_showing: AtomicBool,
}

impl Shared {
    fn new(store: Store, http: Arc<dyn HttpClient>, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            store,
            http,
            secrets,
            lb_auth_failed: Arc::default(),
            lf_auth_failed: Arc::default(),
            cred_lock: Mutex::new(()),
            discord: Default::default(),
            discord_events: Default::default(),
            cached: Mutex::new(None),
            discord_showing: AtomicBool::new(false),
        }
    }

    fn auth_flag(&self, provider: &str) -> &Arc<AtomicBool> {
        if provider == PROVIDER_LB {
            &self.lb_auth_failed
        } else {
            &self.lf_auth_failed
        }
    }

    fn auth_failed(&self, provider: &str) -> bool {
        self.auth_flag(provider).load(Ordering::SeqCst)
    }

    fn set_auth_failed(&self, provider: &str, v: bool) {
        self.auth_flag(provider).store(v, Ordering::SeqCst);
    }

    fn cred_guard(&self) -> MutexGuard<'_, ()> {
        self.cred_lock.lock().unwrap_or_else(|e| e.into_inner())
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
        discord: crate::discord_enabled_resolved(
            store.get::<bool>(keys::DISCORD_ENABLED),
            crate::DEFAULT_DISCORD_APP_ID,
        ),
        app_id: crate::resolve_discord_app_id(
            &store
                .get::<String>(keys::DISCORD_APP_ID)
                .unwrap_or_default(),
            crate::DEFAULT_DISCORD_APP_ID,
        ),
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
    Party(Option<discord::Party>),
    /// `at`: olayın GERÇEK zamanı (unix sn); `listened_at` işleme zamanından değil buradan gelir.
    NowPlaying(Box<NowPlaying>, i64),
    Position {
        ms: u64,
        duration_ms: Option<u64>,
        at: i64,
    },
    /// Çalan şarkının kırpması (başlangıç, bitiş).
    Trim(Option<(u64, Option<u64>)>),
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
            sender::PACE,
        )
    }

    pub(crate) fn start_with(
        store: Store,
        http: Arc<dyn HttpClient>,
        secrets: Arc<dyn SecretStore>,
        connector: Arc<dyn Connector>,
        pace: Duration,
    ) -> Self {
        let shared = Arc::new(Shared::new(store, http, secrets));
        let (tx, rx) = unbounded::<Msg>();
        let (done_tx, done) = unbounded::<()>();
        let (dtx, dh) = discord::spawn(
            connector,
            shared.discord.clone(),
            shared.discord_events.clone(),
        );
        let mut handles: Vec<JoinHandle<()>> = vec![dh];
        let mut links = vec![];
        for provider in [PROVIDER_LB, PROVIDER_LF] {
            let (ctx, crx) = unbounded::<Ctl>();
            // Kendi SQLite bağlantısı (dosya veritabanında); bellek içinde paylaşılan tutamaç.
            let store = shared
                .store
                .reopen()
                .unwrap_or_else(|| shared.store.clone());
            let s = sender::Sender::new(
                provider,
                store,
                shared.http.clone(),
                shared.auth_flag(provider).clone(),
                crx,
                pace,
            );
            if let Ok(h) = std::thread::Builder::new()
                .name(format!("flowy-scrobble-{provider}"))
                .spawn(move || s.run())
            {
                handles.push(h);
            }
            links.push(Link::new(provider, ctx));
        }
        // Anahtar deposu okumaları burada (başlatan iş parçacığında, bir kez) yapılır.
        let mut engine = Engine::new(shared.clone(), Some(dtx), rx, links);
        let _ = std::thread::Builder::new()
            .name("flowy-integrations".into())
            .spawn(move || {
                engine.run();
                drop(engine);
                // Discord ve göndericiler birlikte, toplamda sınırlı süre beklenir; ağ
                // isteğinde takılı kalan bir gönderici bırakılır (süreç çıkınca biter).
                let (jtx, jrx) = mpsc::channel();
                std::thread::spawn(move || {
                    for h in handles {
                        let _ = h.join();
                    }
                    let _ = jtx.send(());
                });
                let _ = jrx.recv_timeout(JOIN_TIMEOUT);
                let _ = done_tx.send(());
            });
        Self { shared, tx, done }
    }

    /// Düzenli kapanış: Discord etkinliğini temizler ve iş parçacıklarını (sınırlı süre)
    /// bekler. Başka bir iş parçacığı hâlâ bir `Arc` tutsa bile kapanış sırası garantilidir;
    /// sonraki `Drop` hemen döner.
    pub fn shutdown(&self) {
        let _ = self.tx.send(Msg::Shutdown);
        let _ = self.done.recv_timeout(Duration::from_secs(2));
    }

    /// Çekirdek olayını besler (yalnızca ilgili olaylar iletilir; ucuzdur).
    pub fn feed(&self, ev: &CoreEvent) {
        match ev {
            CoreEvent::NowPlaying(np) => {
                let _ = self
                    .tx
                    .send(Msg::NowPlaying(Box::new(np.clone()), unix_now()));
            }
            CoreEvent::AudioSettings(a) => {
                let trim = a.song_trim.map(|t| (t.start_ms, t.end_ms));
                let _ = self.tx.send(Msg::Trim(trim));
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

    pub fn set_discord_party(&self, party: Option<discord::Party>) {
        let _ = self.tx.send(Msg::Party(party));
    }

    pub fn discord_user(&self) -> Option<String> {
        self.shared
            .discord_events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .user
            .clone()
    }

    pub fn take_discord_join(&self) -> Option<String> {
        self.shared
            .discord_events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .join
            .take()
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
                linked: false,
                keys_ok: false,
                reauth: false,
            };
            return IntegrationStatus {
                published: false,
                listenbrainz: off.clone(),
                lastfm: off,
                discord: DiscordStatus {
                    state: DiscordLink::Disabled,
                    message: "Discord etkinliği kapalı".into(),
                    showing: false,
                },
            };
        };
        let showing = self.shared.discord_showing.load(Ordering::SeqCst);
        let discord = if !c.discord_enabled {
            DiscordStatus {
                state: DiscordLink::Disabled,
                message: "Discord etkinliği kapalı".into(),
                showing: false,
            }
        } else if !c.app_valid {
            DiscordStatus {
                state: DiscordLink::NotConfigured,
                message: "Discord uygulama kimliği girilmemiş".into(),
                showing: false,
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
                    showing,
                },
                _ => DiscordStatus {
                    state: DiscordLink::Waiting,
                    message: "Discord çalışmıyor; açılınca bağlanılacak".into(),
                    showing: false,
                },
            }
        };
        IntegrationStatus {
            listenbrainz: c.lb,
            lastfm: c.lf,
            discord,
            published: true,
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
        {
            let _g = self.shared.cred_guard();
            self.shared.secrets.set(ACCOUNT_LISTENBRAINZ, token)?;
            self.shared
                .switch_account(PROVIDER_LB, keys::LISTENBRAINZ_USER, &user);
        }
        self.shared.set_auth_failed(PROVIDER_LB, false);
        self.refresh();
        Ok(user)
    }

    /// Belirteci siler ve bekleyen kuyruğu temizler (başka hesaba sızmasın).
    pub fn clear_listenbrainz(&self) -> Result<(), SecretError> {
        {
            let _g = self.shared.cred_guard();
            self.shared.secrets.delete_checked(ACCOUNT_LISTENBRAINZ)?;
            let _ = self.shared.store.scrobble_clear(PROVIDER_LB);
            let _ = self
                .shared
                .store
                .set(keys::LISTENBRAINZ_USER, &String::new());
        }
        self.shared.set_auth_failed(PROVIDER_LB, false);
        self.refresh();
        Ok(())
    }

    // ---- Last.fm ---------------------------------------------------------------------

    /// Kullanıcının kendi API anahtarı (ayar) ve gizli anahtarı (anahtar deposu).
    pub fn set_lastfm_credentials(&self, api_key: &str, secret: &str) -> Result<(), String> {
        let (k, s) = (api_key.trim(), secret.trim());
        if k.is_empty() || s.is_empty() {
            return Err("API anahtarı ve gizli anahtar gerekli".into());
        }
        {
            let _g = self.shared.cred_guard();
            #[cfg(target_os = "linux")]
            self.shared
                .secrets
                .delete_checked(ACCOUNT_LASTFM_SESSION)
                .map_err(|_| "Oturum kapatılamadı. Tekrar dene.".to_string())?;
            self.shared.secrets.set(ACCOUNT_LASTFM_SECRET, s)?;
            self.shared
                .store
                .set(keys::LASTFM_API_KEY, &k.to_string())
                .map_err(|_| "Ayar yazılamadı".to_string())?;
            // Eski oturum başka anahtar çiftine aitti; kuyruk SİLİNMEZ (aynı kullanıcı
            // yeniden bağlanırsa gönderilir, farklı kullanıcıysa `finish_auth` siler).
            #[cfg(not(target_os = "linux"))]
            self.shared.secrets.delete(ACCOUNT_LASTFM_SESSION);
        }
        self.shared.set_auth_failed(PROVIDER_LF, false);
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
        {
            let _g = self.shared.cred_guard();
            self.shared.secrets.set(ACCOUNT_LASTFM_SESSION, &sk)?;
            self.shared
                .switch_account(PROVIDER_LF, keys::LASTFM_USER, &user);
        }
        self.shared.set_auth_failed(PROVIDER_LF, false);
        self.refresh();
        Ok(user)
    }

    /// Oturumu siler ve bekleyen kuyruğu temizler (gizli anahtar kalır).
    pub fn clear_lastfm_session(&self) -> Result<(), SecretError> {
        {
            let _g = self.shared.cred_guard();
            self.shared.secrets.delete_checked(ACCOUNT_LASTFM_SESSION)?;
            let _ = self.shared.store.scrobble_clear(PROVIDER_LF);
            let _ = self.shared.store.set(keys::LASTFM_USER, &String::new());
        }
        self.shared.set_auth_failed(PROVIDER_LF, false);
        self.refresh();
        Ok(())
    }
}

impl Drop for Integrations {
    fn drop(&mut self) {
        self.shutdown();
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
    /// `music.youtube.com/watch?v=` adresi (yalnız geçerli YouTube Music kimliğinde).
    watch_url: Option<String>,
    details_url: Option<String>,
    state_url: Option<String>,
    album_url: Option<String>,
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

/// Bir gönderici iş parçacığına giden kanal ve ona en son gönderilen hedef.
pub(crate) struct Link {
    provider: &'static str,
    tx: Sender<Ctl>,
    last: Option<Target>,
}

impl Link {
    pub(crate) fn new(provider: &'static str, tx: Sender<Ctl>) -> Self {
        Self {
            provider,
            tx,
            last: None,
        }
    }
}

pub(crate) struct Engine {
    sh: Arc<Shared>,
    tracker: ListenTracker,
    discord: Option<mpsc::Sender<discord::Msg>>,
    settings: Settings,
    creds: Creds,
    settings_at: i64,
    rx: Receiver<Msg>,
    links: Vec<Link>,
    /// Anahtar deposu okuma hataları (sağlayıcı başına).
    lb_err: Option<SecretError>,
    lf_err: Option<SecretError>,
    /// Geçici hatada bir sonraki okuma zamanı; ret (`Denied`) sonrası `None`: kullanıcı
    /// ayarlardan bir işlem yapana (`Wake`) kadar yeniden okunmaz (istem yeniden açılmaz).
    creds_retry_at: Option<Instant>,
    creds_backoff: Duration,
    cur: Option<Cur>,
    last_discord: Option<(String, Option<Activity>)>,
    party: Option<discord::Party>,
    debounce: Duration,
    clear_at: Option<Instant>,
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
        links: Vec<Link>,
    ) -> Self {
        let settings = read_settings(&sh.store);
        let mut e = Self {
            sh,
            tracker: ListenTracker::default(),
            discord,
            settings,
            creds: Creds::default(),
            settings_at: 0,
            rx,
            links,
            lb_err: None,
            lf_err: None,
            creds_retry_at: None,
            creds_backoff: CREDS_RETRY,
            cur: None,
            last_discord: None,
            party: None,
            debounce: CLEAR_DEBOUNCE,
            clear_at: None,
        };
        e.load_creds();
        e.publish();
        e
    }

    /// Anahtar deposunu okur. Belirteç/oturum ve kullanıcı adı tek kilit altında birlikte
    /// okunur (yazma tarafı da aynı kilidi tutar). Okuma HATASI kaydın yok olduğu anlamına
    /// gelmez: önceki kimlik bilgileri korunur, hiçbir satır silinmez. Geçici hata üstel
    /// geri çekilmeyle (5 sn → en çok 10 dk) yeniden denenir; ret yeniden denenmez.
    /// Okuma başarılı ve kullanıcı adı onaylıysa başka hesaplara ait sahipsiz satırlar
    /// temizlenir.
    fn load_creds(&mut self) {
        let sh = self.sh.clone();
        {
            let _g = sh.cred_guard();
            // Bir okuma reddedilince bu turda başka okuma yapılmaz: her okuma yeni bir
            // işletim sistemi istemi açabilir.
            let lb = sh.secrets.get_checked(ACCOUNT_LISTENBRAINZ);
            let denied =
                |r: &Result<Option<String>, SecretError>| matches!(r, Err(SecretError::Denied));
            let lb_denied = denied(&lb);
            match lb {
                Ok(t) => {
                    let user = sh.account(keys::LISTENBRAINZ_USER);
                    if t.is_some() && !user.is_empty() {
                        let _ = sh.store.scrobble_drop_other_accounts(PROVIDER_LB, &user);
                    }
                    self.creds.lb = t.map(|t| (t, user));
                    self.lb_err = None;
                }
                Err(e) => self.lb_err = Some(e),
            }
            let key: String = sh.store.get(keys::LASTFM_API_KEY).unwrap_or_default();
            let secret = if lb_denied {
                Err(SecretError::Denied)
            } else {
                sh.secrets.get_checked(ACCOUNT_LASTFM_SECRET)
            };
            let session = if denied(&secret) {
                Err(SecretError::Denied)
            } else {
                sh.secrets.get_checked(ACCOUNT_LASTFM_SESSION)
            };
            match (secret, session) {
                (Ok(secret), Ok(session)) => {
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
                    self.lf_err = None;
                }
                (Err(e), _) | (_, Err(e)) => self.lf_err = Some(e),
            }
        }
        let errs = [self.lb_err, self.lf_err];
        if errs.contains(&Some(SecretError::Denied)) {
            self.creds_retry_at = None;
        } else if errs.iter().any(Option::is_some) {
            self.creds_retry_at = Some(Instant::now() + self.creds_backoff);
            self.creds_backoff = next_creds_backoff(self.creds_backoff);
        } else {
            self.creds_retry_at = None;
            self.creds_backoff = CREDS_RETRY;
        }
        self.sync_senders();
    }

    fn creds_err(&self, provider: &str) -> bool {
        if provider == PROVIDER_LB {
            self.lb_err.is_some()
        } else {
            self.lf_err.is_some()
        }
    }

    fn run(&mut self) {
        let now = unix_now();
        self.refresh_settings(now, true);
        self.wake_senders();
        loop {
            // Motor hiçbir zaman HTTP beklemez: mesajlar hemen işlenir, gönderim ayrı
            // iş parçacıklarındadır.
            match self.rx.recv_timeout(TICK) {
                Ok(Msg::NowPlaying(np, at)) => self.on_now_playing(&np, at),
                Ok(Msg::Position {
                    ms,
                    duration_ms,
                    at,
                }) => self.on_position(ms, duration_ms, at),
                Ok(Msg::Trim(trim)) => self.tracker.on_trim(trim),
                Ok(Msg::Wake) => self.on_wake(unix_now()),
                Ok(Msg::Party(party)) => {
                    self.party = party;
                    self.sync_discord(unix_now());
                }
                Ok(Msg::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                    for l in &self.links {
                        let _ = l.tx.send(Ctl::Shutdown);
                    }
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

    /// Kullanıcı ayarlardan bir işlem yaptı: anahtar deposu reddi/geri çekilmesi sıfırlanır
    /// ve bir kez yeniden okunur.
    pub(crate) fn on_wake(&mut self, now: i64) {
        self.creds_backoff = CREDS_RETRY;
        self.load_creds();
        self.refresh_settings(now, true);
        self.wake_senders();
    }

    fn wake_senders(&self) {
        for l in &self.links {
            let _ = l.tx.send(Ctl::Wake);
        }
    }

    fn wake(&self, provider: &str) {
        if let Some(l) = self.links.iter().find(|l| l.provider == provider) {
            let _ = l.tx.send(Ctl::Wake);
        }
    }

    /// Göndericilere güncel hedefi (hesap + kimlik bilgisi, tek anlık görüntü) yollar.
    fn sync_senders(&mut self) {
        let lb = self
            .creds
            .lb
            .as_ref()
            .filter(|_| self.settings.lb)
            .map(|(t, a)| Target {
                account: a.clone(),
                cred: Cred::Lb { token: t.clone() },
            });
        let lf = self
            .creds
            .lf
            .as_ref()
            .filter(|_| self.settings.lf)
            .map(|(k, s, sk, a)| Target {
                account: a.clone(),
                cred: Cred::Lf {
                    api_key: k.clone(),
                    secret: s.clone(),
                    session: sk.clone(),
                },
            });
        for l in &mut self.links {
            let want = if l.provider == PROVIDER_LB {
                lb.clone()
            } else {
                lf.clone()
            };
            if l.last != want {
                let _ = l.tx.send(Ctl::Target(want.clone()));
                l.last = want;
            }
        }
    }

    fn refresh_settings(&mut self, now: i64, force: bool) {
        if force || now - self.settings_at >= SETTINGS_EVERY_SECS {
            self.settings = read_settings(&self.sh.store);
            self.settings_at = now;
            self.sync_senders();
            self.sync_discord(now);
            self.publish();
        }
    }

    pub(crate) fn tick(&mut self, now: i64) {
        self.refresh_settings(now, false);
        if self.clear_at.is_some() {
            self.sync_discord(now);
        }
        if self.creds_retry_at.is_some_and(|t| Instant::now() >= t) {
            self.load_creds();
            self.publish();
        }
    }

    /// Durum anlık görüntüsünü yayımlar (`Integrations::status` bunu okur).
    fn publish(&self) {
        let sh = &self.sh;
        let s = &self.settings;
        let mk = |enabled: bool,
                  configured: bool,
                  keys_ok: bool,
                  denied: bool,
                  provider: &str,
                  msgs: [&str; 3]| {
            let pending = sh.store.scrobble_pending(provider);
            let (state, message) = if !enabled {
                (LinkState::Disabled, "Kapalı".to_string())
            } else if !configured && denied {
                (
                    LinkState::NotConfigured,
                    "Anahtar deposuna erişim reddedildi; ayarlardan yeniden deneyin".to_string(),
                )
            } else if !configured {
                (LinkState::NotConfigured, msgs[0].to_string())
            } else if sh.auth_failed(provider) {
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
                linked: configured,
                keys_ok,
                reauth: sh.auth_failed(provider),
            }
        };
        let lb = mk(
            s.lb,
            self.creds.lb.is_some(),
            true,
            self.lb_err == Some(SecretError::Denied),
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
            has_key,
            self.lf_err == Some(SecretError::Denied),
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
                    watch_url: discord::watch_url(&t.provider, &t.id),
                    details_url: (t.provider == "ytmusic")
                        .then(|| Kind::Song.web_url(&t.id))
                        .flatten(),
                    state_url: t
                        .artists
                        .iter()
                        .filter_map(|artist| artist.id.as_deref())
                        .find_map(|id| Kind::Artist.web_url(id)),
                    album_url: t
                        .album
                        .as_ref()
                        .and_then(|album| Kind::Album.web_url(&album.id)),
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

    /// "Çalıyor" bildirimi göndericilere iletilir (HTTP motorda yapılmaz).
    fn playing_now(&self, t: &ScrobbleTrack, now: i64) {
        for l in &self.links {
            if l.last.is_some() && !self.sh.auth_failed(l.provider) {
                let _ = l.tx.send(Ctl::NowPlaying(t.clone(), now));
            }
        }
    }

    /// Dinlemeyi kuyruğa alır ve göndericiyi uyandırır. Kimlik reddedilmişken de kuyruğa
    /// girer (kaybolmaz); yalnızca gönderim durur.
    fn enqueue(&mut self, s: &Scrobble, _now: i64) {
        let Ok(payload) = serde_json::to_string(s) else {
            return;
        };
        // Anahtar deposu okunamadıysa (geçici/ret) dinleme yine de kuyruğa girer: sahibi
        // ayardaki kullanıcı adıdır; kimlik bilgisi gelince gönderilir, kayıp yok.
        let lb_acct = match &self.creds.lb {
            Some((_, a)) => Some(a.clone()),
            None if self.creds_err(PROVIDER_LB) => Some(self.sh.account(keys::LISTENBRAINZ_USER)),
            None => None,
        };
        if self.settings.lb
            && let Some(acct) = lb_acct
            && self
                .sh
                .store
                .scrobble_enqueue(PROVIDER_LB, &acct, &payload, s.listened_at)
                .is_ok()
        {
            self.wake(PROVIDER_LB);
        }
        let lf_acct = match &self.creds.lf {
            Some((_, _, _, a)) => Some(a.clone()),
            None if self.creds_err(PROVIDER_LF) => Some(self.sh.account(keys::LASTFM_USER)),
            None => None,
        };
        if self.settings.lf
            && let Some(acct) = lf_acct
            && self
                .sh
                .store
                .scrobble_enqueue(PROVIDER_LF, &acct, &payload, s.listened_at)
                .is_ok()
        {
            self.wake(PROVIDER_LF);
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
            watch_url: c.watch_url.clone(),
            // `flowy` görseli yalnız yerleşik uygulamada yüklüdür; özel kimlikte boş kalırdı.
            fallback_image: Some(s.app_id.as_str()) == crate::DEFAULT_DISCORD_APP_ID,
            details_url: c.details_url.clone(),
            state_url: c.state_url.clone(),
            album_url: c.album_url.clone(),
            party: c.details_url.as_ref().and(self.party.as_ref()).cloned(),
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
        self.sh
            .discord_showing
            .store(want.is_some(), Ordering::SeqCst);
        let _ = tx.send(discord::Msg::Set {
            app_id,
            activity: want.map(Box::new),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Body;
    use crate::http::mock::MockHttp;
    use crate::secrets::MemorySecrets;
    use crate::sender::{SYSTEMATIC_REJECTS, Sender as Snd};
    use crate::tracker::tests::{np, track};
    use std::sync::atomic::AtomicUsize;

    struct NoDiscord;
    impl Connector for NoDiscord {
        fn connect(&self) -> std::io::Result<Box<dyn discord::Pipe>> {
            Err(std::io::ErrorKind::NotFound.into())
        }
    }

    fn lb_sender(sh: &Shared, http: Arc<dyn HttpClient>) -> (Link, Snd) {
        let (tx, rx) = unbounded::<Ctl>();
        let s = Snd::new(
            PROVIDER_LB,
            sh.store.clone(),
            http,
            sh.lb_auth_failed.clone(),
            rx,
            Duration::ZERO,
        );
        (Link::new(PROVIDER_LB, tx), s)
    }

    fn lb_store(lb: bool) -> Store {
        let store = Store::open_in_memory().unwrap();
        store.set(keys::LISTENBRAINZ_ENABLED, &lb).unwrap();
        store
            .set(keys::LISTENBRAINZ_USER, &"ali".to_string())
            .unwrap();
        store
    }

    fn token_secrets() -> Arc<MemorySecrets> {
        let secrets = Arc::new(MemorySecrets::default());
        secrets.set(ACCOUNT_LISTENBRAINZ, "TOKEN").unwrap();
        secrets
    }

    /// Motor + elle sürülen ListenBrainz göndericisi (iş parçacığı yok, deterministik).
    fn engine_with(http: Arc<dyn HttpClient>, lb: bool) -> (Engine, Arc<Shared>, Snd) {
        let sh = Arc::new(Shared::new(lb_store(lb), http.clone(), token_secrets()));
        let (link, s) = lb_sender(&sh, http);
        let (_tx, rx) = unbounded::<Msg>();
        let mut e = Engine::new(sh.clone(), None, rx, vec![link]);
        e.debounce = Duration::ZERO;
        (e, sh, s)
    }

    fn engine(http: Arc<MockHttp>, lb: bool) -> (Engine, Arc<Shared>, Snd) {
        engine_with(http, lb)
    }

    /// Göndericinin mesajlarını uygular ve yapacak iş bitene kadar adım atar.
    fn drive(s: &mut Snd, now: i64) -> usize {
        s.drain();
        let mut n = 0;
        while s.step(now) {
            n += 1;
            assert!(n < 10_000, "gönderici döngüsü bitmedi");
        }
        n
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

    fn listen(title: &str, at: i64) -> Scrobble {
        Scrobble {
            track: ScrobbleTrack {
                title: title.into(),
                artists: vec!["A".into()],
                album: None,
                duration_ms: None,
            },
            listened_at: at,
        }
    }

    fn queue_n(store: &Store, n: i64) {
        for i in 0..n {
            let s = listen(&format!("T{i}"), 1000 + i);
            store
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
        let (mut e, sh, mut s) = engine(http.clone(), true);
        e.on_now_playing(
            &np(
                Some(track("a", Some(200_000))),
                PlaybackState::Playing,
                false,
            ),
            1000,
        );
        // The engine itself never sends HTTP; the sender does.
        assert_eq!(http.count(), 0);
        drive(&mut s, 1000);
        assert_eq!(http.count(), 1);
        assert!(json_body(http.req(0)).contains("playing_now"));
        // The old 30 s rule must NOT fire for a 200 s track (needs 100 s).
        play_secs(&mut e, 99, 1100);
        drive(&mut s, 1100);
        assert_eq!(http.count(), 1);
        play_secs(&mut e, 100, 1100);
        drive(&mut s, 1100);
        assert_eq!(http.count(), 2);
        let body = json_body(http.req(1));
        assert!(body.contains("\"single\"") && body.contains("\"listened_at\":1000"));
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 0);
    }

    #[test]
    fn skip_after_31_seconds_does_not_scrobble() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh, mut s) = engine(http.clone(), true);
        e.on_now_playing(
            &np(
                Some(track("a", Some(300_000))),
                PlaybackState::Playing,
                false,
            ),
            0,
        );
        play_secs(&mut e, 31, 31);
        drive(&mut s, 31);
        assert_eq!(http.count(), 1); // only playing_now
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 0);
    }

    #[test]
    fn disabled_queues_nothing() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh, mut s) = engine(http.clone(), false);
        e.on_now_playing(
            &np(
                Some(track("a", Some(100_000))),
                PlaybackState::Playing,
                false,
            ),
            0,
        );
        play_secs(&mut e, 60, 60);
        drive(&mut s, 60);
        assert_eq!(http.count(), 0);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 0);
    }

    #[test]
    fn offline_queue_backs_off_then_drains_in_batches() {
        let http = Arc::new(MockHttp::default());
        let (_e, sh, mut s) = engine(http.clone(), true);
        queue_n(&sh.store, 120);
        http.push_err();
        drive(&mut s, 5000);
        assert_eq!(http.count(), 1);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 120);
        // The whole provider is deferred, not just the failed batch.
        assert!(
            sh.store
                .scrobble_due(PROVIDER_LB, &lb_acct(), 5029, 50)
                .unwrap()
                .is_empty()
        );
        assert_eq!(drive(&mut s, 5029), 0);
        let due = sh
            .store
            .scrobble_due(PROVIDER_LB, &lb_acct(), 5030, 50)
            .unwrap();
        assert_eq!(due.len(), 50);
        assert_eq!(due[0].attempts, 1);
        // Back online: 50 + 50 + 20.
        drive(&mut s, 5030);
        assert_eq!(http.count(), 1 + 3);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 0);
    }

    #[test]
    fn auth_failure_pauses_but_keeps_queueing() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh, mut s) = engine(http.clone(), true);
        queue_n(&sh.store, 2);
        http.push(401, "{}");
        drive(&mut s, 10);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 2);
        assert!(sh.auth_failed(PROVIDER_LB));
        // A new complete listen is still queued while auth is broken, but not sent.
        e.enqueue(&listen("N", 5000), 11);
        drive(&mut s, 11);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 3);
        assert_eq!(http.count(), 1);
    }

    /// 400 for any request that contains the given track title, 200 otherwise.
    struct RejectTitle {
        bad: &'static str,
        mock: MockHttp,
        accepted: AtomicUsize,
    }
    impl HttpClient for RejectTitle {
        fn send(
            &self,
            r: &crate::http::HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
            let body = json_body(r.clone());
            let bad = body.contains(&format!("\"track_name\":\"{}\"", self.bad));
            if bad {
                self.mock.push(400, "{}");
            } else {
                self.accepted
                    .fetch_add(body.matches("listened_at").count(), Ordering::SeqCst);
            }
            self.mock.send(r)
        }
    }

    #[test]
    fn bisect_with_one_bad_row_terminates_and_drops_only_it() {
        let http = Arc::new(RejectTitle {
            bad: "T37",
            mock: MockHttp::default(),
            accepted: AtomicUsize::new(0),
        });
        let (_e, sh, mut s) = engine_with(http.clone(), true);
        queue_n(&sh.store, 120);
        drive(&mut s, 12);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 0);
        assert_eq!(http.accepted.load(Ordering::SeqCst), 119);
        // 3 batches + ~2·log2(50) bisect requests; never a burst.
        let n = http.mock.count();
        assert!(n <= 16, "çok fazla istek: {n}");
        // The bad row is in the first batch at a deterministic position; repeat runs
        // give the same request count (state lives in the sender, nothing interrupts it).
        let http2 = Arc::new(RejectTitle {
            bad: "T37",
            mock: MockHttp::default(),
            accepted: AtomicUsize::new(0),
        });
        let (_e2, sh2, mut s2) = engine_with(http2.clone(), true);
        queue_n(&sh2.store, 120);
        s2.drain();
        // Interleave wakes/targets between single steps: progress is unaffected.
        let mut steps = 0;
        while s2.step(12) {
            s2.handle(Ctl::Wake);
            steps += 1;
            assert!(steps < 100);
        }
        assert_eq!(http2.mock.count(), n);
        assert_eq!(sh2.store.scrobble_pending(PROVIDER_LB), 0);
    }

    #[test]
    fn stale_response_for_old_account_never_touches_new_accounts_rows() {
        let http = Arc::new(MockHttp::default());
        let (_e, sh, mut s) = engine(http.clone(), true);
        s.drain(); // target = ali
        queue_n(&sh.store, 2);
        let payload = serde_json::to_string(&listen("B", 1)).unwrap();
        sh.store
            .scrobble_enqueue(PROVIDER_LB, "bob", &payload, 1)
            .unwrap();
        // Bob's row carries an old persisted deferral from an earlier session.
        sh.store
            .scrobble_defer_provider(PROVIDER_LB, "bob", 99_999)
            .unwrap();
        // The user switches to bob while ali's request is in flight: Target(bob) is queued
        // but the in-flight step still uses ali's snapshot and gets a Retry.
        s.handle(Ctl::Target(None)); // keep a Some->Some switch below explicit
        s.handle(Ctl::Target(Some(Target {
            account: "ali".into(),
            cred: Cred::Lb { token: "A".into() },
        })));
        http.push_err();
        assert!(s.step(10));
        // Only ali's rows are deferred.
        assert!(
            sh.store
                .scrobble_due(PROVIDER_LB, "ali", 11, 50)
                .unwrap()
                .is_empty()
        );
        // Switching to bob clears bob's persisted deferral and the in-memory one.
        s.handle(Ctl::Target(Some(Target {
            account: "bob".into(),
            cred: Cred::Lb { token: "B".into() },
        })));
        assert_eq!(s.defer_until, 0);
        assert_eq!(drive(&mut s, 11), 1);
        assert_eq!(http.count(), 2);
        assert!(json_body(http.req(1)).contains("\"track_name\":\"B\""));
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 2);
    }

    #[test]
    fn single_request_when_queue_sends_once() {
        let http = Arc::new(MockHttp::default());
        let (_e, sh, mut s) = engine(http.clone(), true);
        queue_n(&sh.store, 3);
        drive(&mut s, 1);
        assert_eq!(http.count(), 1);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 0);
    }

    #[test]
    fn systematic_rejection_defers_instead_of_draining_queue() {
        let http = Arc::new(MockHttp::default());
        let (_e, sh, mut s) = engine(http.clone(), true);
        queue_n(&sh.store, 50);
        for _ in 0..100 {
            http.push(400, "{}");
        }
        drive(&mut s, 100);
        // Stopped after SYSTEMATIC_REJECTS drops; the rest survives and is deferred.
        let left = sh.store.scrobble_pending(PROVIDER_LB);
        assert_eq!(left, 50 - SYSTEMATIC_REJECTS as usize);
        assert!(s.defer_until > 101);
        // The deferral is persisted in the rows (a restart does not bypass it).
        assert!(
            sh.store
                .scrobble_due(PROVIDER_LB, &lb_acct(), 101, 50)
                .unwrap()
                .is_empty()
        );
        // During the deferral nothing is sent or deleted.
        let count = http.count();
        drive(&mut s, 200);
        assert_eq!(http.count(), count);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), left);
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
            Duration::ZERO,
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

    /// Okumaları sayan, her okumada verilen hatayı döndüren depo.
    struct FailingSecrets {
        inner: MemorySecrets,
        err: SecretError,
        reads: AtomicUsize,
    }
    impl FailingSecrets {
        fn new(err: SecretError) -> Self {
            Self {
                inner: MemorySecrets::default(),
                err,
                reads: AtomicUsize::new(0),
            }
        }
    }
    impl SecretStore for FailingSecrets {
        fn get(&self, a: &str) -> Option<String> {
            self.inner.get(a)
        }
        fn get_checked(&self, _: &str) -> Result<Option<String>, SecretError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Err(self.err)
        }
        fn set(&self, a: &str, v: &str) -> Result<(), String> {
            self.inner.set(a, v)
        }
        fn delete(&self, a: &str) {
            self.inner.delete(a)
        }
        fn delete_checked(&self, _: &str) -> Result<(), SecretError> {
            Err(self.err)
        }
    }

    #[test]
    fn failed_disconnect_preserves_both_accounts_and_queues() {
        let store = Store::open_in_memory().unwrap();
        let svc = Integrations::start_with(
            store.clone(),
            Arc::new(MockHttp::default()),
            Arc::new(FailingSecrets::new(SecretError::Denied)),
            Arc::new(NoDiscord),
            Duration::ZERO,
        );
        for (provider, key) in [
            (PROVIDER_LB, keys::LISTENBRAINZ_USER),
            (PROVIDER_LF, keys::LASTFM_USER),
        ] {
            store.set(key, &"ali".to_string()).unwrap();
            store.scrobble_enqueue(provider, "ali", "{}", 1).unwrap();
        }
        assert_eq!(svc.clear_listenbrainz(), Err(SecretError::Denied));
        assert_eq!(svc.clear_lastfm_session(), Err(SecretError::Denied));
        for (provider, key) in [
            (PROVIDER_LB, keys::LISTENBRAINZ_USER),
            (PROVIDER_LF, keys::LASTFM_USER),
        ] {
            assert_eq!(store.get::<String>(key).unwrap(), "ali");
            assert_eq!(store.scrobble_pending(provider), 1);
        }
    }

    #[test]
    fn keyring_read_error_keeps_queue_and_credentials() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh, _s) = engine(http.clone(), true);
        queue_n(&sh.store, 3);
        let before = e.creds.lb.clone();
        assert!(before.is_some());
        // Swap in a failing store: load_creds must not wipe creds or rows.
        e.sh = Arc::new(Shared::new(
            sh.store.clone(),
            http,
            Arc::new(FailingSecrets::new(SecretError::Unavailable)),
        ));
        e.load_creds();
        assert_eq!(e.creds.lb, before);
        assert_eq!(sh.store.scrobble_pending(PROVIDER_LB), 3);
    }

    #[test]
    fn transient_keyring_errors_back_off_exponentially() {
        let mut d = CREDS_RETRY;
        let mut seq = vec![d.as_secs()];
        for _ in 0..10 {
            d = next_creds_backoff(d);
            seq.push(d.as_secs());
        }
        assert_eq!(seq, [5, 10, 20, 40, 80, 160, 320, 600, 600, 600, 600]);
        let http = Arc::new(MockHttp::default());
        let secrets = Arc::new(FailingSecrets::new(SecretError::Unavailable));
        let sh = Arc::new(Shared::new(lb_store(true), http, secrets.clone()));
        let (_tx, rx) = unbounded::<Msg>();
        let mut e = Engine::new(sh, None, rx, vec![]);
        // First retry in ~5 s, the next one in ~10 s.
        let t = e.creds_retry_at.unwrap();
        assert!(t > Instant::now() + Duration::from_secs(4));
        assert!(t <= Instant::now() + Duration::from_secs(5));
        e.load_creds();
        let t = e.creds_retry_at.unwrap();
        assert!(t > Instant::now() + Duration::from_secs(9));
        // Not due yet: tick does not read the keyring.
        let reads = secrets.reads.load(Ordering::SeqCst);
        e.tick(1);
        assert_eq!(secrets.reads.load(Ordering::SeqCst), reads);
    }

    #[test]
    fn denied_keyring_read_is_not_retried_until_user_acts() {
        let http = Arc::new(MockHttp::default());
        let secrets = Arc::new(FailingSecrets::new(SecretError::Denied));
        let sh = Arc::new(Shared::new(lb_store(true), http, secrets.clone()));
        let (_tx, rx) = unbounded::<Msg>();
        let mut e = Engine::new(sh.clone(), None, rx, vec![]);
        assert!(e.creds_retry_at.is_none());
        // Exactly one read per pass: after a denial nothing else is read (no more prompts).
        let reads = secrets.reads.load(Ordering::SeqCst);
        assert_eq!(reads, 1);
        assert_eq!(e.lf_err, Some(SecretError::Denied));
        // However long we wait, no further reads (no repeated OS prompt).
        e.creds_backoff = Duration::ZERO;
        for i in 0..50 {
            e.tick(10 + i);
        }
        assert_eq!(secrets.reads.load(Ordering::SeqCst), reads);
        let st = sh.cached.lock().unwrap().clone().unwrap();
        assert!(st.lb.message.contains("reddedildi"), "{}", st.lb.message);
        // A settings action (refresh/set/clear -> Wake) reads exactly once more.
        e.on_wake(100);
        let after = secrets.reads.load(Ordering::SeqCst);
        assert_eq!(after, 2 * reads);
        e.tick(200);
        assert_eq!(secrets.reads.load(Ordering::SeqCst), after);
    }

    #[test]
    fn startup_keyring_error_queues_under_pending_owner_and_recovers() {
        let http = Arc::new(MockHttp::default());
        let store = lb_store(true);
        let failing = Arc::new(Shared::new(
            store.clone(),
            http.clone(),
            Arc::new(FailingSecrets::new(SecretError::Unavailable)),
        ));
        let (link, mut s) = lb_sender(&failing, http.clone());
        let (_tx, rx) = unbounded::<Msg>();
        let mut e = Engine::new(failing, None, rx, vec![link]);
        assert!(e.lb_err.is_some() && e.creds.lb.is_none());
        e.enqueue(&listen("T", 7), 10);
        drive(&mut s, 10);
        assert_eq!(store.scrobble_pending(PROVIDER_LB), 1);
        assert_eq!(http.count(), 0);
        // Keyring recovers: identity loads, the queued listen is sent, nothing lost.
        e.sh = Arc::new(Shared::new(store.clone(), http.clone(), token_secrets()));
        e.load_creds();
        assert!(e.lb_err.is_none());
        drive(&mut s, 11);
        assert_eq!(http.count(), 1);
        assert_eq!(store.scrobble_pending(PROVIDER_LB), 0);
    }

    #[test]
    fn orphan_rows_are_dropped_only_with_a_confirmed_user() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh, _s) = engine(http, true);
        sh.store.scrobble_enqueue(PROVIDER_LB, "", "{}", 1).unwrap();
        sh.store
            .scrobble_enqueue(PROVIDER_LB, "bob", "{}", 2)
            .unwrap();
        queue_n(&sh.store, 1);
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

    /// Records the start time of each request.
    #[derive(Default)]
    struct TimedHttp {
        mock: MockHttp,
        at: Mutex<Vec<Instant>>,
        delay: Duration,
    }
    impl HttpClient for TimedHttp {
        fn send(
            &self,
            r: &crate::http::HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
            self.at.lock().unwrap().push(Instant::now());
            let res = self.mock.send(r);
            std::thread::sleep(self.delay);
            res
        }
    }

    #[test]
    fn position_flood_does_not_starve_paced_backlog() {
        // File database: the sender reads the queue over its own connection.
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("flowy.db")).unwrap();
        store.set(keys::LISTENBRAINZ_ENABLED, &true).unwrap();
        store
            .set(keys::LISTENBRAINZ_USER, &"ali".to_string())
            .unwrap();
        queue_n(&store, 500);
        let pace = Duration::from_millis(30);
        let http = Arc::new(TimedHttp::default());
        let svc = Integrations::start_with(
            store.clone(),
            http.clone(),
            token_secrets(),
            Arc::new(NoDiscord),
            pace,
        );
        svc.feed(&CoreEvent::NowPlaying(np(
            Some(track("z", Some(600_000))),
            PlaybackState::Playing,
            false,
        )));
        // Position every 3 ms = 10 per pacing interval, like 100 ms against 1 s in the app.
        let t0 = Instant::now();
        let mut i = 0u64;
        while store.scrobble_pending(PROVIDER_LB) > 0 && t0.elapsed() < Duration::from_secs(10) {
            svc.feed(&CoreEvent::Position {
                ms: i * 100,
                duration_ms: Some(600_000),
            });
            i += 1;
            std::thread::sleep(Duration::from_millis(3));
        }
        let elapsed = t0.elapsed();
        drop(svc);
        assert_eq!(store.scrobble_pending(PROVIDER_LB), 0, "kuyruk boşalmadı");
        let bodies: Vec<String> = (0..http.mock.count())
            .map(|k| json_body(http.mock.req(k)))
            .collect();
        let imports = bodies.iter().filter(|b| b.contains("\"import\"")).count();
        assert_eq!(imports, 10);
        assert!(bodies.iter().any(|b| b.contains("playing_now")));
        let at = http.at.lock().unwrap().clone();
        for w in at.windows(2) {
            assert!(w[1] - w[0] >= pace, "aralık çok kısa: {:?}", w[1] - w[0]);
        }
        assert!(i > 10, "sel yeterince yoğun değildi: {i}");
        assert!(elapsed >= pace * 9);
    }

    #[test]
    fn lastfm_is_not_starved_by_listenbrainz_backlog() {
        let store = lb_store(true);
        store.set(keys::LASTFM_ENABLED, &true).unwrap();
        store.set(keys::LASTFM_API_KEY, &"key".to_string()).unwrap();
        store.set(keys::LASTFM_USER, &"ayse".to_string()).unwrap();
        queue_n(&store, 500);
        let payload = serde_json::to_string(&listen("L", 1)).unwrap();
        for i in 0..3 {
            store
                .scrobble_enqueue(PROVIDER_LF, "ayse", &payload, i)
                .unwrap();
        }
        let secrets = token_secrets();
        secrets.set(ACCOUNT_LASTFM_SECRET, "S").unwrap();
        secrets.set(ACCOUNT_LASTFM_SESSION, "SK").unwrap();
        let http = Arc::new(TimedHttp::default());
        let svc = Integrations::start_with(
            store.clone(),
            http,
            secrets,
            Arc::new(NoDiscord),
            Duration::from_millis(30),
        );
        let t0 = Instant::now();
        while store.scrobble_pending(PROVIDER_LF) > 0 && t0.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let lb_left = store.scrobble_pending(PROVIDER_LB);
        drop(svc);
        assert_eq!(store.scrobble_pending(PROVIDER_LF), 0);
        assert!(
            lb_left > 0,
            "Last.fm, ListenBrainz birikimi bitene kadar bekledi"
        );
    }

    #[test]
    fn now_playing_is_sent_quickly_during_long_backlog() {
        let http = Arc::new(TimedHttp {
            delay: Duration::from_millis(40),
            ..Default::default()
        });
        let store = lb_store(true);
        queue_n(&store, 5000);
        let svc = Integrations::start_with(
            store,
            http.clone(),
            token_secrets(),
            Arc::new(NoDiscord),
            Duration::ZERO,
        );
        std::thread::sleep(Duration::from_millis(100));
        let t0 = Instant::now();
        svc.feed(&CoreEvent::NowPlaying(np(
            Some(track("z", Some(200_000))),
            PlaybackState::Playing,
            false,
        )));
        let mut seen = false;
        while t0.elapsed() < Duration::from_secs(3) {
            let n = http.mock.count();
            seen = (0..n).any(|i| json_body(http.mock.req(i)).contains("playing_now"));
            if seen {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(svc);
        assert!(seen, "NowPlaying 3 sn içinde gönderilmedi");
    }

    #[test]
    fn shutdown_is_bounded_while_a_request_hangs() {
        let http = Arc::new(TimedHttp {
            delay: Duration::from_secs(4),
            ..Default::default()
        });
        let store = lb_store(true);
        queue_n(&store, 3);
        let svc = Integrations::start_with(
            store,
            http.clone(),
            token_secrets(),
            Arc::new(NoDiscord),
            Duration::ZERO,
        );
        let t0 = Instant::now();
        while http.mock.count() == 0 && t0.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(http.mock.count(), 1);
        let t = Instant::now();
        drop(svc);
        assert!(
            t.elapsed() < Duration::from_millis(2500),
            "{:?}",
            t.elapsed()
        );
    }

    #[test]
    fn discord_presence_follows_playback_and_settings() {
        let http = Arc::new(MockHttp::default());
        let (mut e, sh, _s) = engine(http, false);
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
        let (mut e, sh, _s) = engine(http, false);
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
        // Yerleşik kimlik varken varsayılan açıktır; testte açıkça kapalı başlatılır.
        store.set(keys::DISCORD_ENABLED, &false).unwrap();
        let svc = Integrations::start_with(
            store.clone(),
            http,
            Arc::new(MemorySecrets::default()),
            Arc::new(NoDiscord),
            Duration::ZERO,
        );
        let st = svc.status();
        assert_eq!(st.listenbrainz.state, LinkState::Disabled);
        assert_eq!(st.discord.state, DiscordLink::Disabled);
        store.set(keys::LASTFM_ENABLED, &true).unwrap();
        store.set(keys::DISCORD_ENABLED, &true).unwrap();
        store.set(keys::DISCORD_APP_ID, &"abc".to_string()).unwrap();
        let st = wait_status(&svc, |s| s.lastfm.state == LinkState::NotConfigured);
        assert_eq!(st.lastfm.state, LinkState::NotConfigured);
        assert!(st.lastfm.message.contains("yapılandırılmadı"));
        assert_eq!(st.discord.state, DiscordLink::NotConfigured);
    }

    #[test]
    fn status_reports_linked_and_keys_even_when_disabled() {
        let http = Arc::new(MockHttp::default());
        let store = Store::open_in_memory().unwrap();
        store.set(keys::DISCORD_ENABLED, &false).unwrap();
        // Kullanıcı adı ayarda kalmış ama Last.fm oturumu (anahtar deposunda) yok.
        store
            .set(keys::LASTFM_API_KEY, &"abcdef0123456789".to_string())
            .unwrap();
        store.set(keys::LASTFM_USER, &"ali".to_string()).unwrap();
        let secrets = Arc::new(MemorySecrets::default());
        secrets.set(ACCOUNT_LISTENBRAINZ, "tok").unwrap();
        store
            .set(keys::LISTENBRAINZ_USER, &"ali".to_string())
            .unwrap();
        let svc =
            Integrations::start_with(store, http, secrets, Arc::new(NoDiscord), Duration::ZERO);
        let st = wait_status(&svc, |s| s.published && s.listenbrainz.linked);
        assert!(st.listenbrainz.linked && st.listenbrainz.keys_ok);
        assert_eq!(st.listenbrainz.state, LinkState::Disabled);
        // Gizli anahtar yok: anahtarlar eksik, oturum yok (kullanıcı adı bunu değiştirmez).
        assert!(!st.lastfm.linked && !st.lastfm.keys_ok);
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
            Duration::ZERO,
        );
        assert!(svc.lastfm_begin_auth().is_err());
        assert_eq!(http.count(), 0);
        svc.set_lastfm_credentials("key", "secret").unwrap();
        http.push(200, r#"{"token":"t"}"#);
        let r = svc.lastfm_begin_auth().unwrap();
        assert!(r.url.contains("token=t"));
    }
}
