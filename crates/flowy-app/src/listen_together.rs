//! Discord davetleri ve canlı oynatma eşitlemesi. Ağ çağrıları arayüzü bekletmez.

mod live;

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use flowy_audio::PlaybackState;
use flowy_core::{AppCommand, CoreEvent, QueueSource, SharedContext, track_key};
use flowy_integrations::{Integrations, Party};
use flowy_plugin_api::{MetadataProvider, Track};
use rand::{TryRngCore, rngs::OsRng};
use slint::{ComponentHandle, Timer, TimerMode};

use crate::bridge::{self, with_shell};
use crate::connections::integrations;
use crate::i18n::{mark, t, tf, tn};
use crate::meta::Meta;
use crate::pages::controller::with_pages;
use crate::{AppState, AppWindow, ConnectionsState, SettingsState};
use live::{Baglanti, Cerceve, Jeton, Kanal, Kip, Olay};

/// Discord davet jetonunu (yerel, ücretsiz) en çok bu aralıkla tazeler.
const HEARTBEAT: Duration = Duration::from_secs(60);
/// Canlı katmana çalarken gönderilen seyrek kalp atışı (saat sapmasını düzeltir). Değişimler hemen gider.
const LIVE_HEARTBEAT: Duration = Duration::from_secs(5 * 60);
/// Konum beklenenden bu kadar saparsa ev sahibi atladı (ya da takıldı) sayılır ve yayınlanır.
const SEEK_MS: u64 = 3_000;
/// Değişim bu kadar süre kararlı kalınca gönderilir: hızlı atlamalar tek mesajda birleşir.
const SETTLE: Duration = Duration::from_millis(750);
/// Dakikada en çok bu kadar durum mesajı (sunucu sınırı CANLI_HIZ = 30). Parça ve
/// çal/duraklat değişimleri için ayrılmış pay daha yüksektir: takılma düzeltmeleri bir
/// duraklatmayı geciktiremez.
const PUBLISH_PER_MIN: usize = 12;
const PUBLISH_PER_MIN_MAJOR: usize = 20;
/// Oturum ömrü boyunca gönderilen istek sayısı (bağlantılar dahil; sunucu bütçesi 400).
/// Yumuşak sınırdan sonra yalnız parça ve çal/duraklat değişimleri gider; sert sınırda hiçbiri.
const PUBLISH_SOFT_BUDGET: u32 = 300;
const PUBLISH_HARD_BUDGET: u32 = 380;
const SESSION_LIFETIME: Duration = Duration::from_secs(6 * 60 * 60);
/// `hos_geldin.durum` bundan eskiyse yok sayılır. Misafir varken ev sahibi en geç
/// `LIVE_HEARTBEAT`'te bir yayınlar; misafir yokken hiç yazmadığı için kayıtlı durum eskiyebilir,
/// o zaman davet örneği kullanılır ve yeni misafir bildirimiyle taze durum hemen gelir.
const JOIN_SAMPLE_AGE_MS: u64 = LIVE_HEARTBEAT.as_millis() as u64 + 60_000;
/// Ev sahibinden canlı akış bu kadar süre gelmezse (ayrıldı, bağlantı yok) konuk oturumdan çıkar.
const HOST_GONE: Duration = Duration::from_secs(120);
/// Kısa bağlantı kesintilerinde ev sahibinin hız ve tonunu değiştirme.
const HOST_TUNE_GRACE: Duration = Duration::from_secs(30);
/// Konuk, kendi çalmasını canlı örnekle bu aralıkta yeniden denetler (sızıntı kendini düzeltir).
const RECHECK: Duration = Duration::from_secs(5);
/// Konuğun engellenen denetim bildirimini tekrarlama aralığı (sürüklemede yağmur olmasın).
const BLOCK_TOAST_EVERY: Duration = Duration::from_secs(3);
/// Discord parti boyutunun üst sınırı: ev sahibi + en çok 20 misafir.
const PARTY_MAX: u32 = live::MISAFIR_AZAMI + 1;
/// Parça sonuna bu kadar kala durmuş konuk "sonda bekliyor" sayılır.
const END_SLACK_MS: u64 = 2_000;
/// Ortak kuyruk: ev sahibinin bir oturumda kabul ettiği en çok misafir önerisi ve aynı anda
/// çözümlenen öneri sayısı; konuğun dakikalık öneri sınırı (sunucu EKLE_HIZ = 10).
const GUEST_ADD_MAX: usize = 50;
const GUEST_ADD_IN_FLIGHT: usize = 3;
const GUEST_LOOKUPS_PER_MIN: usize = 12;
const SUGGEST_PER_MIN: usize = 8;
const GUEST_BLOCKED: &str = mark("Birlikte dinlerken çalmayı oturum sahibi yönetir");
const RETRY_DELAY: Duration = Duration::from_secs(5);
const INVITE_HOLD: Duration = Duration::from_secs(10);
const MAX_POSITION: u64 = 86_400_000;
const DRIFT_MS: u64 = 1_500;
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
const REJOIN_HINT: &str = mark("Yeniden eşitlemek için Discord'dan tekrar katıl");
/// Konuğun şarkıyı yüklemesi için her denemeden sonra beklenen süreler; en çok 3 deneme.
const LOAD_WAITS: [Duration; 3] = [
    Duration::from_secs(8),
    Duration::from_secs(15),
    Duration::from_secs(25),
];

#[derive(Debug, Clone)]
struct Playback {
    track: String,
    position: u64,
    playing: bool,
}

struct Sample {
    playback: Playback,
    at: Instant,
    age: u64,
    live: bool,
}

impl Sample {
    fn from_live(d: live::Durum, now: Instant, server_now: u64) -> Self {
        Self {
            playback: Playback {
                track: d.sarki,
                position: d.konum,
                playing: d.caliyor,
            },
            at: now,
            age: server_now.saturating_sub(d.zaman),
            live: true,
        }
    }

    fn position_at(&self, now: Instant, duration: Option<u64>) -> u64 {
        let age = self
            .age
            .saturating_add(now.saturating_duration_since(self.at).as_millis() as u64);
        live::konum_at(self.playback.position, 0, age, self.playback.playing)
            .min(duration.unwrap_or(MAX_POSITION))
    }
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
        .filter(|c| !c.is_control() && !flowy_import::is_unsafe_text_char(*c))
        .take(20)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn unix_ms() -> u64 {
    flowy_store::unix_now_ms().max(1) as u64
}

/// `flowy://katil/<jeton>` ile gelen, henüz işlenmemiş davet (Discord'un `ACTIVITY_JOIN` sırrıyla
/// aynı jeton ve aynı katılma yolu; arayüz hazır olana dek burada bekler).
static LINK_JOIN: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Doğrulanmış `flowy://katil/` jetonunu katılma yoluna teslim eder; geçersizse `false`.
pub(crate) fn submit_link_join(token: &str) -> bool {
    if !flowy_integrations::deep_link::join_token_valid(token) || Invite::parse(token).is_none() {
        return false;
    }
    *LINK_JOIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(token.to_owned());
    true
}

fn take_link_join() -> Option<String> {
    LINK_JOIN.lock().unwrap_or_else(|e| e.into_inner()).take()
}

struct Invite(Jeton);

impl Invite {
    fn parse(secret: &str) -> Option<Self> {
        live::jeton_oku(secret).map(Self)
    }

    fn label(&self) -> String {
        if self.0.ad.is_empty() {
            t("Arkadaşınla birlikte dinliyorsun").into()
        } else {
            tf("{ad} ile birlikte dinliyorsun", &[("ad", &self.0.ad)])
        }
    }

    fn sample(&self, now: Instant, wall_ms: u64) -> Sample {
        Sample {
            playback: Playback {
                track: self.0.video.clone(),
                position: self.0.konum,
                playing: self.0.caliyor,
            },
            at: now,
            age: wall_ms.saturating_sub(self.0.zaman),
            live: false,
        }
    }
}

/// Canlı katmana gidecek değişimin türü.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    None,
    /// Parça ya da çal/duraklat değişti (ya da bağlantıdan sonraki ilk durum).
    Major,
    /// Konum beklenenden `SEEK_MS` fazla saptı (atlama ya da takılma).
    Seek,
    Heartbeat,
}

fn classify(last: Option<(&Playback, Instant)>, state: &Playback, now: Instant) -> Change {
    let Some((old, at)) = last else {
        return Change::Major;
    };
    let elapsed = now.saturating_duration_since(at);
    if old.track != state.track || old.playing != state.playing {
        return Change::Major;
    }
    let expected = live::konum_at(old.position, 0, elapsed.as_millis() as u64, old.playing);
    if expected.abs_diff(state.position) > SEEK_MS {
        Change::Seek
    } else if state.playing && elapsed >= LIVE_HEARTBEAT {
        Change::Heartbeat
    } else {
        Change::None
    }
}

/// Ev sahibinin canlı katmana ne zaman yazacağını belirler. Yalnız gerçek değişimlerde
/// (parça, çal/duraklat, atlama) ve seyrek kalp atışında gönderir; değişimi `SETTLE` kadar
/// bekletip birleştirir, dakikalık hız ve oturum ömrü bütçesini sunucu sınırlarının altında tutar.
#[derive(Default)]
struct Publisher {
    last: Option<(Playback, Instant)>,
    pending: Option<Instant>,
    force_send: bool,
    recent: VecDeque<Instant>,
    /// Bu oturumda sunucuya harcanan istek (mesaj + bağlantı).
    spent: u32,
}

impl Publisher {
    /// Yeni bağlantı: sunucuya bir istek harcandı, ilk durum hemen gönderilir.
    fn connected(&mut self) {
        self.spent = self.spent.saturating_add(1);
        self.force_send = true;
        self.pending = None;
    }

    /// Sunucunun gönderdiği son durum eskidiyse yeni dinleyiciye güncel konum yayınla.
    fn refresh_for_guest(&mut self, now: Instant) {
        if self
            .last
            .as_ref()
            .is_none_or(|(_, at)| now.saturating_duration_since(*at) >= LIVE_HEARTBEAT)
        {
            self.force_send = true;
        }
    }

    fn exhausted(&self) -> bool {
        self.spent >= PUBLISH_HARD_BUDGET
    }

    fn due(&mut self, state: &Playback, now: Instant) -> bool {
        let change = if self.force_send {
            Change::Major
        } else {
            classify(self.last.as_ref().map(|(p, at)| (p, *at)), state, now)
        };
        if change == Change::None {
            self.pending = None;
            return false;
        }
        let settled = self.force_send
            || change == Change::Heartbeat
            || self.last.is_none()
            || now.saturating_duration_since(*self.pending.get_or_insert(now)) >= SETTLE;
        if !settled {
            return false;
        }
        while self
            .recent
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= Duration::from_secs(60))
        {
            self.recent.pop_front();
        }
        let cap = if change == Change::Major {
            PUBLISH_PER_MIN_MAJOR
        } else {
            PUBLISH_PER_MIN
        };
        if self.recent.len() >= cap {
            return false;
        }
        let budget = if change == Change::Major {
            PUBLISH_HARD_BUDGET
        } else {
            PUBLISH_SOFT_BUDGET
        };
        self.spent < budget
    }

    /// Durum dışı bir ev sahibi mesajı (ör. ortak kuyruk kipi) için hız ve bütçe yeterli mi?
    fn extra_allowed(&mut self, now: Instant) -> bool {
        self.recent
            .retain(|at| now.saturating_duration_since(*at) < Duration::from_secs(60));
        self.recent.len() < PUBLISH_PER_MIN_MAJOR && !self.exhausted()
    }

    fn extra_sent(&mut self, now: Instant) {
        self.recent.push_back(now);
        self.spent = self.spent.saturating_add(1);
    }

    fn sent(&mut self, state: &Playback, now: Instant) {
        self.last = Some((state.clone(), now));
        self.force_send = false;
        self.pending = None;
        self.recent.push_back(now);
        self.spent = self.spent.saturating_add(1);
    }

    /// Ev sahibinin çalması durdu ya da paylaşılamaz oldu: son parçada duraklatılmış görünür.
    fn paused_last(&self, now: Instant) -> Option<Playback> {
        self.last.as_ref().map(|(p, at)| Playback {
            track: p.track.clone(),
            position: live::konum_at(
                p.position,
                0,
                now.saturating_duration_since(*at).as_millis() as u64,
                p.playing,
            ),
            playing: false,
        })
    }
}

