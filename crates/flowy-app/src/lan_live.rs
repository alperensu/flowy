//! Canlı LAN eşitleme (S1): "şu an çalan" bilgisi iki yönde, temel uzaktan kumanda ve
//! kitaplık değişikliği bildirimi. Arayüzden bağımsız; ekrana çizim `pages/devices.rs`'te.
//!
//! - **Yayıncı** (`pusher`): bu cihazın çaldığını saniyede bir değerlendirir; değiştiyse ya da
//!   kalp atışı vaktiyse hosta (masaüstü: bağlı cihazlara, telefon: bağlı bilgisayara) bildirir.
//! - **Olay döngüsü** (`events_loop`): her eşleşmiş bilgisayar için uzun yoklama; `CatalogHint`
//!   gelince aynayı tazeler, `Player` ile karşının çaldığını saklar, `Command`'ı çalıştırır.
//!   Bağlantı koparsa üstel geri çekilme ve (yalnız telefonda) UDP ile yeniden bulma.
//! - **Uzaktan komut** (`AppHandler`): komut çekirdeğin kendi iş parçacığında, uygulanmadan
//!   hemen önce izin + son tarih + oynatma üretimi denetiminden geçer (`AppCommand::Guarded`).
//!
//! Hiçbir uzak kitaplık yazması yoktur.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use flowy_core::{AppCommand, CommandGuard, ControllerHandle, CoreEvent, NowPlaying, RepeatMode};
use flowy_lan::wire::{
    CmdOutcome, LanRemoteOp, LiveEvent, PresenceReport, PresenceTrack, RemoteRequestOut, RepeatWire,
};
use flowy_lan::{
    LanError, RemoteExec, RemoteHandler,
    discovery::{Discovery, LISTEN_PORT},
    execute_at_core,
};
use flowy_plugin_api::Track;

use crate::lan_service::LanService;

/// Telefonun ses ölçeği: çekirdeğin 0..1 konumu %0..200'dür; masaüstünde %0..100.
pub fn volume_pct(core: f32, android: bool) -> u32 {
    let top = if android { 200.0 } else { 100.0 };
    (core.clamp(0.0, 1.0) * top).round() as u32
}

/// Uzaktan gelen yüzdenin (en çok %100) bu cihazın çekirdek konumuna çevrilmesi. Uzaktan
/// komut sesi hiçbir zaman %100'ün üstüne çıkaramaz; telefonda bu çekirdek konumunun yarısıdır.
pub fn core_volume_from_pct(percent: u8, android: bool) -> f32 {
    let pct = f32::from(percent.min(100));
    if android { pct / 200.0 } else { pct / 100.0 }
}

pub fn op_to_cmd(op: LanRemoteOp, android: bool) -> AppCommand {
    match op {
        LanRemoteOp::Play => AppCommand::Play,
        LanRemoteOp::Pause => AppCommand::Pause,
        LanRemoteOp::TogglePlay => AppCommand::TogglePlay,
        LanRemoteOp::Next => AppCommand::Next,
        LanRemoteOp::Prev => AppCommand::Prev,
        LanRemoteOp::Seek { ms } => AppCommand::Seek(ms),
        LanRemoteOp::SetVolume { percent } => {
            AppCommand::SetVolume(core_volume_from_pct(percent, android))
        }
        LanRemoteOp::SetShuffle { on } => AppCommand::SetShuffle(on),
        LanRemoteOp::SetRepeat { mode } => AppCommand::SetRepeat(match mode {
            RepeatWire::Off => RepeatMode::Off,
            RepeatWire::All => RepeatMode::All,
            RepeatWire::One => RepeatMode::One,
        }),
    }
}

fn presence_track(t: &Track) -> Option<PresenceTrack> {
    let artist = t
        .artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    Some(PresenceTrack {
        provider: t.provider.clone(),
        id: t.id.clone(),
        title: t.title.clone(),
        artist,
    })
}

/// Bu cihazın "şu an çalan" raporu. Özel oturumda yalnız `{private: true}` gider.
pub fn build_presence(
    np: &NowPlaying,
    position_ms: u64,
    duration_ms: Option<u64>,
    playback_gen: u64,
    accepting_control: bool,
    android: bool,
) -> PresenceReport {
    if np.private_session {
        return PresenceReport::private_only(accepting_control);
    }
    PresenceReport {
        private: false,
        track: np.track.as_ref().and_then(presence_track),
        position_ms,
        duration_ms,
        playing: matches!(np.state, flowy_audio::PlaybackState::Playing),
        playback_gen,
        volume_pct: volume_pct(np.volume, android),
        shuffle: np.shuffle,
        repeat: match np.repeat {
            RepeatMode::Off => "off",
            RepeatMode::All => "all",
            RepeatMode::One => "one",
        }
        .to_string(),
        accepting_control,
        sent_at_ms: 0,
    }
}

