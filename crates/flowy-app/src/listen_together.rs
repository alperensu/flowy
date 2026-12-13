//! Discord davetleri ve anlık oynatma eşitlemesi. Ağ çağrıları arayüzü bekletmez.

mod live;

use std::cell::RefCell;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use flowy_audio::PlaybackState;
use flowy_core::{AppCommand, CoreEvent, track_key};
use flowy_integrations::{Integrations, Party, deep_link::RELAY_ORIGIN};
use flowy_plugin_api::Track;
use rand::{TryRngCore, rngs::OsRng};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Timer, TimerMode};

use crate::bridge::{self, with_shell};
use crate::connections::integrations;
use crate::pages::controller::with_pages;
use crate::{AppState, AppWindow, ConnectionsState, SettingsState};

/// Dinleyen yokken en seyrek nabız: oturum satırını canlı tutar ve "Katıl" için ilk durumu verir.
/// Sunucu satırı 120 sn sonra siler; nabız bunun yarısıdır.
const HEARTBEAT: Duration = Duration::from_secs(60);
/// Dinleyen varken en seyrek yayın (değişiklikler ayrıca hemen yayınlanır). Konuk konumu
/// ekstrapole ettiği için sıklık yalnız kaymayı sınırlar.
const LISTENER_PUBLISH: Duration = Duration::from_secs(15);
/// Dinleyen yokken "dinleyen var mı" yoklaması (yalnız okuma; yazma bütçesi harcamaz).
const PROBE: Duration = Duration::from_secs(10);
/// İzinsiz kalma ya da hata sonrası ev sahibinin yeniden denemeden önce bekleyeceği süre.
const RETRY_DELAY: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_secs(2);
/// Bağlantı kesikliği: yanıt alınamadan geçebilecek en uzun süre.
const STALE: Duration = Duration::from_secs(18);
/// Katılırken ilk örnek en çok bir nabız (60 sn) eski olabilir; dinleyen görülene kadar bu kadar
/// yaşlı örnek kabul edilir.
const JOIN_SAMPLE_AGE: Duration = Duration::from_secs(90);
/// İlk taze örnekten sonra ev sahibi `LISTENER_PUBLISH` ile yazar; bundan eski örnek ev sahibinin
/// koptuğu demektir.
const ACTIVE_SAMPLE_AGE: Duration = Duration::from_secs(40);
/// Bir örneğin "taze" (ev sahibi dinleyen kipine geçti) sayılacağı yaş.
const FRESH_SAMPLE_AGE: Duration = Duration::from_secs(20);
/// Katılma daveti, ayarlar henüz yüklenmediği için izinsiz görünüyorsa bu kadar beklenir.
const INVITE_HOLD: Duration = Duration::from_secs(10);
/// Yayın hatasından (ağ, 5xx) sonra ev sahibinin en erken yeniden deneyeceği an (sıkı döngü olmasın).
const PUBLISH_RETRY: Duration = Duration::from_secs(5);
/// Hız sınırında (429) bekleme: Retry-After bu aralığa sıkıştırılır; oturum TTL'si 120 sn.
const PUBLISH_RETRY_MAX: Duration = Duration::from_secs(60);
/// Discord gizli sırrı (join secret) en çok bu kadar karakter olabilir.
const SECRET_MAX: usize = 128;
const MAX_POSITION: u64 = 86_400_000;
const DRIFT_MS: u64 = 1_500;
/// Konuğun şarkıyı yüklemesi için her denemeden sonra beklenen süreler; en çok 3 deneme.
const LOAD_WAITS: [Duration; 3] = [
    Duration::from_secs(8),
    Duration::from_secs(15),
    Duration::from_secs(25),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Snapshot {
    track: String,
    position: u64,
    playing: bool,
    timestamp: i64,
}

#[derive(Debug, Deserialize)]
struct Remote {
    #[serde(flatten)]
    playback: Snapshot,
    now: i64,
}

impl Remote {
    fn age(&self) -> u64 {
        self.now.saturating_sub(self.playback.timestamp).max(0) as u64
    }

    fn valid(&self) -> bool {
        flowy_core::is_video_id(&self.playback.track)
            && self.playback.position <= MAX_POSITION
            && self.playback.timestamp > 0
            && self.playback.timestamp <= self.now
    }

    fn position_at(&self, elapsed_ms: u64, duration: Option<u64>) -> u64 {
        let elapsed = if self.playback.playing {
            self.age().saturating_add(elapsed_ms)
        } else {
            0
        };
        self.playback
            .position
            .saturating_add(elapsed)
            .min(duration.unwrap_or(MAX_POSITION))
    }
}

fn correction(local: u64, wanted: u64) -> Option<u64> {
    (local.abs_diff(wanted) > DRIFT_MS).then_some(wanted)
}

fn random_id() -> Option<String> {
    let mut bytes = [0; 16];
    OsRng.try_fill_bytes(&mut bytes).ok()?;
    Some(format!("{:032x}", u128::from_be_bytes(bytes)))
}

fn valid_session(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn display_name(name: &str) -> String {
    name.chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(20)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Discord davet sırrı: `<oturum>.<konuk anahtarı>.<ad>`. Oturum kimliği herkese açıktır (Zengin
/// Varlık); konuk anahtarı yalnız davet sırrında taşındığı için dinleyen işaretini ancak Katıl'a basan
/// konuk yazabilir. Ad son alandır ve boş olabilir.
fn join_secret(id: &str, guest: &str, name: &str) -> String {
    let head = format!("{id}.{guest}.");
    let room = SECRET_MAX - head.len();
    let mut nick = display_name(name);
    while nick.len() > room {
        nick.pop();
    }
    format!("{head}{nick}")
}

#[derive(Clone)]
struct Invite {
    id: String,
    guest: String,
    friend: String,
}

impl Invite {
    fn parse(secret: &str) -> Option<Self> {
        if secret.len() > SECRET_MAX {
            return None;
        }
        let (id, rest) = secret.split_once('.')?;
        let (guest, friend) = rest.split_once('.')?;
        if !valid_session(id) || !valid_session(guest) {
            return None;
        }
        Some(Self {
            id: id.into(),
            guest: guest.into(),
            friend: display_name(friend),
        })
    }

    fn label(&self) -> String {
        if self.friend.is_empty() {
            "Arkadaşınla birlikte dinliyorsun".into()
        } else {
            format!("{} ile birlikte dinliyorsun", self.friend)
        }
    }
}

struct Host {
    id: String,
    token: String,
    /// Konuğun "dinleyen" işaretini yazmak için davet sırrında taşınan anahtar.
    guest: String,
    /// Son BAŞARILI yayın (sunucu kabul etti). Başarısız ya da uçuştaki yayın burada yer almaz.
    last: Option<(Snapshot, Instant)>,
    /// Uçuştaki yayının durumu ve anı; yanıt 204 ise `last` olur.
    sent: Option<(Snapshot, Instant)>,
    /// Bu ana kadar yeniden yayın yok (hata ya da 429 geri çekilmesi).
    retry_at: Option<Instant>,
    in_flight: bool,
    party: Option<Party>,
    /// Sunucu, son yazmada son ~30 sn içinde bir konuğun okuduğunu bildirdi.
    listeners: bool,
    last_probe: Option<Instant>,
    probe_in_flight: bool,
    /// Dinleyen yeni görüldü: bir sonraki yayın hemen yapılır.
    force: bool,
}

impl Host {
    fn new() -> Option<Self> {
        Some(Self {
            id: random_id()?,
            token: random_id()?,
            guest: random_id()?,
            last: None,
            sent: None,
            retry_at: None,
            in_flight: false,
            party: None,
            listeners: false,
            last_probe: None,
            probe_in_flight: false,
            force: false,
        })
    }

    /// Yayın zamanı mı? Dinleyen yokken yalnız ilk yayın (oturumu ve "Katıl"ı kurar) ve en çok
    /// dakikada bir nabız; dinleyen varken değişiklikte ya da `LISTENER_PUBLISH` aralığında.
    fn publish_due(&self, state: &Snapshot, now: Instant) -> bool {
        if self.in_flight || self.retry_at.is_some_and(|at| now < at) {
            return false;
        }
        let Some((old, at)) = &self.last else {
            return true;
        };
        let elapsed = now.saturating_duration_since(*at);
        if !self.listeners {
            return elapsed >= HEARTBEAT;
        }
        let expected = if old.playing {
            old.position.saturating_add(elapsed.as_millis() as u64)
        } else {
            old.position
        };
        self.force
            || elapsed >= LISTENER_PUBLISH
            || old.track != state.track
            || old.playing != state.playing
            || expected.abs_diff(state.position) > 1_000
    }

    /// Dinleyen yokken oturum kurulduktan sonra periyodik "dinleyen var mı" yoklaması.
    fn probe_due(&self, now: Instant) -> bool {
        !self.listeners
            && !self.in_flight
            && !self.probe_in_flight
            && self.party.is_some()
            && self
                .last_probe
                .is_none_or(|at| now.saturating_duration_since(at) >= PROBE)
    }
}

/// Konuğun şarkı yükleme denemeleri: her denemeden sonra yerel parçanın uzak parçaya dönmesi
/// beklenir; süre dolunca (artan bekleme) yeniden denenir, en çok 3 deneme.
#[derive(Default)]
struct LoadRetry {
    track: String,
    attempts: usize,
    last: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
enum LoadStep {
    /// Önceki deneme hâlâ yükleniyor olabilir.
    Wait,
    Load,
    GiveUp,
}

impl LoadRetry {
    fn step(&mut self, track: &str, now: Instant) -> LoadStep {
        if self.track != track {
            *self = Self {
                track: track.into(),
                ..Self::default()
            };
        }
        match self.last {
            // Çözümleme sürüyor ya da PlayTrackAt henüz gönderilmedi: bekle.
            None if self.attempts > 0 => LoadStep::Wait,
            None => {
                self.attempts += 1;
                LoadStep::Load
            }
            Some(last) => {
                let wait = LOAD_WAITS[self.attempts.saturating_sub(1).min(LOAD_WAITS.len() - 1)];
                if now.saturating_duration_since(last) < wait {
                    return LoadStep::Wait;
                }
                if self.attempts >= LOAD_WAITS.len() {
                    return LoadStep::GiveUp;
                }
                self.attempts += 1;
                self.last = None;
                LoadStep::Load
            }
        }
    }

    /// Bekleme, PlayTrackAt gönderildiği anda başlar (çözümleme süresi beklemeden yemez).
    fn dispatched(&mut self, now: Instant) {
        self.last = Some(now);
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

struct Guest {
    invite: Invite,
    revision: u64,
    last_seen: Instant,
    last_poll: Option<Instant>,
    in_flight: bool,
    latest: Option<(Remote, Instant, u64)>,
    resolving: Option<String>,
    retry: LoadRetry,
    applied_sample: Option<Instant>,
    /// Ev sahibinin dinleyen kipine geçtiği (taze örnek) görüldü.
    fresh_seen: bool,
}

impl Guest {
    fn new(invite: Invite, revision: u64, now: Instant) -> Self {
        Self {
            invite,
            revision,
            last_seen: now,
            last_poll: None,
            in_flight: false,
            latest: None,
            resolving: None,
            retry: LoadRetry::default(),
            applied_sample: None,
            fresh_seen: false,
        }
    }

    fn poll_due(&self, now: Instant) -> bool {
        !self.in_flight
            && self
                .last_poll
                .is_none_or(|at| now.saturating_duration_since(at) >= POLL)
    }

    fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_seen) >= STALE
    }

    /// Örnek kabul edilir mi? Katılırken (dinleyen kipi henüz görülmedi) en çok bir nabız yaşında
    /// olabilir; ev sahibi dinleyen kipine geçince çok daha sıkı.
    fn sample_ok(&self, age_ms: u64) -> bool {
        let limit = if self.fresh_seen {
            ACTIVE_SAMPLE_AGE
        } else {
            JOIN_SAMPLE_AGE
        };
        age_ms < limit.as_millis() as u64
    }

    fn current(&self, revision: u64, track: &str) -> bool {
        self.revision == revision
            && self
                .latest
                .as_ref()
                .is_some_and(|(s, _, _)| s.playback.track == track)
    }
}

#[derive(Serialize)]
struct PublishBody<'a> {
    #[serde(flatten)]
    playback: &'a Snapshot,
    konuk: &'a str,
}

enum Request {
    Publish {
        id: String,
        token: String,
        guest: String,
        playback: Snapshot,
    },
    End {
        id: String,
        token: String,
    },
    Read {
        id: String,
        guest: String,
        revision: u64,
    },
    /// Ev sahibinin "dinleyen var mı" yoklaması (yalnız okuma).
    Probe {
        id: String,
    },
    Stop(Sender<()>),
}

enum Reply {
    Published {
        id: String,
        status: Option<u16>,
        listeners: bool,
        retry_after: Option<u64>,
    },
    Probed {
        id: String,
        listeners: Option<bool>,
    },
    State {
        revision: u64,
        result: ReadResult,
    },
}

enum ReadResult {
    Missing,
    Unavailable,
    Active(Remote, u64),
}

fn relay(requests: Receiver<Request>, replies: Sender<Reply>) {
    let client = Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(4))
        .build()
        .ok();
    while let Ok(request) = requests.recv() {
        let reply = match request {
            Request::Publish {
                id,
                token,
                guest,
                playback,
            } => {
                let response = client.as_ref().and_then(|c| {
                    c.post(format!("{RELAY_ORIGIN}/v1/oturum/{id}"))
                        .bearer_auth(token)
                        .json(&PublishBody {
                            playback: &playback,
                            konuk: &guest,
                        })
                        .send()
                        .ok()
                });
                let listeners = response
                    .as_ref()
                    .is_some_and(|r| r.headers().get("x-dinleyen").is_some_and(|v| v == "1"));
                let retry_after = response.as_ref().and_then(|r| {
                    r.headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok())
                });
                let status = response.map(|r| r.status().as_u16());
                Reply::Published {
                    id,
                    status,
                    listeners,
                    retry_after,
                }
            }
            Request::Probe { id } => {
                let listeners = client
                    .as_ref()
                    .and_then(|c| {
                        c.get(format!("{RELAY_ORIGIN}/v1/oturum/{id}/dinleyen"))
                            .send()
                            .ok()
                    })
                    .filter(|r| r.status().is_success())
                    .and_then(|r| {
                        use std::io::Read;
                        let mut bytes = Vec::new();
                        r.take(129).read_to_end(&mut bytes).ok()?;
                        serde_json::from_slice::<serde_json::Value>(&bytes).ok()
                    })
                    .and_then(|v| v["dinleyen"].as_bool());
                Reply::Probed { id, listeners }
            }
            Request::End { id, token } => {
                if let Some(c) = &client {
                    let _ = c
                        .post(format!("{RELAY_ORIGIN}/v1/oturum/{id}"))
                        .bearer_auth(token)
                        .json(&serde_json::json!({ "end": true }))
                        .send();
                }
                continue;
            }
            Request::Read {
                id,
                guest,
                revision,
            } => {
                let start = Instant::now();
                // Konuk anahtarıyla okuma: sunucu bunu dinleyen işareti olarak sayar.
                let response = client.as_ref().and_then(|c| {
                    c.get(format!("{RELAY_ORIGIN}/v1/oturum/{id}"))
                        .bearer_auth(guest)
                        .send()
                        .ok()
                });
                let result = match response {
                    Some(r) if r.status().as_u16() == 404 => ReadResult::Missing,
                    Some(r) if r.status().is_success() => {
                        use std::io::Read;
                        let mut bytes = Vec::new();
                        if r.take(513).read_to_end(&mut bytes).is_ok() && bytes.len() <= 512 {
                            match serde_json::from_slice::<Remote>(&bytes) {
                                Ok(data) if data.valid() => {
                                    ReadResult::Active(data, start.elapsed().as_millis() as u64 / 2)
                                }
                                _ => ReadResult::Unavailable,
                            }
                        } else {
                            ReadResult::Unavailable
                        }
                    }
                    _ => ReadResult::Unavailable,
                };
                Reply::State { revision, result }
            }
            Request::Stop(done) => {
                let _ = done.send(());
                return;
            }
        };
        let _ = replies.send(reply);
    }
}

#[derive(Default)]
struct Local {
    track: Option<Track>,
    position: u64,
    duration: Option<u64>,
    state: Option<PlaybackState>,
    private: bool,
    offline: bool,
}

impl Local {
    fn snapshot(&self) -> Option<Snapshot> {
        let track = self.track.as_ref()?;
        if track.provider != "ytmusic"
            || !flowy_core::is_video_id(&track.id)
            || !matches!(
                self.state,
                Some(PlaybackState::Playing | PlaybackState::Paused)
            )
        {
            return None;
        }
        Some(Snapshot {
            track: track.id.clone(),
            position: self.position.min(MAX_POSITION),
            playing: self.state == Some(PlaybackState::Playing),
            timestamp: flowy_store::unix_now_ms(),
        })
    }
}

struct Together {
    requests: Sender<Request>,
    replies: Receiver<Reply>,
    _timer: Timer,
    local: Local,
    host: Option<Host>,
    guest: Option<Guest>,
    revision: u64,
    next_host: Option<Instant>,
    /// Pencereyi gösterip öne alır (main.rs verir; birlikte dinleme daveti geldiğinde çağrılır).
    activate: fn(),
    /// Alınmış ama ayarlar yüklenmediği için henüz işlenmemiş davet ve alınma anı.
    pending_invite: Option<(Invite, Instant)>,
    /// Ayarlar arayüze en az bir kez yüklendi (ayar okunamadan davet reddedilmez).
    settings_loaded: bool,
}

/// Yayın yanıtının ev sahibi durumuna etkisi (saf: UI ve Discord'a dokunmaz).
#[derive(Debug, PartialEq, Eq)]
enum Published {
    /// Sunucu kabul etti: oturum hazır.
    Accepted,
    /// Geçici hata ya da hız sınırı: `retry_at` ile yeniden denenir.
    Retry,
    /// Oturum yazılamaz (403): ev sahibi kapanır, yeniden kurulur.
    Refused,
}

fn publish_retry_delay(retry_after: Option<u64>) -> Duration {
    retry_after.map_or(PUBLISH_RETRY, |s| {
        Duration::from_secs(s).clamp(PUBLISH_RETRY, PUBLISH_RETRY_MAX)
    })
}

fn record_publish(
    host: &mut Host,
    status: Option<u16>,
    listeners: bool,
    retry_after: Option<u64>,
    now: Instant,
) -> Published {
    host.in_flight = false;
    let sent = host.sent.take();
    match status {
        Some(204) => {
            // Son yayın yalnız sunucu kabul ettikten sonra sayılır; başarısız yazım ev sahibini
            // "yayınlandı" saymaz, böylece TTL'nin dolmadan yeniden denemesi yapılır.
            if let Some(at) = sent {
                host.last = Some(at);
            }
            host.listeners = listeners;
            host.retry_at = None;
            Published::Accepted
        }
        Some(403) => Published::Refused,
        Some(429) => {
            host.retry_at = Some(now + publish_retry_delay(retry_after));
            Published::Retry
        }
        _ => {
            host.retry_at = Some(now + PUBLISH_RETRY);
            Published::Retry
        }
    }
}

/// Bir davetin ne olacağı.
#[derive(Debug, PartialEq, Eq)]
enum InviteStep {
    /// Birlikte dinleme kullanılabilir: davete katıl.
    Join,
    /// Ayarlar henüz yüklenmemiş olabilir: en çok `INVITE_HOLD` kadar bekle.
    Hold,
    /// Ayarlar yüklü ve birlikte dinleme kullanılamıyor: hemen reddet, nedenini söyle.
    Refuse,
    /// Davet bekleme süresini aştı: artık katılmaz (sonradan açılınca kendiliğinden katılmaz).
    Stale,
}

fn invite_step(loaded: bool, permitted: bool, waited: Duration) -> InviteStep {
    if permitted {
        return if waited < INVITE_HOLD {
            InviteStep::Join
        } else {
            InviteStep::Stale
        };
    }
    if loaded || waited >= INVITE_HOLD {
        InviteStep::Refuse
    } else {
        InviteStep::Hold
    }
}

impl Together {
    fn stop_host(&mut self, integrations: Option<&Integrations>) {
        if let Some(host) = self.host.take() {
            if let Some(i) = integrations {
                i.set_discord_party(None);
            }
            if host.last.is_some() || host.in_flight {
                let _ = self.requests.send(Request::End {
                    id: host.id,
                    token: host.token,
                });
            }
        }
    }

    fn leave(&mut self, ui: &AppWindow) {
        self.guest = None;
        ui.global::<AppState>().set_listen_together("".into());
        self.next_host = Some(Instant::now() + RETRY_DELAY);
    }

    /// Davet reddedilirken gösterilen neden (birincil neden önce).
    fn refusal(&self, ui: &AppWindow) -> &'static str {
        let c = ui.global::<ConnectionsState>();
        if !c.get_discord_on() || !c.get_discord_listen_together() {
            "Birlikte dinleme kapalı. Ayarlar > Bağlantılar bölümünden açabilirsin."
        } else if self.local.private || ui.global::<SettingsState>().get_private_session() {
            "Gizli oturum açıkken birlikte dinleme kullanılamaz."
        } else {
            "Çevrimdışıyken birlikte dinleme kullanılamaz."
        }
    }

    fn permitted(&self, ui: &AppWindow) -> bool {
        let c = ui.global::<ConnectionsState>();
        c.get_discord_on()
            && c.get_discord_listen_together()
            && !ui.global::<SettingsState>().get_private_session()
            && !self.local.private
            && !self.local.offline
    }

    fn tick(&mut self, ui: &AppWindow, meta: Option<crate::meta::Meta>, now: Instant) {
        let integration = integrations();
        if let Some(invite) = integration
            .as_ref()
            .and_then(|i| i.take_discord_join())
            .and_then(|s| Invite::parse(&s))
        {
            self.pending_invite = Some((invite, now));
        }
        let permitted = self.permitted(ui);
        let mut invite = None;
        if let Some((pending, since)) = self.pending_invite.take() {
            match invite_step(
                self.settings_loaded,
                permitted,
                now.saturating_duration_since(since),
            ) {
                InviteStep::Join => {
                    // Pencere yalnız davet kabul edilecekken öne gelir (birlikte dinleme kapalıyken değil).
                    (self.activate)();
                    invite = Some(pending);
                }
                InviteStep::Hold => self.pending_invite = Some((pending, since)),
                InviteStep::Refuse => toast(self.refusal(ui)),
                InviteStep::Stale => {
                    toast("Katılma isteği zaman aşımına uğradı. Tekrar Katıl’a bas.");
                }
            }
        }
        if !permitted {
            self.stop_host(integration.as_deref());
            if self.guest.is_some() {
                self.leave(ui);
                toast("Birlikte dinleme sona erdi");
            }
            return;
        }
        if let Some(invite) = invite
            && self.host.as_ref().is_none_or(|host| host.id != invite.id)
        {
            self.stop_host(integration.as_deref());
            self.revision = self.revision.wrapping_add(1);
            self.guest = Some(Guest::new(invite, self.revision, now));
            ui.global::<AppState>()
                .set_listen_together("Birlikte dinlemeye bağlanılıyor…".into());
        }
        while let Ok(reply) = self.replies.try_recv() {
            self.reply(ui, integration.as_deref(), reply, now);
        }
        if let Some(guest) = &mut self.guest {
            if guest.expired(now) {
                self.leave(ui);
                toast("Arkadaşının bağlantısı kesildi. Birlikte dinleme sona erdi.");
                return;
            }
            if guest.poll_due(now) {
                guest.in_flight = self
                    .requests
                    .send(Request::Read {
                        id: guest.invite.id.clone(),
                        guest: guest.invite.guest.clone(),
                        revision: guest.revision,
                    })
                    .is_ok();
                guest.last_poll = Some(now);
            }
            if self.follow(meta, now) {
                self.leave(ui);
                toast("Arkadaşının şarkısı yüklenemedi. Birlikte dinleme sona erdi.");
            }
            return;
        }
        let state = integration
            .as_ref()
            .and_then(|i| i.discord_user())
            .and_then(|_| self.local.snapshot());
        let Some(state) = state else {
            self.stop_host(integration.as_deref());
            return;
        };
        if self.next_host.is_some_and(|at| now < at) {
            return;
        }
        if self.host.is_none() {
            self.host = Host::new();
        }
        let Some(host) = &mut self.host else { return };
        if host.publish_due(&state, now) {
            host.in_flight = self
                .requests
                .send(Request::Publish {
                    id: host.id.clone(),
                    token: host.token.clone(),
                    guest: host.guest.clone(),
                    playback: state.clone(),
                })
                .is_ok();
            // `last` yalnız başarılı yanıtta güncellenir (bkz. record_publish).
            host.sent = Some((state, now));
            host.force = false;
        } else if host.probe_due(now) {
            host.probe_in_flight = self
                .requests
                .send(Request::Probe {
                    id: host.id.clone(),
                })
                .is_ok();
            host.last_probe = Some(now);
        }
    }

    fn reply(
        &mut self,
        ui: &AppWindow,
        integration: Option<&Integrations>,
        response: Reply,
        now: Instant,
    ) {
        match response {
            Reply::Probed { id, listeners } => {
                let Some(host) = self.host.as_mut().filter(|h| h.id == id) else {
                    return;
                };
                host.probe_in_flight = false;
                if listeners == Some(true) {
                    host.listeners = true;
                    host.force = true;
                }
            }
            Reply::Published {
                id,
                status,
                listeners,
                retry_after,
            } => {
                let Some(host) = self.host.as_mut().filter(|h| h.id == id) else {
                    return;
                };
                match record_publish(host, status, listeners, retry_after, now) {
                    Published::Accepted => {
                        if host.party.is_none()
                            && let Some(i) = integration
                            && let Some(name) = i.discord_user()
                        {
                            let party = Party {
                                id: id.clone(),
                                join: join_secret(&id, &host.guest, &name),
                            };
                            host.party = Some(party.clone());
                            i.set_discord_party(Some(party));
                        }
                    }
                    Published::Refused => {
                        self.stop_host(integration);
                        self.next_host = Some(now + RETRY_DELAY);
                    }
                    Published::Retry => {
                        // Hız sınırında (429) "Katıl" kalır; diğer hatalarda davet geri çekilir.
                        if status != Some(429)
                            && host.party.take().is_some()
                            && let Some(i) = integration
                        {
                            i.set_discord_party(None);
                        }
                    }
                }
            }
            Reply::State { revision, result } => {
                let Some(guest) = self.guest.as_mut().filter(|g| g.revision == revision) else {
                    return;
                };
                guest.in_flight = false;
                match result {
                    ReadResult::Active(remote, latency) if guest.sample_ok(remote.age()) => {
                        if remote.age() < FRESH_SAMPLE_AGE.as_millis() as u64 {
                            guest.fresh_seen = true;
                        }
                        guest.last_seen = now;
                        guest.latest = Some((remote, now, latency));
                        ui.global::<AppState>()
                            .set_listen_together(guest.invite.label().into());
                    }
                    ReadResult::Missing | ReadResult::Active(..) => {
                        self.leave(ui);
                        toast("Arkadaşının oturumu sona erdi");
                    }
                    ReadResult::Unavailable => {}
                }
            }
        }
    }

    /// Konuğu ev sahibinin durumuna getirir. `true`: şarkı birkaç denemede de yüklenemedi, konuk
    /// oturumdan ayrılmalı.
    fn follow(&mut self, meta: Option<crate::meta::Meta>, now: Instant) -> bool {
        let Some(guest) = &mut self.guest else {
            return false;
        };
        let Some((remote, at, latency)) = &guest.latest else {
            return false;
        };
        if let Some(track) = self
            .local
            .track
            .as_ref()
            .filter(|t| t.provider == "ytmusic" && t.id == remote.playback.track)
        {
            guest.retry.reset();
            // Her ağ örneği en fazla bir düzeltme üretir; motor tekrar konum verene kadar beklenir.
            if self.local.state == Some(PlaybackState::Stopped) || guest.applied_sample == Some(*at)
            {
                return false;
            }
            guest.applied_sample = Some(*at);
            let target = remote.position_at(
                *latency + at.elapsed().as_millis() as u64,
                self.local.duration,
            );
            let ms = correction(self.local.position, target);
            let playing = remote.playback.playing;
            if ms.is_some() || (self.local.state == Some(PlaybackState::Playing)) != playing {
                with_shell(|sh| {
                    sh.send(AppCommand::SyncTrack {
                        key: track_key(track),
                        ms,
                        playing,
                    })
                });
            }
        } else if let Some(meta) = meta
            && guest.resolving.is_none()
        {
            // Yerel parça henüz ev sahibininki değil: yüklenmesi beklenir, artan beklemeyle en
            // çok 3 kez yeniden denenir (her deneme kuyruğu sıfırladığı için sık denenmez).
            match guest.retry.step(&remote.playback.track, now) {
                LoadStep::Wait => {}
                LoadStep::GiveUp => return true,
                LoadStep::Load => {
                    let id = remote.playback.track.clone();
                    let revision = guest.revision;
                    guest.resolving = Some(id.clone());
                    let yt = meta.yt.clone();
                    meta.spawn(async move {
                        let query = id.clone();
                        let track =
                            crate::meta::guarded(async move { yt.track_by_video_id(&query).await })
                                .await;
                        let _ = slint::invoke_from_event_loop(move || {
                            resolve(revision, &id, track.ok())
                        });
                    });
                }
            }
        }
        false
    }
}

thread_local! {
    static TOGETHER: RefCell<Option<(slint::Weak<AppWindow>, Together)>> = const { RefCell::new(None) };
}

fn with_together(f: impl FnOnce(&AppWindow, &mut Together)) {
    TOGETHER.with_borrow_mut(|slot| {
        if let Some((weak, state)) = slot
            && let Some(ui) = weak.upgrade()
        {
            f(&ui, state);
        }
    });
}

fn toast(text: &'static str) {
    bridge::post(move |sh| sh.show_toast(text));
}

fn resolve(revision: u64, id: &str, track: Option<Track>) {
    with_together(|ui, s| {
        let Some(guest) = s.guest.as_mut().filter(|g| g.revision == revision) else {
            return;
        };
        guest.resolving = None;
        if !guest.current(revision, id) {
            // Ev sahibi bu arada başka şarkıya geçti; sonuç bayat (yeniden denemenin sayacı sıfırlanır).
            guest.retry.reset();
            return;
        }
        let Some(track) = track else {
            s.leave(ui);
            toast("Arkadaşının şarkısı açılamadı");
            return;
        };
        let Some((remote, at, latency)) = &guest.latest else {
            return;
        };
        let ms = remote.position_at(
            *latency + at.elapsed().as_millis() as u64,
            track.duration_ms,
        );
        guest.applied_sample = Some(*at);
        let playing = remote.playback.playing;
        guest.retry.dispatched(Instant::now());
        with_shell(|sh| sh.send(AppCommand::PlayTrackAt { track, ms, playing }));
    });
}

pub fn install(ui: &AppWindow, activate: fn()) {
    let (tx, rx) = unbounded();
    let (send, recv) = unbounded();
    if std::thread::Builder::new()
        .name("flowy-listen-together".into())
        .spawn(move || relay(rx, send))
        .is_err()
    {
        return;
    }
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(250), || {
        let mut meta = None;
        with_pages(|p| meta = p.listen_together_meta());
        with_together(|ui, state| state.tick(ui, meta, Instant::now()));
    });
    TOGETHER.with_borrow_mut(|slot| {
        *slot = Some((
            ui.as_weak(),
            Together {
                requests: tx,
                replies: recv,
                _timer: timer,
                local: Local::default(),
                host: None,
                guest: None,
                revision: 0,
                next_host: None,
                activate,
                pending_invite: None,
                settings_loaded: false,
            },
        ));
    });
    ui.global::<AppState>().on_leave_listen_together(leave);
}

