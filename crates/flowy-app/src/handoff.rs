//! "Bu cihazda devam et": çalan sırayı ve konumu eşleşmiş başka bir Flowy cihazına devretmek.
//!
//! İki yön vardır, ikisi de mevcut LAN eşleşmesi, izin ve canlı durum üstündedir:
//! - **Telefon → bilgisayar**: `POST /v2/handoff`; bilgisayar devri kendi çekirdeğinde, korumalı
//!   komut olarak (izin + son tarih yürütme noktasında yeniden okunur) uygular, yanıt sonuçtur.
//!   Uygulandıysa telefon kendi çalmasını duraklatır.
//! - **Bilgisayar → telefon**: `LanHost::send_handoff` devri telefonun uzun yoklamasına koyar;
//!   bilgisayar sonucu göremez, telefonun bir sonraki durum bildirimini bekler. Telefon devredilen
//!   şarkıyı çaldığını bildirince bilgisayar duraklar; bildirmezse bilgisayarda çalma sürer.
//!
//! Şarkı kimlikleri iki tarafta farklıdır: bilgisayarın yerel şarkısı (`local:<uuid>`) telefonda
//! `lan:<host>_<uuid>` olarak görünür; telefonun kendi dosyaları bilgisayarda çalınamaz.
//! Gönderen kimliği karşı tarafın göreceği biçime çevirir; alan her şarkıyı kendi deposundan
//! (ayna ya da yerel kitaplık) yeniden kurar ve kuramadığını atlar. Hiçbir adres ya da yol taşınmaz.

use std::sync::Arc;
use std::time::{Duration, Instant};

use flowy_core::{AppCommand, CommandGuard, HandoffAck, QueueSnapshot, RepeatMode};
use flowy_lan::wire::{CmdOutcome, HandoffPayload, HandoffTrack};
use flowy_lan::{RemoteExec, execute_at_core};
use flowy_plugin_api::{ArtistRef, Track};

use crate::lan_service::LanService;

/// Devrin gideceği yer, gönderenin bakışıyla.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Peer {
    /// Bu cihazın bağlı olduğu bilgisayar (telefon → bilgisayar).
    Host { host_id: String },
    /// Bu bilgisayara bağlı bir cihaz (bilgisayar → telefon). `my_host_id`: bu bilgisayarın
    /// LAN kimliği; yerel şarkılar karşıda onunla adlanır.
    Device {
        device_id: String,
        my_host_id: String,
    },
}

/// Bir şarkının karşı tarafa gidecek biçimi; gidemiyorsa `None`.
pub fn outgoing_track(t: &Track, to: &Peer) -> Option<HandoffTrack> {
    let (provider, id) = match (t.provider.as_str(), to) {
        ("ytmusic", _) if flowy_ytmusic::is_valid_video_id(&t.id) => {
            ("ytmusic".to_string(), t.id.clone())
        }
        // Bilgisayarın yerel şarkısı telefonda aynası üzerinden çalınır.
        ("local", Peer::Device { my_host_id, .. }) if flowy_store::is_uuid_like(&t.id) => (
            flowy_store::LAN_PROVIDER.to_string(),
            flowy_store::lan_track_id(my_host_id, &t.id),
        ),
        // Telefondaki ayna şarkısı, yalnız kendi bilgisayarına giderken onun yerel şarkısıdır.
        ("lan", Peer::Host { host_id }) => {
            let (host, track) = flowy_store::split_lan_track_id(&t.id)?;
            if host != host_id {
                return None;
            }
            (flowy_store::LOCAL_PROVIDER.to_string(), track.to_string())
        }
        _ => return None,
    };
    let artist = t
        .artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    Some(HandoffTrack {
        provider,
        id,
        title: t.title.clone(),
        artist,
        duration_ms: t.duration_ms,
    })
}