fn android() -> bool {
    cfg!(target_os = "android")
}

// ---- Durum ------------------------------------------------------------------------------

struct Live {
    handle: Option<ControllerHandle>,
    now: Option<NowPlaying>,
    position: (u64, Option<u64>, Instant),
    /// Bağlı bilgisayarın çaldığı (host → bu cihaz).
    host_presence: HashMap<String, (PresenceReport, Instant)>,
    /// Bilgisayara komut gönderebilir miyiz (rıza + izin).
    can_control: HashMap<String, bool>,
    /// Hostun komutlarında tekrar koruması: (host, oturum) → son `n`.
    last_cmd: HashMap<(String, String), u64>,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);
/// Diğer cihazlar bu cihazda çalmayı yönetebilsin (telefon rızası, varsayılan açık).
static ACCEPT: AtomicBool = AtomicBool::new(true);
/// Bağlantı/rıza değişince artar: yolda olan komutlar yürütme noktasında bunu görür.
static LINK_EPOCH: AtomicU64 = AtomicU64::new(0);
static SESSION: OnceLock<String> = OnceLock::new();
static CMD_N: AtomicU64 = AtomicU64::new(0);

pub const ACCEPT_KEY: &str = "lan.accept_control";

fn with_live<R>(f: impl FnOnce(&mut Live) -> R) -> R {
    let mut g = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let l = g.get_or_insert_with(|| Live {
        handle: None,
        now: None,
        position: (0, None, Instant::now()),
        host_presence: HashMap::new(),
        can_control: HashMap::new(),
        last_cmd: HashMap::new(),
    });
    f(l)
}

pub fn set_handle(h: ControllerHandle) {
    with_live(|l| l.handle = Some(h));
}

fn handle() -> Option<ControllerHandle> {
    with_live(|l| l.handle.clone())
}

pub fn accepting_control() -> bool {
    ACCEPT.load(Ordering::SeqCst)
}

/// Telefon rızası: kapatınca yolda olan komutlar yürütme noktasında reddedilir.
pub fn set_accepting_control(on: bool) {
    ACCEPT.store(on, Ordering::SeqCst);
    LINK_EPOCH.fetch_add(1, Ordering::SeqCst);
}

pub fn load_accept(store: &flowy_store::Store) {
    ACCEPT.store(
        store.get::<bool>(ACCEPT_KEY).unwrap_or(true),
        Ordering::SeqCst,
    );
}

/// `Shell::apply` her çekirdek olayında çağırır (arayüz iş parçacığı; yalnız bellek işi).
pub fn on_core_event(ev: &CoreEvent) {
    match ev {
        CoreEvent::NowPlaying(np) => with_live(|l| l.now = Some(np.clone())),
        CoreEvent::Position { ms, duration_ms } => {
            with_live(|l| l.position = (*ms, *duration_ms, Instant::now()));
        }
        // Beğeni ve liste değişimi: kitaplık izleyicisi zaten yazımı görür; bu, gecikmeyi kısaltır.
        CoreEvent::LikedChanged { .. } | CoreEvent::PlaylistChanged { .. } => {
            if let Some(s) = crate::pages::devices::service() {
                s.host().notify_catalog_changed();
            }
        }
        _ => {}
    }
}

/// Bu cihazın şu anki raporu (`None`: henüz bir şey bilinmiyor).
fn current_presence() -> Option<(PresenceReport, Instant)> {
    with_live(|l| {
        let np = l.now.as_ref()?;
        let (pos, dur, at) = l.position;
        // Çalıyorsa konum, son bildirimden bu yana geçen süreyle ilerletilir.
        let pos = if matches!(np.state, flowy_audio::PlaybackState::Playing) {
            pos + at.elapsed().as_millis() as u64
        } else {
            pos
        };
        let g = l.handle.as_ref().map_or(0, ControllerHandle::playback_gen);
        Some((
            build_presence(np, pos, dur, g, accepting_control(), android()),
            at,
        ))
    })
}

