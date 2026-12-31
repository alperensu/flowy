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

use flowy_core::{
    AppCommand, CommandGuard, ControllerHandle, CoreEvent, HandoffSnapshot, NowPlaying, RepeatMode,
};
use flowy_lan::wire::{
    CAP_HANDOFF, CmdOutcome, HandoffPayload, HandoffRequestOut, LanRemoteOp, LiveEvent,
    PresenceReport, PresenceTrack, RemoteRequestOut, RepeatWire,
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
    /// Bilgisayar çalma devrini (`handoff_v1`) biliyor mu (son `hello`'dan).
    host_handoff: HashMap<String, bool>,
    /// Hostun komutlarında tekrar koruması: (host, oturum) → (son `n`, son kullanım sırası).
    /// Her host için en çok [`MAX_CMD_SESSIONS_PER_HOST`] oturum tutulur (en eski atılır).
    last_cmd: HashMap<(String, String), (u64, u64)>,
    cmd_tick: u64,
    /// Her bağlı bilgisayarın bu cihaz için son bildirdiği izin dönemi. Girdi yoksa bağlantı
    /// yoktur (unutuldu ya da koptu): o bilgisayarın komutları yürütülmez.
    host_epoch: HashMap<String, u64>,
    /// Her bilgisayarın olay döngüsünü durduran bayrak (unutulunca hemen kapatılır).
    stops: HashMap<String, Arc<AtomicBool>>,
}

/// Bir bilgisayardan en çok bu kadar komut oturumu hatırlanır.
const MAX_CMD_SESSIONS_PER_HOST: usize = 8;
/// Bir bilgisayarın komut kuyruğu; dolunca yenisi atılır.
const CMD_QUEUE: usize = 32;

static LIVE: Mutex<Option<Live>> = Mutex::new(None);
/// Diğer cihazlar bu cihazda çalmayı yönetebilsin (telefon rızası, varsayılan açık; kayıtlı
/// değer `load_accept` ile arayüz yayımlanmadan önce yüklenir).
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
        host_handoff: HashMap::new(),
        last_cmd: HashMap::new(),
        cmd_tick: 0,
        host_epoch: HashMap::new(),
        stops: HashMap::new(),
    });
    f(l)
}

pub fn set_handle(h: ControllerHandle) {
    with_live(|l| l.handle = Some(h));
}

/// Çekirdek denetleyicisine komut göndermek için (arayüz katmanından).
pub fn controller_handle() -> Option<ControllerHandle> {
    handle()
}

fn handle() -> Option<ControllerHandle> {
    with_live(|l| l.handle.clone())
}

/// Çekirdeğe giden kanal (çalma devri de korumalı komutla buradan uygulanır).
pub(crate) fn core_handle() -> Option<ControllerHandle> {
    handle()
}

/// Devir için bu cihazın çaldığı: sıra, çalıyor mu, tekrar kipi, bu çalmanın başlangıç kimliği
/// ve özel oturum dönemi çekirdekte TEK komutla, özel oturum ve önizleme denetimiyle birlikte
/// okunur (özel oturumda, önizlemede ya da çalan yoksa `None`).
pub fn playback_snapshot(core: &ControllerHandle) -> Option<HandoffSnapshot> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    core.send(AppCommand::SnapshotHandoff(tx));
    rx.recv_timeout(Duration::from_secs(2)).ok().flatten()
}

/// Devir karşıda sürünce bu cihaz duraklar: yalnız devredilen çalma (aynı başlangıç) ve aynı
/// özel oturum dönemi sürüyorsa; bu arada başka bir çalma ya da özel oturum başladıysa
/// duraklatılmaz.
pub fn pause_here_if_handed_off(core: &ControllerHandle, snap: &HandoffSnapshot) {
    core.send(AppCommand::PauseIfHandedOff {
        start_gen: snap.start_gen,
        private_epoch: snap.private_epoch,
    });
}