struct Host {
    id: String,
    guest: String,
    born: Instant,
    channel: Option<Kanal>,
    connected: bool,
    disconnected_at: Option<Instant>,
    publisher: Publisher,
    /// Sunucunun bildirdiği misafir sayısı; `None`: sunucu bildirmiyor (eski sürüm), her zaman yayınla.
    guests: Option<u32>,
    /// Oturum kalıcı olarak bitti (süre, bütçe ya da yetki): yenisi açılmalı.
    ended: bool,
    creation_retry: Option<Duration>,
    /// Sunucudaki ortak kuyruk kipi; `None`: sunucu kipi bilmiyor (eski sürüm), gönderilmez.
    server_shared: Option<bool>,
    /// Gelen, henüz işlenmemiş misafir önerileri (video kimliği).
    incoming: VecDeque<String>,
    resolving: HashSet<String>,
    added: HashSet<String>,
    failures: VecDeque<String>,
    lookup_times: VecDeque<Instant>,
    advertised: Option<(Playback, Option<SharedContext>, Option<u32>, Instant)>,
}

fn publish_due(last: Option<(&Playback, Instant)>, state: &Playback, now: Instant) -> bool {
    last.is_none_or(|(old, at)| {
        let elapsed = now.saturating_duration_since(at);
        let expected = live::konum_at(old.position, 0, elapsed.as_millis() as u64, old.playing);
        old.track != state.track
            || old.playing != state.playing
            || expected.abs_diff(state.position) > 1_000
            || elapsed >= HEARTBEAT
    })
}

/// Yalnız ilk misafirde ve son misafir ayrıldığında çalma hızını değiştir.
fn host_tune_change(previous: Option<u32>, count: u32) -> Option<AppCommand> {
    let hosting = count > 0;
    ((previous.unwrap_or(0) > 0) != hosting).then_some(AppCommand::SetHosting(hosting))
}

impl Host {
    fn new(now: Instant) -> Option<Self> {
        let id = random_id()?;
        let token = random_id()?;
        let guest = random_id()?;
        let channel = Kanal::baslat(id.clone(), token, Some(guest.clone()));
        Some(Self {
            id,
            guest,
            born: now,
            channel,
            connected: false,
            disconnected_at: None,
            publisher: Publisher::default(),
            guests: None,
            ended: false,
            creation_retry: None,
            server_shared: None,
            incoming: VecDeque::new(),
            resolving: HashSet::new(),
            added: HashSet::new(),
            failures: VecDeque::new(),
            lookup_times: VecDeque::new(),
            advertised: None,
        })
    }

    fn poll(&mut self, now: Instant, shared: bool) {
        let Some(channel) = &self.channel else { return };
        let events = channel.olaylar.clone();
        self.poll_events(now, shared, events.try_iter(), |cmd| {
            with_shell(|sh| sh.send(cmd))
        });
    }

    fn poll_events(
        &mut self,
        now: Instant,
        shared: bool,
        events: impl IntoIterator<Item = Olay>,
        mut send: impl FnMut(AppCommand),
    ) {
        for event in events {
            match event {
                Olay::Bagli => {
                    self.connected = true;
                    self.disconnected_at = None;
                    self.publisher.connected();
                }
                Olay::Koptu => {
                    self.connected = false;
                    self.disconnected_at.get_or_insert(now);
                }
                Olay::Kurulamadi(wait) => self.creation_retry = Some(wait),
                Olay::Bitti => {
                    self.connected = false;
                    self.ended = true;
                }
                Olay::Cerceve(Cerceve::Misafir { adet }) => {
                    if let Some(cmd) = host_tune_change(self.guests, adet) {
                        send(cmd);
                    }
                    if adet > self.guests.unwrap_or(0) {
                        self.publisher.refresh_for_guest(now);
                    }
                    self.guests = Some(adet);
                }
                Olay::Cerceve(Cerceve::HosGeldin { ortak, .. }) => self.server_shared = ortak,
                Olay::Cerceve(Cerceve::Ekle { sarki }) => {
                    if shared
                        && self.incoming.len() < GUEST_ADD_MAX
                        && !self.incoming.contains(&sarki)
                    {
                        self.incoming.push_back(sarki);
                    }
                }
                Olay::Cerceve(_) => {}
            }
        }
        if self
            .disconnected_at
            .is_some_and(|at| now.saturating_duration_since(at) >= HOST_TUNE_GRACE)
            && let Some(cmd) = self.release_tune()
        {
            send(cmd);
        }
    }

    /// Zorlanan hız ve tonu bırakır; yalnız ilk çağrı komut döndürür. Sunucu misafir sayısını
    /// bildiriyorsa sayı sıfırlanır, yeniden bağlanınca gelen sayı ev sahibi kipini geri açar.
    fn release_tune(&mut self) -> Option<AppCommand> {
        self.disconnected_at = None;
        let previous = self.guests;
        self.guests = previous.map(|_| 0);
        host_tune_change(previous, 0)
    }

    fn remember_suggestion(&mut self, id: &str, added: bool) {
        if !self.resolving.remove(id) {
            return;
        }
        if added {
            self.added.insert(id.to_owned());
            GUEST_ADDED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert_with(HashSet::new)
                .insert(format!("ytmusic:{id}"));
        } else {
            if self.failures.len() >= GUEST_ADD_MAX {
                self.failures.pop_front();
            }
            self.failures.push_back(id.to_owned());
        }
    }

    /// Canlı katmana yazılacak mı? Sunucu misafir sayısını bildiriyorsa yalnız misafir varken.
    fn live_wanted(&self) -> bool {
        self.connected && self.guests.is_none_or(|n| n > 0)
    }

    fn sync_mode(&mut self, shared: bool, now: Instant) {
        if self.connected
            && self.server_shared.is_some_and(|on| on != shared)
            && self.publisher.extra_allowed(now)
            && let Some(channel) = &self.channel
            && channel.yayin.try_send(live::ev_kip_yaz(shared)).is_ok()
        {
            self.server_shared = Some(shared);
            self.publisher.extra_sent(now);
        }
    }