/// Neden devredilemediği (kullanıcıya gösterilen metin `refusal_text`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildError {
    /// Çalan bir şey yok.
    Nothing,
    /// Çalan şarkı karşı cihazda çalınamaz (örn. telefonun kendi dosyası).
    CurrentCannotTravel,
}

/// Sıranın anlık görüntüsünden (çalan ilk sırada) devir yükü: gidemeyen şarkılar atlanır,
/// sıra korunur, boyut sınırına göre sondan kırpılır.
pub fn build_payload(
    snapshot: &QueueSnapshot,
    playing: bool,
    repeat: RepeatMode,
    to: &Peer,
) -> Result<HandoffPayload, BuildError> {
    let Some(current) = snapshot.tracks.first() else {
        return Err(BuildError::Nothing);
    };
    let Some(first) = outgoing_track(current, to) else {
        return Err(BuildError::CurrentCannotTravel);
    };
    let tracks: Vec<HandoffTrack> = std::iter::once(first)
        .chain(
            snapshot
                .tracks
                .iter()
                .skip(1)
                .filter_map(|t| outgoing_track(t, to)),
        )
        .collect();
    let repeat = match repeat {
        RepeatMode::Off => "off",
        RepeatMode::All => "all",
        RepeatMode::One => "one",
    };
    HandoffPayload::fit(tracks, 0, snapshot.position_ms, playing, repeat)
        .ok_or(BuildError::CurrentCannotTravel)
}

/// YouTube Music şarkısı yalnız kimliğinden kurulur; kapak kimlikten türetilir (ağ yok).
pub fn yt_track(h: &HandoffTrack) -> Option<Track> {
    if h.provider != "ytmusic" || !flowy_ytmusic::is_valid_video_id(&h.id) {
        return None;
    }
    Some(Track {
        provider: h.provider.clone(),
        id: h.id.clone(),
        title: h.title.clone(),
        artists: (!h.artist.is_empty())
            .then(|| ArtistRef {
                id: None,
                name: h.artist.clone(),
            })
            .into_iter()
            .collect(),
        album: None,
        duration_ms: h.duration_ms,
        thumbnails: flowy_ytmusic::video_thumbnails(&h.id),
        explicit: false,
        view_count: None,
    })
}

/// Gelen devrin çalınacak hâli: kurulamayan şarkılar atlanır. Devredilen şarkı kurulduysa
/// konumuyla başlar; kurulamadıysa ondan sonraki ilk şarkı baştan başlar. Ondan sonra
/// çalınacak bir şey yoksa `None` (önceki şarkılara dönülmez).
pub fn resolve_payload(
    payload: &HandoffPayload,
    lookup: impl Fn(&HandoffTrack) -> Option<Track>,
) -> Option<(Vec<Track>, usize, u64)> {
    let index = payload.index as usize;
    let mut tracks = Vec::with_capacity(payload.tracks.len());
    let mut start: Option<(usize, u64)> = None;
    for (i, h) in payload.tracks.iter().enumerate() {
        let Some(t) = lookup(h) else { continue };
        if start.is_none() && i >= index {
            start = Some((
                tracks.len(),
                if i == index { payload.position_ms } else { 0 },
            ));
        }
        tracks.push(t);
    }
    let (start, ms) = start?;
    Some((tracks, start, ms))
}

pub fn repeat_of(s: &str) -> RepeatMode {
    match s {
        "all" => RepeatMode::All,
        "one" => RepeatMode::One,
        _ => RepeatMode::Off,
    }
}

/// Bilgisayarda (host) gelen bir devrin şarkısı: YouTube Music ya da bu bilgisayarın yerel
/// kitaplığındaki bir şarkı.
pub fn host_lookup(store: &flowy_store::Store, h: &HandoffTrack) -> Option<Track> {
    match h.provider.as_str() {
        "ytmusic" => yt_track(h),
        "local" if flowy_store::is_uuid_like(&h.id) => store
            .local_track(&h.id)
            .ok()
            .flatten()
            .map(|r| r.to_track()),
        _ => None,
    }
}

