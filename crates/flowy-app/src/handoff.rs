//! "Bu cihazda devam et": çalan sırayı ve konumu eşleşmiş başka bir Flowy cihazına devretmek.
//!
//! İki yön vardır, ikisi de mevcut LAN eşleşmesi, izin ve canlı durum üstündedir:
//! - **Telefon → bilgisayar**: `POST /v2/handoff`; bilgisayar devri kendi çekirdeğinde, korumalı
//!   komut olarak (izin + son tarih yürütme noktasında yeniden okunur) uygular, yanıt sonuçtur.
//!   Uygulandıysa telefon kendi çalmasını duraklatır.
//! - **Bilgisayar → telefon**: `LanHost::send_handoff_guarded` devri telefonun uzun yoklamasına
//!   koyar; telefon gerçek sonucu `POST /v2/handoff/result` ile bildirir. Bilgisayar yalnız
//!   teslim edilmiş, aynı izin döneminde ve bekleme süresinde gelen `Applied` yanıtında duraklar;
//!   yanıt gelmezse ya da sonuç belirsizse bilgisayarda çalma sürer.
//!
//! Bütün yol açık bağlamla çalışır ([`Ctx`]: LAN hizmeti + bu cihazın çekirdeği); işçiler
//! arayüz iş parçacığına ait hiçbir durumu okumaz. Özel oturum dönemi kuyruğa alırken, ilk
//! teslimde ve ters yönde HTTP gönderiminden hemen önce kilitsiz olarak denetlenir.
//!
//! Şarkı kimlikleri iki tarafta farklıdır: bilgisayarın yerel şarkısı (`local:<uuid>`) telefonda
//! `lan:<host>_<uuid>` olarak görünür; telefonun kendi dosyaları bilgisayarda çalınamaz.
//! Gönderen kimliği karşı tarafın göreceği biçime çevirir; alan her şarkıyı kendi deposundan
//! (ayna ya da yerel kitaplık) yeniden kurar ve kuramadığını atlar. Hiçbir adres ya da yol taşınmaz.

use std::sync::Arc;
use std::time::{Duration, Instant};