    fn update(
        &mut self,
        integration: &Integrations,
        name: Option<String>,
        state: Option<Playback>,
        source: Option<&SharedContext>,
        now: Instant,
    ) {
        if (!self.connected || name.is_none()) && self.advertised.take().is_some() {
            integration.set_discord_party(None);
        }
        let Some(state) = state.or_else(|| self.publisher.paused_last(now)) else {
            return;
        };
        if self.live_wanted()
            && self.publisher.due(&state, now)
            && let Some(channel) = &self.channel
            && channel
                .yayin
                .try_send(live::ev_durum_yaz(
                    &state.track,
                    state.position,
                    state.playing,
                ))
                .is_ok()
        {
            self.publisher.sent(&state, now);
        }
        let Some(name) = name.filter(|_| self.connected) else {
            return;
        };
        let guests = self.guests.filter(|n| *n > 0);
        let advertise = self
            .advertised
            .as_ref()
            .is_none_or(|(old, context, size, at)| {
                context.as_ref() != source
                    || *size != guests
                    || publish_due(Some((old, *at)), &state, now)
            });
        if advertise {
            let jeton = Jeton {
                oturum: self.id.clone(),
                konuk: self.guest.clone(),
                video: state.track.clone(),
                konum: state.position,
                zaman: unix_ms(),
                caliyor: state.playing,
                kaynak: source.map(|s| s.id.clone()),
                tohum: source.and_then(|s| s.seed),
                dizin: source.map(|s| s.index),
                ad: name,
            };
            if let Some(join) = live::jeton_baglanti(&jeton) {
                integration.set_discord_party(Some(Party {
                    id: self.id.clone(),
                    join: Some(join),
                    size: guests.map(|n| (n.saturating_add(1).min(PARTY_MAX), PARTY_MAX)),
                }));
                self.advertised = Some((state, source.cloned(), guests, now));
            }
        }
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

struct Source {
    kind: QueueSource,
    tracks: Vec<Track>,
    seed: Option<u64>,
    index: usize,
}

enum Resolved {
    Track(Track),
    Source(Source),
}

struct Guest {
    invite: Invite,
    revision: u64,
    channel: Option<Kanal>,
    connection: Baglanti,
    initial: bool,
    latest: Option<Sample>,
    resolving: bool,
    retry: LoadRetry,
    applied_sample: Option<Instant>,
    /// Canlı örneğin son denetlendiği an (bkz. `RECHECK`).
    checked: Option<Instant>,
    source: Option<Source>,
    /// Sunucunun bildirdiği misafir sayısı (Discord parti boyutu için).
    guests: Option<u32>,
    /// Oturum kalıcı olarak bitti.
    ended: bool,
    advertised: Option<Option<u32>>,
    /// Ev sahibinin ortak kuyruğu açık mı? `None`: sunucu bildirmedi (öneri gönderilmez).
    shared: Option<bool>,
    /// Canlı akışta ev sahibi var mı (çalma denetimi yalnız o zaman kilitlenir)?
    host_live: bool,
    /// Canlı akış bir kez kuruldu mu ve ev sahibi ne zamandan beri yok?
    was_live: bool,
    host_lost: Option<Instant>,
}

impl Guest {
    fn new(invite: Invite, revision: u64, now: Instant) -> Self {
        let sample = invite.sample(now, unix_ms());
        Self {
            invite,
            revision,
            channel: None,
            connection: Baglanti::yeni(),
            initial: true,
            latest: Some(sample),
            resolving: false,
            retry: LoadRetry::default(),
            applied_sample: None,
            checked: None,
            source: None,
            guests: None,
            ended: false,
            advertised: None,
            shared: None,
            host_live: false,
            was_live: false,
            host_lost: None,
        }
    }

    fn host_present(&mut self, present: bool, now: Instant) {
        if present {
            self.was_live = true;
            self.host_lost = None;
        } else if self.host_live || self.host_lost.is_none() {
            self.host_lost.get_or_insert(now);
        }
        self.host_live = present;
    }

    /// Ev sahibi canlı akıştan `HOST_GONE` süredir yok: oturum fiilen bitti.
    fn host_gone(&self, now: Instant) -> bool {
        self.was_live
            && !self.host_live
            && self
                .host_lost
                .is_some_and(|at| now.saturating_duration_since(at) >= HOST_GONE)
    }

    /// Çalma denetimi yalnız canlı ev sahibi akışı varken kilitlidir; yedek (Discord anlık
    /// görüntüsü) kipinde konuk 0.2.9'daki gibi serbesttir.
    fn locks_controls(&self) -> bool {
        self.host_live && self.connection.kip() == Kip::Canli
    }

    /// Konuğun Discord etkinliği: aynı oturumun partisi (katıl düğmesi yok) ve kişi sayısı.
    fn advertise(&mut self, integration: Option<&Integrations>) {
        let Some(integration) = integration else {
            return;
        };
        if !self.locks_controls() {
            if self.advertised.take().is_some() {
                integration.set_discord_party(None);
            }
            return;
        }
        if self.advertised == Some(self.guests) {
            return;
        }
        let members = self
            .guests
            .unwrap_or(1)
            .max(1)
            .saturating_add(1)
            .min(PARTY_MAX);
        integration.set_discord_party(Some(Party {
            id: self.invite.0.oturum.clone(),
            join: None,
            size: Some((members, PARTY_MAX)),
        }));
        self.advertised = Some(self.guests);
    }

    fn start_live(&mut self) {
        if self.initial {
            self.initial = false;
            self.channel = Kanal::baslat(
                self.invite.0.oturum.clone(),
                self.invite.0.konuk.clone(),
                None,
            );
            *GUEST_OUTBOX.lock().unwrap_or_else(|e| e.into_inner()) =
                self.channel.as_ref().map(|c| c.yayin.clone());
        }
    }

    fn poll_events(&mut self, now: Instant) {
        let Some(channel) = &self.channel else { return };
        let events: Vec<Olay> = channel.olaylar.try_iter().collect();
        for event in events {
            match event {
                Olay::Bagli => self.connection.basarili(),
                Olay::Cerceve(Cerceve::HosGeldin {
                    durum,
                    simdi,
                    ortak,
                    ..
                }) => {
                    self.shared = ortak;
                    self.host_present(durum.is_some(), now);
                    if let Some(d) = durum
                        && simdi.saturating_sub(d.zaman) < JOIN_SAMPLE_AGE_MS
                    {
                        self.latest = Some(Sample::from_live(d, now, simdi));
                        self.applied_sample = None;
                    }
                }
                Olay::Cerceve(Cerceve::Kip { ortak }) => self.shared = Some(ortak),
                Olay::Cerceve(Cerceve::Hata { kod }) => match kod.as_str() {
                    "kapali" => toast(t("Oturum sahibi ortak kuyruğu kapattı")),
                    "kota" => toast(t("Bu oturumun öneri sınırına ulaşıldı")),
                    "ev_yok" => toast(t("Oturum sahibi şu an bağlı değil")),
                    _ => {}
                },
                Olay::Cerceve(Cerceve::Misafir { adet }) => self.guests = Some(adet),
                Olay::Bitti => {
                    self.connection.koptu();
                    self.host_present(false, now);
                    self.shared = None;
                    // Canlı akış hiç kurulmadıysa (ör. ev sahibinin oturum oluşturması başarısız)
                    // 0.2.9'daki gibi Discord anlık görüntüsüyle devam edilir; kurulduysa oturum bitti.
                    if self.was_live {
                        self.ended = true;
                    }
                }
                Olay::Cerceve(Cerceve::Durum(d)) => {
                    self.connection.basarili();
                    self.host_present(true, now);
                    let simdi = d.simdi;
                    self.latest = Some(Sample::from_live(d, now, simdi));
                    self.applied_sample = None;
                }
                Olay::Koptu => {
                    self.connection.koptu();
                    self.shared = None;
                    self.host_disconnected(now);
                }
                Olay::Cerceve(Cerceve::Ev { .. }) => self.host_disconnected(now),
                Olay::Cerceve(_) | Olay::Kurulamadi(_) => {}
            }
        }
    }

    fn host_disconnected(&mut self, now: Instant) {
        self.host_present(false, now);
        if self.latest.as_ref().is_some_and(|sample| sample.live) {
            self.latest = None;
        }
    }

    fn show_status(&self, ui: &AppWindow) {
        let app = ui.global::<AppState>();
        let status = match (self.connection.kip(), self.locks_controls(), self.shared) {
            (Kip::Canli, false, _) => t("Oturum sahibi şu an bağlı değil"),
            (Kip::Canli, true, Some(true)) => {
                t("Canlı eşitleme · ortak kuyruk açık, şarkı önerebilirsin")
            }
            _ => self.connection.durum_metni(),
        };
        if app.get_listen_together_status().as_str() != status {
            app.set_listen_together_status(status.into());
        }
        let hint = if self.connection.kip() == Kip::Yedek {
            t(REJOIN_HINT)
        } else {
            ""
        };
        if app.get_listen_together_hint().as_str() != hint {
            app.set_listen_together_hint(hint.into());
        }
    }
}

#[derive(Default)]
struct Local {
    track: Option<Track>,
    position: u64,
    duration: Option<u64>,
    state: Option<PlaybackState>,
    source: Option<SharedContext>,
    /// Şu anki parça için motordan gerçek konum/oynatma onayı geldi mi?
    /// (`NowPlaying` akış çözülmeden önce gelir; `Position` ancak motor parçayı açınca gelir.)
    loaded: bool,
    /// Konuk için yeni yükleme komutu gönderildi; eski parçanın kuyruktan kalan bayat
    /// `Position` olayları `QueueChanged` gelene kadar yeni yükleme onayı sayılmaz.
    awaiting_load: bool,
    private: bool,
    offline: bool,
    /// Kuyruktaki sıradaki YouTube Music parçalarının kimlikleri (misafir önerisi tekrarı için).
    upcoming: HashSet<String>,
}

/// Ev sahibi yerel bir dosya çalarken (yalnız YouTube Music şarkıları paylaşılır) bildirim
/// gerekiyor mu? Aynı şarkı için bir kez `true` döner; paylaşım yokken ya da şarkı YouTube
/// şarkısıysa hiç.
fn local_notice_due(
    notified: &mut Option<String>,
    hosting: bool,
    track: Option<&flowy_plugin_api::Track>,
) -> bool {
    match track.filter(|t| hosting && flowy_core::is_local(t)) {
        Some(t) if notified.as_deref() != Some(t.id.as_str()) => {
            *notified = Some(t.id.clone());
            true
        }
        Some(_) => false,
        None => {
            if !hosting {
                *notified = None;
            }
            false
        }
    }
}

impl Local {
    fn playback(&self) -> Option<Playback> {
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
        Some(Playback {
            track: track.id.clone(),
            position: self.position.min(MAX_POSITION),
            playing: self.state == Some(PlaybackState::Playing),
        })
    }

    fn begin_load(&mut self) {
        self.loaded = false;
        self.awaiting_load = true;
    }

    fn on_event(&mut self, event: &CoreEvent) -> bool {
        match event {
            CoreEvent::NowPlaying(now) => {
                if self.track.as_ref().map(track_key) != now.track.as_ref().map(track_key) {
                    self.position = 0;
                    self.source = None;
                    self.duration = now.track.as_ref().and_then(|t| t.duration_ms);
                    self.loaded = false;
                }
                if now.state == PlaybackState::Stopped || now.track.is_none() {
                    self.loaded = false;
                }
                self.track.clone_from(&now.track);
                self.state = Some(now.state);
                self.private = now.private_session;
            }
            CoreEvent::QueueChanged {
                shared_context,
                tracks,
                ..
            } => {
                self.source.clone_from(shared_context);
                self.upcoming = tracks
                    .iter()
                    .filter(|t| t.provider == "ytmusic")
                    .map(|t| t.id.clone())
                    .collect();
                if self.awaiting_load {
                    self.awaiting_load = false;
                    self.loaded = false;
                }
            }
            CoreEvent::Position { ms, duration_ms } => {
                self.position = *ms;
                self.duration = duration_ms.or(self.duration);
                if !self.awaiting_load
                    && self.track.is_some()
                    && matches!(
                        self.state,
                        Some(PlaybackState::Playing | PlaybackState::Paused)
                    )
                {
                    self.loaded = true;
                }
            }
            CoreEvent::OfflineChanged(offline) => self.offline = *offline,
            _ => return false,
        }
        true
    }
}

#[derive(Debug, PartialEq, Eq)]
enum FollowAction {
    Idle,
    Sync {
        key: String,
        ms: Option<u64>,
        playing: bool,
    },
    Load,
    GiveUp,
}

fn follow_step(local: &Local, guest: &mut Guest, can_resolve: bool, now: Instant) -> FollowAction {
    let Some(sample) = &guest.latest else {
        return FollowAction::Idle;
    };
    let same_track = local
        .track
        .as_ref()
        .filter(|t| t.provider == "ytmusic" && t.id == sample.playback.track);
    if !guest.initial
        && let Some(track) = same_track
    {
        if guest.applied_sample == Some(sample.at)
            && (!sample.live
                || guest
                    .checked
                    .is_some_and(|at| now.saturating_duration_since(at) < RECHECK))
        {
            return FollowAction::Idle;
        }
        let ready = local.loaded
            && matches!(
                local.state,
                Some(PlaybackState::Playing | PlaybackState::Paused)
            );
        if guest.applied_sample == Some(sample.at) && !ready {
            // Yeniden denetim yalnız çalan/duraklatılmış parçayı düzeltir; asla yeniden yüklemez.
            return FollowAction::Idle;
        }
        // Konuk aynı parçanın sonunda durdu (ev sahibi bir sonrakini henüz yayınlamadı) ya da
        // ev sahibi duraklatmış: parçayı yeniden yüklemek yerine bekle; yükleme denemesi
        // tükenirse oturumdan düşülürdü.
        let at_end = local.duration.is_some_and(|d| {
            sample
                .position_at(now, local.duration)
                .saturating_add(END_SLACK_MS)
                >= d
        });
        if matches!(local.state, None | Some(PlaybackState::Stopped))
            && !local.awaiting_load
            && guest.checked.is_some()
            && (at_end || !sample.playback.playing)
        {
            return FollowAction::Idle;
        }
        if ready {
            let sample_at = sample.at;
            let live = sample.live;
            let target = sample.position_at(now, local.duration);
            let playing = sample.playback.playing;
            let ms = live::sapma_duzelt(local.position, target);
            guest.retry.reset();
            guest.applied_sample = Some(sample_at);
            guest.checked = Some(now);
            if !live {
                guest.latest = None;
            }
            if ms.is_some() || (local.state == Some(PlaybackState::Playing)) != playing {
                return FollowAction::Sync {
                    key: track_key(track),
                    ms,
                    playing,
                };
            }
            return FollowAction::Idle;
        }
    }
    // Paylaşılan albüm/listede konuk parçanın sonunda kendiliğinden bir sonrakine geçti; ev
    // sahibinin yeni parça bildirimi gecikmeli gelir. Eski parçayı yeniden yükleme, bekle.
    if !guest.initial
        && let Some(source) = &guest.source
        && let Some(index) = source
            .tracks
            .iter()
            .position(|t| t.id == sample.playback.track)
        && let Some(current) = local.track.as_ref()
        && current.provider == "ytmusic"
        && if source.seed.is_some() {
            current.id != sample.playback.track && source.tracks.iter().any(|t| t.id == current.id)
        } else {
            source
                .tracks
                .get(index + 1)
                .is_some_and(|t| t.id == current.id)
        }
        && matches!(
            local.state,
            Some(PlaybackState::Playing | PlaybackState::Paused)
        )
        && source.tracks[index].duration_ms.is_some_and(|d| {
            sample
                .position_at(now, Some(d))
                .saturating_add(END_SLACK_MS)
                >= d
        })
    {
        return FollowAction::Idle;
    }
    if can_resolve && !guest.resolving {
        return match guest.retry.step(&sample.playback.track, now) {
            LoadStep::GiveUp => FollowAction::GiveUp,
            LoadStep::Load => FollowAction::Load,
            LoadStep::Wait => FollowAction::Idle,
        };
    }
    FollowAction::Idle
}

struct Together {
    _timer: Timer,
    local: Local,
    host: Option<Host>,
    guest: Option<Guest>,
    revision: u64,
    next_host: Option<Instant>,
    /// Ev sahibinin yerel dosyası için bildirim bir kez gösterilir (şarkı kimliği).
    local_notified: Option<String>,
    activate: fn(),
    pending_invite: Option<(Invite, Instant)>,
    settings_loaded: bool,
    /// Ev sahibinin seçtiği kip: ortak kuyruk (misafirler öneri ekleyebilir) ya da yalnız dinle.
    shared: bool,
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
        if GUEST_ADDED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .is_some()
        {
            bridge::post(|sh| sh.refresh_guest_badges());
        }
        if let Some(mut host) = self.host.take() {
            if let Some(cmd) = host.release_tune() {
                with_shell(|sh| sh.send(cmd));
            }
            if let Some(i) = integrations {
                i.set_discord_party(None);
            }
        }
    }

    fn leave(&mut self, ui: &AppWindow) {
        if self.guest.take().is_some() {
            if let Some(i) = integrations() {
                i.set_discord_party(None);
            }
            bridge::post(|sh| sh.send(AppCommand::EndSharedPlayback));
        }
        FOLLOWING.store(false, Ordering::Release);
        SHARED.store(false, Ordering::Release);
        *GUEST_OUTBOX.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.local.awaiting_load = false;
        clear_bar(ui);
        self.next_host = Some(Instant::now() + RETRY_DELAY);
    }

    /// Ev sahibi çubuğu: misafir varken kaç kişinin dinlediğini gösterir, yokken gizlenir.
    fn show_host(&self, ui: &AppWindow) {
        if self.guest.is_some() {
            return;
        }
        let guests = self
            .host
            .as_ref()
            .filter(|h| h.connected)
            .and_then(|h| h.guests)
            .unwrap_or(0);
        let app = ui.global::<AppState>();
        if guests == 0 {
            if app.get_listen_together_host() {
                clear_bar(ui);
            }
            return;
        }
        let title = tn("{n} kişi seninle dinliyor", guests as usize);
        if app.get_listen_together().as_str() != title {
            app.set_listen_together(title.into());
        }
        let status = t("Çalma, duraklatma ve atlama herkes için geçerli");
        if app.get_listen_together_status().as_str() != status {
            app.set_listen_together_status(status.into());
        }
        if !app.get_listen_together_hint().is_empty() {
            app.set_listen_together_hint("".into());
        }
        app.set_listen_together_host(true);
        if app.get_listen_together_shared() != self.shared {
            app.set_listen_together_shared(self.shared);
        }
    }

    /// Davet reddedilirken gösterilen neden (birincil neden önce).
    fn refusal(&self, ui: &AppWindow) -> &'static str {
        let c = ui.global::<ConnectionsState>();
        if !c.get_discord_on() || !c.get_discord_listen_together() {
            t("Birlikte dinleme kapalı. Ayarlar > Bağlantılar bölümünden açabilirsin.")
        } else if self.local.private || ui.global::<SettingsState>().get_private_session() {
            t("Gizli oturum açıkken birlikte dinleme kullanılamaz.")
        } else {
            t("Çevrimdışıyken birlikte dinleme kullanılamaz.")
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
            .or_else(take_link_join)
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
                    toast(t(
                        "Katılma isteği zaman aşımına uğradı. Tekrar Katıl’a bas.",
                    ));
                }
            }
        }
        if !permitted {
            self.stop_host(integration.as_deref());
            if self.guest.is_some() {
                self.leave(ui);
                toast(t("Birlikte dinleme sona erdi"));
            } else {
                self.show_host(ui);
            }
            return;
        }

        if let Some(invite) = invite
            && self
                .host
                .as_ref()
                .is_none_or(|host| host.id != invite.0.oturum)
        {
            self.stop_host(integration.as_deref());
            if self.guest.is_some() {
                self.leave(ui);
            }
            clear_bar(ui);
            self.revision = self.revision.wrapping_add(1);
            ui.global::<AppState>()
                .set_listen_together(invite.label().into());
            self.guest = Some(Guest::new(invite, self.revision, now));
        }
        if let Some(guest) = &mut self.guest {
            guest.poll_events(now);
            if guest.ended || guest.host_gone(now) {
                self.leave(ui);
                toast(t("Birlikte dinleme oturumu sona erdi"));
                return;
            }
            let following = guest.locks_controls();
            SHARED.store(following && guest.shared == Some(true), Ordering::Release);
            FOLLOWING.store(following, Ordering::Release);
            guest.advertise(integration.as_deref());
            guest.show_status(ui);
            if self.follow(meta, now) {
                self.leave(ui);
                toast(t(
                    "Arkadaşının şarkısı yüklenemedi. Birlikte dinleme sona erdi.",
                ));
            }
            return;
        }
        self.host_tick(integration.as_deref(), now);
        self.take_suggestions(meta, now);
        self.show_host(ui);
    }

    /// Ev sahibi: oturum kimliği geçici kesintilerde (Discord IPC, parça yüklenmesi, durma,
    /// paylaşılamayan parça) korunur; yalnız izin kaybında, ömür dolunca ya da sunucu
    /// oturumu kalıcı olarak kapatınca yenilenir. Böylece katılmış konuklar ortada kalmaz.
    fn host_tick(&mut self, integration: Option<&Integrations>, now: Instant) {
        let Some(integration) = integration else {
            self.stop_host(None);
            return;
        };
        if let Some(host) = &mut self.host {
            host.poll(now, self.shared);
            host.sync_mode(self.shared, now);
        }
        if let Some(host) = &self.host {
            let exhausted = host.publisher.exhausted();
            if let Some(wait) = host.creation_retry {
                self.stop_host(Some(integration));
                self.next_host = Some(now + wait);
            } else if exhausted || host.ended || now.duration_since(host.born) >= SESSION_LIFETIME {
                self.stop_host(Some(integration));
                self.next_host = Some(now + RETRY_DELAY);
                if exhausted {
                    toast(t("Birlikte dinleme oturumu sona erdi"));
                }
            }
        }
        if self.next_host.is_some_and(|at| now < at) {
            return;
        }
        let name = integration.discord_user();
        let playback = self.local.playback();
        if local_notice_due(
            &mut self.local_notified,
            self.host.is_some(),
            self.local.track.as_ref(),
        ) {
            toast(t(
                "Yerel dosyalar Birlikte dinleme'de paylaşılmaz; bu şarkı katılanlara gönderilmiyor",
            ));
        }
        if self.host.is_none() {
            if name.is_none() || playback.is_none() {
                return;
            }
            self.host = Host::new(now);
        }
        if let Some(host) = &mut self.host {
            // Parça yüklenirken yalnız durum ve Discord'daki parça bilgisi bekler.
            if !host.connected && host.advertised.take().is_some() {
                integration.set_discord_party(None);
            }
            if self.local.loaded || playback.is_none() {
                host.update(integration, name, playback, self.local.source.as_ref(), now);
            }
        }
    }

    /// Öneriler boş çözümleme yuvası açılana kadar bekler; başarısız aramalar ekleme kotasından düşmez.
    fn take_suggestions(&mut self, meta: Option<Meta>, now: Instant) {
        let Some(host) = &mut self.host else { return };
        if !self.shared {
            host.incoming.clear();
            return;
        }
        let Some(meta) = meta else { return };
        host.lookup_times
            .retain(|at| now.saturating_duration_since(*at) < Duration::from_secs(60));
        while host.lookup_times.len() < GUEST_LOOKUPS_PER_MIN
            && host.resolving.len() < GUEST_ADD_IN_FLIGHT
            && host.added.len() + host.resolving.len() < GUEST_ADD_MAX
            && let Some(id) = host.incoming.pop_front()
        {
            if !suggestion_accepted(
                true,
                &id,
                self.local.track.as_ref(),
                &self.local.upcoming,
                &host.added,
                host.resolving.len(),
            ) || host.resolving.contains(&id)
                || host.failures.contains(&id)
            {
                continue;
            }
            host.lookup_times.push_back(now);
            host.resolving.insert(id.clone());
            let session = host.id.clone();
            let yt = meta.yt.clone();
            meta.spawn(async move {
                let query = id.clone();
                let resolved = crate::meta::guarded(async move {
                    tokio::time::timeout(RESOLVE_TIMEOUT, yt.track_by_video_id(&query))
                        .await
                        .unwrap_or_else(|_| {
                            Err(flowy_plugin_api::ProviderError::new(
                                flowy_plugin_api::ErrorKind::Network,
                                "zaman aşımı",
                            ))
                        })
                })
                .await
                .ok();
                let _ = slint::invoke_from_event_loop(move || {
                    with_together(|_, s| s.suggestion_resolved(&session, &id, resolved));
                });
            });
        }
    }

    fn suggestion_resolved(&mut self, session: &str, id: &str, track: Option<Track>) {
        let Some(host) = self
            .host
            .as_mut()
            .filter(|h| h.id == session && h.resolving.contains(id))
        else {
            return;
        };
        let Some(track) = resolve_suggestion(host, &self.local, self.shared, id, track) else {
            return;
        };
        let mut sent = false;
        with_shell(|sh| {
            sent = sh.try_send(AppCommand::AddGuestSuggestion {
                session: session.to_owned(),
                track: Box::new(track),
            });
        });
        if !sent {
            host.resolving.remove(id);
        }
    }

    /// Yükleme üç kez sonuçsuz kalırsa `true` döner.
    fn follow(&mut self, meta: Option<Meta>, now: Instant) -> bool {
        let Some(guest) = &mut self.guest else {
            return false;
        };
        match follow_step(&self.local, guest, meta.is_some(), now) {
            FollowAction::Idle => false,
            FollowAction::GiveUp => true,
            FollowAction::Sync { key, ms, playing } => {
                with_shell(|sh| sh.send(AppCommand::SyncTrack { key, ms, playing }));
                false
            }
            FollowAction::Load => {
                let Some(meta) = meta else {
                    return false;
                };
                let Some(id) = guest.latest.as_ref().map(|s| s.playback.track.clone()) else {
                    return false;
                };
                let revision = guest.revision;
                if let Some(source) = &mut guest.source
                    && let Some(index) = source.tracks.iter().position(|track| track.id == id)
                {
                    source.index = index;
                    play_resolved(&mut self.local, guest, now, None);
                } else {
                    guest.resolving = true;
                    let jeton = guest.initial.then(|| guest.invite.0.clone());
                    let yt = meta.yt.clone();
                    meta.spawn(async move {
                        let query = id.clone();
                        let resolved = crate::meta::guarded(async move {
                            if let Some(jeton) = jeton
                                && let Some(source) = load_source(&yt, &jeton).await
                            {
                                return Ok(Resolved::Source(source));
                            }
                            yt.track_by_video_id(&query).await.map(Resolved::Track)
                        })
                        .await;
                        let _ = slint::invoke_from_event_loop(move || {
                            resolve(revision, &id, resolved.ok());
                        });
                    });
                }
                false
            }
        }
    }
}