/// Telefonda gelen bir devrin şarkısı: YouTube Music ya da devri gönderen bilgisayarın
/// aynasındaki bir şarkı (başka bir bilgisayarın kimliği taşınamaz).
pub fn device_lookup(
    receiver: &flowy_lan::LanReceiver,
    from_host: &str,
    h: &HandoffTrack,
) -> Option<Track> {
    match h.provider.as_str() {
        "ytmusic" => yt_track(h),
        "lan" => {
            let (host, _) = flowy_store::split_lan_track_id(&h.id)?;
            if host != from_host {
                return None;
            }
            let (host, mirror) = receiver.mirror_track(&h.id).ok().flatten()?;
            Some(mirror.to_track(&host))
        }
        _ => None,
    }
}

/// Çözülmüş devri çekirdekte, korumalı komut olarak uygular: izin ve son tarih uygulanmadan
/// hemen önce yeniden okunur. Birlikte dinlemede konuk kilidi uygulanır.
pub fn apply_at_core(
    exec: RemoteExec,
    payload: &HandoffPayload,
    tracks: Vec<Track>,
    start: usize,
    ms: u64,
) -> CmdOutcome {
    let playing = payload.playing;
    let repeat = repeat_of(&payload.repeat);
    let probe = AppCommand::PlayHandoff {
        tracks: Vec::new(),
        start: 0,
        ms: 0,
        playing,
        repeat,
        accepted: None,
    };
    if crate::listen_together::guest_blocks(&probe) {
        return CmdOutcome::Denied;
    }
    let Some(handle) = crate::lan_live::core_handle() else {
        return CmdOutcome::TargetOffline;
    };
    execute_at_core(exec, Duration::from_secs(5), move |check| {
        // Hazırlık (depo okumaları) ile geri dönülemez uygulama ayrıdır: ilk bakış yalnız
        // reddedileni erkenden bildirir; izin, son tarih ve bekleyenin vazgeçmesi çekirdekte,
        // sıra değişmeden hemen önce `commit` ile tek geçişte karara bağlanır. Uygulandıysa
        // gönderen hiçbir zaman "süresi doldu" yanıtı almaz; sonucu (`Applied` ya da
        // `Unplayable`) çekirdek kabulden sonra bildirir.
        let (commit, done) = (check.clone(), check.clone());
        let cmd = AppCommand::PlayHandoff {
            tracks,
            start,
            ms,
            playing,
            repeat,
            accepted: Some(HandoffAck {
                commit: Arc::new(move || commit.commit(0)),
                done: Arc::new(move |ok| {
                    done.finish(if ok {
                        CmdOutcome::Applied
                    } else {
                        CmdOutcome::Unplayable
                    });
                }),
            }),
        };
        handle.try_send(AppCommand::Guarded {
            cmd: Box::new(cmd),
            guard: CommandGuard(Arc::new(move |current_gen| check.precheck(current_gen))),
        })
    })
}

/// Bilgisayarda: bir telefonun devrini al. Yerel kitaplık okuması çekirdek dışında yapılır.
pub fn receive_on_host(exec: RemoteExec, payload: HandoffPayload) -> CmdOutcome {
    // İzin önce: izni gitmiş bir gönderen için depo bile okunmaz.
    if !(exec.permitted)() {
        return CmdOutcome::Denied;
    }
    let Some(service) = crate::pages::devices::service() else {
        return CmdOutcome::TargetOffline;
    };
    let store = service.store().clone();
    let Some((tracks, start, ms)) = resolve_payload(&payload, |h| host_lookup(&store, h)) else {
        return CmdOutcome::Denied;
    };
    let outcome = apply_at_core(exec, &payload, tracks, start, ms);
    if outcome == CmdOutcome::Applied {
        toast(crate::i18n::t("Başka bir cihazdaki çalma burada sürüyor").to_string());
    }
    outcome
}

