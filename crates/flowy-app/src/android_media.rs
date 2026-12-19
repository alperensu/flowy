//! Android medya oturumu için çalar durumu ve komut köprüsü (platformdan bağımsız, test edilebilir).
//!
//! Tek çalar ve tek kuyruk Rust denetleyicisindedir. Kotlin `MediaSessionService` yalnız platform
//! oturumudur: durum buradan [`set_sink`] ile ona akar, bildirim/kilit ekranı/kulaklık komutları
//! [`command`] ile aynı denetleyiciye döner.

use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use flowy_audio::PlaybackState;
use flowy_core::{AppCommand, ControllerHandle, CoreEvent};

/// Oturumun gördüğü çalar durumu.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaSnapshot {
    pub has_track: bool,
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art_url: String,
    /// Süre bilinmiyorsa -1.
    pub duration_ms: i64,
    pub position_ms: i64,
    pub playing: bool,
    pub has_next: bool,
    pub has_prev: bool,
}

/// Oturumdan gelen komutlar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MediaCommand {
    Play,
    Pause,
    Next,
    Prev,
    Seek(u64),
    Stop,
    /// Başka bir uygulama sesi geçici kıstırıyor (ses odağı): sesi kıs / eski düzeye döndür.
    Duck(bool),
}

/// Kotlin köprüsüne anlık görüntü iletir; çalma durumu değiştikçe çağrılır.
pub type Sink = Box<dyn Fn(&MediaSnapshot) + Send + Sync>;

/// Kısılmış ses düzeyi: asıl düzeyin bu oranı.
const DUCK_FACTOR: f32 = 0.25;
/// Konum bu kadar ms'den fazla saparsa (atlama/arama) hemen bildirilir.
const SEEK_JUMP_MS: i64 = 2_000;
/// Sapma olmasa da konum en geç bu aralıkla yeniden bildirilir (saat kayması düzeltmesi).
const RESYNC: std::time::Duration = std::time::Duration::from_secs(10);

struct Hub {
    handle: Option<ControllerHandle>,
    snap: MediaSnapshot,
    /// Sink'e son bildirilen konum ve anı (çalarken ileri sararak tahmin edilir).
    pushed_pos: i64,
    pushed_at: Instant,
    /// Kullanıcının seçtiği ses düzeyi (kısma çarpanı hariç).
    volume: f32,
    ducked: bool,
    /// Kısma sırasında uygulanan düzey (kullanıcı değişikliğini kendi komutumuzdan ayırmak için).
    duck_level: f32,
    /// Bir sonraki konum olayı (kullanıcı araması) eşiğe bakılmadan bildirilsin.
    force_position: bool,
}

static HUB: Mutex<Option<Hub>> = Mutex::new(None);
static SINK: OnceLock<Sink> = OnceLock::new();

fn with<R>(f: impl FnOnce(&mut Hub) -> R) -> R {
    let mut g = HUB.lock().unwrap_or_else(|e| e.into_inner());
    let hub = g.get_or_insert_with(|| Hub {
        handle: None,
        snap: MediaSnapshot {
            has_prev: true,
            duration_ms: -1,
            ..Default::default()
        },
        pushed_pos: 0,
        pushed_at: Instant::now(),
        volume: 0.6,
        ducked: false,
        duck_level: 0.0,
        force_position: false,
    });
    f(hub)
}

/// Kotlin köprüsünü bağlar (bir kez).
pub fn set_sink(sink: Sink) {
    let _ = SINK.set(sink);
}

/// Denetleyici hazır (veya gitti).
pub fn set_handle(handle: Option<ControllerHandle>) {
    with(|h| h.handle = handle);
}

/// Denetleyici var mı (ikinci bir çalar kurulmasın diye).
pub fn has_core() -> bool {
    with(|h| h.handle.is_some())
}