async fn load_source(yt: &flowy_ytmusic::YtMusic, jeton: &Jeton) -> Option<Source> {
    let kind = QueueSource::from_shared_id(jeton.kaynak.as_deref()?)?;
    let tracks = tokio::time::timeout(RESOLVE_TIMEOUT, async {
        match &kind {
            QueueSource::Album(id) => yt.album(id).await.map(|album| album.tracks),
            QueueSource::Playlist(id) => yt.playlist(id).await.map(|playlist| playlist.tracks),
            _ => unreachable!("paylaşılamayan kaynak"),
        }
    })
    .await
    .ok()?
    .ok()?;
    let index = if let Some(index) = jeton.dizin {
        index as usize
    } else {
        tracks.iter().position(|track| track.id == jeton.video)?
    };
    if tracks.get(index)?.id != jeton.video {
        return None;
    }
    Some(Source {
        kind,
        tracks,
        seed: jeton.tohum,
        index,
    })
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

/// Ev sahibi bir misafir önerisini kabul eder mi? (saf; bkz. `take_suggestions`)
fn suggestion_accepted(
    shared: bool,
    id: &str,
    current: Option<&Track>,
    upcoming: &HashSet<String>,
    suggested: &HashSet<String>,
    resolving: usize,
) -> bool {
    shared
        && flowy_core::is_video_id(id)
        && !current.is_some_and(|t| t.provider == "ytmusic" && t.id == id)
        && !upcoming.contains(id)
        && !suggested.contains(id)
        && suggested.len() < GUEST_ADD_MAX
        && resolving < GUEST_ADD_IN_FLIGHT
}

/// Çözümlenen öneri kuyruğa gönderilecekse parçayı döner; yalnız kalıcı hatalar `host.failures`'a
/// yazılır, geçici retler (`!shared`, o an çalan ya da kuyruktaki parça) yalnızca `resolving`'i açar.
fn resolve_suggestion(
    host: &mut Host,
    local: &Local,
    shared: bool,
    id: &str,
    track: Option<Track>,
) -> Option<Track> {
    let Some(track) = track.filter(|t| t.provider == "ytmusic" && t.id == id) else {
        host.remember_suggestion(id, false);
        return None;
    };
    if !shared
        || local.upcoming.contains(id)
        || local
            .track
            .as_ref()
            .is_some_and(|t| t.provider == "ytmusic" && t.id == id)
    {
        host.resolving.remove(id);
        return None;
    }
    Some(track)
}

/// Misafirin önerdiği ve ev sahibinin kuyruğa eklediği parçalar (`track_key`); kuyruk
/// satırında "Misafir ekledi" etiketi için. Ev sahibi oturumu bitince temizlenir.
static GUEST_ADDED: std::sync::Mutex<Option<HashSet<String>>> = std::sync::Mutex::new(None);

/// Kuyruk satırı bu parçayı misafir mi ekledi?
pub fn guest_added(key: &str) -> bool {
    GUEST_ADDED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|set| set.contains(key))
}