/// Karşının (bağlı bilgisayarın) son raporu ve yaşı.
pub fn host_presence(host_id: &str) -> Option<(PresenceReport, Duration)> {
    with_live(|l| {
        l.host_presence
            .get(host_id)
            .map(|(p, at)| (p.clone(), at.elapsed()))
    })
}

pub fn can_control_host(host_id: &str) -> bool {
    with_live(|l| l.can_control.get(host_id).copied().unwrap_or(false))
}

// ---- Uzaktan komut: çekirdekte yürütme ---------------------------------------------------

/// Uzak komutu çekirdeğin kendi iş parçacığında, uygulanmadan hemen önce denetler.
pub struct AppHandler;

impl RemoteHandler for AppHandler {
    fn execute(&self, exec: RemoteExec) -> CmdOutcome {
        let cmd = op_to_cmd(exec.op, android());
        // Birlikte dinlemede konuk kilidi arayüzle birebir aynı kuralla uygulanır.
        if crate::listen_together::guest_blocks(&cmd) {
            return CmdOutcome::Denied;
        }
        let Some(handle) = handle() else {
            return CmdOutcome::TargetOffline;
        };
        execute_at_core(exec, Duration::from_secs(5), move |check| {
            handle.try_send(AppCommand::Guarded {
                cmd: Box::new(cmd),
                guard: CommandGuard(Arc::new(move |current_gen| check.run(current_gen))),
            })
        })
    }
}

/// Hostun gönderdiği bir komut (telefonda): tekrar ve rıza denetimi, sonra çekirdekte yürütme.
fn run_host_command(
    host_id: &str,
    session: String,
    n: u64,
    ttl_ms: u64,
    expect_gen: Option<u64>,
    op: LanRemoteOp,
) {
    let fresh = with_live(|l| {
        let last = l
            .last_cmd
            .entry((host_id.to_string(), session))
            .or_insert(0);
        if n > *last {
            *last = n;
            true
        } else {
            false
        }
    });
    if !fresh {
        return;
    }
    let epoch = LINK_EPOCH.load(Ordering::SeqCst);
    let exec = RemoteExec {
        requester: flowy_lan::wire::FROM_HOST.to_string(),
        op,
        expect_gen,
        deadline: Instant::now() + Duration::from_millis(ttl_ms.min(10_000)),
        permitted: Arc::new(move || {
            accepting_control() && LINK_EPOCH.load(Ordering::SeqCst) == epoch
        }),
    };
    std::thread::spawn(move || {
        AppHandler.execute(exec);
    });
}

/// Bilgisayara komut gönderir (telefondan masaüstüne). Sonuç: host ne dedi.
pub fn send_to_host(
    service: &LanService,
    host_id: &str,
    op: LanRemoteOp,
    expect_gen: Option<u64>,
) -> Result<CmdOutcome, LanError> {
    let client = service.receiver().client(host_id)?;
    let session = SESSION
        .get_or_init(|| uuid::Uuid::new_v4().to_string())
        .clone();
    let n = CMD_N.fetch_add(1, Ordering::SeqCst) + 1;
    client
        .post_remote(&RemoteRequestOut {
            session,
            n,
            expires_in_ms: 5_000,
            target: flowy_lan::wire::TARGET_HOST.to_string(),
            expect_gen,
            op,
        })
        .map(|r| r.outcome)
}

// ---- Yayıncı ----------------------------------------------------------------------------

const HEARTBEAT_PLAYING: Duration = Duration::from_secs(15);
const HEARTBEAT_IDLE: Duration = Duration::from_secs(60);
const POSITION_JUMP_MS: u64 = 2_500;

/// Önceki gönderimle karşılaştırıp yeni gönderim gerekip gerekmediğine karar verir.
pub fn needs_send(
    prev: Option<(&PresenceReport, Instant)>,
    now: &PresenceReport,
    at: Instant,
) -> bool {
    let Some((p, sent)) = prev else { return true };
    let key = |r: &PresenceReport| {
        (
            r.private,
            r.track.as_ref().map(|t| (t.provider.clone(), t.id.clone())),
            r.playing,
            r.playback_gen,
            r.volume_pct,
            r.shuffle,
            r.repeat.clone(),
            r.accepting_control,
        )
    };
    if key(p) != key(now) {
        return true;
    }
    let elapsed = at.saturating_duration_since(sent);
    let beat = if now.playing {
        HEARTBEAT_PLAYING
    } else {
        HEARTBEAT_IDLE
    };
    if elapsed >= beat {
        return true;
    }
    // Konum beklenenden çok saptıysa (sarma) hemen.
    let expected = if p.playing {
        p.position_ms + elapsed.as_millis() as u64
    } else {
        p.position_ms
    };
    now.position_ms.abs_diff(expected) > POSITION_JUMP_MS
}