/// Çekirdeğin ömrü: etkinlik ya da ön plan hizmeti yaşadıkça çekirdek (çalar) açık kalır; ikisi de
/// gidince `IDLE` kancası çekirdeği kapatır. Etkinlik yeniden yaratılınca aynı çekirdeğe bağlanır.
#[derive(Default)]
struct Life {
    activity: bool,
    service: bool,
}

static LIFE: Mutex<Life> = Mutex::new(Life {
    activity: false,
    service: false,
});
static IDLE: OnceLock<fn()> = OnceLock::new();

/// Etkinlik ve hizmet yokken çağrılacak kapatma kancası (bir kez).
pub fn set_idle_hook(f: fn()) {
    let _ = IDLE.set(f);
}

fn life_changed(f: impl FnOnce(&mut Life)) {
    let idle = {
        let mut l = LIFE.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut l);
        !l.activity && !l.service
    };
    if idle && let Some(hook) = IDLE.get() {
        hook();
    }
}

/// Etkinlik (arayüz) var/yok.
pub fn activity_alive(alive: bool) {
    life_changed(|l| l.activity = alive);
}

/// Ön plan medya hizmeti var/yok (Kotlin bildirir).
pub fn service_alive(alive: bool) {
    life_changed(|l| l.service = alive);
}

/// Ne etkinlik ne hizmet var mı (çekirdek başlarken kontrol için).
pub fn is_idle() -> bool {
    let l = LIFE.lock().unwrap_or_else(|e| e.into_inner());
    !l.activity && !l.service
}

/// Çekirdeği kapat ve oturumu boşalt (hizmet/bildirim kalkar).
pub fn teardown() {
    let (handle, out) = with(|h| {
        let handle = h.handle.take();
        h.snap = MediaSnapshot {
            has_prev: true,
            duration_ms: -1,
            ..Default::default()
        };
        h.ducked = false;
        h.force_position = false;
        (handle, push(h))
    });
    if let Some(handle) = handle {
        handle.send(AppCommand::Shutdown);
    }
    emit(out);
}

fn push(h: &mut Hub) -> Option<MediaSnapshot> {
    h.pushed_pos = h.snap.position_ms;
    h.pushed_at = Instant::now();
    Some(h.snap.clone())
}

fn emit(snap: Option<MediaSnapshot>) {
    if let (Some(s), Some(sink)) = (snap, SINK.get()) {
        sink(&s);
    }
}

/// Çekirdek olayını işler; oturumun görmesi gereken bir şey değiştiyse Kotlin'e bildirir.
pub fn on_event(ev: &CoreEvent) {
    let out = with(|h| apply(h, ev));
    emit(out);
}