/// Konuk tarafı: ortak kuyruk açık mı ve öneri kanalı (canlı bağlantının gönderim ucu).
static SHARED: AtomicBool = AtomicBool::new(false);
static GUEST_OUTBOX: std::sync::Mutex<Option<crossbeam_channel::Sender<String>>> =
    std::sync::Mutex::new(None);
static SUGGEST_TIMES: std::sync::Mutex<VecDeque<Instant>> = std::sync::Mutex::new(VecDeque::new());

/// Konuğun "kuyruğa ekle" isteğini ev sahibine öneri olarak gönderir; gösterilecek bildirimi döner.
fn suggest(track: &Track) -> &'static str {
    let Some(frame) = (track.provider == "ytmusic")
        .then(|| live::misafir_ekle_yaz(&track.id))
        .flatten()
    else {
        return t("Bu şarkı ortak kuyruğa eklenemez");
    };
    let now = Instant::now();
    let mut times = SUGGEST_TIMES.lock().unwrap_or_else(|e| e.into_inner());
    times.retain(|at| now.saturating_duration_since(*at) < Duration::from_secs(60));
    if times.len() >= SUGGEST_PER_MIN {
        return t("Çok hızlı öneriyorsun, biraz bekle");
    }
    let sent = GUEST_OUTBOX
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|tx| tx.try_send(frame).is_ok());
    if !sent {
        return t("Öneri şu an gönderilemedi, biraz sonra yeniden dene");
    }
    times.push_back(now);
    t("Öneri oturum sahibinin kuyruğuna gönderildi")
}

fn clear_bar(ui: &AppWindow) {
    let app = ui.global::<AppState>();
    app.set_listen_together("".into());
    app.set_listen_together_status("".into());
    app.set_listen_together_hint("".into());
    app.set_listen_together_host(false);
}

/// Konuk bir oturumu izliyor mu? Komut yolları (pencere, mini çalar, medya tuşları) farklı
/// iş parçacıklarından denetler; bu yüzden atomiktir.
static FOLLOWING: AtomicBool = AtomicBool::new(false);
static LAST_BLOCK_TOAST: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// Konuk izlerken çalmayı değiştiren kullanıcı komutları engellenir (oturum sahibi tek kaynaktır).
/// Birlikte dinlemenin kendi eşitleme komutları (`SyncTrack`, `PlayTrackAt`,
/// `PlaySharedContext`) bu listede değildir.
fn blocked_for_guest(cmd: &AppCommand) -> bool {
    if cmd.is_tune_control() {
        return true;
    }
    matches!(
        cmd,
        AppCommand::PlayContext { .. }
            | AppCommand::PlayTrack(_)
            | AppCommand::PlayHandoff { .. }
            | AppCommand::Next
            | AppCommand::Prev
            | AppCommand::TogglePlay
            | AppCommand::Play
            | AppCommand::Pause
            | AppCommand::Seek(_)
            | AppCommand::SetLoopA
            | AppCommand::SetLoopB
            | AppCommand::ClearLoop
            | AppCommand::StartRadio(_)
            | AppCommand::Preview(_)
            | AppCommand::RestoreQueue { .. }
            | AppCommand::AddNext(_)
            | AppCommand::AddLast(_)
            | AppCommand::AddNextMany(_)
            | AppCommand::AddLastMany(_)
            | AppCommand::AddAt { .. }
            | AppCommand::SetRepeat(_)
            | AppCommand::SetShuffle(_)
            | AppCommand::SetShuffleMode(_)
            | AppCommand::CycleShuffle { .. }
            | AppCommand::ClearUpcoming
            | AppCommand::ClearManual
            | AppCommand::RemoveUpcoming(_)
            | AppCommand::RemoveUpcomingGroup { .. }
            | AppCommand::RestoreUpcomingGroup { .. }
            | AppCommand::QueueEditHistory { .. }
            | AppCommand::MoveUpcoming(..)
            | AppCommand::MoveUpcomingGroup { .. }
            | AppCommand::DropHiddenArtistTracks
            | AppCommand::AcceptRecommendation { .. }
            | AppCommand::AcceptCurrentRecommendation { .. }
            | AppCommand::RejectRecommendation(_)
            | AppCommand::RejectCurrentRecommendation { .. }
            | AppCommand::TrackBlockChanged { .. }
            | AppCommand::SetAutoRadio(_)
    )
}

#[derive(Debug, PartialEq)]
enum GuestCommand<'a> {
    Pass,
    Block,
    /// Ortak kuyruk açık: "kuyruğa ekle" ev sahibine öneri olur (yerel kuyruğa eklenmez).
    Suggest(&'a Track),
    SuggestMany,
}

fn guest_decision(cmd: &AppCommand, following: bool, shared: bool) -> GuestCommand<'_> {
    if !following || !blocked_for_guest(cmd) {
        return GuestCommand::Pass;
    }
    match cmd {
        AppCommand::AddNext(track) | AppCommand::AddLast(track) if shared => {
            GuestCommand::Suggest(track)
        }
        AppCommand::AddNextMany(tracks)
        | AppCommand::AddLastMany(tracks)
        | AppCommand::AddAt { tracks, .. }
            if shared =>
        {
            match tracks.as_slice() {
                [track] => GuestCommand::Suggest(track),
                _ => GuestCommand::SuggestMany,
            }
        }
        _ => GuestCommand::Block,
    }
}

/// Komut gönderilmeden önce çağrılır: konuk izlerken çalmayı değiştiren komutu yutar, kısa bir
/// bildirim gösterir ve `true` döner. Herhangi bir iş parçacığından çağrılabilir.
pub fn guest_blocks(cmd: &AppCommand) -> bool {
    match guest_decision(
        cmd,
        FOLLOWING.load(Ordering::Acquire),
        SHARED.load(Ordering::Acquire),
    ) {
        GuestCommand::Pass => return false,
        GuestCommand::Suggest(track) => {
            toast(suggest(track));
            return true;
        }
        GuestCommand::SuggestMany => {
            toast(t("Ortak kuyruğa şarkılar tek tek önerilir"));
            return true;
        }
        GuestCommand::Block => {}
    }
    let now = Instant::now();
    let mut last = LAST_BLOCK_TOAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_none_or(|at| now.saturating_duration_since(at) >= BLOCK_TOAST_EVERY) {
        *last = Some(now);
        toast(t(GUEST_BLOCKED));
    }
    true
}

fn play_resolved(local: &mut Local, guest: &mut Guest, now: Instant, track: Option<Track>) {
    let Some(sample) = &guest.latest else { return };
    let playing = sample.playback.playing;
    let command = if let Some(track) = track {
        let ms = sample.position_at(now, track.duration_ms);
        AppCommand::PlayTrackAt { track, ms, playing }
    } else if let Some(source) = &guest.source {
        let ms = sample.position_at(now, source.tracks[source.index].duration_ms);
        AppCommand::PlaySharedContext {
            tracks: source.tracks.clone(),
            start: source.index,
            source: source.kind.clone(),
            seed: source.seed,
            ms,
            playing,
        }
    } else {
        return;
    };
    local.begin_load();
    guest.retry.dispatched(now);
    with_shell(|sh| sh.send(command));
    guest.start_live();
}

fn resolve(revision: u64, id: &str, resolved: Option<Resolved>) {
    with_together(|_, s| {
        let Some(guest) = s.guest.as_mut().filter(|g| g.revision == revision) else {
            return;
        };
        guest.resolving = false;
        if guest.latest.as_ref().is_none_or(|s| s.playback.track != id) {
            guest.retry.reset();
            return;
        }
        let now = Instant::now();
        match resolved {
            Some(Resolved::Track(track)) => play_resolved(&mut s.local, guest, now, Some(track)),
            Some(Resolved::Source(source)) => {
                guest.source = Some(source);
                play_resolved(&mut s.local, guest, now, None);
            }
            None => guest.retry.dispatched(now),
        }
    });
}

pub fn install(ui: &AppWindow, activate: fn()) {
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
                _timer: timer,
                local: Local::default(),
                host: None,
                guest: None,
                revision: 0,
                next_host: None,
                local_notified: None,
                activate,
                pending_invite: None,
                settings_loaded: false,
                shared: false,
            },
        ));
    });
    ui.global::<AppState>().on_leave_listen_together(leave);
    ui.global::<AppState>()
        .on_set_listen_together_shared(set_shared_queue);
}

/// Ev sahibi ortak kuyruğu açar ya da kapatır (sunucuya bir sonraki tikte gider).
pub fn set_shared_queue(on: bool) {
    with_together(|ui, state| {
        state.shared = on;
        ui.global::<AppState>().set_listen_together_shared(on);
    });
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
    FOLLOWING.store(false, Ordering::Release);
    TOGETHER.with_borrow_mut(|slot| {
        if let Some((_, mut state)) = slot.take() {
            state.stop_host(integrations().as_deref());
        }
    });
}