fn pusher(service: Arc<LanService>, stop: Arc<AtomicBool>) {
    let mut last_host: Option<(PresenceReport, Instant)> = None;
    let mut last_peer: HashMap<String, (PresenceReport, Instant)> = HashMap::new();
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_secs(1));
        let Some((report, _)) = current_presence() else {
            continue;
        };
        let at = Instant::now();
        if service.host().is_running()
            && needs_send(last_host.as_ref().map(|(p, t)| (p, *t)), &report, at)
        {
            service.host().publish_host_presence(report.clone());
            last_host = Some((report.clone(), at));
        }
        for h in service.receiver().hosts().unwrap_or_default() {
            if !can_control_host(&h.host_id) {
                continue;
            }
            let prev = last_peer.get(&h.host_id).map(|(p, t)| (p, *t));
            if !needs_send(prev, &report, at) {
                continue;
            }
            match service
                .receiver()
                .client(&h.host_id)
                .and_then(|c| c.post_presence(&report))
            {
                Ok(()) => {
                    last_peer.insert(h.host_id.clone(), (report.clone(), at));
                }
                Err(LanError::Refused(code)) if code == "control_off" => {
                    with_live(|l| l.can_control.insert(h.host_id.clone(), false));
                }
                Err(_) => {}
            }
        }
    }
}

// ---- Olay döngüsü -----------------------------------------------------------------------

const BACKOFF: [u64; 4] = [1, 2, 5, 15];
/// İki yoklama arasındaki en kısa süre (anında dönen bir yanıt dönguyü döndürmesin).
const POLL_FLOOR: Duration = Duration::from_millis(300);

struct LoopCtx {
    service: Arc<LanService>,
    host_id: String,
    stop: Arc<AtomicBool>,
}

impl LoopCtx {
    fn host_exists(&self) -> bool {
        self.service
            .receiver()
            .store()
            .lan_host(&self.host_id)
            .ok()
            .flatten()
            .is_some()
    }
}