fn apply(h: &mut Hub, ev: &CoreEvent) -> Option<MediaSnapshot> {
    match ev {
        CoreEvent::NowPlaying(np) => {
            // Kısılmışken gelen düzey ya bizim kıstığımız düzeydir ya da eski düzeyin gecikmiş
            // yankısıdır; ikisinden farklıysa kullanıcı sesi değiştirmiştir ve yeni seçim korunur.
            if !h.ducked
                || ((np.volume - h.duck_level).abs() > 0.001
                    && (np.volume - h.volume).abs() > 0.001)
            {
                h.volume = np.volume;
            }
            let before = h.snap.clone();
            let playing = np.state == PlaybackState::Playing;
            match np.track.as_ref() {
                Some(t) => {
                    let key = flowy_core::track_key(t);
                    if key != h.snap.key {
                        h.snap.position_ms = 0;
                        h.snap.duration_ms = t.duration_ms.map(|d| d as i64).unwrap_or(-1);
                    }
                    h.snap.has_track = true;
                    h.snap.key = key;
                    h.snap.title = t.title.clone();
                    h.snap.artist = t.artist_line();
                    h.snap.album = t.album.as_ref().map(|a| a.name.clone()).unwrap_or_default();
                    h.snap.art_url = t
                        .best_thumbnail(512)
                        .map(|x| art_for_session(&x.url))
                        .unwrap_or_default();
                }
                None => {
                    h.snap = MediaSnapshot {
                        has_prev: true,
                        duration_ms: -1,
                        ..Default::default()
                    };
                }
            }
            h.snap.playing = playing && h.snap.has_track;
            if h.snap != before {
                // Durum/parça değişti: konum tahmini taze değilse de yeniden başlar.
                return push(h);
            }
            None
        }
        CoreEvent::Position { ms, duration_ms } => {
            let ms = (*ms).min(i64::MAX as u64) as i64;
            let before_duration = h.snap.duration_ms;
            if let Some(d) = duration_ms {
                h.snap.duration_ms = (*d).min(i64::MAX as u64) as i64;
            }
            let duration_changed = h.snap.duration_ms != before_duration;
            h.snap.position_ms = ms;
            if !h.snap.has_track {
                return None;
            }
            // Duraklatılmışken motor konumu yalnız arama/atlama sonrası bildirir: küçük de olsa
            // oturum eski konumda kalmasın. Kullanıcı aramaları ve süre değişimi de zorunludur.
            if std::mem::take(&mut h.force_position)
                || duration_changed
                || (!h.snap.playing && ms != h.pushed_pos)
            {
                return push(h);
            }
            let expected = h.pushed_pos
                + if h.snap.playing {
                    h.pushed_at.elapsed().as_millis() as i64
                } else {
                    0
                };
            if (ms - expected).abs() > SEEK_JUMP_MS || h.pushed_at.elapsed() > RESYNC {
                return push(h);
            }
            None
        }
        CoreEvent::QueueChanged { tracks, .. } => {
            let has_next = !tracks.is_empty();
            if h.snap.has_next != has_next {
                h.snap.has_next = has_next;
                return push(h);
            }
            None
        }
        _ => None,
    }
}

/// Oturuma gidecek kapak adresi: uzak kapaklar olduğu gibi; yerel kitaplığın `local-cover:`
/// adresleri uygulamanın kendi önbellek dosyasına (`file://`) çevrilir; çözülemezse boş.
fn art_for_session(url: &str) -> String {
    if url.starts_with(flowy_store::LOCAL_COVER_URL_PREFIX) {
        return crate::images::local_cover_file(url)
            .filter(|p| p.is_file())
            .map(|p| format!("file://{}", p.to_string_lossy().replace('\\', "/")))
            .unwrap_or_default();
    }
    url.to_string()
}