use flowy_core::{
    AppCommand, CommandGuard, ControllerHandle, HandoffAck, QueueSnapshot, RepeatMode,
};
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
/// hemen önce yeniden okunur. Birlikte dinlemede konuk kilidi uygulanır. `core`: devri alan bu
/// cihazın çekirdeği (açıkça verilir; hiçbir arayüz durumu okunmaz).
pub fn apply_at_core(
    core: &ControllerHandle,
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
    let handle = core.clone();
    execute_at_core(exec, Duration::from_secs(5), move |check| {
        // Hazırlık (depo okumaları) ile geri dönülemez uygulama ayrıdır: ilk bakış yalnız
        // reddedileni erkenden bildirir; izin (depo okuyabilir) geri alınabilir evrede, son
        // tarih ve bekleyenin vazgeçmesi çekirdekte, sıra değişmeden hemen önce `commit` ile tek
        // geçişte karara bağlanır. Uygulandıysa gönderen hiçbir zaman "süresi doldu" yanıtı
        // almaz; sonucu (`Applied` ya da `Unplayable`) çekirdek kabulden sonra bildirir, gelmezse
        // sonuç "belirsiz"dir.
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
/// `store` ve `core` sunucunun işleyicisine kurulurken verilir: bu, sunucunun engellenebilir
/// işçisinde çalışır ve arayüz iş parçacığına ait hiçbir şeyi okumaz.
pub fn receive_on_host(
    core: &ControllerHandle,
    store: &flowy_store::Store,
    exec: RemoteExec,
    payload: HandoffPayload,
) -> CmdOutcome {
    // İzin önce: izni gitmiş bir gönderen için depo bile okunmaz.
    if !(exec.permitted)() {
        return CmdOutcome::Denied;
    }
    let Some((tracks, start, ms)) = resolve_payload(&payload, |h| host_lookup(store, h)) else {
        return CmdOutcome::Denied;
    };
    let outcome = apply_at_core(core, exec, &payload, tracks, start, ms);
    if outcome == CmdOutcome::Applied {
        toast(crate::i18n::t("Başka bir cihazdaki çalma burada sürüyor").to_string());
    }
    outcome
}

/// Telefonda: bağlı bilgisayarın devrini al (komutlarla aynı rıza, tekrar ve izin dönemi
/// denetiminden geçmiş olarak gelir).
pub fn receive_on_device(
    core: &ControllerHandle,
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
    let outcome = apply_at_core(core, exec, &payload, tracks, start, ms);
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
/// Herhangi bir iş parçacığında çalışır: hizmet açıkça verilir.
pub fn targets(service: &LanService) -> Vec<TargetRow> {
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

/// Telefonun cihaz seçici alt sayfası: her açılış bir yenileme ister; alt sayfa yalnız en son
/// istenen yenileme bitince açılır ve o anki satırlar (etiket + anahtar + "Cihaz ayarları"
/// satırının yeri) açık kaldığı sürece donar. Seçim aynı donmuş listeden anahtarla çözülür;
/// geç dönen eski yenilemeler yok sayılır.
#[derive(Debug, Default)]
pub struct SheetState {
    want: u64,
    frozen: Option<Vec<TargetRow>>,
}

/// Alt sayfada seçilen satırın anlamı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SheetPick {
    /// Bu hedefe devret (anahtar donmuş listeden).
    Start(TargetRow),
    /// Son satır: Cihazlarım ayarı.
    Settings,
    /// Açık bir devir alt sayfasına ait olmayan ya da geçersiz seçim.
    Ignore,
}

impl SheetState {
    /// Kullanıcı alt sayfayı istedi: önceki her şey geçersiz, yeni yenilemenin numarası döner.
    pub fn begin(&mut self) -> u64 {
        self.want += 1;
        self.frozen = None;
        self.want
    }

    /// Yenileme `request` bitti. En son istenen ve henüz gösterilmemişse satırlar donar ve
    /// gösterilecek seçenekler (hedef adları + en sonda ayarlar satırı) döner; değilse `None`.
    /// Eski bir yenileme hiçbir şeyi değiştirmez (açık alt sayfanın donmuş listesine dokunmaz).
    /// `blocked`: şu an başka bir alt sayfa açık; en son istek o zaman açılmadan biter.
    pub fn complete(
        &mut self,
        request: u64,
        rows: Vec<TargetRow>,
        settings_label: &str,
        blocked: bool,
    ) -> Option<Vec<String>> {
        if request != self.want || self.frozen.is_some() {
            return None;
        }
        if blocked {
            self.abandon();
            return None;
        }
        let mut options: Vec<String> = rows.iter().map(|r| r.label.clone()).collect();
        options.push(settings_label.to_string());
        self.frozen = Some(rows);
        Some(options)
    }

    /// Bu istek gösterilmeden biter.
    fn abandon(&mut self) {
        self.want += 1;
        self.frozen = None;
    }

    /// Açık alt sayfada `index` seçildi; seçim bir kez kullanılır.
    pub fn pick(&mut self, index: i32) -> SheetPick {
        let Some(rows) = self.frozen.take() else {
            return SheetPick::Ignore;
        };
        match usize::try_from(index) {
            Ok(i) if i < rows.len() => SheetPick::Start(rows[i].clone()),
            Ok(i) if i == rows.len() => SheetPick::Settings,
            _ => SheetPick::Ignore,
        }
    }
}

thread_local! {
    /// Masaüstü panelinde gösterilen son hedefler (anahtarla çözülür) ve uygulanan son
    /// yenilemenin numarası: eski bir yenileme yenisinin üstüne yazmaz.
    static PANEL: std::cell::RefCell<(u64, u64, Vec<TargetRow>)> =
        const { std::cell::RefCell::new((0, 0, Vec::new())) };
    static SHEET: std::cell::RefCell<SheetState> = std::cell::RefCell::new(SheetState::default());
}

/// Hedefleri bir işçide okur, sonucu olay döngüsüne verir. Hizmet arayüz iş parçacığında alınır
/// ve işçiye taşınır (işçi arayüz durumunu okumaz).
fn read_targets_then(done: impl FnOnce(Vec<TargetRow>) + Send + 'static) {
    let Some(service) = crate::pages::devices::service() else {
        done(Vec::new());
        return;
    };
    std::thread::Builder::new()
        .name("flowy-handoff-targets".into())
        .spawn(move || {
            let rows = targets(&service);
            done(rows);
        })
        .ok();
}

/// Cihaz seçiciyi bağlar: `refresh` masaüstü panelinin listesini tazeler, `pick-key` paneldeki
/// satırı anahtarıyla başlatır; telefonda `open-sheet` alt sayfayı yenileme bitince açar,
/// `sheet-pick` açık alt sayfanın donmuş satırından devri başlatır.
pub fn install(ui: &crate::AppWindow) {
    use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
    let st = ui.global::<crate::HandoffState>();
    let weak = ui.as_weak();
    st.on_refresh(move || {
        let request = PANEL.with(|p| {
            let mut p = p.borrow_mut();
            p.0 += 1;
            p.0
        });
        let weak = weak.clone();
        read_targets_then(move |rows| {
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let fresh = PANEL.with(|p| {
                    let mut p = p.borrow_mut();
                    if request <= p.1 {
                        return false;
                    }
                    p.1 = request;
                    p.2 = rows.clone();
                    true
                });
                if !fresh {
                    return;
                }
                ui.global::<crate::HandoffState>()
                    .set_targets(ModelRc::new(VecModel::from(
                        rows.iter()
                            .map(|r| crate::HandoffTarget {
                                key: r.key.as_str().into(),
                                label: r.label.as_str().into(),
                            })
                            .collect::<Vec<_>>(),
                    )));
            });
        });
    });
    st.on_pick_key(move |key| {
        let row = PANEL.with(|p| p.borrow().2.iter().find(|r| r.key == key.as_str()).cloned());
        if let Some(r) = row {
            start(r.key, r.label);
        }
    });
    let weak = ui.as_weak();
    st.on_open_sheet(move || {
        // Mini çalar, çalan sayfası ya da söz sayfası: okuma sürerken görünüm değişirse açılmaz.
        let gorunum = |ui: &crate::AppWindow| {
            (
                ui.global::<crate::Phone>().get_now_open(),
                ui.global::<crate::NowState>().get_fullscreen(),
            )
        };
        let Some(acan) = weak.upgrade().map(|ui| gorunum(&ui)) else {
            return;
        };
        let request = SHEET.with(|s| s.borrow_mut().begin());
        let weak = weak.clone();
        read_targets_then(move |rows| {
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let sheet = ui.global::<crate::OptionSheet>();
                // Başka bir alt sayfa açıksa en son istek onun üstüne açılmaz; eski bir istek
                // ise (açık devir alt sayfası dahil) hiçbir şeye dokunmaz. Seçimi pencere işler.
                let blocked = sheet.get_open() || gorunum(&ui) != acan;
                let settings = crate::i18n::t("Cihaz ayarları");
                let Some(options) =
                    SHEET.with(|s| s.borrow_mut().complete(request, rows, settings, blocked))
                else {
                    return;
                };
                let options: Vec<SharedString> = options.iter().map(|o| o.into()).collect();
                sheet.invoke_show(
                    "handoff".into(),
                    crate::i18n::t("Bu cihazda devam et").into(),
                    ModelRc::new(VecModel::from(options)),
                    -1,
                );
            });
        });
    });
    st.on_sheet_pick(move |i| match SHEET.with(|s| s.borrow_mut().pick(i)) {
        SheetPick::Start(r) => {
            start(r.key, r.label);
            false
        }
        SheetPick::Settings => true,
        SheetPick::Ignore => false,
    });
}

