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
    pub liked: bool,
    pub has_next: bool,
    pub has_prev: bool,
}

/// Oturumdan gelen komutlar.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaCommand {
    Play,
    Pause,
    Next,
    Prev,
    Seek(u64),
    Stop,
    /// Beğeni/kaydet: hedef parça anahtarı ve istenen durum. Kullanıcının dokunduğu andaki
    /// parça gösterildiği için çalan parça bu arada değiştiyse komut yürütülmez; uygulama
    /// içindeki kalple aynı kurallar (bilgisayar beğenisi, yinelenen komut) işler.
    SetLike {
        key: String,
        liked: bool,
    },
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
    track: Option<flowy_plugin_api::Track>,
    /// Sink'e son bildirilen konum ve anı (çalarken ileri sararak tahmin edilir).
    pushed_pos: i64,
    pushed_at: Instant,
    /// Bir sonraki konum olayı (kullanıcı araması) eşiğe bakılmadan bildirilsin.
    force_position: bool,
}

static HUB: Mutex<Option<Hub>> = Mutex::new(None);
static SINK: OnceLock<Sink> = OnceLock::new();

fn with<R>(f: impl FnOnce(&mut Hub) -> R) -> R {
    let mut g = HUB.lock().unwrap_or_else(|e| e.into_inner());
    let hub = g.get_or_insert_with(|| Hub {
        handle: None,
        track: None,
        snap: MediaSnapshot {
            has_prev: true,
            duration_ms: -1,
            ..Default::default()
        },
        pushed_pos: 0,
        pushed_at: Instant::now(),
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

/// Arayüz var mı (olay döngüsüne gönderilen işler çalışır mı).
pub fn ui_alive() -> bool {
    LIFE.lock().unwrap_or_else(|e| e.into_inner()).activity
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
        h.force_position = false;
        h.track = None;
        (handle, push(h))
    });
    if let Some(handle) = handle {
        handle.send(AppCommand::Shutdown);
    }
    emit(out);
}

/// Kalp dolu mu: çekirdeğin beğenisi ya da bağlı bilgisayarın beğenisi.
fn heart_for_session(key: &str, core_liked: bool) -> bool {
    crate::pages::library::heart_filled(key, core_liked)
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

/// Kalp kümeleri ya da bekleyen dokunuşlar değişti: çalan şarkının kalbi, çekirdekten olay
/// gelmese de (hesaba yazılan beğeni, bilgisayardan gelen değişiklik) uygulamadakiyle aynı olur.
pub fn refresh_heart() {
    let out = with(|h| set_heart(h, crate::pages::library::hearted));
    emit(out);
}

fn set_heart(h: &mut Hub, hearted: impl Fn(&str) -> bool) -> Option<MediaSnapshot> {
    if !h.snap.has_track {
        return None;
    }
    let liked = hearted(&h.snap.key);
    if liked == h.snap.liked {
        return None;
    }
    h.snap.liked = liked;
    push(h)
}

fn apply(h: &mut Hub, ev: &CoreEvent) -> Option<MediaSnapshot> {
    match ev {
        CoreEvent::NowPlaying(np) => {
            let before = h.snap.clone();
            let playing = np.state == PlaybackState::Playing;
            h.track = np.track.clone();
            match np.track.as_ref() {
                Some(t) => {
                    let key = flowy_core::track_key(t);
                    if key != h.snap.key {
                        h.snap.position_ms = 0;
                        h.snap.duration_ms = t.duration_ms.map(|d| d as i64).unwrap_or(-1);
                    }
                    h.snap.has_track = true;
                    // Uygulamadaki kalple aynı: bilgisayardan gelen beğeni de dolu sayılır.
                    h.snap.liked = heart_for_session(&key, np.liked);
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
        CoreEvent::LikedChanged { key, liked } if *key == h.snap.key => {
            let liked = heart_for_session(key, *liked);
            if h.snap.liked != liked {
                h.snap.liked = liked;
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

/// Oturumun (Android Auto göz atma ağacı) seçtiği bir bağlamı aynı denetleyiciye gönderir.
/// `true`: denetleyici vardı ve komut kuyruğa girdi.
pub fn send(cmd: AppCommand) -> bool {
    let handle = with(|h| h.handle.clone());
    handle.is_some_and(|h| h.try_send(cmd))
}

/// Beğeni komutunun hedefi şu an çalan parça mı?
pub fn like_target_is_current(current: Option<&str>, target: &str) -> bool {
    !target.is_empty() && current == Some(target)
}

/// Oturumdan gelen komut: aynı denetleyiciye gider. Oynat/duraklat/durdur denetleyicinin güncel
/// durumuna göre karar veren (idempotent) komutlardır; gecikmiş bir anlık görüntü onları ters çevirmez.
pub fn command(cmd: MediaCommand) {
    let (handle, track) = with(|h| (h.handle.clone(), h.track.clone()));
    let Some(handle) = handle else { return };
    match cmd {
        MediaCommand::Play => handle.send(AppCommand::Play),
        MediaCommand::Pause | MediaCommand::Stop => handle.send(AppCommand::Pause),
        MediaCommand::SetLike { key, liked } => {
            // Hedef parça artık çalan değilse hiçbir şey yapılmaz (gecikmiş dokunuş başka
            // parçanın beğenisini değiştirmesin). Uygulamadaki kalple aynı yol; arayüz kapalıyken
            // de işler.
            if let Some(track) = track
                && like_target_is_current(Some(&flowy_core::track_key(&track)), &key)
            {
                crate::likes::request(Some(handle), &track, liked);
                crate::pages::controller::post_pages(move |p| p.show_heart(&key));
            }
        }
        MediaCommand::Next => handle.send(AppCommand::Next),
        MediaCommand::Prev => handle.send(AppCommand::Prev),
        MediaCommand::Seek(ms) => {
            with(|h| h.force_position = true);
            handle.send(AppCommand::Seek(ms));
        }
        // Kısma çarpanı kullanıcının ses düzeyinden ayrı tutulur (denetleyicide); geri alma ve
        // kullanıcı değişiklikleri birbirini ezmez.
        MediaCommand::Duck(on) => {
            handle.send(AppCommand::SetDuck(if on { DUCK_FACTOR } else { 1.0 }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> Hub {
        Hub {
            handle: None,
            track: None,
            snap: MediaSnapshot {
                has_prev: true,
                duration_ms: -1,
                ..Default::default()
            },
            pushed_pos: 0,
            pushed_at: Instant::now(),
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

    /// D4: hesaba yazılan beğenide çekirdekten olay gelmez; bildirimin kalbi yine de değişir ve
    /// aynı durum ikinci kez yayımlanmaz.
    #[test]
    fn the_session_heart_follows_the_combined_state_without_a_core_event() {
        let mut h = hub();
        assert!(set_heart(&mut h, |_| true).is_none(), "çalan parça yok");
        h.snap.has_track = true;
        h.snap.key = "ytmusic:a".into();
        let s = set_heart(&mut h, |k| k == "ytmusic:a").unwrap();
        assert!(s.liked);
        assert!(set_heart(&mut h, |k| k == "ytmusic:a").is_none());
        assert!(!set_heart(&mut h, |_| false).unwrap().liked);
    }

    #[test]
    fn like_target_must_be_the_current_track() {
        assert!(like_target_is_current(Some("ytmusic:a"), "ytmusic:a"));
        // Gecikmiş kaydet: ekranda A vardı, çalan artık B.
        assert!(!like_target_is_current(Some("ytmusic:b"), "ytmusic:a"));
        assert!(!like_target_is_current(None, "ytmusic:a"));
        assert!(!like_target_is_current(Some(""), ""));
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