/// Ayarlar arayüze yüklendi (bkz. connections::reload): artık "ayar henüz yok" beklemesi gerekmez.
pub(crate) fn settings_loaded() {
    with_together(|_, state| state.settings_loaded = true);
}

pub fn leave() {
    with_together(|ui, state| {
        if state.guest.is_some() {
            state.leave(ui);
        }
    });
}

pub(crate) fn check_permission(ui: &AppWindow) {
    with_together(|_, state| {
        if !state.permitted(ui) {
            state.stop_host(integrations().as_deref());
            if state.guest.is_some() {
                state.leave(ui);
            }
        }
    });
}

pub fn shutdown() {
    TOGETHER.with_borrow_mut(|slot| {
        if let Some((_, mut state)) = slot.take() {
            state.stop_host(integrations().as_deref());
            let (tx, rx) = crossbeam_channel::bounded(1);
            let _ = state.requests.send(Request::Stop(tx));
            let _ = rx.recv_timeout(Duration::from_millis(800));
        }
    });
}

pub(crate) fn core_event(event: &CoreEvent) {
    with_together(|ui, state| {
        match event {
            CoreEvent::NowPlaying(now) => {
                if state.local.track.as_ref().map(track_key) != now.track.as_ref().map(track_key) {
                    state.local.position = 0;
                    state.local.duration = now.track.as_ref().and_then(|t| t.duration_ms);
                }
                state.local.track.clone_from(&now.track);
                state.local.state = Some(now.state);
                state.local.private = now.private_session;
            }
            CoreEvent::Position { ms, duration_ms } => {
                state.local.position = *ms;
                state.local.duration = *duration_ms;
            }
            CoreEvent::OfflineChanged(offline) => state.local.offline = *offline,
            _ => return,
        }
        if !state.permitted(ui) {
            state.stop_host(integrations().as_deref());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playback(playing: bool) -> Snapshot {
        Snapshot {
            track: "dQw4w9WgXcQ".into(),
            position: 6_000,
            playing,
            timestamp: 12_000,
        }
    }

    #[test]
    fn drift_projects_server_age_only_while_playing_and_clamps_to_duration() {
        let mut remote = Remote {
            playback: playback(true),
            now: 13_200,
        };
        assert_eq!(remote.position_at(300, None), 7_500);
        assert_eq!(remote.position_at(300, Some(7_000)), 7_000);
        remote.playback.playing = false;
        assert_eq!(remote.position_at(300, None), 6_000);
        assert_eq!(correction(4_600, 6_000), None, "1,4 sn sapma tolere edilir");
        assert_eq!(
            correction(4_000, 6_000),
            Some(6_000),
            "2 sn sapma düzeltilir (eşik 1,5 sn)"
        );
        assert_eq!(correction(8_001, 6_000), Some(6_000));
    }

    #[test]
    fn state_machine_keeps_one_request_and_ignores_stale_resolutions() {
        let now = Instant::now();
        let mut host = Host::new().unwrap();
        assert_ne!(host.id, host.token);
        assert!(valid_session(&host.id) && valid_session(&host.token));
        let playing = playback(true);
        // İlk yayın oturumu ve "Katıl"ı kurar.
        assert!(host.publish_due(&playing, now));
        host.last = Some((playing.clone(), now));
        assert!(!host.publish_due(&playing, now));
        host.in_flight = true;
        host.listeners = true;
        assert!(!host.publish_due(&playback(false), now + LISTENER_PUBLISH));
        host.in_flight = false;

        let invite = Invite::parse(&format!("{}.{}.Deniz", host.id, host.guest)).unwrap();
        let mut guest = Guest::new(invite, 1, now);
        assert!(guest.poll_due(now));
        guest.in_flight = true;
        assert!(!guest.poll_due(now + POLL));
        guest.latest = Some((
            Remote {
                playback: playing,
                now: 12_000,
            },
            now,
            0,
        ));
        assert!(guest.current(1, "dQw4w9WgXcQ"));
        assert!(!guest.current(2, "dQw4w9WgXcQ"));
        assert!(!guest.current(1, "abcdefghijk"));
        assert!(guest.expired(now + STALE));
    }

    fn published(host: &mut Host, state: &Snapshot, at: Instant, listeners: bool) {
        host.last = Some((state.clone(), at));
        host.listeners = listeners;
        host.force = false;
    }

    #[test]
    fn without_listeners_the_host_only_sends_a_slow_heartbeat() {
        let t0 = Instant::now();
        let mut host = Host::new().unwrap();
        let song = playback(true);
        assert!(host.publish_due(&song, t0), "ilk yayın oturumu kurar");
        published(&mut host, &song, t0, false);
        // Şarkı değişse, duraklatılsa ya da konum atlasa bile dinleyen yokken yayın yok.
        let other = Snapshot {
            track: "abcdefghijk".into(),
            ..playback(false)
        };
        for secs in [1, 5, 15, 30, 59] {
            let at = t0 + Duration::from_secs(secs);
            assert!(!host.publish_due(&other, at), "{secs} sn");
        }
        assert!(host.publish_due(&other, t0 + HEARTBEAT));
        // Nabız TTL'nin (120 sn) çok altında kalır.
        assert!(HEARTBEAT * 2 <= Duration::from_secs(120));
        // Oturum kurulmadan (parti yok) yoklama yapılmaz; kurulunca 10 sn'de bir.
        assert!(!host.probe_due(t0 + PROBE));
        host.party = Some(Party {
            id: host.id.clone(),
            join: format!("{}.Deniz", host.id),
        });
        // Oturum kurulur kurulmaz ilk yoklama hemen yapılır.
        assert!(host.probe_due(t0));
        host.last_probe = Some(t0);
        assert!(!host.probe_due(t0 + PROBE - Duration::from_millis(1)));
        assert!(host.probe_due(t0 + PROBE));
        host.probe_in_flight = true;
        assert!(!host.probe_due(t0 + PROBE * 3));
    }

    #[test]
    fn with_a_listener_the_host_publishes_changes_at_once_and_otherwise_every_15s() {
        let t0 = Instant::now();
        let mut host = Host::new().unwrap();
        let song = playback(true);
        published(&mut host, &song, t0, true);
        let later = t0 + Duration::from_secs(3);
        // Konum beklenen çizgide: yayın yok.
        let on_track = Snapshot {
            position: song.position + 3_000,
            ..song.clone()
        };
        assert!(!host.publish_due(&on_track, later));
        // Sıçrama, duraklatma ve şarkı değişimi hemen yayınlanır.
        let jumped = Snapshot {
            position: song.position + 30_000,
            ..song.clone()
        };
        assert!(host.publish_due(&jumped, later));
        assert!(host.publish_due(&playback(false), later));
        let other = Snapshot {
            track: "abcdefghijk".into(),
            ..song.clone()
        };
        assert!(host.publish_due(&other, later));
        // Değişiklik yoksa LISTENER_PUBLISH aralığı.
        let steady = |secs: u64| Snapshot {
            position: song.position + secs * 1000,
            ..song.clone()
        };
        assert!(!host.publish_due(&steady(14), t0 + Duration::from_secs(14)));
        assert!(host.publish_due(&steady(15), t0 + LISTENER_PUBLISH));
        // Yoklama dinleyeni bulunca bir sonraki tik hemen yayınlar; yayın başlayınca bayrak söner.
        let mut host = Host::new().unwrap();
        published(&mut host, &song, t0, false);
        assert!(!host.publish_due(&on_track, later));
        host.listeners = true;
        host.force = true;
        assert!(host.publish_due(&on_track, later));
        // Uçuştaki istek varken ikinci yayın yok.
        host.in_flight = true;
        assert!(!host.publish_due(&other, later));
    }

    #[test]
    fn guest_accepts_a_heartbeat_old_sample_only_while_joining() {
        let now = Instant::now();
        let invite =
            Invite::parse(&format!("{}.{}.Deniz", "a".repeat(32), "b".repeat(32))).unwrap();
        let mut guest = Guest::new(invite, 1, now);
        let sec = |s: u64| s * 1000;
        // Katılırken bir nabız (60 sn) eski örnek kabul edilir; 90 sn ve üstü edilmez.
        assert!(guest.sample_ok(sec(60)));
        assert!(!guest.sample_ok(sec(90)));
        // Ev sahibi dinleyen kipine geçince eşik daralır (ev sahibi koptu = hızlı fark).
        guest.fresh_seen = true;
        assert!(guest.sample_ok(sec(39)));
        assert!(!guest.sample_ok(sec(40)));
        assert!(HEARTBEAT < JOIN_SAMPLE_AGE);
        assert!(LISTENER_PUBLISH < ACTIVE_SAMPLE_AGE);
    }

    /// Yükleme denemesi: `step` Load döndüğünde yerel çağrı gerçekleşir; `dispatched` PlayTrackAt anı.
    fn load(retry: &mut LoadRetry, track: &str, at: Instant) -> LoadStep {
        let step = retry.step(track, at);
        if step == LoadStep::Load {
            retry.dispatched(at);
        }
        step
    }

    #[test]
    fn load_retries_wait_back_off_and_stop_after_three() {
        let t0 = Instant::now();
        let mut retry = LoadRetry::default();
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert_eq!(load(&mut retry, "aaaaaaaaaaa", at(0)), LoadStep::Load);
        // Yükleme sürerken tekrar yüklenmez (eski hata: her 4 sn'de yeniden başlatıyordu).
        for s in [1, 4, 7] {
            assert_eq!(
                load(&mut retry, "aaaaaaaaaaa", at(s)),
                LoadStep::Wait,
                "{s}"
            );
        }
        assert_eq!(load(&mut retry, "aaaaaaaaaaa", at(8)), LoadStep::Load);
        assert_eq!(load(&mut retry, "aaaaaaaaaaa", at(8 + 14)), LoadStep::Wait);
        assert_eq!(load(&mut retry, "aaaaaaaaaaa", at(8 + 15)), LoadStep::Load);
        assert_eq!(load(&mut retry, "aaaaaaaaaaa", at(23 + 24)), LoadStep::Wait);
        // Üçüncü denemeden sonra son bekleme dolunca vazgeçilir; dördüncü deneme yok.
        assert_eq!(
            load(&mut retry, "aaaaaaaaaaa", at(23 + 25)),
            LoadStep::GiveUp
        );
        assert_eq!(retry.attempts, 3);
        // Ev sahibi başka şarkıya geçerse sayaç yeniden başlar; yüklenince sıfırlanır.
        assert_eq!(load(&mut retry, "bbbbbbbbbbb", at(80)), LoadStep::Load);
        assert_eq!(retry.attempts, 1);
        retry.reset();
        assert_eq!(load(&mut retry, "bbbbbbbbbbb", at(81)), LoadStep::Load);
    }

    #[test]
    fn load_wait_starts_when_play_is_dispatched_not_when_resolution_starts() {
        // Çözümleme 9 sn sürdü: bekleme PlayTrackAt anında başlamalı; 8 sn'lik ilk bekleme
        // çözümleme süresinden yenmemeli.
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut retry = LoadRetry::default();
        assert_eq!(retry.step("aaaaaaaaaaa", at(0)), LoadStep::Load);
        // Çözümleme sürerken (PlayTrackAt yok) hiçbir yeni yükleme yok, süre dolsa bile.
        assert_eq!(retry.step("aaaaaaaaaaa", at(20)), LoadStep::Wait);
        retry.dispatched(at(9));
        assert_eq!(retry.step("aaaaaaaaaaa", at(9 + 7)), LoadStep::Wait);
        assert_eq!(retry.step("aaaaaaaaaaa", at(9 + 8)), LoadStep::Load);
    }

    #[test]
    fn a_stale_resolution_cannot_push_attempts_past_the_wait_table() {
        let t0 = Instant::now();
        let mut retry = LoadRetry::default();
        // Hiç yüklenmemiş durumdan dispatch çağrısı bile sayacı taşırmaz; tablo dışı indeks yok.
        retry.dispatched(t0);
        assert_eq!(
            retry.step("aaaaaaaaaaa", t0 + Duration::from_secs(100)),
            LoadStep::Load
        );
        for k in 1..=5 {
            let at = t0 + Duration::from_secs(200 * k);
            let _ = retry.step("aaaaaaaaaaa", at);
            retry.dispatched(at);
        }
        assert!(retry.attempts <= LOAD_WAITS.len());
        retry.reset();
        assert_eq!(retry.step("aaaaaaaaaaa", t0), LoadStep::Load);
    }

    #[test]
    fn invite_is_held_while_settings_load_then_refused_with_a_message() {
        // Ayarlar henüz yüklenmedi: en çok 10 sn beklenir.
        assert_eq!(invite_step(false, false, Duration::ZERO), InviteStep::Hold);
        assert_eq!(
            invite_step(false, false, INVITE_HOLD - Duration::from_millis(1)),
            InviteStep::Hold
        );
        assert_eq!(invite_step(false, false, INVITE_HOLD), InviteStep::Refuse);
        // Ayarlar yüklü ve birlikte dinleme kapalı: hemen reddedilir (10 sn beklenmez).
        assert_eq!(invite_step(true, false, Duration::ZERO), InviteStep::Refuse);
        // Ayarlar yüklenmeden izin gelirse katılır.
        assert_eq!(
            invite_step(false, true, Duration::from_secs(3)),
            InviteStep::Join
        );
    }

    #[test]
    fn a_stale_invite_is_dropped_and_never_joins_later() {
        // İzin, davetten 10 sn sonra gelse bile davet artık katılmaz.
        assert_eq!(invite_step(true, true, Duration::ZERO), InviteStep::Join);
        assert_eq!(invite_step(true, true, INVITE_HOLD), InviteStep::Stale);
        assert_eq!(invite_step(false, true, INVITE_HOLD * 2), InviteStep::Stale);
    }

    #[test]
    fn join_secret_carries_a_guest_key_and_fits_discord_limit() {
        let id = "a".repeat(32);
        let guest = "b".repeat(32);
        // Çok uzun, çok baytlı bir ad bile 128 karakteri aşmaz ve karakter sınırında kesilir.
        let secret = join_secret(&id, &guest, &"ç".repeat(40));
        assert!(secret.len() <= SECRET_MAX, "{}", secret.len());
        let invite = Invite::parse(&secret).unwrap();
        assert_eq!(invite.id, id);
        assert_eq!(invite.guest, guest);
        // Eski biçim (yalnız oturum + ad) artık konuk anahtarı taşımadığı için reddedilir.
        assert!(Invite::parse(&format!("{id}.Deniz")).is_none());
        assert!(Invite::parse(&format!("{id}.{guest}.Deniz")).is_some());
        assert!(Invite::parse(&format!("{id}.zz.Deniz")).is_none());
    }

    fn fresh_host() -> Host {
        Host::new().unwrap()
    }

    #[test]
    fn publish_after_429_backs_off_and_a_failed_write_never_counts_as_published() {
        let t0 = Instant::now();
        let mut host = fresh_host();
        let song = playback(true);
        assert!(host.publish_due(&song, t0));
        // Yayın gönderildi ve 429 döndü: son başarılı yazım yok, ev sahibi yeniden deneyecek.
        host.sent = Some((song.clone(), t0));
        host.in_flight = true;
        assert_eq!(
            record_publish(&mut host, Some(429), false, Some(3600), t0),
            Published::Retry
        );
        assert!(host.last.is_none(), "başarısız yazım yayın sayılmaz");
        // Retry-After 3600 sn olsa bile geri çekilme en çok 60 sn (oturum 120 sn yaşar).
        assert!(!host.publish_due(&song, t0 + Duration::from_secs(59)));
        assert!(host.publish_due(&song, t0 + PUBLISH_RETRY_MAX));
        // Geçici hatada (ağ, 5xx) geri çekilme 5 sn.
        host.sent = Some((song.clone(), t0));
        host.in_flight = true;
        assert_eq!(
            record_publish(&mut host, None, false, None, t0),
            Published::Retry
        );
        assert!(!host.publish_due(&song, t0 + Duration::from_secs(4)));
        assert!(host.publish_due(&song, t0 + PUBLISH_RETRY));
        // Başarılı yanıt son yayını (gönderilen durum) kaydeder ve geri çekilmeyi temizler.
        host.sent = Some((song.clone(), t0));
        host.in_flight = true;
        assert_eq!(
            record_publish(&mut host, Some(204), true, None, t0),
            Published::Accepted
        );
        assert!(host.last.is_some());
        assert!(host.retry_at.is_none());
        assert!(host.listeners);
        assert_eq!(publish_retry_delay(Some(1)), PUBLISH_RETRY);
        assert_eq!(publish_retry_delay(None), PUBLISH_RETRY);
        assert_eq!(publish_retry_delay(Some(30)), Duration::from_secs(30));
    }

    #[test]
    fn a_refused_write_ends_the_host_and_a_403_is_not_retried_in_place() {
        let t0 = Instant::now();
        let mut host = fresh_host();
        host.sent = Some((playback(true), t0));
        host.in_flight = true;
        assert_eq!(
            record_publish(&mut host, Some(403), false, None, t0),
            Published::Refused
        );
        assert!(host.last.is_none());
    }
}