/// Bir cihaz seçildi (arayüz iş parçacığında): hizmet ve çekirdek burada alınır, devir arka
/// planda gönderilir, sonuç bildirimle söylenir.
pub fn start(key: String, label: String) {
    let ctx = match (
        crate::pages::devices::service(),
        crate::lan_live::core_handle(),
    ) {
        (Some(service), Some(core)) => Ctx::new(service, core),
        _ => {
            toast(crate::i18n::t("Cihazlarım kapalı").to_string());
            return;
        }
    };
    std::thread::Builder::new()
        .name("flowy-handoff".into())
        .spawn(move || {
            let sent = send(&ctx, &key, &label);
            toast(sent.message);
        })
        .ok();
}

/// Konum en çok bu kadar bekler: karşı cihaz devri çaldığını bildirmezse burada sürer.
pub const CONFIRM_WAIT: Duration = Duration::from_secs(8);

/// Bir devrin gönderen tarafı: LAN hizmeti ve bu cihazın çekirdeği açıkça taşınır, hiçbir
/// arayüz durumu okunmaz (her iş parçacığında çalışır).
#[derive(Clone)]
pub struct Ctx {
    pub service: Arc<LanService>,
    pub core: ControllerHandle,
    /// Karşı cihazın gerçek yanıtı en çok bu kadar beklenir.
    pub confirm_wait: Duration,
}