/// Bir eşleşmiş bilgisayar için canlı bağlantı. Eski (v0.4.2) host `/v2`'ye 404 dönerse
/// sessizce biter; v1 çalışmaya devam eder.
fn events_loop(ctx: LoopCtx, v1_only: Arc<AtomicBool>) {
    let mut failures = 0usize;
    let mut discovery: Option<Discovery> = None;
    while !ctx.stop.load(Ordering::SeqCst) && ctx.host_exists() {
        let client = match ctx.service.receiver().client(&ctx.host_id) {
            Ok(c) => c,
            Err(_) => {
                std::thread::sleep(Duration::from_secs(5));
                continue;
            }
        };
        match client.hello() {
            Ok(h) => {
                failures = 0;
                discovery = None;
                let control = h.perms.control;
                with_live(|l| l.can_control.insert(ctx.host_id.clone(), control));
                LINK_EPOCH.fetch_add(1, Ordering::SeqCst);
                // İlk yoklama: host bilinmeyen `since` için anlık görüntü (resync) yollar.
                let mut since = u64::MAX;
                crate::pages::devices::request_refresh(&ctx.host_id);
                crate::pages::devices::live_changed();
                if poll_until_broken(&ctx, &client, &mut since).is_err() {
                    // Yürütme noktasında rıza yeniden okunur: bağlantı değişti.
                    LINK_EPOCH.fetch_add(1, Ordering::SeqCst);
                }
                with_live(|l| {
                    l.host_presence.remove(&ctx.host_id);
                    l.can_control.insert(ctx.host_id.clone(), false);
                });
                crate::pages::devices::live_changed();
            }
            // Eski sürüm: v1'de kal, sessizce çık.
            Err(LanError::NotFound) => {
                v1_only.store(true, Ordering::SeqCst);
                return;
            }
            Err(_) => {}
        }
        failures += 1;
        if failures >= 2 && discovery.is_none() && android() {
            let svc = ctx.service.clone();
            discovery = Discovery::start(
                ctx.service.receiver().clone(),
                std::net::Ipv4Addr::UNSPECIFIED,
                LISTEN_PORT,
                false,
                Arc::new(move |host| {
                    let _ = &svc;
                    crate::pages::devices::request_refresh(host);
                }),
            )
            .ok();
        }
        let wait = BACKOFF[(failures - 1).min(BACKOFF.len() - 1)];
        let until = Instant::now() + Duration::from_secs(wait);
        while Instant::now() < until && !ctx.stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

fn poll_until_broken(
    ctx: &LoopCtx,
    client: &flowy_lan::LanClient,
    since: &mut u64,
) -> Result<(), ()> {
    while !ctx.stop.load(Ordering::SeqCst) {
        let started = Instant::now();
        let resp = client.poll_events(*since, 20).map_err(|_| ())?;
        *since = resp.seq;
        let mut useful = false;
        for ev in resp.events {
            match ev {
                LiveEvent::CatalogHint { .. } => {
                    useful = true;
                    crate::pages::devices::request_refresh(&ctx.host_id);
                }
                LiveEvent::Player { presence, .. } => {
                    useful = true;
                    with_live(|l| {
                        l.host_presence
                            .insert(ctx.host_id.clone(), (presence, Instant::now()));
                    });
                    crate::pages::devices::live_changed();
                }
                LiveEvent::Command {
                    session,
                    n,
                    ttl_ms,
                    expect_gen,
                    op,
                } => {
                    useful = true;
                    run_host_command(&ctx.host_id, session, n, ttl_ms, expect_gen, op);
                }
                LiveEvent::Keepalive => {}
            }
        }
        // Hemen dönen ve boş bir yanıt döngüyü döndürmesin.
        if !useful && started.elapsed() < POLL_FLOOR {
            std::thread::sleep(POLL_FLOOR);
        }
    }
    Ok(())
}

/// Yayıncıyı ve her eşleşmiş bilgisayar için olay döngüsünü başlatır. Bir kez çağrılır.
pub fn start(service: Arc<LanService>) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    load_accept(service.store());
    let stop = Arc::new(AtomicBool::new(false));
    service.host().set_remote_handler(Arc::new(AppHandler));
    service
        .host()
        .on_presence(Arc::new(|_device| crate::pages::devices::live_changed()));
    {
        let (s, st) = (service.clone(), stop.clone());
        std::thread::Builder::new()
            .name("flowy-lan-live-push".into())
            .spawn(move || pusher(s, st))
            .ok();
    }
    std::thread::Builder::new()
        .name("flowy-lan-live-manager".into())
        .spawn(move || {
            // host_id → (durdurma bayrağı, v1'de kaldı, son başlatma)
            type Entry = (Arc<AtomicBool>, Arc<AtomicBool>, Instant);
            let mut running: HashMap<String, Entry> = HashMap::new();
            loop {
                std::thread::sleep(Duration::from_secs(3));
                let hosts = service.receiver().hosts().unwrap_or_default();
                running.retain(|id, (flag, _, _)| {
                    let keep = hosts.iter().any(|h| &h.host_id == id);
                    if !keep {
                        flag.store(true, Ordering::SeqCst);
                    }
                    keep
                });
                for h in hosts {
                    let restart = match running.get(&h.host_id) {
                        None => true,
                        // v1'de kalan host 10 dakikada bir yeniden denenir (güncellenmiş olabilir).
                        Some((_, v1, at)) => {
                            v1.load(Ordering::SeqCst) && at.elapsed() > Duration::from_secs(600)
                        }
                    };
                    if !restart {
                        continue;
                    }
                    let flag = Arc::new(AtomicBool::new(false));
                    let v1 = Arc::new(AtomicBool::new(false));
                    let ctx = LoopCtx {
                        service: service.clone(),
                        host_id: h.host_id.clone(),
                        stop: flag.clone(),
                    };
                    let v1c = v1.clone();
                    std::thread::Builder::new()
                        .name("flowy-lan-live-events".into())
                        .spawn(move || events_loop(ctx, v1c))
                        .ok();
                    running.insert(h.host_id, (flag, v1, Instant::now()));
                }
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_audio::PlaybackState;

    fn np(volume: f32, private: bool) -> NowPlaying {
        NowPlaying {
            track: Some(Track {
                provider: "ytmusic".into(),
                id: "ytvideo0001".into(),
                title: "Şarkı".into(),
                artists: vec![],
                album: None,
                duration_ms: Some(1000),
                thumbnails: vec![],
                explicit: false,
                view_count: None,
            }),
            state: PlaybackState::Playing,
            repeat: RepeatMode::Off,
            shuffle: false,
            volume,
            liked: false,
            private_session: private,
            source: None,
            recommended: false,
            smart: false,
            smart_status: Default::default(),
        }
    }

    #[test]
    fn volume_converts_with_each_sides_own_scale() {
        // Masaüstü: çekirdek 0..1 = %0..100. Telefon: %0..200.
        assert_eq!(volume_pct(1.0, false), 100);
        assert_eq!(volume_pct(0.5, false), 50);
        assert_eq!(volume_pct(1.0, true), 200);
        assert_eq!(volume_pct(0.5, true), 100);
        assert_eq!(volume_pct(0.25, true), 50);
        // Telefondan masaüstüne: telefon %100 raporlar (çekirdek 0.5); masaüstü bunu %100 görür.
        let phone_pct = volume_pct(0.5, true);
        assert_eq!(phone_pct, 100);
        // Masaüstü %60 gönderir → telefon çekirdek konumu 0.3 (= %60), asla 0.6 (= %120) değil.
        assert!((core_volume_from_pct(60, true) - 0.3).abs() < 1e-6);
        assert!((core_volume_from_pct(60, false) - 0.6).abs() < 1e-6);
        // Telefondan masaüstüne %100 = masaüstünde 1.0.
        assert!((core_volume_from_pct(100, false) - 1.0).abs() < 1e-6);
        // Uzaktan komut hiçbir tarafta %100'ün üstüne çıkaramaz.
        assert!((core_volume_from_pct(250, true) - 0.5).abs() < 1e-6);
        assert!((core_volume_from_pct(250, false) - 1.0).abs() < 1e-6);
        // Eşleme komuta da yansır.
        match op_to_cmd(LanRemoteOp::SetVolume { percent: 60 }, true) {
            AppCommand::SetVolume(v) => assert!((v - 0.3).abs() < 1e-6),
            other => panic!("{other:?}"),
        }
        // Telefonun %200 raporu masaüstünde %200 olarak gösterilir (gösterim, komut değil).
        assert_eq!(volume_pct(1.0, true), 200);
    }

    #[test]
    fn private_sessions_report_nothing_but_private() {
        let r = build_presence(&np(0.5, true), 5000, Some(9000), 7, true, false);
        assert!(r.private && r.track.is_none() && r.position_ms == 0 && !r.playing);
        let r = build_presence(&np(0.5, false), 5000, Some(9000), 7, true, false);
        assert!(!r.private && r.track.is_some() && r.playing && r.playback_gen == 7);
        assert_eq!(r.volume_pct, 50);
    }

    #[test]
    fn ops_map_to_the_closed_command_set() {
        assert!(matches!(
            op_to_cmd(LanRemoteOp::Next, false),
            AppCommand::Next
        ));
        assert!(matches!(
            op_to_cmd(LanRemoteOp::Seek { ms: 5 }, false),
            AppCommand::Seek(5)
        ));
        assert!(matches!(
            op_to_cmd(
                LanRemoteOp::SetRepeat {
                    mode: RepeatWire::One
                },
                false
            ),
            AppCommand::SetRepeat(RepeatMode::One)
        ));
    }

    #[test]
    fn presence_is_sent_on_change_heartbeat_and_seek_only() {
        let t = Instant::now();
        let base = build_presence(&np(0.5, false), 10_000, Some(9000), 1, true, false);
        assert!(needs_send(None, &base, t));
        // Aynı şey, birkaç saniye sonra konum doğal ilerlemiş: gönderme.
        let mut later = base.clone();
        later.position_ms = 13_000;
        assert!(!needs_send(
            Some((&base, t)),
            &later,
            t + Duration::from_secs(3)
        ));
        // Sarma: hemen.
        later.position_ms = 60_000;
        assert!(needs_send(
            Some((&base, t)),
            &later,
            t + Duration::from_secs(3)
        ));
        // Parça değişti (üretim): hemen.
        let mut next = base.clone();
        next.playback_gen = 2;
        assert!(needs_send(Some((&base, t)), &next, t));
        // Kalp atışı.
        let mut beat = base.clone();
        beat.position_ms = 10_000 + 16_000;
        assert!(needs_send(
            Some((&base, t)),
            &beat,
            t + Duration::from_secs(16)
        ));
    }
}