/// Oturumdan gelen komut: aynı denetleyiciye gider. Oynat/duraklat/durdur denetleyicinin güncel
/// durumuna göre karar veren (idempotent) komutlardır; gecikmiş bir anlık görüntü onları ters çevirmez.
pub fn command(cmd: MediaCommand) {
    let (handle, volume, ducked) = with(|h| (h.handle.clone(), h.volume, h.ducked));
    let Some(handle) = handle else { return };
    match cmd {
        MediaCommand::Play => handle.send(AppCommand::Play),
        MediaCommand::Pause | MediaCommand::Stop => handle.send(AppCommand::Pause),
        MediaCommand::Next => handle.send(AppCommand::Next),
        MediaCommand::Prev => handle.send(AppCommand::Prev),
        MediaCommand::Seek(ms) => {
            with(|h| h.force_position = true);
            handle.send(AppCommand::Seek(ms));
        }
        MediaCommand::Duck(on) => {
            if on && !ducked {
                let level = volume * DUCK_FACTOR;
                with(|h| {
                    h.ducked = true;
                    h.duck_level = level;
                });
                handle.send(AppCommand::SetVolume(level));
            } else if !on && ducked {
                with(|h| h.ducked = false);
                handle.send(AppCommand::SetVolume(volume));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> Hub {
        Hub {
            handle: None,
            snap: MediaSnapshot {
                has_prev: true,
                duration_ms: -1,
                ..Default::default()
            },
            pushed_pos: 0,
            pushed_at: Instant::now(),
            volume: 0.6,
            ducked: false,
            duck_level: 0.0,
            force_position: false,
        }
    }

    #[test]
    fn small_position_steps_are_not_pushed_but_jumps_are() {
        let mut h = hub();
        h.snap.has_track = true;
        h.snap.playing = true;
        // Süre zaten biliniyor: yalnız küçük konum adımları bildirilmez (süre değişimi bildirilir).
        h.snap.duration_ms = 200_000;
        assert!(
            apply(
                &mut h,
                &CoreEvent::Position {
                    ms: 100,
                    duration_ms: Some(200_000)
                }
            )
            .is_none()
        );
        assert!(
            apply(
                &mut h,
                &CoreEvent::Position {
                    ms: 600,
                    duration_ms: None
                }
            )
            .is_none()
        );
        let s = apply(
            &mut h,
            &CoreEvent::Position {
                ms: 90_000,
                duration_ms: None,
            },
        )
        .expect("atlama bildirilir");
        assert_eq!(s.position_ms, 90_000);
        assert_eq!(s.duration_ms, 200_000);
    }

    #[test]
    fn paused_small_seek_and_duration_change_are_pushed() {
        let mut h = hub();
        h.snap.has_track = true;
        h.snap.playing = false;
        h.snap.position_ms = 10_000;
        h.snap.duration_ms = 200_000;
        h.pushed_pos = 10_000;
        let s = apply(
            &mut h,
            &CoreEvent::Position {
                ms: 11_000,
                duration_ms: None,
            },
        )
        .expect("duraklatılmışken 1 sn'lik arama da bildirilir");
        assert_eq!(s.position_ms, 11_000);
        // Aynı konum tekrar bildirilmez; süre değişirse bildirilir.
        assert!(
            apply(
                &mut h,
                &CoreEvent::Position {
                    ms: 11_000,
                    duration_ms: Some(200_000)
                }
            )
            .is_none()
        );
        let s = apply(
            &mut h,
            &CoreEvent::Position {
                ms: 11_000,
                duration_ms: Some(180_000),
            },
        )
        .expect("süre değişimi bildirilir");
        assert_eq!(s.duration_ms, 180_000);
    }

    #[test]
    fn forced_position_after_seek_command_even_when_playing() {
        let mut h = hub();
        h.snap.has_track = true;
        h.snap.playing = true;
        h.force_position = true;
        let s = apply(
            &mut h,
            &CoreEvent::Position {
                ms: 500,
                duration_ms: None,
            },
        );
        assert!(s.is_some());
        assert!(!h.force_position);
    }

    #[test]
    fn user_volume_change_while_ducked_is_kept() {
        let np = |v: f32| {
            CoreEvent::NowPlaying(flowy_core::NowPlaying {
                track: None,
                state: PlaybackState::Stopped,
                repeat: flowy_core::RepeatMode::Off,
                shuffle: false,
                volume: v,
                liked: false,
                private_session: false,
                source: None,
                recommended: false,
                smart: false,
                smart_status: Default::default(),
            })
        };
        let mut h = hub();
        h.volume = 0.6;
        h.ducked = true;
        h.duck_level = 0.15;
        // Kıstığımız düzey ve eski düzeyin gecikmiş yankısı seçim sayılmaz.
        apply(&mut h, &np(0.15));
        apply(&mut h, &np(0.6));
        assert!((h.volume - 0.6).abs() < 1e-6);
        // Kullanıcı kısılmışken sesi 0.9 yaptı: odak dönünce 0.9'a dönülmeli.
        apply(&mut h, &np(0.9));
        assert!((h.volume - 0.9).abs() < 1e-6);
    }

    #[test]
    fn queue_change_updates_has_next_once() {
        let mut h = hub();
        let ev = CoreEvent::QueueChanged {
            tracks: Vec::new(),
            manual: 0,
            revision: 1,
            recommended: Vec::new(),
            shared_context: None,
        };
        assert!(apply(&mut h, &ev).is_none());
    }
}