/// Bağlı bilgisayar çalma devrini biliyor mu.
pub fn host_takes_handoff(host_id: &str) -> bool {
    with_live(|l| l.host_handoff.get(host_id).copied().unwrap_or(false))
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
            pos.saturating_add(at.elapsed().as_millis() as u64)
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

/// Bilgisayarın bu cihaz için bildirdiği izin dönemi ve kumanda izni (yanıtlardan). Döngü
/// durdurulmuşsa (unutuldu) hiçbir şey yazılmaz. `true`: değer değişti.
fn note_host_state(host_id: &str, stop: &AtomicBool, epoch: u64, control: bool) -> bool {
    with_live(|l| {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        let e = l.host_epoch.insert(host_id.to_string(), epoch);
        let c = l.can_control.insert(host_id.to_string(), control);
        e != Some(epoch) || c != Some(control)
    })
}

pub fn host_epoch(host_id: &str) -> Option<u64> {
    with_live(|l| l.host_epoch.get(host_id).copied())
}

/// Bilgisayarla ilgili bütün canlı durumu siler ve yolda olan komutları geçersiz kılar.
fn forget_state(host_id: &str) {
    with_live(|l| {
        l.host_presence.remove(host_id);
        l.can_control.remove(host_id);
        l.host_handoff.remove(host_id);
        l.host_epoch.remove(host_id);
        l.last_cmd.retain(|(h, _), _| h != host_id);
        l.stops.remove(host_id);
    });
    LINK_EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// Kullanıcı bir bilgisayarı unuttu: olay döngüsü hemen durur, o bilgisayarın komutları artık
/// yürütülmez (yolda olanlar yürütme noktasında reddedilir).
pub fn on_host_forgotten(host_id: &str) {
    let flag = with_live(|l| l.stops.get(host_id).cloned());
    if let Some(f) = flag {
        f.store(true, Ordering::SeqCst);
    }
    forget_state(host_id);
    crate::pages::devices::live_changed();
}

// ---- Uzaktan komut: çekirdekte yürütme ---------------------------------------------------

/// Uzak komutu çekirdeğin kendi iş parçacığında, uygulanmadan hemen önce denetler. Sunucunun
/// engellenebilir işçisinde çağrılır: deposu ve çekirdeği kurulurken verilir, arayüz iş
/// parçacığına ait hiçbir durumu okumaz.
pub struct AppHandler {
    store: flowy_store::Store,
    /// Bu cihazın çekirdeği; `None`: uygulamanın çekirdeği (kurulunca `set_handle` ile gelir).
    core: Option<ControllerHandle>,
}

impl AppHandler {
    /// Uygulamanın kendi çekirdeğiyle.
    pub fn new(store: flowy_store::Store) -> Self {
        Self { store, core: None }
    }

    /// Belirli bir çekirdekle (aynı süreçte birden çok örnek: uçtan uca testler).
    pub fn with_core(store: flowy_store::Store, core: ControllerHandle) -> Self {
        Self {
            store,
            core: Some(core),
        }
    }

    fn core(&self) -> Option<ControllerHandle> {
        self.core.clone().or_else(handle)
    }
}

impl RemoteHandler for AppHandler {
    fn handoff(&self, exec: RemoteExec, payload: HandoffPayload) -> CmdOutcome {
        let Some(core) = self.core() else {
            return CmdOutcome::TargetOffline;
        };
        crate::handoff::receive_on_host(&core, &self.store, exec, payload)
    }

    fn execute(&self, exec: RemoteExec) -> CmdOutcome {
        let cmd = op_to_cmd(exec.op, android());
        // Birlikte dinlemede konuk kilidi arayüzle birebir aynı kuralla uygulanır.
        if crate::listen_together::guest_blocks(&cmd) {
            return CmdOutcome::Denied;
        }
        let Some(handle) = self.core() else {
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

/// Bir bilgisayarın komut kuyruğundaki iş: oynatma komutu ya da çalma devri.
pub(crate) enum Job {
    Op(RemoteExec),
    /// Yük, devrin oturumu ve numarası (sonuç bu ikiliye bağlı olarak bilgisayara bildirilir).
    Handoff(RemoteExec, Box<HandoffPayload>, String, u64),
}

/// Hostun gönderdiği bir komut ya da devir (telefonda) yürütülmeye aday mı: rıza açık, oturum
/// kimliği biçimli, bağlantı ve izin dönemi aynı, `n` bu oturumda yeni.
fn accept_host_command(host_id: &str, session: String, n: u64, cmd_epoch: u64) -> bool {
    if !accepting_control() || !flowy_store::is_uuid_like(&session) {
        return false;
    }
    with_live(|l| {
        // Bağlantı yoksa (unutuldu) ya da komut eski izin döneminden kaldıysa yürütülmez.
        if l.host_epoch.get(host_id) != Some(&cmd_epoch) {
            return false;
        }
        l.cmd_tick += 1;
        let tick = l.cmd_tick;
        let key = (host_id.to_string(), session);
        if !l.last_cmd.contains_key(&key) {
            let oldest = {
                let mine: Vec<_> = l
                    .last_cmd
                    .iter()
                    .filter(|((h, _), _)| h == host_id)
                    .map(|(k, (_, used))| (k.clone(), *used))
                    .collect();
                (mine.len() >= MAX_CMD_SESSIONS_PER_HOST)
                    .then(|| mine.into_iter().min_by_key(|(_, used)| *used))
                    .flatten()
            };
            if let Some((k, _)) = oldest {
                l.last_cmd.remove(&k);
            }
        }
        let entry = l.last_cmd.entry(key).or_insert((0, tick));
        entry.1 = tick;
        if n > entry.0 {
            entry.0 = n;
            true
        } else {
            false
        }
    })
}

/// Kabul edilmiş bir komutun yürütme noktası denetimiyle birlikte hâli.
fn host_exec(
    host_id: &str,
    op: LanRemoteOp,
    expect_gen: Option<u64>,
    ttl_ms: u64,
    cmd_epoch: u64,
) -> RemoteExec {
    let link = LINK_EPOCH.load(Ordering::SeqCst);
    let host = host_id.to_string();
    RemoteExec {
        requester: flowy_lan::wire::FROM_HOST.to_string(),
        op,
        expect_gen,
        deadline: Instant::now() + Duration::from_millis(ttl_ms.min(10_000)),
        // Yürütme noktasında yeniden okunur: rıza, bağlantı dönemi ve bilgisayarın izin dönemi.
        permitted: Arc::new(move || command_permitted(&host, link, cmd_epoch)),
    }
}

/// Hostun gönderdiği bir komut (telefonda): rıza, bağlantı, tekrar ve izin dönemi denetimi,
/// sonra bu bilgisayarın sınırlı kuyruğuna. `true`: kuyruğa alındı.
#[allow(clippy::too_many_arguments)]
fn run_host_command(
    host_id: &str,
    queue: &std::sync::mpsc::SyncSender<Job>,
    session: String,
    n: u64,
    ttl_ms: u64,
    expect_gen: Option<u64>,
    cmd_epoch: u64,
    op: LanRemoteOp,
) -> bool {
    if !accept_host_command(host_id, session, n, cmd_epoch) {
        return false;
    }
    let exec = host_exec(host_id, op, expect_gen, ttl_ms, cmd_epoch);
    queue.try_send(Job::Op(exec)).is_ok()
}

/// Hostun gönderdiği çalma devri (telefonda): komutla aynı denetimler, yük yeniden doğrulanır.
fn run_host_handoff(
    host_id: &str,
    queue: &std::sync::mpsc::SyncSender<Job>,
    session: String,
    n: u64,
    ttl_ms: u64,
    cmd_epoch: u64,
    payload: HandoffPayload,
) -> bool {
    // Karşıdan gelen yük, host doğrulamış olsa da burada yeniden denetlenir.
    let Some(payload) = payload.validated() else {
        return false;
    };
    if !accept_host_command(host_id, session.clone(), n, cmd_epoch) {
        return false;
    }
    let exec = host_exec(host_id, LanRemoteOp::Play, None, ttl_ms, cmd_epoch);
    queue
        .try_send(Job::Handoff(exec, Box::new(payload), session, n))
        .is_ok()
}

/// Telefondaki yürütme noktası denetimi: rıza açık, bağlantı aynı dönemde, bilgisayar hâlâ
/// eşleşmiş ve komutun yazıldığı izin dönemi bilgisayarın son bildirdiğiyle aynı.
fn command_permitted(host_id: &str, link: u64, cmd_epoch: u64) -> bool {
    accepting_control()
        && LINK_EPOCH.load(Ordering::SeqCst) == link
        && with_live(|l| l.host_epoch.get(host_id) == Some(&cmd_epoch))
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

/// Bilgisayara çalma devri gönderir (telefondan masaüstüne). Sonuç: hostun yürütme noktası.
/// `still_valid` istek yola çıkmadan hemen önce okunur (özel oturum başladıysa hiçbir şey
/// gönderilmez: `LanError::Cancelled`).
pub fn send_handoff_to_host(
    service: &LanService,
    host_id: &str,
    payload: HandoffPayload,
    still_valid: &dyn Fn() -> bool,
) -> Result<CmdOutcome, LanError> {
    let client = service.receiver().client(host_id)?;
    let session = SESSION
        .get_or_init(|| uuid::Uuid::new_v4().to_string())
        .clone();
    let req = HandoffRequestOut {
        session,
        n: CMD_N.fetch_add(1, Ordering::SeqCst) + 1,
        expires_in_ms: 5_000,
        target: flowy_lan::wire::TARGET_HOST.to_string(),
        payload,
    };
    if !still_valid() {
        return Err(LanError::Cancelled);
    }
    client.post_handoff(&req).map(|r| r.outcome)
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
        p.position_ms.saturating_add(elapsed.as_millis() as u64)
    } else {
        p.position_ms
    };
    now.position_ms.abs_diff(expected) > POSITION_JUMP_MS
}

fn pusher(service: Arc<LanService>, stop: Arc<AtomicBool>) {
    let mut last_host: Option<(PresenceReport, Instant)> = None;
    let mut last_peer: HashMap<String, (PresenceReport, Instant)> = HashMap::new();
    // Bilgisayarın izin dönemi değişince (kumanda kapatılıp açıldı) rapor yeniden gider: host
    // kapatıldığında bu cihazın durumunu unutmuştur.
    let mut seen_epoch: HashMap<String, u64> = HashMap::new();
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
                last_peer.remove(&h.host_id);
                seen_epoch.remove(&h.host_id);
                continue;
            }
            let epoch = host_epoch(&h.host_id).unwrap_or(0);
            if seen_epoch.insert(h.host_id.clone(), epoch) != Some(epoch) {
                last_peer.remove(&h.host_id);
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
                    last_peer.remove(&h.host_id);
                    with_live(|l| l.can_control.insert(h.host_id.clone(), false));
                }
                Err(_) => {}
            }
        }
    }
}

/// Bir telefon bu bilgisayarın kitaplığını değiştirdi (host işlemi işlemiş durumda): çekirdek
/// beğeni ve liste durumunu yeniden okur, kullanıcıya kısa bir bildirim gider. Cihaz adı
/// bildirimden önce temizlenir ve sınırlanır.
struct EditHandler {
    store: flowy_store::Store,
}

impl flowy_lan::LibraryEditHandler for EditHandler {
    fn on_library_edit(&self, s: &flowy_store::LibraryEditSummary) {
        if let Some(h) = handle() {
            if s.likes_changed {
                h.send(AppCommand::RefreshLiked);
            }
            if !s.playlists_changed.is_empty() || s.lists_changed {
                h.send(AppCommand::LocalPlaylistChanged);
            }
        }
        // Açık yerel liste yenilenir; yalnız taşıma içeren düzenleme de (aşağıdaki bildirim
        // yolu onu atlar). Yoksa masaüstü eski konumlarla çalışmaya devam eder.
        if !s.playlists_changed.is_empty() {
            let ids = s.playlists_changed.clone();
            crate::pages::controller::post_pages(move |p| p.local_playlists_edited(&ids));
        }
        let who = flowy_store::safe_text(&s.device_label, 40);
        if s.history_changed {
            crate::pages::controller::post_pages(|p| p.history_synced(false));
        }
        if s.history_held > 0 {
            let msg = crate::i18n::tf(
                "“{who}” dinleme geçmişini sildi; burada ne olacağını Cihazlar sayfasında seç",
                &[("who", &who)],
            );
            crate::bridge::post(move |sh| sh.show_toast(&msg));
        }
        if s.history_changed || s.history_held > 0 {
            crate::pages::devices::live_changed();
        }
        // Her silinen liste için "Geri al": liste aynı kimlik ve aynı şarkı kimlikleriyle döner.
        for d in &s.lists_deleted {
            let text = crate::i18n::tf(
                "“{who}” “{name}” listesini sildi",
                &[
                    ("who", &who),
                    ("name", &flowy_store::safe_text(&d.name, 60)),
                ],
            );
            let (store, backup) = (self.store.clone(), d.backup_id);
            crate::bridge::post(move |sh| {
                sh.show_undo_toast(&text, move || {
                    if store.lan_restore_deleted_playlist(backup).is_ok() {
                        if let Some(h) = handle() {
                            h.send(AppCommand::LocalPlaylistChanged);
                        }
                        crate::likes::lan_changed();
                    }
                });
            });
        }
        if s.deletions_held > 0 {
            let msg = crate::i18n::tf(
                "“{who}” çok sayıda beğeniyi kaldırmak istiyor; Cihazlar sayfasında onayla",
                &[("who", &who)],
            );
            crate::bridge::post(move |sh| sh.show_toast(&msg));
            crate::pages::devices::live_changed();
            if s.likes_changed {
                crate::likes::lan_changed();
            }
            return;
        }
        let msg = if s.backup_quota_full {
            crate::i18n::tf(
                "“{who}” bir listeyi silemedi: silinen liste yedeği kotası dolu — Cihazlar sayfasından eski yedekleri temizleyin",
                &[("who", &who)],
            )
        } else if let Some(n) = s.mass_deleted_lists {
            crate::i18n::tf(
                "“{who}” kısa sürede {n} liste sildi; Cihazlar sayfasındaki geçmişten geri alabilirsin",
                &[("who", &who), ("n", &n)],
            )
        } else if let Some(w) = &s.destructive {
            crate::i18n::tf(
                "“{who}” “{name}” listesinden çok sayıda şarkı çıkardı ({n}); geri almak için listenin geçmişine bak",
                &[
                    ("who", &who),
                    ("name", &flowy_store::safe_text(&w.playlist_name, 60)),
                    ("n", &w.removed),
                ],
            )
        } else if !s.lists_deleted.is_empty() {
            // Silme bildirimi geri al çubuğunda.
            crate::likes::lan_changed();
            return;
        } else if s.likes_changed || s.lists_changed || s.entries_added > 0 || s.entries_removed > 0
        {
            crate::i18n::tf("“{who}” kitaplığı düzenledi", &[("who", &who)])
        } else {
            return;
        };
        crate::bridge::post(move |sh| sh.show_toast(&msg));
        crate::likes::lan_changed();
    }
}

// ---- Giden kutusu (ortak hesap düzenlemeleri) ---------------------------------------------

static KICK: std::sync::LazyLock<(std::sync::Mutex<bool>, std::sync::Condvar)> =
    std::sync::LazyLock::new(Default::default);

/// Vazgeçilmiş işlemler bu aralıkla yeniden denenir.
const REVIVE_EVERY: Duration = Duration::from_secs(6 * 3600);

/// Giden kutusuna yeni değişiklik yazıldı ya da gönderim yeniden denenmeli: gönderici uyanır.
pub fn kick() {
    let (m, c) = &*KICK;
    *m.lock().unwrap_or_else(|e| e.into_inner()) = true;
    c.notify_all();
}

/// Kayıt eşitlemesi istendi: bağlantı kuruldu, bilgisayarda yeni kayıt var ya da izin değişti.
static SYNC_WANTED: AtomicBool = AtomicBool::new(false);
/// Yarıda kalan tur bu kadar sonra yeniden denenir.
const SYNC_RETRY: Duration = Duration::from_secs(15);
/// Yalnız yeni dinlemeler bu aralıkla gönderilir.
const EVENTS_EVERY: Duration = Duration::from_secs(60);

/// Beğeniler bilgisayarla eşitlensin (gönderici iş parçacığında, bağlantı varsa hemen).
pub(crate) fn want_sync() {
    SYNC_WANTED.store(true, Ordering::SeqCst);
    kick();
}

/// Kayıt eşitlemesinin bir bakışı. Bağlantı yoksa ya da gidecek bir şey yoksa ağa çıkmaz; istek
/// bağlantı gelene kadar bekler.
fn sync_tick(
    service: &LanService,
    host: &str,
    retry_at: &mut Option<Instant>,
    events_at: &mut Option<Instant>,
) {
    if host_epoch(host).is_none() || retry_at.is_some_and(|at| Instant::now() < at) {
        return;
    }
    let store = service.receiver().store();
    if !SYNC_WANTED.swap(false, Ordering::SeqCst) && !store.sync_client_dirty(host) {
        // Yeni dinlemeler için bu kadar aralıkla bakılır: her şarkı için ayrı tur açılmaz.
        if events_at.is_some_and(|at| at.elapsed() < EVENTS_EVERY) {
            return;
        }
        *events_at = Some(Instant::now());
        if !store.sync_events_dirty(host) {
            return;
        }
    }
    match service.receiver().sync_round(host) {
        Ok(rep) => {
            *retry_at = None;
            if rep.broke_off || rep.more {
                // Yapılanlar aşağıda gösterilir; kalanı sonra (yarıda kaldıysa) ya da hemen sürer.
                SYNC_WANTED.store(true, Ordering::SeqCst);
                if rep.broke_off || rep.stalled {
                    *retry_at = Some(Instant::now() + SYNC_RETRY);
                } else {
                    kick();
                }
            }
            if rep.changed {
                if let Some(h) = handle() {
                    h.send(AppCommand::RefreshLiked);
                }
                crate::likes::lan_changed();
            }
            if rep.history {
                crate::pages::controller::post_pages(|p| p.history_synced(false));
            }
            let msg = if rep.history_held > 0 {
                Some(crate::i18n::t(
                    "Bilgisayarda dinleme geçmişi silinmiş; burada ne olacağını Cihazlar sayfasında seç",
                ))
            } else if rep.held > 0 {
                Some(crate::i18n::t(
                    "Bilgisayarda çok sayıda beğeni kaldırılmış; Cihazlar sayfasında onayla",
                ))
            } else if rep.merged_now && store.sync_status(host).ghosts > 0 {
                Some(crate::i18n::t(
                    "Bazı beğenilerin bilgisayarda yok; ne yapılacağını Cihazlar sayfasında seç",
                ))
            } else {
                None
            };
            if let Some(msg) = msg {
                crate::bridge::post(move |sh| sh.show_toast(msg));
            }
        }
        Err(_) => {
            SYNC_WANTED.store(true, Ordering::SeqCst);
            *retry_at = Some(Instant::now() + SYNC_RETRY);
        }
    }
    crate::pages::devices::live_changed();
}

/// Eşitleme bakımı (süresi dolan yedek ve geri alma kayıtları); eşleşme gerekmez, kendi aralığı vardır.
fn sync_upkeep(store: &flowy_store::Store) {
    if let Err(e) = store.sync_upkeep() {
        crate::warn(format!("eşitleme bakımı yapılamadı: {e:#}"));
    }
}

/// Geçmiş temizlendi ama ilk eşitlemeden önceki yedek silinemedi (dosya başka bir programda açık):
/// silme bakımda yeniden denenir.
pub(crate) fn note_undeleted_backup(store: &flowy_store::Store) {
    if store.sync_backup_undeleted() {
        crate::warn("eşitleme öncesi yedek silinemedi; yeniden denenecek");
    }
}

/// Bekleyen işlemleri ortak hesap bilgisayarına yollar. Uygulama kapanırken yarıda kalanlar
/// (`sending`) açılışta yeniden `pending` olur; ana bilgisayar işlem kimliğiyle tekrarı eler.
fn outbox_sender(service: Arc<LanService>, stop: Arc<AtomicBool>) {
    let store = service.receiver().store().clone();
    let _ = store.lan_outbox_recover();
    let mut swept: Option<(String, Option<i64>)> = None;
    let mut sweep_in = 0u32;
    let mut revived: Option<Instant> = None;
    let mut sync_retry: Option<Instant> = None;
    let mut sync_events_at: Option<Instant> = None;
    while !stop.load(Ordering::SeqCst) {
        {
            let (m, c) = &*KICK;
            let g = m.lock().unwrap_or_else(|e| e.into_inner());
            let (mut g, _) = c
                .wait_timeout_while(g, Duration::from_secs(2), |kicked| !*kicked)
                .unwrap_or_else(|e| e.into_inner());
            *g = false;
        }
        sync_upkeep(&store);
        let Some(host) = crate::account_edit::home_host(&store) else {
            continue;
        };
        // Vazgeçilmiş işlemler (yanıtı okunamayan) günde birkaç kez yeniden denenir; bir hafta
        // sonra kesin başarısız sayılır. Bilgisayar o zamana dek günlüğünü tutar.
        if revived.is_none_or(|at| at.elapsed() > REVIVE_EVERY) {
            revived = Some(Instant::now());
            let _ = store.lan_outbox_expire_given_up(&host);
            let _ = store.lan_outbox_retry_failed(&host);
        }
        // Yedek kotası dolu diye bekleyen silmeler dakikada bir kendiliğinden yeniden denenir.
        let _ = store.lan_outbox_resume_quota(&host, false);
        // Süren taşıma: parçalar giden kutusuna sınırlı hızla beslenir.
        if let Ok(rep) = store.lan_migration_pump(&flowy_store::MigEnv {
            valid_video_id: flowy_ytmusic::is_valid_video_id,
        }) && (rep.ops > 0 || rep.finished)
        {
            crate::pages::devices::migration_changed();
        }
        // Migrated local lists are hidden only once the computer's account shows them: looked at
        // when its mirror changed, and about once a minute for local edits.
        let snapshot = store
            .lan_host(&host)
            .ok()
            .flatten()
            .and_then(|h| h.active_snapshot);
        sweep_in = sweep_in.saturating_sub(1);
        if sweep_in == 0 || swept != Some((host.clone(), snapshot)) {
            swept = Some((host.clone(), snapshot));
            sweep_in = 30;
            if store.lan_migration_sweep(&host).unwrap_or(0) > 0 {
                crate::likes::lan_changed();
            }
        }
        sync_tick(&service, &host, &mut sync_retry, &mut sync_events_at);
        if !store.lan_outbox_has_active(&host) {
            continue;
        }
        match service.receiver().flush_outbox(&host) {
            Ok(rep) => {
                if rep.acked > 0 || rep.dropped > 0 || rep.failed > 0 || rep.refreshed {
                    crate::likes::lan_changed();
                }
                if rep.dropped > 0 {
                    let msg = crate::i18n::t(
                        "Bazı değişiklikler artık geçerli değildi (şarkı ya da liste kalkmış)",
                    )
                    .to_string();
                    crate::bridge::post(move |sh| sh.show_toast(&msg));
                }
            }
            Err(_) => {
                // Bağlantı yok / reddedildi: durum giden kutusunda (bekliyor, duraklatıldı) durur.
                crate::likes::lan_changed();
            }
        }
    }
}

// ---- Devir sonucu -----------------------------------------------------------------------

/// Bir devir sonucunun gönderilebileceği süre (bilgisayar 8 sn bekler).
const RESULT_WINDOW: Duration = Duration::from_secs(6);
/// Tek bir sonuç isteğinin üst sınırı.
const RESULT_REQUEST: Duration = Duration::from_secs(2);
/// Bekleyen sonuç sayısı (dolunca yenisi atılır).
const RESULT_QUEUE: usize = 4;

/// Telefonun bilgisayara bildirdiği sonuç: alındı, çalınacak bir şey yok ya da reddedildi.
/// Belirsiz sonuç bildirilmez (`None`).
fn reported_outcome(outcome: CmdOutcome) -> Option<CmdOutcome> {
    match outcome {
        CmdOutcome::Applied | CmdOutcome::Unplayable => Some(outcome),
        CmdOutcome::Uncertain => None,
        _ => Some(CmdOutcome::Denied),
    }
}

/// Bir sonuç isteğinin hatası yeniden denenmeli mi: ağ, hız sınırı, meşgul ve sunucu hataları
/// geçicidir; yetki, izin ve biçim hataları değildir.
fn result_retryable(e: &LanError) -> bool {
    match e {
        LanError::Network(_) => true,
        LanError::Refused(code) => {
            matches!(code.as_str(), "rate_limited" | "busy" | "internal")
                || code.starts_with("HTTP 5")
                || code == "HTTP 429"
        }
        _ => false,
    }
}

/// Devir sonuçlarını bilgisayara götüren sınırlı işçi: her istek kısa zaman aşımlıdır, geçici
/// hatada sonucun süresi içinde yeniden denenir, `ok=false` yanıtı okunur (bilgisayar almadı).
fn spawn_result_poster(
    service: Arc<LanService>,
    host: String,
) -> std::sync::mpsc::SyncSender<(flowy_lan::wire::HandoffResult, Instant)> {
    let (tx, rx) =
        std::sync::mpsc::sync_channel::<(flowy_lan::wire::HandoffResult, Instant)>(RESULT_QUEUE);
    std::thread::Builder::new()
        .name("flowy-lan-handoff-result".into())
        .spawn(move || {
            for (res, until) in rx {
                post_result_until(&service, &host, &res, until);
            }
        })
        .ok();
    tx
}

fn post_result_until(
    service: &LanService,
    host: &str,
    res: &flowy_lan::wire::HandoffResult,
    until: Instant,
) {
    let mut attempt = 0u32;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            crate::diag::log("lan", "devir sonucu süresinde iletilemedi");
            return;
        }
        let sent = service
            .receiver()
            .client(host)
            .and_then(|c| c.post_handoff_result(res, left.min(RESULT_REQUEST)));
        match sent {
            Ok(true) => return,
            Ok(false) => {
                crate::diag::log("lan", "bilgisayar devir sonucunu almadı");
                return;
            }
            Err(e) if result_retryable(&e) => {
                attempt += 1;
                let pause = Duration::from_millis(150 * u64::from(attempt.min(4)));
                std::thread::sleep(pause.min(until.saturating_duration_since(Instant::now())));
            }
            Err(_) => return,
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
    // Bu bilgisayarın komutları tek iş parçacığında, sınırlı kuyrukla, sırayla çalışır. Devir
    // sonuçları ayrı, sınırlı bir işçiyle gider: yavaş bir yanıt arkadaki komutları tutmaz.
    let (queue, jobs) = std::sync::mpsc::sync_channel::<Job>(CMD_QUEUE);
    {
        let (service, host) = (ctx.service.clone(), ctx.host_id.clone());
        let results = spawn_result_poster(service.clone(), host.clone());
        std::thread::Builder::new()
            .name("flowy-lan-live-cmd".into())
            .spawn(move || {
                let handler = AppHandler::new(service.store().clone());
                for job in jobs {
                    match job {
                        Job::Op(exec) => {
                            handler.execute(exec);
                        }
                        Job::Handoff(exec, payload, session, n) => {
                            let outcome = match handler.core() {
                                Some(core) => crate::handoff::receive_on_device(
                                    &core, &service, &host, exec, *payload,
                                ),
                                None => CmdOutcome::TargetOffline,
                            };
                            // Gerçek sonuç bilgisayara bildirilir (devrin oturumuna ve
                            // numarasına bağlı); bilgisayar yalnız eşleşen kabulde duraklar.
                            // Belirsiz sonuç bildirilmez: bilgisayar beklemeyi bitirir ve
                            // çalmayı sürdürür.
                            let Some(outcome) = reported_outcome(outcome) else {
                                continue;
                            };
                            let res = flowy_lan::wire::HandoffResult {
                                session,
                                n,
                                outcome,
                            };
                            if results
                                .try_send((res, Instant::now() + RESULT_WINDOW))
                                .is_err()
                            {
                                crate::diag::log("lan", "devir sonucu kuyruğu dolu; atlandı");
                            }
                        }
                    }
                }
            })
            .ok();
    }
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
        match ctx.service.receiver().hello(&ctx.host_id) {
            Ok((h, outcome)) => {
                failures = 0;
                if outcome.resumed > 0 || outcome.edits {
                    // Düzenleme izni açık / duraklayanlar sürdürüldü: giden kutusu hemen denenir.
                    kick();
                }
                discovery = None;
                note_host_state(&ctx.host_id, &ctx.stop, h.perms.epoch, h.perms.control);
                let handoff = h.caps.iter().any(|c| c == CAP_HANDOFF);
                with_live(|l| {
                    if !ctx.stop.load(Ordering::SeqCst) {
                        l.host_handoff.insert(ctx.host_id.clone(), handoff);
                    }
                });
                LINK_EPOCH.fetch_add(1, Ordering::SeqCst);
                want_sync();
                // İlk yoklama: host bilinmeyen `since` için anlık görüntü (resync) yollar.
                let mut since = u64::MAX;
                crate::pages::devices::request_refresh(&ctx.host_id);
                crate::pages::devices::live_changed();
                if poll_until_broken(&ctx, &client, &mut since, &queue, h.perms.edits).is_err() {
                    // Yürütme noktasında rıza yeniden okunur: bağlantı değişti.
                    LINK_EPOCH.fetch_add(1, Ordering::SeqCst);
                }
                if ctx.stop.load(Ordering::SeqCst) {
                    // Unutuldu ya da yeniden başlatıldı: durumu `forget_state` / yeni döngü yönetir.
                    return;
                }
                with_live(|l| {
                    l.host_presence.remove(&ctx.host_id);
                    l.can_control.remove(&ctx.host_id);
                    l.host_handoff.remove(&ctx.host_id);
                    l.host_epoch.remove(&ctx.host_id);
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
    queue: &std::sync::mpsc::SyncSender<Job>,
    mut edits: bool,
) -> Result<(), ()> {
    while !ctx.stop.load(Ordering::SeqCst) {
        let started = Instant::now();
        let known = host_epoch(&ctx.host_id);
        let resp = client
            .poll_events_known(*since, 20, known)
            .map_err(|_| ())?;
        // Yanıt yoldayken bilgisayar unutulmuş olabilir: hiçbir şey işlenmez.
        if ctx.stop.load(Ordering::SeqCst) || !ctx.host_exists() {
            return Err(());
        }
        *since = resp.seq;
        // İzin dönemi ve kumanda izni önce işlenir: bu yanıttaki komutlar yeni dönemle karşılaşır.
        if note_host_state(&ctx.host_id, &ctx.stop, resp.perm_epoch, resp.control) {
            crate::pages::devices::live_changed();
        }
        // The edit permission follows the events too: turned on again, the paused edits go on at
        // once (not only after the next reconnect); turned off, they pause.
        // Also when the flag did not change but edits are on and ops still sit paused (a
        // transition between two answers was missed, or a pause happened meanwhile).
        let stuck = resp.edits
            && ctx
                .service
                .receiver()
                .store()
                .lan_outbox_pause_reason(&ctx.host_id)
                .ok()
                .flatten()
                .is_some_and(|r| matches!(r.as_str(), "edits_off" | "revoked"));
        if resp.edits != edits {
            want_sync();
        }
        if resp.sync_seq.is_some_and(|seq| {
            ctx.service
                .receiver()
                .store()
                .sync_client_behind(&ctx.host_id, seq)
        }) || resp.sync_events_seq.is_some_and(|seq| {
            ctx.service
                .receiver()
                .store()
                .sync_events_behind(&ctx.host_id, seq)
        }) {
            want_sync();
        }
        if resp.sync_events_seq.is_none()
            && let Err(e) = ctx.service.receiver().store().sync_events_off(&ctx.host_id)
        {
            crate::warn(format!("geçmiş izni yazılamadı: {e:#}"));
        }
        if resp.edits != edits || stuck {
            edits = resp.edits;
            if let Ok(outcome) = ctx
                .service
                .receiver()
                .note_edits(&ctx.host_id, edits, None, None)
            {
                if outcome.resumed > 0 || outcome.edits {
                    kick();
                }
                if outcome.refresh_needed {
                    crate::pages::devices::request_refresh(&ctx.host_id);
                }
            }
            crate::pages::devices::live_changed();
        }
        let mut useful = false;
        for ev in resp.events {
            match ev {
                LiveEvent::CatalogHint { .. } => {
                    useful = true;
                    crate::pages::devices::request_refresh(&ctx.host_id);
                }
                LiveEvent::Player { presence, .. } => {
                    useful = true;
                    // Karşıdan gelen rapor saklanmadan önce temizlenir ve sınırlanır.
                    let presence = presence.sanitized();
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
                    perm_epoch,
                    op,
                } => {
                    useful |= run_host_command(
                        &ctx.host_id,
                        queue,
                        session,
                        n,
                        ttl_ms,
                        expect_gen,
                        perm_epoch,
                        op,
                    );
                }
                LiveEvent::Handoff {
                    session,
                    n,
                    ttl_ms,
                    perm_epoch,
                    payload,
                } => {
                    useful |= run_host_handoff(
                        &ctx.host_id,
                        queue,
                        session,
                        n,
                        ttl_ms,
                        perm_epoch,
                        payload,
                    );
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
    let stop = Arc::new(AtomicBool::new(false));
    {
        // Eşleşme varsa kayıt eşitlemesi hazırlanır (ilk seferde veritabanının yedeği alınır).
        let store = service.receiver().store().clone();
        std::thread::Builder::new()
            .name("flowy-sync-prepare".into())
            .spawn(move || {
                if let Err(e) = store.sync_prepare() {
                    crate::warn(format!("beğeni eşitlemesi hazırlanamadı: {e:#}"));
                }
                note_undeleted_backup(&store);
            })
            .ok();
    }
    service
        .host()
        .set_remote_handler(Arc::new(AppHandler::new(service.store().clone())));
    service
        .host()
        .set_library_edit_handler(Arc::new(EditHandler {
            store: service.receiver().store().clone(),
        }));
    service
        .host()
        .on_presence(Arc::new(|_device| crate::pages::devices::live_changed()));
    {
        let (s, st) = (service.clone(), stop.clone());
        std::thread::Builder::new()
            .name("flowy-lan-outbox".into())
            .spawn(move || outbox_sender(s, st))
            .ok();
    }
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
                        forget_state(id);
                    }
                    keep
                });
                for h in hosts {
                    let restart = match running.get(&h.host_id) {
                        None => true,
                        // Durdurulmuş ama hâlâ eşleşmiş (unutulup yeniden eşleşti): yeniden başlat.
                        Some((flag, _, _)) if flag.load(Ordering::SeqCst) => true,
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
                    with_live(|l| l.stops.insert(h.host_id.clone(), flag.clone()));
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

    const SESSION_A: &str = "11111111-1111-4111-8111-111111111111";

    fn queue() -> (
        std::sync::mpsc::SyncSender<Job>,
        std::sync::mpsc::Receiver<Job>,
    ) {
        std::sync::mpsc::sync_channel(CMD_QUEUE)
    }

    fn op_exec(job: Job) -> RemoteExec {
        match job {
            Job::Op(e) => e,
            Job::Handoff(..) => panic!("komut bekleniyordu"),
        }
    }

    fn run(
        host: &str,
        tx: &std::sync::mpsc::SyncSender<Job>,
        session: &str,
        n: u64,
        epoch: u64,
    ) -> bool {
        run_host_command(
            host,
            tx,
            session.to_string(),
            n,
            5_000,
            None,
            epoch,
            LanRemoteOp::Next,
        )
    }

    /// Bağlantı dönemi (`LINK_EPOCH`) süreç genelinde: bir bilgisayarı unutan test onu ilerletir
    /// ve aynı anda koşan başka testin komutunu "bağlantı değişti" diye düşürür. Bu dönemi
    /// okuyan ya da ilerleten testler sırayla koşar.
    static LINK_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn link_guard() -> std::sync::MutexGuard<'static, ()> {
        LINK_TESTS.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// C1/F3: a host command runs only while the link, the consent, the host's permission epoch
    /// and the pairing all still stand at the execution point.
    #[test]
    fn a_host_command_dies_with_the_epoch_the_link_and_the_pairing() {
        let _serial = link_guard();
        let host = "test-host-epoch";
        let stop = AtomicBool::new(false);
        let (tx, rx) = queue();
        // No link yet: refused.
        assert!(!run(host, &tx, SESSION_A, 1, 7));
        note_host_state(host, &stop, 7, true);
        assert!(run(host, &tx, SESSION_A, 1, 7));
        // Replayed and old-epoch commands are refused; so are bad session ids.
        assert!(!run(host, &tx, SESSION_A, 1, 7));
        assert!(!run(host, &tx, SESSION_A, 2, 6));
        assert!(!run(host, &tx, "not-a-uuid", 1, 7));
        let exec = op_exec(rx.try_recv().unwrap());
        assert!((exec.permitted)());
        // The host turned control off and on again: the epoch moved, the delivered command dies.
        note_host_state(host, &stop, 8, true);
        assert!(!(exec.permitted)());
        // Forgetting the host kills what is still in flight and clears its state.
        assert!(run(host, &tx, SESSION_A, 2, 8));
        let exec = op_exec(rx.try_recv().unwrap());
        assert!((exec.permitted)());
        let flag = Arc::new(AtomicBool::new(false));
        with_live(|l| l.stops.insert(host.to_string(), flag.clone()));
        on_host_forgotten(host);
        assert!(flag.load(Ordering::SeqCst));
        assert!(!(exec.permitted)());
        assert_eq!(host_epoch(host), None);
        assert!(!can_control_host(host));
        // A stopped loop cannot write state back.
        assert!(!note_host_state(host, &flag, 9, true));
        assert_eq!(host_epoch(host), None);
    }

    /// A handoff from the computer passes the same consent, replay and epoch checks as a
    /// command, shares its replay window, and an invalid payload never reaches the queue.
    #[test]
    fn a_host_handoff_is_judged_like_a_command() {
        let _serial = link_guard();
        use flowy_lan::wire::{HandoffPayload, HandoffTrack};
        let host = "test-host-handoff";
        let stop = AtomicBool::new(false);
        let (tx, rx) = queue();
        let payload = HandoffPayload {
            tracks: vec![HandoffTrack {
                provider: "ytmusic".into(),
                id: "ytvideo0001".into(),
                title: "Şarkı".into(),
                artist: "Sanatçı".into(),
                duration_ms: Some(1_000),
            }],
            index: 0,
            position_ms: 500,
            playing: true,
            repeat: "off".into(),
        };
        let send = |n: u64, epoch: u64, p: HandoffPayload| {
            run_host_handoff(host, &tx, SESSION_A.to_string(), n, 5_000, epoch, p)
        };
        // No link: refused.
        assert!(!send(1, 3, payload.clone()));
        note_host_state(host, &stop, 3, true);
        assert!(send(1, 3, payload.clone()));
        // Replay and an older epoch: refused.
        assert!(!send(1, 3, payload.clone()));
        assert!(!send(2, 2, payload.clone()));
        // A malformed payload is refused before the replay window moves.
        let mut bad = payload.clone();
        bad.tracks[0].id = "../../x".into();
        assert!(!send(5, 3, bad));
        assert!(send(2, 3, payload.clone()));
        match rx.try_recv().unwrap() {
            Job::Handoff(exec, p, ..) => {
                assert_eq!(*p, payload);
                assert!((exec.permitted)());
                // The computer changed the permission: the queued handoff dies at its
                // execution point.
                note_host_state(host, &stop, 4, true);
                assert!(!(exec.permitted)());
            }
            Job::Op(_) => panic!("devir bekleniyordu"),
        }
        on_host_forgotten(host);
        assert!(!host_takes_handoff(host));
    }

    /// F4: sessions per host and queued commands are bounded.
    /// Z7: only definite answers go back to the computer; transient failures are retried,
    /// refusals are not.
    #[test]
    fn handoff_results_report_definite_answers_and_retry_only_transient_failures() {
        assert_eq!(
            reported_outcome(CmdOutcome::Applied),
            Some(CmdOutcome::Applied)
        );
        assert_eq!(
            reported_outcome(CmdOutcome::Unplayable),
            Some(CmdOutcome::Unplayable)
        );
        assert_eq!(reported_outcome(CmdOutcome::Uncertain), None);
        for o in [
            CmdOutcome::Expired,
            CmdOutcome::Stale,
            CmdOutcome::Denied,
            CmdOutcome::TargetOffline,
        ] {
            assert_eq!(reported_outcome(o), Some(CmdOutcome::Denied), "{o:?}");
        }
        for e in [
            LanError::Network("timeout".into()),
            LanError::Refused("rate_limited".into()),
            LanError::Refused("busy".into()),
            LanError::Refused("HTTP 503".into()),
            LanError::Refused("HTTP 429".into()),
        ] {
            assert!(result_retryable(&e), "{e:?}");
        }
        for e in [
            LanError::Unauthorized,
            LanError::Refused("control_off".into()),
            LanError::Refused("bad_request".into()),
            LanError::Protocol("x".into()),
            LanError::FingerprintMismatch,
        ] {
            assert!(!result_retryable(&e), "{e:?}");
        }
    }

    #[test]
    fn host_command_state_and_queue_are_bounded() {
        let _serial = link_guard();
        let host = "test-host-bounds";
        let stop = AtomicBool::new(false);
        note_host_state(host, &stop, 1, true);
        let (tx, _rx) = queue();
        let mut queued = 0;
        for i in 0..(CMD_QUEUE + 40) {
            let session = format!("00000000-0000-4000-8000-{i:012}");
            if run(host, &tx, &session, 1, 1) {
                queued += 1;
            }
        }
        assert_eq!(queued, CMD_QUEUE, "the queue is bounded");
        let sessions = with_live(|l| l.last_cmd.keys().filter(|(h, _)| h == host).count());
        assert!(sessions <= MAX_CMD_SESSIONS_PER_HOST, "{sessions}");
    }

    /// F7: arithmetic on a report from the other side never overflows.
    #[test]
    fn extreme_reports_do_not_overflow() {
        let mut r = build_presence(&np(0.5, false), u64::MAX, Some(u64::MAX), 1, true, false);
        r.volume_pct = u32::MAX;
        let clean = r.clone().sanitized();
        assert!(clean.position_ms <= 86_400_000 && clean.volume_pct <= 200);
        let t = Instant::now();
        let _ = needs_send(Some((&r, t)), &r, t + Duration::from_secs(1));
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