/// Telefonda: bağlı bilgisayarın devrini al (komutlarla aynı rıza, tekrar ve izin dönemi
/// denetiminden geçmiş olarak gelir).
pub fn receive_on_device(
    service: &LanService,
    from_host: &str,
    exec: RemoteExec,
    payload: HandoffPayload,
) -> CmdOutcome {
    if !(exec.permitted)() {
        return CmdOutcome::Denied;
    }
    let receiver = service.receiver().clone();
    let Some((tracks, start, ms)) =
        resolve_payload(&payload, |h| device_lookup(&receiver, from_host, h))
    else {
        return CmdOutcome::Denied;
    };
    let outcome = apply_at_core(exec, &payload, tracks, start, ms);
    if outcome == CmdOutcome::Applied {
        toast(crate::i18n::t("Bilgisayardaki çalma burada sürüyor").to_string());
    }
    outcome
}

fn toast(msg: String) {
    crate::bridge::post(move |sh| sh.show_toast(&msg));
}

// ---- Gönderme ----------------------------------------------------------------------------

/// Cihaz seçicide bir satır.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetRow {
    /// `h:<host_id>` ya da `d:<device_id>`.
    pub key: String,
    pub label: String,
}

/// Şu an devredilebilecek cihazlar: bağlı ve izinli, devri bilen, çalmayı yönetmeye açık.
pub fn targets() -> Vec<TargetRow> {
    let Some(service) = crate::pages::devices::service() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    // Bu cihazın bağlı olduğu bilgisayarlar.
    for h in service.receiver().hosts().unwrap_or_default() {
        if crate::lan_live::can_control_host(&h.host_id)
            && crate::lan_live::host_takes_handoff(&h.host_id)
            && crate::lan_live::host_presence(&h.host_id).is_some()
        {
            out.push(TargetRow {
                key: format!("h:{}", h.host_id),
                label: flowy_store::safe_text(&h.label, 48),
            });
        }
    }
    // Bu bilgisayara bağlı cihazlar (paylaşım açıkken).
    let host = service.host();
    if host.is_running() {
        for d in host.devices().unwrap_or_default() {
            let accepting = host
                .device_presence(&d.device_id)
                .is_some_and(|p| p.report.accepting_control);
            if d.allow_control
                && d.revoked_at.is_none()
                && host.device_online(&d.device_id)
                && host.device_takes_handoff(&d.device_id)
                && accepting
            {
                out.push(TargetRow {
                    key: format!("d:{}", d.device_id),
                    label: flowy_store::safe_text(&d.label, 48),
                });
            }
        }
    }
    out
}

thread_local! {
    /// Arayüzde gösterilen hedefler (sıra = satır); anahtarlar arayüze verilmez.
    static SHOWN: std::cell::RefCell<Vec<TargetRow>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Cihaz seçiciyi bağlar: `refresh` hedefleri o an okur (bellek + küçük bir depo okuması),
/// `pick` satır sırasıyla devri başlatır.
pub fn install(ui: &crate::AppWindow) {
    use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
    let st = ui.global::<crate::HandoffState>();
    let weak = ui.as_weak();
    st.on_refresh(move || {
        // Cihaz okumaları (depo + kilitler) arayüz iş parçacığında yapılmaz: hedefler işçide
        // okunur, model olay döngüsünde kurulur.
        let weak = weak.clone();
        std::thread::Builder::new()
            .name("flowy-handoff-targets".into())
            .spawn(move || {
                let rows = targets();
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    let st = ui.global::<crate::HandoffState>();
                    st.set_targets(ModelRc::new(VecModel::from(
                        rows.iter()
                            .map(|r| crate::HandoffTarget {
                                key: r.key.as_str().into(),
                                label: r.label.as_str().into(),
                            })
                            .collect::<Vec<_>>(),
                    )));
                    let mut options: Vec<SharedString> =
                        rows.iter().map(|r| r.label.as_str().into()).collect();
                    options.push(crate::i18n::t("Cihaz ayarları").into());
                    st.set_sheet_options(ModelRc::new(VecModel::from(options)));
                    SHOWN.with(|s| *s.borrow_mut() = rows);
                });
            })
            .ok();
    });
    st.on_pick(move |i| {
        let row = SHOWN.with(|s| {
            usize::try_from(i)
                .ok()
                .and_then(|i| s.borrow().get(i).cloned())
        });
        if let Some(r) = row {
            start(r.key, r.label);
        }
    });
}