impl Ctx {
    pub fn new(service: Arc<LanService>, core: ControllerHandle) -> Self {
        Self {
            service,
            core,
            confirm_wait: CONFIRM_WAIT,
        }
    }
}

/// Bir devrin gönderen için sonu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendEnd {
    /// Karşı cihaz devri gerçekten aldı: bu cihaz (aynı çalma sürüyorsa) duraklatıldı.
    Applied,
    /// Karşı cihaz almadı (ya da hiç gönderilmedi): burada çalma sürer.
    NotApplied,
    /// Karşı cihazın alıp almadığı bilinmiyor: burada çalma sürer, duraklatılmaz.
    Uncertain,
}

/// [`send`] sonucu: ne olduğu ve kullanıcıya söylenecek metin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub end: SendEnd,
    pub message: String,
}

fn not_applied(message: impl Into<String>) -> Sent {
    Sent {
        end: SendEnd::NotApplied,
        message: message.into(),
    }
}

/// Devri gönderir ve gerçek sonucu bekler. Bu cihaz yalnız karşı cihazın gerçek `Applied`
/// yanıtında (ve aynı çalma, aynı özel oturum dönemi sürüyorsa) duraklar; belirsiz sonuçta ve
/// zaman aşımında çalma burada sürer.
pub fn send(ctx: &Ctx, key: &str, label: &str) -> Sent {
    use crate::i18n::{t, tf};
    let service = &ctx.service;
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
        return not_applied(t("Cihaz bulunamadı"));
    };
    let nothing = || not_applied(t("Devredilecek bir şey çalmıyor"));
    // Gizlilik denetimi, sıra, çalma durumu, çalma başlangıcı ve özel oturum dönemi çekirdekte
    // tek komutla alınır.
    let Some(snap) = crate::lan_live::playback_snapshot(&ctx.core) else {
        return nothing();
    };
    let payload = match build_payload(&snap.queue, snap.playing, snap.repeat, &peer) {
        Ok(p) => p,
        Err(BuildError::Nothing) => return nothing(),
        Err(BuildError::CurrentCannotTravel) => {
            return not_applied(t("Bu şarkı diğer cihazda çalınamaz"));
        }
    };
    // Devir yalnız okunduğu özel oturum dönemi sürerken yola çıkabilir: kuyruğa alınırken, ilk
    // teslimde ve ters yönde HTTP gönderiminden hemen önce bu kilitsiz denetim okunur.
    let still: Arc<dyn Fn() -> bool + Send + Sync> = {
        let (core, epoch) = (ctx.core.clone(), snap.private_epoch);
        Arc::new(move || core.private_epoch() == epoch)
    };
    let applied = || {
        // Yalnız gönderdiğimiz çalma hâlâ sürüyorsa (aynı başlangıç, aynı özel oturum dönemi)
        // duraklar.
        if snap.playing {
            crate::lan_live::pause_here_if_handed_off(&ctx.core, &snap);
        }
        Sent {
            end: SendEnd::Applied,
            message: tf("Çalma “{name}” cihazında sürüyor", &[("name", &label)]),
        }
    };
    let unplayable = || {
        not_applied(tf(
            "“{name}” cihazında çalınabilir şarkı yok; çalma burada sürüyor",
            &[("name", &label)],
        ))
    };
    let uncertain = || Sent {
        end: SendEnd::Uncertain,
        message: tf(
            "“{name}” devri alıp almadığını bildirmedi; çalma burada sürüyor",
            &[("name", &label)],
        ),
    };
    let no_answer = || {
        not_applied(tf(
            "“{name}” yanıt vermedi; çalma burada sürüyor",
            &[("name", &label)],
        ))
    };
    let unreachable = || not_applied(tf("“{name}” cihazına ulaşılamadı", &[("name", &label)]));
    if !still() {
        return nothing();
    }
    match peer {
        Peer::Host { host_id } => {
            match crate::lan_live::send_handoff_to_host(service, &host_id, payload, &*still) {
                Ok(CmdOutcome::Applied) => applied(),
                Ok(CmdOutcome::Unplayable) => unplayable(),
                Ok(CmdOutcome::Denied) => {
                    not_applied(t("Bilgisayar çalmayı devralmaya izin vermiyor."))
                }
                Ok(CmdOutcome::Uncertain) => uncertain(),
                Ok(_) => no_answer(),
                Err(flowy_lan::LanError::Refused(code)) if code == "control_off" => {
                    not_applied(t("Bilgisayar çalmayı devralmaya izin vermiyor."))
                }
                // Özel oturum gönderimden hemen önce başladı: hiçbir şey yola çıkmadı.
                Err(flowy_lan::LanError::Cancelled) => nothing(),
                // İstek yola çıkmış olabilir (yanıt kayboldu ya da okunamadı): bilgisayarın alıp
                // almadığı bilinmez, ama burada çalma sürer (duraklatılmaz); "ulaşılamadı" denmez.
                Err(flowy_lan::LanError::NoAnswer(_)) => uncertain(),
                // Bağlantı hiç kurulamadı, yetki ya da kimlik reddi: istek işlenmedi.
                Err(_) => unreachable(),
            }
        }
        Peer::Device { device_id, .. } => {
            let host = service.host();
            let ticket =
                match host.send_handoff_until(&device_id, payload, still.clone(), ctx.confirm_wait)
                {
                    Ok(t) => t,
                    Err(flowy_lan::SendError::Denied) => {
                        return not_applied(t("Cihaz çalmayı devralmaya izin vermiyor."));
                    }
                    Err(flowy_lan::SendError::Unsupported) => {
                        return not_applied(t(
                            "Bu cihaz çalma devrini desteklemiyor; uygulamasını güncelleyin.",
                        ));
                    }
                    Err(flowy_lan::SendError::Withdrawn) => return nothing(),
                    Err(_) => return unreachable(),
                };
            // Tek mutlak son tarih: yanıt yuvası da bekleyen de aynı ana kadar sürer; sonradan
            // gelen yanıt hiç tüketilmez.
            let until = ticket.deadline;
            // Telefonun gerçek sonucu (bu devrin oturumuna, numarasına, teslimine ve izin
            // dönemine bağlı) beklenir.
            loop {
                // Süre, sonuç okunmadan ÖNCE ölçülür; yuva yalnız süresi dolmadan kaydedilmiş
                // yanıtı verir (sonrası hubda reddedilir), bu yüzden geç gelen kabul tüketilmez.
                let expired = Instant::now() >= until;
                if let Some(outcome) = host.handoff_result(&ticket) {
                    return match outcome {
                        CmdOutcome::Applied => applied(),
                        CmdOutcome::Unplayable => unplayable(),
                        _ => not_applied(t("Cihaz çalmayı devralmaya izin vermiyor.")),
                    };
                }
                // Özel oturum başladı ya da süre doldu: yalnız bu devir (cihaz + oturum + numara)
                // geri çekilir. Telefon henüz almadıysa hiç çalmaz; aldıysa geri çağrılamaz ve
                // sonucu bilinmez. Her iki durumda bu cihaz çalmayı sürdürür.
                let private = !still();
                if private || expired {
                    let withdrawn = host.cancel_handoff(&ticket);
                    host.forget_handoff(&ticket);
                    return match (withdrawn, private) {
                        (true, true) => nothing(),
                        (true, false) => no_answer(),
                        (false, _) => uncertain(),
                    };
                }
                std::thread::sleep(Duration::from_millis(100));
            }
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
            from_source: Vec::new(),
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

    fn row(key: &str, label: &str) -> TargetRow {
        TargetRow {
            key: key.into(),
            label: label.into(),
        }
    }

    /// Z2: the phone sheet opens only with the rows of the latest refresh; labels, keys and the
    /// settings row are frozen for that sheet, a pick resolves from them once, and a refresh
    /// that comes back late never replaces what is shown.
    #[test]
    fn the_phone_sheet_shows_and_resolves_one_frozen_list() {
        let mut sh = SheetState::default();
        // Nothing to pick before the first list arrived (no empty sheet, no stale rows).
        let g1 = sh.begin();
        assert_eq!(sh.pick(0), SheetPick::Ignore);
        assert_eq!(
            sh.complete(g1, vec![row("h:A", "A")], "Ayarlar", false),
            Some(vec!["A".to_string(), "Ayarlar".to_string()])
        );
        // A second completion for the same request does not reopen or replace it.
        assert_eq!(
            sh.complete(g1, vec![row("h:B", "B")], "Ayarlar", false),
            None
        );
        // A left, B joined meanwhile: the open sheet still means A at row 0.
        assert_eq!(sh.pick(0), SheetPick::Start(row("h:A", "A")));
        // Used once.
        assert_eq!(sh.pick(0), SheetPick::Ignore);

        // Reopened twice quickly: the first refresh comes back last and is dropped.
        let g2 = sh.begin();
        let g3 = sh.begin();
        assert_eq!(
            sh.complete(g2, vec![row("h:A", "A")], "Ayarlar", false),
            None
        );
        assert_eq!(
            sh.complete(g3, vec![row("d:B", "B"), row("h:C", "C")], "Ayarlar", false),
            Some(vec!["B".into(), "C".into(), "Ayarlar".into()])
        );
        // The settings row is the one after the frozen targets, never a newer target.
        assert_eq!(sh.pick(2), SheetPick::Settings);

        // No targets: the only row is the settings row.
        let g4 = sh.begin();
        assert_eq!(
            sh.complete(g4, Vec::new(), "Ayarlar", false),
            Some(vec!["Ayarlar".to_string()])
        );
        assert_eq!(sh.pick(0), SheetPick::Settings);

        // Another sheet was open when the latest list came: it is not shown over it, and the
        // request ends.
        let g5 = sh.begin();
        assert_eq!(
            sh.complete(g5, vec![row("h:A", "A")], "Ayarlar", true),
            None
        );
        assert_eq!(
            sh.complete(g5, vec![row("h:A", "A")], "Ayarlar", false),
            None
        );
        assert_eq!(sh.pick(0), SheetPick::Ignore);
        // Double tap: the second request opens the sheet first; the first one comes back
        // late while that sheet is open and must leave it alone.
        let first = sh.begin();
        let second = sh.begin();
        assert!(
            sh.complete(second, vec![row("h:B", "B")], "Ayarlar", false)
                .is_some()
        );
        assert_eq!(
            sh.complete(first, vec![row("h:A", "A")], "Ayarlar", true),
            None
        );
        assert_eq!(sh.pick(0), SheetPick::Start(row("h:B", "B")));
        // A stale completion while another sheet is open does not cancel the newer request.
        let old = sh.begin();
        let newer = sh.begin();
        assert_eq!(sh.complete(old, Vec::new(), "Ayarlar", true), None);
        assert_eq!(
            sh.complete(newer, vec![row("h:C", "C")], "Ayarlar", false),
            Some(vec!["C".into(), "Ayarlar".into()])
        );
        // Out-of-range and negative picks do nothing.
        let g6 = sh.begin();
        sh.complete(g6, vec![row("h:A", "A")], "Ayarlar", false)
            .unwrap();
        assert_eq!(sh.pick(-1), SheetPick::Ignore);
        let g7 = sh.begin();
        sh.complete(g7, vec![row("h:A", "A")], "Ayarlar", false)
            .unwrap();
        assert_eq!(sh.pick(5), SheetPick::Ignore);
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
