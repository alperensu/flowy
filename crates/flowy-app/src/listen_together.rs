//! Discord davetleri ve canlı oynatma eşitlemesi. Ağ çağrıları arayüzü bekletmez.

mod live;

use std::cell::RefCell;
use std::time::{Duration, Instant};

use flowy_audio::PlaybackState;
use flowy_core::{AppCommand, CoreEvent, QueueSource, SharedContext, track_key};
use flowy_integrations::{Integrations, Party};
use flowy_plugin_api::{MetadataProvider, Track};
use rand::{TryRngCore, rngs::OsRng};
use slint::{ComponentHandle, Timer, TimerMode};

use crate::bridge::{self, with_shell};
use crate::connections::integrations;
use crate::i18n::{mark, t, tf};
use crate::meta::Meta;
use crate::pages::controller::with_pages;
use crate::{AppState, AppWindow, ConnectionsState, SettingsState};
use live::{Baglanti, Cerceve, Jeton, Kanal, Kip, Olay};

const HEARTBEAT: Duration = Duration::from_secs(60);
const SESSION_LIFETIME: Duration = Duration::from_secs(6 * 60 * 60);
const JOIN_SAMPLE_AGE_MS: u64 = 90_000;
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
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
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

struct Host {
    id: String,
    guest: String,
    born: Instant,
    channel: Option<Kanal>,
    connected: bool,
    published: Option<(Playback, Instant)>,
    advertised: Option<(Playback, Option<SharedContext>, Instant)>,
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
            published: None,
            advertised: None,
        })
    }

    fn update(
        &mut self,
        integration: &Integrations,
        name: String,
        state: Playback,
        source: Option<&SharedContext>,
        now: Instant,
    ) {
        if let Some(channel) = &self.channel {
            for event in channel.olaylar.try_iter() {
                match event {
                    Olay::Bagli => {
                        self.connected = true;
                        self.published = None;
                    }
                    Olay::Koptu => self.connected = false,
                    Olay::Cerceve(_) => {}
                }
            }
            if self.connected
                && publish_due(
                    self.published.as_ref().map(|(old, at)| (old, *at)),
                    &state,
                    now,
                )
                && channel
                    .yayin
                    .try_send(live::ev_durum_yaz(
                        &state.track,
                        state.position,
                        state.playing,
                    ))
                    .is_ok()
            {
                self.published = Some((state.clone(), now));
            }
        }
        let advertise = self.advertised.as_ref().is_none_or(|(old, context, at)| {
            context.as_ref() != source || publish_due(Some((old, *at)), &state, now)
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
                    join,
                }));
                self.advertised = Some((state, source.cloned(), now));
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
    source: Option<Source>,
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
            source: None,
        }
    }

    fn start_live(&mut self) {
        if self.initial {
            self.initial = false;
            self.channel = Kanal::baslat(
                self.invite.0.oturum.clone(),
                self.invite.0.konuk.clone(),
                None,
            );
        }
    }

    fn poll_events(&mut self, now: Instant) {
        let Some(channel) = &self.channel else { return };
        for event in channel.olaylar.try_iter() {
            match event {
                Olay::Bagli => self.connection.basarili(),
                Olay::Cerceve(Cerceve::HosGeldin {
                    durum: Some(d),
                    simdi,
                }) if simdi.saturating_sub(d.zaman) < JOIN_SAMPLE_AGE_MS => {
                    self.latest = Some(Sample::from_live(d, now, simdi));
                    self.applied_sample = None;
                }
                Olay::Cerceve(Cerceve::Durum(d)) => {
                    self.connection.basarili();
                    let simdi = d.simdi;
                    self.latest = Some(Sample::from_live(d, now, simdi));
                    self.applied_sample = None;
                }
                Olay::Koptu | Olay::Cerceve(Cerceve::Ev { .. }) => {
                    self.connection.koptu();
                    if self.latest.as_ref().is_some_and(|sample| sample.live) {
                        self.latest = None;
                    }
                }
                Olay::Cerceve(_) => {}
            }
        }
    }

    fn show_status(&self, ui: &AppWindow) {
        let app = ui.global::<AppState>();
        let status = self.connection.durum_metni();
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
            CoreEvent::QueueChanged { shared_context, .. } => {
                self.source.clone_from(shared_context);
                if self.awaiting_load {
                    self.awaiting_load = false;
                    self.loaded = false;
                }
            }
            CoreEvent::Position { ms, duration_ms } => {
                self.position = *ms;
                self.duration = *duration_ms;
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
        if guest.applied_sample == Some(sample.at) {
            return FollowAction::Idle;
        }
        if local.loaded
            && matches!(
                local.state,
                Some(PlaybackState::Playing | PlaybackState::Paused)
            )
        {
            let sample_at = sample.at;
            let live = sample.live;
            let target = sample.position_at(now, local.duration);
            let playing = sample.playback.playing;
            let ms = live::sapma_duzelt(local.position, target);
            guest.retry.reset();
            guest.applied_sample = Some(sample_at);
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
    activate: fn(),
    pending_invite: Option<(Invite, Instant)>,
    settings_loaded: bool,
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
        if self.host.take().is_some()
            && let Some(i) = integrations
        {
            i.set_discord_party(None);
        }
    }

    fn leave(&mut self, ui: &AppWindow) {
        self.guest = None;
        self.local.awaiting_load = false;
        let app = ui.global::<AppState>();
        app.set_listen_together("".into());
        app.set_listen_together_status("".into());
        app.set_listen_together_hint("".into());
        self.next_host = Some(Instant::now() + RETRY_DELAY);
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
            && self
                .host
                .as_ref()
                .is_none_or(|host| host.id != invite.0.oturum)
        {
            self.stop_host(integration.as_deref());
            self.revision = self.revision.wrapping_add(1);
            ui.global::<AppState>()
                .set_listen_together(invite.label().into());
            self.guest = Some(Guest::new(invite, self.revision, now));
        }
        if let Some(guest) = &mut self.guest {
            guest.poll_events(now);
            guest.show_status(ui);
            if self.follow(meta, now) {
                self.leave(ui);
                toast("Arkadaşının şarkısı yüklenemedi. Birlikte dinleme sona erdi.");
            }
            return;
        }
        let Some((integration, name, state)) = integration
            .as_deref()
            .and_then(|i| Some((i, i.discord_user()?, self.local.playback()?)))
        else {
            self.stop_host(integration.as_deref());
            return;
        };
        if self.next_host.is_some_and(|at| now < at) {
            return;
        }
        if self
            .host
            .as_ref()
            .is_some_and(|host| now.duration_since(host.born) >= SESSION_LIFETIME)
        {
            self.stop_host(Some(integration));
        }
        if self.host.is_none() {
            self.host = Host::new(now);
        }
        if let Some(host) = &mut self.host {
            host.update(integration, name, state, self.local.source.as_ref(), now);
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
        }
    });
}

pub(crate) fn core_event(event: &CoreEvent) {
    with_together(|ui, state| {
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
}