/// Bir cihaz seçildi: devir arka planda gönderilir, sonuç bildirimle söylenir.
pub fn start(key: String, label: String) {
    std::thread::Builder::new()
        .name("flowy-handoff".into())
        .spawn(move || {
            let msg = send(&key, &label);
            toast(msg);
        })
        .ok();
}

/// Konum en çok bu kadar bekler: karşı cihaz devri çaldığını bildirmezse burada sürer.
const CONFIRM_WAIT: Duration = Duration::from_secs(8);

fn send(key: &str, label: &str) -> String {
    use crate::i18n::{t, tf};
    let Some(service) = crate::pages::devices::service() else {
        return t("Cihazlarım kapalı").to_string();
    };
    let peer = if let Some(id) = key.strip_prefix("h:") {
        Peer::Host {
            host_id: id.to_string(),
        }
    } else if let Some(id) = key.strip_prefix("d:") {
        Peer::Device {
            device_id: id.to_string(),
            my_host_id: service.host().host_id().to_string(),
        }
    } else {
        return t("Cihaz bulunamadı").to_string();
    };
    // Gizlilik denetimi, sıra, çalma durumu, çalma başlangıcı ve özel oturum dönemi çekirdekte
    // tek komutla alınır.
    let Some(snap) = crate::lan_live::playback_snapshot() else {
        return t("Devredilecek bir şey çalmıyor").to_string();
    };
    let payload = match build_payload(&snap.queue, snap.playing, snap.repeat, &peer) {
        Ok(p) => p,
        Err(BuildError::Nothing) => return t("Devredilecek bir şey çalmıyor").to_string(),
        Err(BuildError::CurrentCannotTravel) => {
            return t("Bu şarkı diğer cihazda çalınamaz").to_string();
        }
    };
    let done = || tf("Çalma “{name}” cihazında sürüyor", &[("name", &label)]);
    let no_answer = || {
        tf(
            "“{name}” yanıt vermedi; çalma burada sürüyor",
            &[("name", &label)],
        )
    };
    // Teslimden önce: özel oturum bu arada başladıysa devir hiç gönderilmez.
    if !crate::lan_live::handoff_still_allowed(&snap) {
        return t("Devredilecek bir şey çalmıyor").to_string();
    }
    match peer {
        Peer::Host { host_id } => {
            match crate::lan_live::send_handoff_to_host(&service, &host_id, payload) {
                Ok(CmdOutcome::Applied) => {
                    // Yalnız gönderdiğimiz çalma hâlâ sürüyorsa (aynı başlangıç, aynı özel
                    // oturum dönemi) duraklar.
                    if snap.playing {
                        crate::lan_live::pause_here_if_handed_off(&snap);
                    }
                    done()
                }
                Ok(CmdOutcome::Unplayable) => tf(
                    "“{name}” cihazında çalınabilir şarkı yok; çalma burada sürüyor",
                    &[("name", &label)],
                ),
                Ok(CmdOutcome::Denied) => {
                    t("Bilgisayar çalmayı devralmaya izin vermiyor.").to_string()
                }
                Ok(_) => no_answer(),
                Err(flowy_lan::LanError::Refused(code)) if code == "control_off" => {
                    t("Bilgisayar çalmayı devralmaya izin vermiyor.").to_string()
                }
                Err(_) => tf("“{name}” cihazına ulaşılamadı", &[("name", &label)]),
            }
        }
        Peer::Device { device_id, .. } => {
            let sent_at = Instant::now();
            let ticket = match service.host().send_handoff(&device_id, payload) {
                Ok(t) => t,
                Err(e) => {
                    return match e {
                        flowy_lan::SendError::Denied => {
                            t("Cihaz çalmayı devralmaya izin vermiyor.").to_string()
                        }
                        flowy_lan::SendError::Unsupported => {
                            t("Bu cihaz çalma devrini desteklemiyor; uygulamasını güncelleyin.")
                                .to_string()
                        }
                        _ => tf("“{name}” cihazına ulaşılamadı", &[("name", &label)]),
                    };
                }
            };
            // Telefonun gerçek sonucu (bu devrin oturumuna ve numarasına bağlı) beklenir.
            while sent_at.elapsed() < CONFIRM_WAIT {
                std::thread::sleep(Duration::from_millis(250));
                if let Some(outcome) = service.host().handoff_result(&ticket) {
                    return match outcome {
                        CmdOutcome::Applied => {
                            if snap.playing {
                                crate::lan_live::pause_here_if_handed_off(&snap);
                            }
                            done()
                        }
                        CmdOutcome::Unplayable => tf(
                            "“{name}” cihazında çalınabilir şarkı yok; çalma burada sürüyor",
                            &[("name", &label)],
                        ),
                        _ => t("Cihaz çalmayı devralmaya izin vermiyor.").to_string(),
                    };
                }
                // Özel oturum başladı: yalnız bu devir (cihaz + oturum + numara) geri çekilir;
                // telefon henüz almadıysa hiç çalmaz, bu cihaz çalmayı sürdürür.
                if !crate::lan_live::handoff_still_allowed(&snap) {
                    service.host().cancel_handoff(&ticket);
                    service.host().forget_handoff(&ticket);
                    return t("Devredilecek bir şey çalmıyor").to_string();
                }
            }
            service.host().cancel_handoff(&ticket);
            service.host().forget_handoff(&ticket);
            no_answer()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_core::QueueSource;

    const HOST: &str = "11111111-1111-4111-8111-111111111111";
    const OTHER: &str = "33333333-3333-4333-8333-333333333333";
    const LOCAL: &str = "22222222-2222-4222-8222-222222222222";

    fn track(provider: &str, id: &str, title: &str) -> Track {
        Track {
            provider: provider.into(),
            id: id.into(),
            title: title.into(),
            artists: vec![
                ArtistRef {
                    id: None,
                    name: "A".into(),
                },
                ArtistRef {
                    id: None,
                    name: "B".into(),
                },
            ],
            album: None,
            duration_ms: Some(1000),
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn snapshot(tracks: Vec<Track>) -> QueueSnapshot {
        QueueSnapshot {
            tracks,
            source: QueueSource::Single,
            position_ms: 61_500,
        }
    }

    fn to_device() -> Peer {
        Peer::Device {
            device_id: "d".into(),
            my_host_id: HOST.into(),
        }
    }

    fn to_host(id: &str) -> Peer {
        Peer::Host { host_id: id.into() }
    }

    #[test]
    fn identities_are_translated_for_the_other_side() {
        let yt = track("ytmusic", "ytvideo0001", "Y");
        let local = track("local", LOCAL, "L");
        let mirrored = track("lan", &format!("{HOST}_{LOCAL}"), "M");
        // Computer → phone: the local track goes as its mirror id.
        let l = outgoing_track(&local, &to_device()).unwrap();
        assert_eq!(
            (l.provider.as_str(), l.id.as_str()),
            ("lan", format!("{HOST}_{LOCAL}").as_str())
        );
        assert_eq!(l.artist, "A, B");
        assert!(outgoing_track(&mirrored, &to_device()).is_none());
        // Phone → its computer: the mirror id goes back as the computer's local id.
        let m = outgoing_track(&mirrored, &to_host(HOST)).unwrap();
        assert_eq!((m.provider.as_str(), m.id.as_str()), ("local", LOCAL));
        // ... but never to another computer, and the phone's own files never travel.
        assert!(outgoing_track(&mirrored, &to_host(OTHER)).is_none());
        assert!(outgoing_track(&local, &to_host(HOST)).is_none());
        assert_eq!(
            outgoing_track(&yt, &to_host(HOST)).unwrap().id,
            "ytvideo0001"
        );
        assert!(outgoing_track(&track("ytmusic", "bad id", "x"), &to_device()).is_none());
    }

    #[test]
    fn the_payload_keeps_order_position_play_state_and_repeat() {
        let snap = snapshot(vec![
            track("ytmusic", "ytvideo0001", "1"),
            track("local", LOCAL, "2"),
            track("spotify", "x", "3"),
            track("ytmusic", "ytvideo0004", "4"),
        ]);
        let p = build_payload(&snap, true, RepeatMode::One, &to_device()).unwrap();
        let titles: Vec<_> = p.tracks.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["1", "2", "4"]);
        assert_eq!((p.index, p.position_ms, p.playing), (0, 61_500, true));
        assert_eq!(p.repeat, "one");
        // What the other side reads back is the same queue.
        let (tracks, start, ms) =
            resolve_payload(&p, |h| Some(track(&h.provider, &h.id, &h.title))).unwrap();
        assert_eq!(tracks.len(), 3);
        assert_eq!((start, ms), (0, 61_500));
    }

    #[test]
    fn a_current_track_that_cannot_travel_is_refused() {
        let snap = snapshot(vec![
            track("local", LOCAL, "phone file"),
            track("ytmusic", "ytvideo0001", "next"),
        ]);
        assert_eq!(
            build_payload(&snap, true, RepeatMode::Off, &to_host(HOST)),
            Err(BuildError::CurrentCannotTravel)
        );
        assert_eq!(
            build_payload(&snapshot(vec![]), true, RepeatMode::Off, &to_device()),
            Err(BuildError::Nothing)
        );
    }

    #[test]
    fn the_receiver_skips_what_it_cannot_play_and_keeps_the_position_only_for_the_current() {
        let h = |id: &str| HandoffTrack {
            provider: "ytmusic".into(),
            id: id.into(),
            title: id.into(),
            artist: String::new(),
            duration_ms: None,
        };
        let p = HandoffPayload {
            tracks: vec![h("ytvideo0001"), h("ytvideo0002"), h("ytvideo0003")],
            index: 1,
            position_ms: 9_000,
            playing: true,
            repeat: "off".into(),
        };
        // Everything plays: start at the handed track with its position.
        let all = resolve_payload(&p, yt_track).unwrap();
        assert_eq!((all.0.len(), all.1, all.2), (3, 1, 9_000));
        // The handed track is missing here: the next one starts from the beginning.
        let skip = resolve_payload(&p, |t| {
            (t.id != "ytvideo0002").then(|| yt_track(t)).flatten()
        })
        .unwrap();
        assert_eq!(skip.0[skip.1].id, "ytvideo0003");
        assert_eq!(skip.2, 0);
        // Nothing at or after the handed track: refused.
        assert!(
            resolve_payload(&p, |t| (t.id == "ytvideo0001")
                .then(|| yt_track(t))
                .flatten())
            .is_none()
        );
    }

    #[test]
    fn rebuilt_youtube_tracks_carry_only_safe_derived_fields() {
        let t = yt_track(&HandoffTrack {
            provider: "ytmusic".into(),
            id: "ytvideo0001".into(),
            title: "T".into(),
            artist: "A, B".into(),
            duration_ms: Some(5),
        })
        .unwrap();
        assert_eq!(t.artists.len(), 1);
        assert!(t.thumbnails.iter().all(|th| th.url.starts_with("https://")));
        assert!(
            yt_track(&HandoffTrack {
                provider: "local".into(),
                id: LOCAL.into(),
                title: String::new(),
                artist: String::new(),
                duration_ms: None,
            })
            .is_none()
        );
    }
}