pub(crate) fn core_event(event: &CoreEvent) {
    with_together(|ui, state| {
        if let CoreEvent::GuestSuggestionResult { session, id, added } = event {
            if let Some(host) = state.host.as_mut().filter(|host| &host.id == session) {
                host.remember_suggestion(id, *added);
            }
            return;
        }
        if !state.local.on_event(event) {
            return;
        }
        if !state.permitted(ui) {
            state.stop_host(integrations().as_deref());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_files_are_never_published_and_the_host_is_told_once() {
        let local = flowy_plugin_api::Track {
            provider: flowy_core::LOCAL_PROVIDER.into(),
            id: "0b0c9c3e-6f64-4f2c-9d62-2d1d2f9c7a11".into(),
            title: "Yerel".into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        };
        let mut l = Local {
            track: Some(local.clone()),
            state: Some(PlaybackState::Playing),
            ..Default::default()
        };
        assert!(l.playback().is_none(), "yerel dosya konuklara gönderilmez");
        l.track.as_mut().unwrap().provider = "ytmusic".into();
        l.track.as_mut().unwrap().id = "dQw4w9WgXcQ".into();
        assert!(l.playback().is_some());
        let mut seen = None;
        assert!(local_notice_due(&mut seen, true, Some(&local)));
        assert!(!local_notice_due(&mut seen, true, Some(&local)), "bir kez");
        assert!(
            !local_notice_due(&mut seen, false, Some(&local)),
            "paylaşım yok"
        );
        assert!(
            local_notice_due(&mut seen, true, Some(&local)),
            "oturum yenilenince"
        );
    }

    #[test]
    fn invitesecret_starts_at_projected_position_and_rejects_the_old_format() {
        let now = Instant::now();
        let ticket = Jeton {
            oturum: "f".repeat(32),
            konuk: "a".repeat(32),
            video: "dQw4w9WgXcQ".into(),
            konum: 1_000,
            zaman: 2_000,
            caliyor: true,
            kaynak: Some("PLtest".into()),
            tohum: Some(1234),
            dizin: Some(2),
            ad: "Ayşe".into(),
        };
        let secret = live::jeton_yaz(&ticket).unwrap();
        let invite = Invite::parse(&secret).unwrap();
        assert_eq!(invite.0, ticket);
        assert!(Invite::parse(&format!("{}.{}.Ayşe", ticket.oturum, ticket.konuk)).is_none());
        let sample = invite.sample(now, 3_000);
        assert_eq!(
            sample.position_at(now + Duration::from_secs(1), None),
            3_000
        );
        assert_eq!(
            sample.position_at(now + Duration::from_secs(1), Some(2_500)),
            2_500
        );
    }

    #[test]
    fn link_join_accepts_only_valid_tokens() {
        let ticket = Jeton {
            oturum: "f".repeat(32),
            konuk: "a".repeat(32),
            video: "dQw4w9WgXcQ".into(),
            konum: 1_000,
            zaman: 2_000,
            caliyor: true,
            kaynak: None,
            tohum: None,
            dizin: None,
            ad: "Ayse".into(),
        };
        let token = live::jeton_baglanti(&ticket).unwrap();
        assert!(!submit_link_join("s2.abc"));
        assert!(!submit_link_join(&format!("{token}%41")));
        assert!(take_link_join().is_none());
        assert!(submit_link_join(&token));
        assert_eq!(take_link_join().as_deref(), Some(token.as_str()));
        assert!(take_link_join().is_none());
    }

    #[test]
    fn publishes_on_change_and_every_minute() {
        let now = Instant::now();
        let playback = Playback {
            track: "dQw4w9WgXcQ".into(),
            position: 1_000,
            playing: true,
        };
        assert!(publish_due(None, &playback, now));
        let last = (&playback, now);
        let next = |secs: u64| Playback {
            position: 1_000 + secs * 1000,
            ..playback.clone()
        };
        let later = now + Duration::from_secs(2);
        assert!(!publish_due(Some(last), &next(2), later));
        assert!(publish_due(Some(last), &next(4), later));
        assert!(publish_due(
            Some(last),
            &Playback {
                playing: false,
                ..next(2)
            },
            later
        ));
        assert!(!publish_due(
            Some(last),
            &next(59),
            now + Duration::from_secs(59)
        ));
        assert!(publish_due(Some(last), &next(60), now + HEARTBEAT));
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

    fn yt_track(id: &str, duration_ms: Option<u64>) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: "Test".into(),
            artists: vec![],
            album: None,
            duration_ms,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn now_playing_event(track: Option<Track>, state: PlaybackState) -> CoreEvent {
        CoreEvent::NowPlaying(flowy_core::NowPlaying {
            track,
            state,
            repeat: flowy_core::RepeatMode::Off,
            shuffle: false,
            volume: 1.0,
            liked: false,
            private_session: false,
            source: None,
            recommended: false,
            smart: false,
            smart_status: Default::default(),
        })
    }

    fn queue_changed_event() -> CoreEvent {
        CoreEvent::QueueChanged {
            tracks: vec![],
            manual: 0,
            revision: 1,
            recommended: vec![],
            shared_context: None,
        }
    }

    fn test_guest(video: &str, position: u64, playing: bool, live: bool, at: Instant) -> Guest {
        let ticket = Jeton {
            oturum: "f".repeat(32),
            konuk: "a".repeat(32),
            video: video.into(),
            konum: position,
            zaman: 2_000,
            caliyor: playing,
            kaynak: None,
            tohum: None,
            dizin: None,
            ad: "Ayşe".into(),
        };
        let mut guest = Guest::new(Invite(ticket), 1, at);
        guest.latest = Some(Sample {
            playback: Playback {
                track: video.into(),
                position,
                playing,
            },
            at,
            age: 0,
            live,
        });
        guest
    }

    #[test]
    fn failed_guest_load_retries_three_times_and_gives_up_even_after_now_playing() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let track = yt_track("dQw4w9WgXcQ", Some(180_000));
        let mut local = Local::default();
        let mut guest = test_guest("dQw4w9WgXcQ", 10_000, true, true, t0);

        // 1. deneme: PlayTrackAt gönderilir; çekirdek akış çözülmeden NowPlaying yayımlar.
        assert_eq!(
            follow_step(&local, &mut guest, true, at(0)),
            FollowAction::Load
        );
        local.begin_load();
        guest.retry.dispatched(at(0));
        guest.initial = false;
        local.on_event(&now_playing_event(
            Some(track.clone()),
            PlaybackState::Playing,
        ));
        local.on_event(&queue_changed_event());
        assert!(
            !local.loaded,
            "akış çözülmeden NowPlaying yükleme onayı sayılmaz"
        );

        // Akış çözümü başarısız olur ve oynatıcı Stopped'a düşer.
        local.on_event(&now_playing_event(
            Some(track.clone()),
            PlaybackState::Stopped,
        ));
        assert_eq!(
            follow_step(&local, &mut guest, true, at(7)),
            FollowAction::Idle
        );
        assert_eq!(
            follow_step(&local, &mut guest, true, at(8)),
            FollowAction::Load
        );

        // 2. deneme de başarısız olur.
        local.begin_load();
        guest.retry.dispatched(at(8));
        local.on_event(&now_playing_event(
            Some(track.clone()),
            PlaybackState::Stopped,
        ));
        local.on_event(&queue_changed_event());
        assert_eq!(
            follow_step(&local, &mut guest, true, at(8 + 14)),
            FollowAction::Idle
        );
        assert_eq!(
            follow_step(&local, &mut guest, true, at(8 + 15)),
            FollowAction::Load
        );

        // 3. deneme de başarısız olur: son bekleme dolunca vazgeçilir.
        local.begin_load();
        guest.retry.dispatched(at(23));
        local.on_event(&now_playing_event(Some(track), PlaybackState::Stopped));
        local.on_event(&queue_changed_event());
        assert_eq!(
            follow_step(&local, &mut guest, true, at(23 + 24)),
            FollowAction::Idle
        );
        assert_eq!(
            follow_step(&local, &mut guest, true, at(23 + 25)),
            FollowAction::GiveUp
        );
    }

    #[test]
    fn load_delay_resyncs_once_playback_position_is_confirmed() {
        for live in [true, false] {
            let t0 = Instant::now();
            let at = |s: u64| t0 + Duration::from_secs(s);
            let track = yt_track("dQw4w9WgXcQ", Some(180_000));
            let mut local = Local::default();
            let mut guest = test_guest("dQw4w9WgXcQ", 10_000, true, live, t0);

            assert_eq!(
                follow_step(&local, &mut guest, true, at(0)),
                FollowAction::Load
            );
            local.begin_load();
            guest.retry.dispatched(at(0));
            guest.initial = false;
            local.on_event(&now_playing_event(
                Some(track.clone()),
                PlaybackState::Playing,
            ));
            local.on_event(&queue_changed_event());

            // 2 sn boyunca hâlâ yükleniyor: örnek uygulanmış sayılmaz, yedek örnek silinmez.
            assert_eq!(
                follow_step(&local, &mut guest, true, at(2)),
                FollowAction::Idle
            );
            assert!(guest.applied_sample.is_none());
            assert!(guest.latest.is_some());

            // 4 sn sonra motor ilk konumu 10_000 ms olarak onaylar: hedef 14_000 ms'ye eşitlenir.
            local.on_event(&CoreEvent::Position {
                ms: 10_000,
                duration_ms: Some(180_000),
            });
            assert!(local.loaded);
            assert_eq!(
                follow_step(&local, &mut guest, true, at(4)),
                FollowAction::Sync {
                    key: track_key(&track),
                    ms: Some(14_000),
                    playing: true,
                }
            );
            assert_eq!(guest.retry.attempts, 0);
            assert_eq!(guest.applied_sample, Some(t0));
            assert_eq!(guest.latest.is_some(), live);

            // Aynı örnek tekrar uygulanmaz ve parça sonradan bittiğinde yeniden yüklenmez.
            assert_eq!(
                follow_step(&local, &mut guest, true, at(5)),
                FollowAction::Idle
            );
            local.on_event(&now_playing_event(Some(track), PlaybackState::Stopped));
            assert_eq!(
                follow_step(&local, &mut guest, true, at(20)),
                FollowAction::Idle
            );
        }
    }

    #[test]
    fn stale_position_before_queue_changed_does_not_confirm_new_load() {
        let track = yt_track("dQw4w9WgXcQ", Some(180_000));
        let mut local = Local::default();
        local.on_event(&now_playing_event(
            Some(track.clone()),
            PlaybackState::Playing,
        ));
        local.on_event(&CoreEvent::Position {
            ms: 5_000,
            duration_ms: Some(180_000),
        });
        assert!(local.loaded);

        local.begin_load();
        assert!(!local.loaded);
        // Yeni komut çekirdeğe ulaşmadan önce gelen eski Position onayı sayılmaz.
        local.on_event(&CoreEvent::Position {
            ms: 5_100,
            duration_ms: Some(180_000),
        });
        assert!(!local.loaded);

        local.on_event(&now_playing_event(Some(track), PlaybackState::Playing));
        local.on_event(&queue_changed_event());
        assert!(!local.loaded);
        assert!(!local.awaiting_load);

        local.on_event(&CoreEvent::Position {
            ms: 60_000,
            duration_ms: Some(180_000),
        });
        assert!(local.loaded);
    }

    /// 6 saatlik ev sahibi zaman çizelgesi (250 ms tik): 3,5 dk'lık parçalar ve her parça
    /// başında 2 sn yükleme (konum 0'da, çalıyor), saatte bir 40 sn takılma, yarım saatte bir
    /// 60 sn duraklatma, 20 dk'da bir 30 sn ileri atlama. (durum, motor onayı) döner.
    fn host_timeline() -> Vec<(Duration, Playback, bool)> {
        const TRACK_MS: u64 = 210_000;
        const LOAD_MS: u64 = 2_000;
        let mut out = Vec::new();
        let mut track = 0u32;
        let mut pos = 0u64;
        let mut track_started = 0u64;
        let mut stalled_until = 0u64;
        let mut paused_until = 0u64;
        let tick = 250u64;
        for i in 0..(6 * 3_600_000 / tick) {
            let now = i * tick;
            if now > 0 && now % 3_600_000 == 1_800_000 {
                stalled_until = now + 40_000;
            }
            if now > 0 && now.is_multiple_of(1_800_000) {
                paused_until = now + 60_000;
            }
            if now > 0 && now % 1_200_000 == 600_000 {
                pos += 30_000;
            }
            let loading = now - track_started < LOAD_MS;
            let playing = now >= paused_until;
            if playing && !loading && now >= stalled_until {
                pos += tick;
            }
            if pos >= TRACK_MS {
                track += 1;
                pos = 0;
                track_started = now;
            }
            out.push((
                Duration::from_millis(now),
                Playback {
                    track: format!("{track:011}"),
                    position: pos,
                    playing,
                },
                !(now - track_started < LOAD_MS),
            ));
        }
        out
    }

    #[test]
    fn host_publishing_stays_well_under_the_session_budget() {
        let t0 = Instant::now();
        let timeline = host_timeline();
        // Eski kural (0.2.9): her tikte `publish_due` (1 sn sapma, 60 sn kalp atışı), yükleme
        // onayı beklenmeden. Bağlantı 1 istek.
        let mut old_last: Option<(Playback, Instant)> = None;
        let mut old_sent = 1u32;
        let mut old_budget_hit = None;
        let mut old_per_minute = std::collections::BTreeMap::<u64, u32>::new();
        for (at, state, _) in &timeline {
            let now = t0 + *at;
            if publish_due(old_last.as_ref().map(|(p, t)| (p, *t)), state, now) {
                old_last = Some((state.clone(), now));
                old_sent += 1;
                *old_per_minute.entry(at.as_secs() / 60).or_default() += 1;
                if old_sent == 400 && old_budget_hit.is_none() {
                    old_budget_hit = Some(*at);
                }
            }
        }
        // Yeni kural: yalnız motor onaylı durum, değişimler + seyrek kalp atışı, hız/bütçe sınırı.
        let mut publisher = Publisher::default();
        publisher.connected();
        let mut per_minute = std::collections::BTreeMap::<u64, u32>::new();
        for (at, state, loaded) in &timeline {
            let now = t0 + *at;
            if *loaded && publisher.due(state, now) {
                publisher.sent(state, now);
                *per_minute.entry(at.as_secs() / 60).or_default() += 1;
            }
        }
        let new_sent = publisher.spent;
        let busiest = per_minute.values().copied().max().unwrap_or(0);
        let old_busiest = old_per_minute.values().copied().max().unwrap_or(0);
        println!(
            "6 sa ev sahibi istekleri: eski={old_sent} (400 bütçesi {:?} sonra doldu, en yoğun dakika={old_busiest}), yeni={new_sent}, en yoğun dakika={busiest}",
            old_budget_hit
                .map(|d| d.as_secs() / 60)
                .map(|m| format!("{m} dk"))
        );
        assert!(
            old_sent > 400,
            "eski kural 6 saatte bütçeyi aşıyordu: {old_sent}"
        );
        assert!(
            new_sent < 250,
            "yeni kural bütçenin çok altında kalmalı: {new_sent}"
        );
        assert!(busiest as usize <= PUBLISH_PER_MIN && busiest < 30);
    }

    #[test]
    fn publisher_settles_rapid_changes_and_respects_budget() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let state = |track: &str, position: u64, playing: bool| Playback {
            track: track.into(),
            position,
            playing,
        };
        let mut p = Publisher::default();
        p.connected();
        // Bağlantıdan sonraki ilk durum hemen gider.
        assert!(p.due(&state("aaaaaaaaaaa", 0, true), at(0)));
        p.sent(&state("aaaaaaaaaaa", 0, true), at(0));
        // Hızlı atlamalar: değişim 750 ms kararlı kalmadan gönderilmez, son durum gider.
        assert!(!p.due(&state("bbbbbbbbbbb", 0, true), at(1_000)));
        assert!(!p.due(&state("ccccccccccc", 0, true), at(1_500)));
        assert!(p.due(&state("ccccccccccc", 0, true), at(1_750)));
        p.sent(&state("ccccccccccc", 0, true), at(1_750));
        // Küçük sapma (yükleme, saat) yayın sebebi değildir; 3 sn üstü atlamadır.
        assert!(!p.due(&state("ccccccccccc", 2_000, true), at(1_750 + 4_000)));
        assert!(!p.due(&state("ccccccccccc", 60_000, true), at(10_000)));
        assert!(p.due(&state("ccccccccccc", 60_000, true), at(10_750)));
        p.sent(&state("ccccccccccc", 60_000, true), at(10_750));
        // Kalp atışı yalnız çalarken ve 5 dk'da bir.
        let later = 10_750 + LIVE_HEARTBEAT.as_millis() as u64;
        let pos = 60_000 + LIVE_HEARTBEAT.as_millis() as u64;
        assert!(p.due(&state("ccccccccccc", pos, true), at(later)));
        // Yumuşak bütçe dolunca yalnız parça/çal-duraklat değişimi; sert bütçede hiçbiri.
        p.spent = PUBLISH_SOFT_BUDGET;
        assert!(!p.due(&state("ccccccccccc", pos, true), at(later)));
        assert!(
            p.due(&state("ccccccccccc", pos, false), at(later)) || {
                // Değişim önce 750 ms bekler.
                p.due(&state("ccccccccccc", pos, false), at(later + 750))
            }
        );
        p.spent = PUBLISH_HARD_BUDGET;
        assert!(!p.due(&state("ddddddddddd", 0, true), at(later + 5_000)));
    }

    #[test]
    fn guest_churn_keeps_the_last_sample_and_mode_sync_can_use_the_hard_budget() {
        let now = Instant::now();
        let mut publisher = Publisher::default();
        let playing = Playback {
            track: "aaaaaaaaaaa".into(),
            position: 0,
            playing: true,
        };
        publisher.sent(&playing, now);
        for second in 1..60 {
            let at = now + Duration::from_secs(second);
            publisher.refresh_for_guest(at);
            assert!(!publisher.due(
                &Playback {
                    position: second * 1000,
                    ..playing.clone()
                },
                at
            ));
        }
        let later = now + LIVE_HEARTBEAT;
        publisher.refresh_for_guest(later);
        let paused = publisher.paused_last(later).unwrap();
        assert!(!paused.playing);
        assert_eq!(paused.position, LIVE_HEARTBEAT.as_millis() as u64);
        publisher.spent = PUBLISH_SOFT_BUDGET;
        assert!(publisher.extra_allowed(later));
        publisher.spent = PUBLISH_HARD_BUDGET - 1;
        publisher.extra_sent(later);
        assert!(publisher.exhausted());
        assert!(!publisher.extra_allowed(later));
    }

    #[test]
    fn unknown_position_duration_does_not_discard_track_duration() {
        let mut local = Local::default();
        local.on_event(&now_playing_event(
            Some(yt_track("aaaaaaaaaaa", Some(180_000))),
            PlaybackState::Playing,
        ));
        local.on_event(&CoreEvent::Position {
            ms: 1_000,
            duration_ms: None,
        });
        assert_eq!(local.duration, Some(180_000));
    }

    #[test]
    fn guest_local_resume_is_corrected_back_to_the_hosts_pause() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let track = yt_track("dQw4w9WgXcQ", Some(180_000));
        let mut local = Local::default();
        let mut guest = test_guest("dQw4w9WgXcQ", 30_000, false, true, t0);
        guest.initial = false;
        local.on_event(&now_playing_event(
            Some(track.clone()),
            PlaybackState::Paused,
        ));
        local.on_event(&CoreEvent::Position {
            ms: 30_000,
            duration_ms: Some(180_000),
        });
        assert_eq!(
            follow_step(&local, &mut guest, true, at(0)),
            FollowAction::Idle
        );
        // Bir sızıntıyla (ör. eski sürüm, medya tuşu) konuk kendi başına devam etti.
        local.on_event(&now_playing_event(
            Some(track.clone()),
            PlaybackState::Playing,
        ));
        local.on_event(&CoreEvent::Position {
            ms: 31_000,
            duration_ms: Some(180_000),
        });
        assert_eq!(
            follow_step(&local, &mut guest, true, at(1_000)),
            FollowAction::Idle,
            "aynı örnek RECHECK dolmadan yeniden uygulanmaz"
        );
        assert_eq!(
            follow_step(&local, &mut guest, true, at(RECHECK.as_millis() as u64 + 1)),
            FollowAction::Sync {
                key: track_key(&track),
                ms: None,
                playing: false,
            },
            "ev sahibi duraklatmışsa konuk yeniden duraklatılır"
        );
    }

    #[test]
    fn guest_waits_at_the_end_of_a_track_instead_of_reloading_it() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let track = yt_track("dQw4w9WgXcQ", Some(180_000));
        let mut local = Local::default();
        let mut guest = test_guest("dQw4w9WgXcQ", 175_000, true, true, t0);
        guest.initial = false;
        local.on_event(&now_playing_event(
            Some(track.clone()),
            PlaybackState::Playing,
        ));
        local.on_event(&CoreEvent::Position {
            ms: 175_000,
            duration_ms: Some(180_000),
        });
        assert_eq!(
            follow_step(&local, &mut guest, true, at(0)),
            FollowAction::Idle
        );
        // Konuğun tek parçalık kuyruğu bitti; ev sahibi bir sonrakini henüz yayınlamadı.
        local.on_event(&now_playing_event(Some(track), PlaybackState::Stopped));
        for ms in [6_000, 30_000, 60_000] {
            assert_eq!(
                follow_step(&local, &mut guest, true, at(ms)),
                FollowAction::Idle,
                "{ms}: yeniden yükleme ya da vazgeçme yok"
            );
        }
    }

    #[test]
    fn hosting_changes_only_at_the_first_and_last_listener() {
        assert!(host_tune_change(None, 0).is_none());
        assert!(matches!(
            host_tune_change(None, 1),
            Some(AppCommand::SetHosting(true))
        ));
        assert!(host_tune_change(Some(1), 2).is_none());
        assert!(host_tune_change(Some(2), 1).is_none());
        assert!(matches!(
            host_tune_change(Some(1), 0),
            Some(AppCommand::SetHosting(false))
        ));
    }

    #[test]
    fn guest_playback_commands_are_blocked_but_sync_commands_pass() {
        let track = yt_track("dQw4w9WgXcQ", Some(180_000));
        for cmd in [
            AppCommand::TogglePlay,
            AppCommand::Next,
            AppCommand::Prev,
            AppCommand::Seek(1_000),
            AppCommand::SetSpeed(1.5),
            AppCommand::SetPitch(2.0),
            AppCommand::SetPreservePitch(false),
            AppCommand::ApplyTunePreset(flowy_core::TunePreset::Slowed),
            AppCommand::ResetTune,
            AppCommand::SetSongTune(true),
            AppCommand::SetRememberTune(true),
            AppCommand::SetLoopA,
            AppCommand::SetLoopB,
            AppCommand::ClearLoop,
            AppCommand::PlayTrack(track.clone()),
            AppCommand::PlayContext {
                tracks: vec![track.clone()],
                start: 0,
                source: QueueSource::Single,
            },
            AppCommand::StartRadio(track.clone()),
            AppCommand::AddNext(track.clone()),
            AppCommand::AddLast(track.clone()),
            AppCommand::SetRepeat(flowy_core::RepeatMode::One),
            AppCommand::SetShuffle(true),
            AppCommand::SetAutoRadio(true),
            AppCommand::ClearUpcoming,
            AppCommand::RemoveUpcoming(0),
            AppCommand::MoveUpcoming(0, 1),
            AppCommand::TrackBlockChanged {
                track: track.clone(),
                blocked: true,
            },
        ] {
            assert!(blocked_for_guest(&cmd), "{cmd:?}");
        }
        for cmd in [
            AppCommand::SyncTrack {
                key: track_key(&track),
                ms: None,
                playing: true,
            },
            AppCommand::PlayTrackAt {
                track: track.clone(),
                ms: 0,
                playing: true,
            },
            AppCommand::PlaySharedContext {
                tracks: vec![track.clone()],
                start: 0,
                source: QueueSource::Single,
                seed: None,
                ms: 0,
                playing: true,
            },
            AppCommand::SetVolume(0.5),
            AppCommand::ToggleLike(track.clone()),
        ] {
            assert!(!blocked_for_guest(&cmd), "{cmd:?}");
        }
        // İzleme yokken (ya da yedek kipte) hiçbir şey engellenmez.
        assert_eq!(
            guest_decision(&AppCommand::TogglePlay, false, true),
            GuestCommand::Pass
        );
        assert_eq!(
            guest_decision(&AppCommand::AddLast(track.clone()), false, true),
            GuestCommand::Pass
        );
        assert_eq!(
            guest_decision(&AppCommand::TogglePlay, true, false),
            GuestCommand::Block
        );
        // Ortak kuyruk açıkken "kuyruğa ekle" öneri olur; çalma denetimi yine engelli.
        let add = AppCommand::AddLast(track.clone());
        assert_eq!(
            guest_decision(&add, true, true),
            GuestCommand::Suggest(&track)
        );
        assert_eq!(guest_decision(&add, true, false), GuestCommand::Block);
        assert_eq!(
            guest_decision(&AppCommand::AddNextMany(vec![track.clone()]), true, true),
            GuestCommand::Suggest(&track)
        );
        assert_eq!(
            guest_decision(
                &AppCommand::AddNextMany(vec![track.clone(), track.clone()]),
                true,
                true
            ),
            GuestCommand::SuggestMany
        );
        assert_eq!(
            guest_decision(&AppCommand::Seek(5), true, true),
            GuestCommand::Block
        );

        // Öneri çerçevesi tam iki alan; YouTube Music dışı parça gönderilmez; dakikalık sınır.
        // (Yalnız bu test GUEST_OUTBOX/SUGGEST_TIMES kullanır; FOLLOWING değiştirilmez.)
        let (tx, rx) = crossbeam_channel::bounded(1);
        *GUEST_OUTBOX.lock().unwrap() = Some(tx);
        SUGGEST_TIMES.lock().unwrap().clear();
        let mut local_track = track.clone();
        local_track.provider = "local".into();
        suggest(&local_track);
        assert!(rx.try_recv().is_err());
        for _ in 0..SUGGEST_PER_MIN {
            suggest(&track);
            let frame: serde_json::Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
            assert_eq!(frame["tip"], "ekle");
            assert_eq!(frame["sarki"], "dQw4w9WgXcQ");
            assert_eq!(frame.as_object().unwrap().len(), 2);
        }
        suggest(&track);
        assert!(rx.try_recv().is_err(), "sınır aşılınca gönderilmez");
        *GUEST_OUTBOX.lock().unwrap() = None;
    }

    #[test]
    fn host_accepts_only_new_suggestions_while_shared_queue_is_on() {
        let current = yt_track("aaaaaaaaaaa", Some(1));
        let upcoming: HashSet<String> = ["bbbbbbbbbbb".to_owned()].into();
        let mut suggested: HashSet<String> = ["ccccccccccc".to_owned()].into();
        let ok = |shared, id: &str, suggested: &HashSet<String>, resolving| {
            suggestion_accepted(shared, id, Some(&current), &upcoming, suggested, resolving)
        };
        assert!(ok(true, "ddddddddddd", &suggested, 0));
        assert!(
            !ok(false, "ddddddddddd", &suggested, 0),
            "yalnız dinle kipi"
        );
        assert!(!ok(true, "aaaaaaaaaaa", &suggested, 0), "çalan parça");
        assert!(!ok(true, "bbbbbbbbbbb", &suggested, 0), "zaten kuyrukta");
        assert!(
            !ok(true, "ccccccccccc", &suggested, 0),
            "daha önce önerildi"
        );
        assert!(!ok(true, "kisa", &suggested, 0), "geçersiz kimlik");
        assert!(!ok(true, "ddddddddddd", &suggested, GUEST_ADD_IN_FLIGHT));
        for i in 0..GUEST_ADD_MAX {
            suggested.insert(format!("{i:011}"));
        }
        assert!(!ok(true, "ddddddddddd", &suggested, 0), "oturum üst sınırı");
    }

    #[test]
    fn guest_controls_lock_only_with_a_live_host_and_leave_after_it_is_gone() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut guest = test_guest("dQw4w9WgXcQ", 0, true, false, t0);
        // Canlı akış yokken (yedek kip) denetim serbest; hiç kurulmadıysa oturum bitmez.
        assert!(!guest.locks_controls());
        guest.connection.koptu();
        guest.host_present(false, at(0));
        assert!(!guest.host_gone(at(1_000)));
        // Ev sahibi canlı: kilitli.
        guest.connection.basarili();
        guest.host_present(true, at(0));
        assert!(guest.locks_controls());
        // Ev sahibi ayrıldı (ev_kapandi): kilit hemen kalkar, HOST_GONE sonra oturum biter.
        guest.connection.koptu();
        guest.host_present(false, at(10));
        assert!(!guest.locks_controls());
        guest.host_present(false, at(60));
        assert!(!guest.host_gone(at(10 + HOST_GONE.as_secs() - 1)));
        assert!(guest.host_gone(at(10 + HOST_GONE.as_secs())));
        // Ev sahibi dönerse sayaç sıfırlanır.
        guest.connection.basarili();
        guest.host_present(true, at(200));
        assert!(!guest.host_gone(at(10_000)));
    }

    #[test]
    fn shared_context_guest_that_moved_to_the_next_track_is_not_reloaded() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let source = || Source {
            kind: QueueSource::Single,
            tracks: vec![
                yt_track("aaaaaaaaaaa", Some(180_000)),
                yt_track("bbbbbbbbbbb", Some(200_000)),
            ],
            seed: None,
            index: 0,
        };
        let mut local = Local::default();
        local.on_event(&now_playing_event(
            Some(yt_track("bbbbbbbbbbb", Some(200_000))),
            PlaybackState::Playing,
        ));
        local.on_event(&CoreEvent::Position {
            ms: 1_000,
            duration_ms: Some(200_000),
        });
        // Ev sahibinin son örneği A'nın sonunu gösteriyor; konuk kendiliğinden B'ye geçti: bekle.
        let mut guest = test_guest("aaaaaaaaaaa", 179_000, true, true, t0);
        guest.initial = false;
        guest.source = Some(source());
        assert_eq!(
            follow_step(&local, &mut guest, true, at(2_000)),
            FollowAction::Idle
        );
        // Ev sahibi A'nın ortasındaysa konuk gerçekten ileride: A yeniden yüklenir.
        let mut guest = test_guest("aaaaaaaaaaa", 60_000, true, true, t0);
        guest.initial = false;
        guest.source = Some(source());
        assert_eq!(
            follow_step(&local, &mut guest, true, at(0)),
            FollowAction::Load
        );
    }

    #[test]
    fn shuffled_guest_advances_to_a_nonadjacent_track_without_reloading() {
        let now = Instant::now();
        let current = yt_track("ccccccccccc", Some(180_000));
        let mut guest = test_guest("aaaaaaaaaaa", 179_000, true, true, now);
        guest.initial = false;
        guest.source = Some(Source {
            kind: QueueSource::Single,
            tracks: vec![
                yt_track("aaaaaaaaaaa", Some(180_000)),
                yt_track("bbbbbbbbbbb", Some(1)),
                current.clone(),
            ],
            seed: Some(0),
            index: 0,
        });
        let mut local = Local::default();
        local.on_event(&now_playing_event(Some(current), PlaybackState::Playing));
        assert_eq!(
            follow_step(&local, &mut guest, true, now),
            FollowAction::Idle
        );
    }

    fn test_host(now: Instant) -> Host {
        Host {
            id: "0".repeat(32),
            guest: "1".repeat(32),
            born: now,
            channel: None,
            connected: false,
            disconnected_at: None,
            publisher: Publisher::default(),
            guests: None,
            ended: false,
            creation_retry: None,
            server_shared: None,
            incoming: VecDeque::new(),
            resolving: HashSet::new(),
            added: HashSet::new(),
            failures: VecDeque::new(),
            lookup_times: VecDeque::new(),
            advertised: None,
        }
    }

    #[test]
    fn host_tune_survives_short_disconnect_and_resumes_after_long_one() {
        let now = Instant::now();
        let mut host = test_host(now);
        let guest = || Olay::Cerceve(Cerceve::Misafir { adet: 1 });
        let mut tick = |seconds, events: Vec<Olay>| {
            let mut changes = Vec::new();
            host.poll_events(now + Duration::from_secs(seconds), false, events, |cmd| {
                let AppCommand::SetHosting(enabled) = cmd else {
                    panic!("hız ve ton komutu bekleniyordu")
                };
                changes.push(enabled);
            });
            changes
        };
        assert_eq!(tick(0, vec![Olay::Bagli, guest()]), [true]);
        assert!(tick(1, vec![Olay::Koptu]).is_empty());
        assert!(tick(30, vec![Olay::Bagli, guest()]).is_empty());
        assert!(tick(31, vec![]).is_empty());
        assert!(tick(32, vec![Olay::Koptu]).is_empty());
        assert!(tick(61, vec![Olay::Koptu]).is_empty());
        assert_eq!(tick(62, vec![]), [false]);
        assert!(tick(63, vec![]).is_empty());
        assert_eq!(tick(64, vec![Olay::Bagli, guest()]), [true]);
        assert_eq!(
            tick(65, vec![Olay::Cerceve(Cerceve::Misafir { adet: 0 })]),
            [false]
        );
    }

    #[test]
    fn host_tune_is_released_once_when_the_session_ends_or_stops() {
        let now = Instant::now();
        let guest = || Olay::Cerceve(Cerceve::Misafir { adet: 1 });
        let poll = |host: &mut Host, seconds, events: Vec<Olay>| {
            let mut changes = 0;
            host.poll_events(now + Duration::from_secs(seconds), false, events, |_| {
                changes += 1;
            });
            changes
        };

        // Süre dolup bırakıldıktan sonra oturumu durdurmak ikinci bir komut göndermez.
        let mut host = test_host(now);
        assert_eq!(poll(&mut host, 0, vec![Olay::Bagli, guest()]), 1);
        assert_eq!(poll(&mut host, 1, vec![Olay::Koptu]), 0);
        assert_eq!(poll(&mut host, 31, vec![]), 1);
        assert!(host.release_tune().is_none());

        // Bekleme sürerken oturum biterse durdurma bir kez bırakır, geride süre kalmaz.
        let mut host = test_host(now);
        assert_eq!(poll(&mut host, 0, vec![Olay::Bagli, guest()]), 1);
        assert_eq!(poll(&mut host, 1, vec![Olay::Koptu, Olay::Bitti]), 0);
        assert!(host.ended);
        assert!(matches!(
            host.release_tune(),
            Some(AppCommand::SetHosting(false))
        ));
        assert!(host.release_tune().is_none());
        assert!(host.disconnected_at.is_none());
        assert_eq!(poll(&mut host, 60, vec![]), 0);
    }

    #[test]
    fn temporary_suggestion_rejections_do_not_poison_host_failures() {
        let now = Instant::now();
        let mut host = test_host(now);
        let id = "aaaaaaaaaaa";
        let track = yt_track(id, Some(180_000));

        // 1. Ortak kuyruk kapandıysa geçici ret: failures'a eklenmez.
        host.resolving.insert(id.into());
        assert!(
            resolve_suggestion(&mut host, &Local::default(), false, id, Some(track.clone()))
                .is_none()
        );
        assert!(!host.resolving.contains(id));
        assert!(!host.failures.contains(&id.to_owned()));

        // 2. Parça o an çalıyorsa geçici ret: failures'a eklenmez.
        let playing_local = Local {
            track: Some(track.clone()),
            ..Default::default()
        };
        host.resolving.insert(id.into());
        assert!(
            resolve_suggestion(&mut host, &playing_local, true, id, Some(track.clone())).is_none()
        );
        assert!(!host.resolving.contains(id));
        assert!(!host.failures.contains(&id.to_owned()));

        // 3. Parça zaten kuyruktaysa geçici ret: failures'a eklenmez.
        let mut queued_local = Local::default();
        queued_local.upcoming.insert(id.into());
        host.resolving.insert(id.into());
        assert!(
            resolve_suggestion(&mut host, &queued_local, true, id, Some(track.clone())).is_none()
        );
        assert!(!host.resolving.contains(id));
        assert!(!host.failures.contains(&id.to_owned()));

        // 4. Uygun durumda parça döner.
        host.resolving.insert(id.into());
        assert!(resolve_suggestion(&mut host, &Local::default(), true, id, Some(track)).is_some());
        assert!(host.resolving.contains(id));
        assert!(host.failures.is_empty());

        // 5. Kalıcı hata (parça bulunamadı / uyumsuz): failures'a eklenir.
        let missing = "bbbbbbbbbbb";
        host.resolving.insert(missing.into());
        assert!(resolve_suggestion(&mut host, &Local::default(), true, missing, None).is_none());
        assert!(!host.resolving.contains(missing));
        assert!(host.failures.contains(&missing.to_owned()));
    }
}
