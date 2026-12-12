//! Discord davetleri ve anlık oynatma eşitlemesi. Ağ çağrıları arayüzü bekletmez.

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

const PUBLISH: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_secs(2);
const STALE: Duration = Duration::from_secs(18);
const MAX_POSITION: u64 = 86_400_000;
const DRIFT_MS: u64 = 2_000;
const LOAD_GRACE: Duration = Duration::from_secs(4);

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

#[derive(Clone)]
struct Invite {
    id: String,
    friend: String,
}

impl Invite {
    fn parse(secret: &str) -> Option<Self> {
        let (id, friend) = secret.split_once('.')?;
        if secret.len() > 128 || !valid_session(id) {
            return None;
        }
        Some(Self {
            id: id.into(),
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
    last: Option<(Snapshot, Instant)>,
    in_flight: bool,
    party: Option<Party>,
}

impl Host {
    fn new() -> Option<Self> {
        Some(Self {
            id: random_id()?,
            token: random_id()?,
            last: None,
            in_flight: false,
            party: None,
        })
    }

    fn publish_due(&self, state: &Snapshot, now: Instant) -> bool {
        !self.in_flight
            && self.last.as_ref().is_none_or(|(old, at)| {
                let elapsed = now.saturating_duration_since(*at);
                let expected = if old.playing {
                    old.position.saturating_add(elapsed.as_millis() as u64)
                } else {
                    old.position
                };
                elapsed >= PUBLISH
                    || old.track != state.track
                    || old.playing != state.playing
                    || expected.abs_diff(state.position) > 1_000
            })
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
    loaded_at: Option<Instant>,
    applied_sample: Option<Instant>,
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
            loaded_at: None,
            applied_sample: None,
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

    fn current(&self, revision: u64, track: &str) -> bool {
        self.revision == revision
            && self
                .latest
                .as_ref()
                .is_some_and(|(s, _, _)| s.playback.track == track)
    }
}

enum Request {
    Publish {
        id: String,
        token: String,
        playback: Snapshot,
    },
    End {
        id: String,
        token: String,
    },
    Read {
        id: String,
        revision: u64,
    },
    Stop(Sender<()>),
}

enum Reply {
    Published { id: String, status: Option<u16> },
    State { revision: u64, result: ReadResult },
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
                playback,
            } => {
                let status = client
                    .as_ref()
                    .and_then(|c| {
                        c.post(format!("{RELAY_ORIGIN}/v1/oturum/{id}"))
                            .bearer_auth(token)
                            .json(&playback)
                            .send()
                            .ok()
                    })
                    .map(|r| r.status().as_u16());
                Reply::Published { id, status }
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
            Request::Read { id, revision } => {
                let start = Instant::now();
                let response = client
                    .as_ref()
                    .and_then(|c| c.get(format!("{RELAY_ORIGIN}/v1/oturum/{id}")).send().ok());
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
}

impl Together {
    fn stop_host(&mut self, integrations: Option<&Integrations>) {
        if let Some(host) = self.host.take() {
            if let Some(i) = integrations {
                i.set_discord_party(None);
            }
            if host.last.is_some() {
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
        self.next_host = Some(Instant::now() + PUBLISH);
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
        let invite = integration
            .as_ref()
            .and_then(|i| i.take_discord_join())
            .and_then(|s| Invite::parse(&s));
        if !self.permitted(ui) {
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
                        revision: guest.revision,
                    })
                    .is_ok();
                guest.last_poll = Some(now);
            }
            self.follow(meta, now);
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
                    playback: state.clone(),
                })
                .is_ok();
            host.last = Some((state, now));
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
            Reply::Published { id, status } => {
                let Some(host) = self.host.as_mut().filter(|h| h.id == id) else {
                    return;
                };
                host.in_flight = false;
                if status == Some(403) {
                    self.stop_host(integration);
                    self.next_host = Some(now + PUBLISH);
                } else if status == Some(204)
                    && host.party.is_none()
                    && let Some(i) = integration
                    && let Some(name) = i.discord_user()
                {
                    let party = Party {
                        id: id.clone(),
                        join: format!("{id}.{}", display_name(&name)),
                    };
                    host.party = Some(party.clone());
                    i.set_discord_party(Some(party));
                } else if status != Some(204)
                    && host.party.take().is_some()
                    && let Some(i) = integration
                {
                    i.set_discord_party(None);
                }
            }
            Reply::State { revision, result } => {
                let Some(guest) = self.guest.as_mut().filter(|g| g.revision == revision) else {
                    return;
                };
                guest.in_flight = false;
                match result {
                    ReadResult::Active(remote, latency)
                        if remote.age() < STALE.as_millis() as u64 =>
                    {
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

    fn follow(&mut self, meta: Option<crate::meta::Meta>, now: Instant) {
        let Some(guest) = &mut self.guest else { return };
        let Some((remote, at, latency)) = &guest.latest else {
            return;
        };
        if guest
            .loaded_at
            .is_some_and(|loaded| now.saturating_duration_since(loaded) < LOAD_GRACE)
            && self
                .local
                .track
                .as_ref()
                .is_none_or(|t| t.id != remote.playback.track)
        {
            return;
        }
        if let Some(track) = self
            .local
            .track
            .as_ref()
            .filter(|t| t.provider == "ytmusic" && t.id == remote.playback.track)
        {
            // Her ağ örneği en fazla bir düzeltme üretir; motor tekrar konum verene kadar beklenir.
            if self.local.state == Some(PlaybackState::Stopped) || guest.applied_sample == Some(*at)
            {
                return;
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
            && guest.resolving.as_deref() != Some(&remote.playback.track)
        {
            let id = remote.playback.track.clone();
            let revision = guest.revision;
            guest.resolving = Some(id.clone());
            let yt = meta.yt.clone();
            meta.spawn(async move {
                let query = id.clone();
                let track =
                    crate::meta::guarded(async move { yt.track_by_video_id(&query).await }).await;
                let _ = slint::invoke_from_event_loop(move || resolve(revision, &id, track.ok()));
            });
        }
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
        let Some(guest) = s.guest.as_mut().filter(|g| g.current(revision, id)) else {
            return;
        };
        guest.resolving = None;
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
        guest.loaded_at = Some(Instant::now());
        guest.applied_sample = Some(*at);
        let playing = remote.playback.playing;
        with_shell(|sh| sh.send(AppCommand::PlayTrackAt { track, ms, playing }));
    });
}

pub fn install(ui: &AppWindow) {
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
            },
        ));
    });
    ui.global::<AppState>().on_leave_listen_together(leave);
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
        assert_eq!(correction(4_000, 6_000), None);
        assert_eq!(correction(8_001, 6_000), Some(6_000));
    }

    #[test]
    fn state_machine_keeps_one_request_and_ignores_stale_resolutions() {
        let now = Instant::now();
        let mut host = Host::new().unwrap();
        assert_ne!(host.id, host.token);
        assert!(valid_session(&host.id) && valid_session(&host.token));
        let playing = playback(true);
        assert!(host.publish_due(&playing, now));
        host.last = Some((playing.clone(), now));
        assert!(!host.publish_due(&playing, now));
        assert!(host.publish_due(&playback(false), now));
        host.in_flight = true;
        assert!(!host.publish_due(&playback(false), now + PUBLISH));
        host.in_flight = false;
        assert!(host.publish_due(&playing, now + PUBLISH));

        let invite = Invite::parse(&format!("{}.Deniz", host.id)).unwrap();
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
}
