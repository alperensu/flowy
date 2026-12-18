//! Ayarlar > Ses: ekolayzer ve sessizliği atla arayüzü.
//!
//! Saf eşlemeler (dB biçimi, kırpma, hazır ayar ↔ bant eşlemesi, eğri yolu, azaltıcı) test edilir.
//! Çekirdek her değişiklikte `CoreEvent::AudioSettings` yollar ve ayarları kendisi kaydeder
//! (`audio.eq`, `audio.skip_silence`); burada ikinci bir kayıt yoktur. Köprü olayı
//! `apply_event` ile `AudioState` globaline yazar; kaydırıcılar sürüklenirken değer anında
//! yerelde güncellenir, çekirdeğe en çok 25 ms'de bir gider, bırakınca son değer her zaman.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use flowy_audio::{
    BAND_GAIN_MAX_DB, BAND_GAIN_MIN_DB, CUSTOM_PRESET_ID, CUSTOM_PRESET_NAME, EQ_BANDS,
    EQ_FREQUENCIES_HZ, EQ_PRESETS, EqParams, EqSettings, PREAMP_MAX_DB, PREAMP_MIN_DB,
};
use flowy_core::{AppCommand, AudioSettings};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::bridge::with_shell;
use crate::{AppWindow, AudioState};

/// Kaydırıcı adımı (dB): ekranda ve çekirdekte yarım desibel.
const STEP_DB: f32 = 0.5;

pub const OUTPUT_DEVICE_KEY: &str = "audio.output_device";

pub fn watch_outputs(
    ui: &AppWindow,
    store: &flowy_store::Store,
    store_tx: crossbeam_channel::Sender<crate::StoreJob>,
) -> Timer {
    type Devices = Vec<(String, String)>;
    let state = Rc::new(RefCell::new((
        store.get::<String>(OUTPUT_DEVICE_KEY),
        Devices::new(),
    )));
    let weak = ui.as_weak();
    let (scan_tx, scan_rx) = crossbeam_channel::bounded::<()>(1);
    let (devices_tx, devices_rx) = crossbeam_channel::bounded(1);
    if let Err(e) = std::thread::Builder::new()
        .name("flowy-output-devices".into())
        .spawn(move || {
            let mut reported_error = false;
            while scan_rx.recv().is_ok() {
                match flowy_audio::output_devices() {
                    Ok(devices) => {
                        reported_error = false;
                        if devices_tx.send(devices).is_err() {
                            break;
                        }
                    }
                    Err(e) if !reported_error => {
                        crate::warn(format!("çıkış aygıtları listelenemedi: {e:#}"));
                        reported_error = true;
                    }
                    Err(_) => {}
                }
            }
        })
    {
        crate::warn(format!("çıkış aygıtları iş parçacığı: {e}"));
    }
    let _ = scan_tx.try_send(());
    let timer = Timer::default();
    let polled = state.clone();
    let mut ticks = 0u32;
    timer.start(TimerMode::Repeated, Duration::from_secs(2), move || {
        let Some(ui) = weak.upgrade() else { return };
        let s = ui.global::<crate::SettingsState>();
        let mut state = polled.borrow_mut();
        if let Ok(devices) = devices_rx.try_recv()
            && state.1 != devices
        {
            let preferred_pos =
                |rows: &Devices| rows.iter().position(|(id, _)| Some(id) == state.0.as_ref());
            let previous = preferred_pos(&state.1).is_some();
            let current = preferred_pos(&devices);
            if previous != current.is_some() {
                let device = current.map(|i| devices[i].0.clone());
                with_shell(|sh| sh.send(AppCommand::SetOutputDevice(device)));
            }
            let labels: Vec<SharedString> = std::iter::once("Varsayılan aygıt".into())
                .chain(devices.iter().enumerate().map(|(index, (_, title))| {
                    let same_name = devices.iter().filter(|(_, other)| other == title).count();
                    if same_name > 1 {
                        let occurrence = devices[..=index]
                            .iter()
                            .filter(|(_, other)| other == title)
                            .count();
                        format!("{title} ({occurrence})").into()
                    } else {
                        title.as_str().into()
                    }
                }))
                .collect();
            s.set_output_options(ModelRc::new(VecModel::from(labels)));
            s.set_output_index(current.map_or(0, |i| i as i32 + 1));
            state.1 = devices;
        }
        // Aygıt listesi Ayarlar açıkken 2 sn'de, diğer zamanlarda 10 sn'de bir çıkarılır
        // (takılan aygıt yine benimsenir, WASAPI'yi boşuna yormaz).
        ticks = ticks.wrapping_add(1);
        if scan_due(
            ui.global::<crate::AppState>().get_page() == crate::Page::Settings,
            ticks,
        ) {
            let _ = scan_tx.try_send(());
        }
    });
    ui.global::<crate::SettingsState>()
        .on_select_output(move |index| {
            let mut state = state.borrow_mut();
            let preferred = if index == 0 {
                None
            } else if let Some((id, _)) =
                usize::try_from(index - 1).ok().and_then(|i| state.1.get(i))
            {
                Some(id.clone())
            } else {
                return;
            };
            state.0.clone_from(&preferred);
            with_shell(|sh| sh.send(AppCommand::SetOutputDevice(preferred.clone())));
            let _ = store_tx.send(Box::new(move |store| {
                if let Err(e) = store.set(OUTPUT_DEVICE_KEY, &preferred) {
                    crate::warn(format!("çıkış aygıtı kaydedilemedi: {e}"));
                }
            }));
        });
    timer
}
/// Aygıt taraması bu tikte yapılsın mı (tik = 2 sn).
fn scan_due(settings_open: bool, tick: u32) -> bool {
    settings_open || tick.is_multiple_of(5)
}

/// Sürüklerken çekirdeğe gönderim aralığı.
const SEND_INTERVAL: Duration = Duration::from_millis(25);
/// Eğri çiziminin görünüm kutusu (Slint `Path` ile aynı).
pub const CURVE_W: f32 = 400.0;
pub const CURVE_H: f32 = 80.0;
const CURVE_POINTS: usize = 64;

/// dB değerini adıma yuvarlar ve `lo..=hi` aralığına kırpar; NaN 0 olur.
pub fn snap_db(v: f32, lo: f32, hi: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    ((v / STEP_DB).round() * STEP_DB).clamp(lo, hi)
}

pub fn snap_band_db(v: f32) -> f32 {
    snap_db(v, BAND_GAIN_MIN_DB, BAND_GAIN_MAX_DB)
}

pub fn snap_preamp_db(v: f32) -> f32 {
    snap_db(v, PREAMP_MIN_DB, PREAMP_MAX_DB)
}

/// "+3,5 dB", "−2 dB", "0 dB" (Türkçe ondalık virgül, gerçek eksi işareti).
pub fn format_db(v: f32) -> String {
    let v = snap_db(v, -99.0, 99.0);
    let abs = v.abs();
    let num = if abs.fract() == 0.0 {
        format!("{}", abs as i32)
    } else {
        format!("{abs:.1}").replace('.', ",")
    };
    if v > 0.0 {
        format!("+{num} dB")
    } else if v < 0.0 {
        format!("\u{2212}{num} dB")
    } else {
        "0 dB".to_string()
    }
}

/// Bant etiketi: "31 Hz", "1 kHz", "16 kHz".
pub fn band_label(band: usize) -> String {
    let f = EQ_FREQUENCIES_HZ[band.min(EQ_BANDS - 1)];
    if f >= 1000.0 {
        format!("{} kHz", (f / 1000.0) as u32)
    } else {
        format!("{} Hz", f as u32)
    }
}

/// Seçicideki adlar: hazır ayarlar sırayla, en sonda "Özel".
pub fn preset_names() -> Vec<String> {
    EQ_PRESETS
        .iter()
        .map(|p| p.name.to_string())
        .chain(std::iter::once(CUSTOM_PRESET_NAME.to_string()))
        .collect()
}

/// "Özel"in seçici dizini.
pub fn custom_index() -> usize {
    EQ_PRESETS.len()
}

/// Seçicide işaretlenecek dizin. Kayıtlı kimlik hazır ayarsa o; "Özel" iken eğri bir hazır
/// ayarla bire bir aynıysa o hazır ayar (kullanıcı elle aynı eğriyi kurmuş olabilir); değilse "Özel".
pub fn preset_index(eq: &EqSettings) -> usize {
    if let Some(i) = EQ_PRESETS.iter().position(|p| p.id == eq.preset) {
        return i;
    }
    let curve = eq.curve();
    EQ_PRESETS
        .iter()
        .position(|p| p.preamp_db == curve.preamp_db && p.gains_db == curve.gains_db)
        .unwrap_or_else(custom_index)
}

/// Seçici dizininin çekirdek kimliği (`SetEqPreset`); aralık dışı `None`.
pub fn preset_id_at(index: usize) -> Option<&'static str> {
    match index {
        i if i < EQ_PRESETS.len() => Some(EQ_PRESETS[i].id),
        i if i == EQ_PRESETS.len() => Some(CUSTOM_PRESET_ID),
        _ => None,
    }
}

/// Eğriyi (ön yükseltme dâhil) SVG yol komutlarına çevirir: logaritmik frekans ekseni,
/// bantlar arası kosinüs geçişi, uçlarda düz. `CURVE_W` x `CURVE_H` kutusu, ortası 0 dB.
pub fn curve_path(gains: &[f32; EQ_BANDS], preamp_db: f32) -> String {
    let span = BAND_GAIN_MAX_DB - BAND_GAIN_MIN_DB;
    let mut out = String::new();
    for i in 0..CURVE_POINTS {
        let t = i as f32 / (CURVE_POINTS - 1) as f32;
        let pos = t * (EQ_BANDS - 1) as f32; // bant dizini cinsinden (oktav aralıkları eşit)
        let k = (pos.floor() as usize).min(EQ_BANDS - 2);
        let f = pos - k as f32;
        let w = (1.0 - (f * std::f32::consts::PI).cos()) / 2.0;
        let db = gains[k] + (gains[k + 1] - gains[k]) * w + preamp_db;
        let y = CURVE_H
            * (1.0 - (db.clamp(BAND_GAIN_MIN_DB, BAND_GAIN_MAX_DB) - BAND_GAIN_MIN_DB) / span);
        let x = t * CURVE_W;
        out.push_str(&format!(
            "{} {x:.1} {y:.1} ",
            if i == 0 { "M" } else { "L" }
        ));
    }
    out.trim_end().to_string()
}

/// Sürüklemede çekirdeğe gidecek komut sıklığını sınırlar. Bırakınca son değer
/// (`force`) her zaman gönderilir.
#[derive(Debug, Default)]
pub struct SendThrottle {
    last: Option<Instant>,
}

impl SendThrottle {
    pub fn should_send(&mut self, now: Instant, force: bool) -> bool {
        let send = force
            || match self.last {
                None => true,
                Some(t) => now.duration_since(t) >= SEND_INTERVAL,
            };
        if send {
            self.last = Some(now);
        }
        send
    }
}

/// Kısıcı + "son değer asla kaybolmaz": kısılan değer saklanır ve zamanlayıcı ya da bir sonraki
/// gönderimle (durağan tutuş, iptal edilen sürükleme) motora iletilir.
#[derive(Debug, Default)]
pub struct TrailingSend {
    throttle: SendThrottle,
    pending: Option<f32>,
}

impl TrailingSend {
    /// Şimdi gönderilecek değer (kısılmadıysa); kısıldıysa değer beklemeye alınır.
    pub fn offer(&mut self, now: Instant, value: f32, force: bool) -> Option<f32> {
        if self.throttle.should_send(now, force) {
            self.pending = None;
            Some(value)
        } else {
            self.pending = Some(value);
            None
        }
    }

    /// Bekleyen son değer (varsa) gönderim için alınır.
    pub fn flush(&mut self, now: Instant) -> Option<f32> {
        let v = self.pending.take()?;
        self.throttle.should_send(now, true);
        Some(v)
    }
}

/// Çekirdek ayarlarının arayüz karşılığı.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioView {
    pub enabled: bool,
    pub preset_index: usize,
    pub gains: [f32; EQ_BANDS],
    pub preamp_db: f32,
    pub skip_silence: bool,
    pub sleep_fade_secs: u32,
}

pub fn view_of(s: &AudioSettings) -> AudioView {
    let c: EqParams = s.eq.curve().sanitized();
    AudioView {
        enabled: s.eq.enabled,
        preset_index: preset_index(&s.eq),
        gains: c.gains_db,
        preamp_db: c.preamp_db,
        skip_silence: s.skip_silence,
        sleep_fade_secs: s.sleep_fade_secs,
    }
}

/// Bant modelleri: kaydırıcı değerleri ve "+3 dB" metinleri.
pub struct AudioModel {
    pub bands: Rc<VecModel<f32>>,
    pub texts: Rc<VecModel<SharedString>>,
    preamp: Cell<f32>,
    /// Sürüklenen kaydırıcılar (bantlar + ön yükseltme): çekirdek yankısı bunları ezmez.
    dragging: Cell<[bool; EQ_BANDS + 1]>,
}

impl Default for AudioModel {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioModel {
    pub fn new() -> AudioModel {
        AudioModel {
            bands: Rc::new(VecModel::from(vec![0.0; EQ_BANDS])),
            texts: Rc::new(VecModel::from(vec![SharedString::from("0 dB"); EQ_BANDS])),
            preamp: Cell::new(0.0),
            dragging: Cell::new([false; EQ_BANDS + 1]),
        }
    }

    /// Kaydırıcı `slot` (bant dizini ya da `EQ_BANDS` = ön yükseltme) sürükleniyor mu işaretler.
    pub fn set_dragging(&self, slot: usize, on: bool) {
        let mut d = self.dragging.get();
        if let Some(x) = d.get_mut(slot) {
            *x = on;
            self.dragging.set(d);
        }
    }

    pub fn band(&self, i: usize) -> f32 {
        self.bands.row_data(i).unwrap_or(0.0)
    }

    pub fn preamp(&self) -> f32 {
        self.preamp.get()
    }

    pub fn set_band(&self, i: usize, db: f32) {
        if i < EQ_BANDS {
            self.bands.set_row_data(i, db);
            self.texts.set_row_data(i, format_db(db).into());
        }
    }

    pub fn set_preamp(&self, db: f32) {
        self.preamp.set(db);
    }

    pub fn gains(&self) -> [f32; EQ_BANDS] {
        let mut g = [0.0; EQ_BANDS];
        for (i, v) in g.iter_mut().enumerate() {
            *v = self.band(i);
        }
        g
    }

    pub fn curve(&self) -> String {
        curve_path(&self.gains(), self.preamp.get())
    }

    /// Çekirdeğin bildirdiği ayarı modele yazar.
    ///
    /// Sürüklenen kaydırıcılar yerel değerinde kalır: eski bir yankı elin altındaki değeri
    /// geri sıçratmaz. Dönen görünüm de bu yerel değerleri taşır.
    pub fn apply(&self, s: &AudioSettings) -> AudioView {
        let mut v = view_of(s);
        let dragging = self.dragging.get();
        for (i, g) in v.gains.iter_mut().enumerate() {
            if dragging[i] {
                *g = self.band(i);
            } else {
                self.set_band(i, *g);
            }
        }
        if dragging[EQ_BANDS] {
            v.preamp_db = self.preamp.get();
        } else {
            self.preamp.set(v.preamp_db);
        }
        v
    }
}

thread_local! {
    static MODEL: AudioModel = AudioModel::new();
    static THROTTLE: RefCell<[TrailingSend; EQ_BANDS + 1]> =
        RefCell::new(std::array::from_fn(|_| TrailingSend::default()));
    /// Kısılan son değeri, sürükleme durup bırakma gelmese de gönderir.
    static TRAILING: Timer = Timer::default();
    static UI: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
}

fn write_view(st: &AudioState<'_>, v: &AudioView, m: &AudioModel) {
    st.set_eq_enabled(v.enabled);
    st.set_preset_index(v.preset_index as i32);
    st.set_preamp(v.preamp_db);
    st.set_preamp_text(format_db(v.preamp_db).into());
    st.set_skip_silence(v.skip_silence);
    st.set_sleep_fade_secs(v.sleep_fade_secs as i32);
    st.set_curve(m.curve().into());
}

/// `slot` için değeri çekirdeğe yollar (bant dizini ya da `EQ_BANDS` = ön yükseltme).
fn send_slot(slot: usize, db: f32) {
    with_shell(|sh| {
        sh.send(if slot < EQ_BANDS {
            AppCommand::SetEqBand {
                band: slot,
                gain_db: db,
            }
        } else {
            AppCommand::SetEqPreamp(db)
        })
    });
}

/// Kısılan değeri gönderir ya da bir pencere sonrasına zamanlar.
fn offer_slot(slot: usize, db: f32, done: bool) {
    let sent = THROTTLE.with(|t| t.borrow_mut()[slot].offer(Instant::now(), db, done));
    match sent {
        Some(v) => send_slot(slot, v),
        None => TRAILING.with(|timer| {
            timer.start(TimerMode::SingleShot, SEND_INTERVAL, || {
                let now = Instant::now();
                for slot in 0..=EQ_BANDS {
                    let v = THROTTLE.with(|t| t.borrow_mut()[slot].flush(now));
                    if let Some(v) = v {
                        send_slot(slot, v);
                    }
                }
            });
        }),
    }
}

fn ui_handle() -> Option<AppWindow> {
    UI.with(|u| u.borrow().as_ref().and_then(|w| w.upgrade()))
}

/// Köprü: çekirdeğin `AudioSettings` olayını arayüze uygular.
pub fn apply_event(ui: &AppWindow, s: &AudioSettings) {
    MODEL.with(|m| {
        let v = m.apply(s);
        write_view(&ui.global::<AudioState>(), &v, m);
    });
}

/// Modelleri ve sabit metinleri kurar, geri çağrıları bağlar (açılışta bir kez).
pub fn install(ui: &AppWindow) {
    UI.with(|u| *u.borrow_mut() = Some(ui.as_weak()));
    let st = ui.global::<AudioState>();
    MODEL.with(|m| {
        st.set_bands(ModelRc::from(m.bands.clone()));
        st.set_band_texts(ModelRc::from(m.texts.clone()));
        st.set_curve(m.curve().into());
    });
    let labels: Vec<SharedString> = (0..EQ_BANDS).map(|i| band_label(i).into()).collect();
    st.set_band_labels(ModelRc::new(VecModel::from(labels)));
    let names: Vec<SharedString> = preset_names().into_iter().map(Into::into).collect();
    st.set_presets(ModelRc::new(VecModel::from(names)));
    st.set_band_min(BAND_GAIN_MIN_DB);
    st.set_band_max(BAND_GAIN_MAX_DB);
    st.set_preamp_min(PREAMP_MIN_DB);
    st.set_preamp_max(PREAMP_MAX_DB);

    st.on_set_eq_enabled(|on| {
        with_shell(|sh| sh.send(AppCommand::SetEqEnabled(on)));
    });
    st.on_select_preset(|i| {
        if let Some(id) = usize::try_from(i).ok().and_then(preset_id_at) {
            with_shell(|sh| sh.send(AppCommand::SetEqPreset(id.to_string())));
        }
    });
    st.on_band_changed(|i, v, done| {
        let Ok(band) = usize::try_from(i) else { return };
        if band >= EQ_BANDS {
            return;
        }
        let db = snap_band_db(v);
        MODEL.with(|m| {
            m.set_dragging(band, !done);
            m.set_band(band, db);
            if let Some(ui) = ui_handle() {
                let st = ui.global::<AudioState>();
                st.set_curve(m.curve().into());
                st.set_preset_index(custom_index() as i32);
            }
        });
        offer_slot(band, db, done);
    });
    st.on_preamp_changed(|v, done| {
        let db = snap_preamp_db(v);
        MODEL.with(|m| {
            m.set_dragging(EQ_BANDS, !done);
            m.set_preamp(db);
            if let Some(ui) = ui_handle() {
                let st = ui.global::<AudioState>();
                st.set_preamp(db);
                st.set_preamp_text(format_db(db).into());
                st.set_curve(m.curve().into());
                st.set_preset_index(custom_index() as i32);
            }
        });
        offer_slot(EQ_BANDS, db, done);
    });
    st.on_reset_eq(|| {
        with_shell(|sh| sh.send(AppCommand::ResetEq));
    });
    st.on_set_skip_silence(|on| {
        with_shell(|sh| sh.send(AppCommand::SetSkipSilence(on)));
    });
    st.on_set_sleep_fade_secs(|secs| {
        let secs = u32::try_from(secs).unwrap_or(20).clamp(10, 30);
        with_shell(|sh| sh.send(AppCommand::SetSleepFadeSecs(secs)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_audio::find_preset;

    #[test]
    fn device_scan_is_throttled_unless_settings_are_open() {
        assert!((1..=10).all(|t| scan_due(true, t)));
        assert_eq!((1..=10).filter(|t| scan_due(false, *t)).count(), 2);
    }

    #[test]
    fn db_formatting() {
        assert_eq!(format_db(0.0), "0 dB");
        assert_eq!(format_db(3.0), "+3 dB");
        assert_eq!(format_db(3.5), "+3,5 dB");
        assert_eq!(format_db(-2.0), "\u{2212}2 dB");
        assert_eq!(format_db(-0.5), "\u{2212}0,5 dB");
        assert_eq!(format_db(12.0), "+12 dB");
        // Adıma yuvarlanır: 0,2 -> 0, 0,3 -> 0,5.
        assert_eq!(format_db(0.2), "0 dB");
        assert_eq!(format_db(0.3), "+0,5 dB");
    }

    #[test]
    fn clamping_and_snapping() {
        assert_eq!(snap_band_db(99.0), 12.0);
        assert_eq!(snap_band_db(-99.0), -12.0);
        assert_eq!(snap_band_db(f32::NAN), 0.0);
        assert_eq!(snap_band_db(f32::INFINITY), 0.0);
        assert_eq!(snap_band_db(2.74), 2.5);
        assert_eq!(snap_band_db(2.76), 3.0);
        assert_eq!(snap_preamp_db(20.0), 6.0);
        assert_eq!(snap_preamp_db(-20.0), -12.0);
        assert_eq!(snap_preamp_db(-4.1), -4.0);
    }

    #[test]
    fn band_labels_in_hz() {
        let all: Vec<String> = (0..EQ_BANDS).map(band_label).collect();
        assert_eq!(all[0], "31 Hz");
        assert_eq!(all[4], "500 Hz");
        assert_eq!(all[5], "1 kHz");
        assert_eq!(all[9], "16 kHz");
    }

    #[test]
    fn preset_names_and_ids_round_trip() {
        let names = preset_names();
        assert_eq!(names.len(), EQ_PRESETS.len() + 1);
        assert_eq!(names[0], "Düz");
        assert_eq!(names[1], "Bas güçlendirme");
        assert_eq!(names.last().unwrap(), "Özel");
        for (i, p) in EQ_PRESETS.iter().enumerate() {
            assert_eq!(preset_id_at(i), Some(p.id));
        }
        assert_eq!(preset_id_at(custom_index()), Some(CUSTOM_PRESET_ID));
        assert_eq!(preset_id_at(custom_index() + 1), None);
    }

    #[test]
    fn sleep_fade_secs_reach_the_view_and_echo_back() {
        let eq = EqSettings::default();
        for secs in [10, 20, 30] {
            let s = AudioSettings {
                eq: eq.clone(),
                skip_silence: false,
                sleep_fade_secs: secs,
            };
            assert_eq!(view_of(&s).sleep_fade_secs, secs);
            assert_eq!(AudioModel::new().apply(&s).sleep_fade_secs, secs);
        }
    }

    #[test]
    fn preset_maps_to_bands_and_back() {
        for (i, p) in EQ_PRESETS.iter().enumerate() {
            let eq = EqSettings::from_preset(p.id).unwrap();
            let view = view_of(&AudioSettings {
                eq,
                skip_silence: false,
                sleep_fade_secs: 20,
            });
            assert_eq!(view.preset_index, i, "{}", p.id);
            assert_eq!(view.gains, p.gains_db);
            assert_eq!(view.preamp_db, p.preamp_db);
            assert!(view.enabled);
        }
    }

    #[test]
    fn edited_bands_become_ozel() {
        let mut eq = EqSettings::from_preset("bas").unwrap();
        // Bir bant elle değişince çekirdek "Özel"e geçirir.
        let mut curve = eq.curve();
        curve.gains_db[3] += 1.5;
        eq = EqSettings::custom(curve);
        assert_eq!(preset_index(&eq), custom_index());
        assert_eq!(preset_names()[preset_index(&eq)], "Özel");
        // Ön yükseltme değişince de.
        let mut curve = find_preset("rock").map(|p| EqParams {
            preamp_db: p.preamp_db,
            gains_db: p.gains_db,
        });
        curve.as_mut().unwrap().preamp_db = 0.0;
        assert_eq!(
            preset_index(&EqSettings::custom(curve.unwrap())),
            custom_index()
        );
    }

    #[test]
    fn hand_built_copy_of_a_preset_is_detected() {
        let p = find_preset("vokal").unwrap();
        let eq = EqSettings::custom(EqParams {
            preamp_db: p.preamp_db,
            gains_db: p.gains_db,
        });
        assert_eq!(eq.preset, CUSTOM_PRESET_ID);
        assert_eq!(preset_names()[preset_index(&eq)], "Vokal");
        // Varsayılan (düz, kapalı) ayar "Düz".
        assert_eq!(preset_index(&EqSettings::default()), 0);
    }

    #[test]
    fn curve_path_is_bounded_and_tracks_gain() {
        let flat = curve_path(&[0.0; EQ_BANDS], 0.0);
        assert!(flat.starts_with("M 0.0 40.0"));
        assert_eq!(flat.matches('L').count(), CURVE_POINTS - 1);
        let mut g = [0.0; EQ_BANDS];
        g[0] = 12.0;
        let boosted = curve_path(&g, 6.0);
        // 12 + 6 dB kırpılır: en üst çizgi (y = 0).
        assert!(boosted.starts_with("M 0.0 0.0"));
        let cut = curve_path(&[-12.0; EQ_BANDS], -12.0);
        assert!(cut.contains(&format!(" {CURVE_H:.1}")));
    }

    #[test]
    fn throttle_limits_drag_but_never_drops_the_final_value() {
        let mut t = SendThrottle::default();
        let t0 = Instant::now();
        assert!(t.should_send(t0, false));
        assert!(!t.should_send(t0 + Duration::from_millis(5), false));
        assert!(!t.should_send(t0 + Duration::from_millis(20), false));
        assert!(t.should_send(t0 + Duration::from_millis(30), false));
        assert!(t.should_send(t0 + Duration::from_millis(31), true));
    }

    #[test]
    fn trailing_send_keeps_the_last_throttled_value_until_flushed() {
        let mut t = TrailingSend::default();
        let t0 = Instant::now();
        assert_eq!(t.offer(t0, 1.0, false), Some(1.0));
        // 25 ms penceresinde kısılan değerler kaybolmaz: sonuncusu bekler.
        assert_eq!(t.offer(t0 + Duration::from_millis(5), 2.0, false), None);
        assert_eq!(t.offer(t0 + Duration::from_millis(9), 3.0, false), None);
        assert_eq!(t.flush(t0 + Duration::from_millis(30)), Some(3.0));
        assert_eq!(t.flush(t0 + Duration::from_millis(31)), None);
        // Bırakma (force) bekleyeni siler, kendisini yollar.
        assert_eq!(t.offer(t0 + Duration::from_millis(32), 4.0, false), None);
        assert_eq!(
            t.offer(t0 + Duration::from_millis(33), 5.0, true),
            Some(5.0)
        );
        assert_eq!(t.flush(t0 + Duration::from_millis(80)), None);
    }

    #[test]
    fn echo_does_not_overwrite_a_slider_being_dragged() {
        let m = AudioModel::new();
        m.set_band(2, 4.0);
        m.set_preamp(-3.0);
        m.set_dragging(2, true);
        m.set_dragging(EQ_BANDS, true);
        let v = m.apply(&AudioSettings {
            eq: EqSettings::from_preset("rock").unwrap(),
            skip_silence: false,
            sleep_fade_secs: 20,
        });
        assert_eq!(m.band(2), 4.0);
        assert_eq!(v.gains[2], 4.0);
        assert_eq!(m.preamp(), -3.0);
        assert_eq!(v.preamp_db, -3.0);
        // Diğer bantlar yankıyı alır; bırakınca yankı yine ezer.
        let rock = find_preset("rock").unwrap();
        assert_eq!(m.band(0), rock.gains_db[0]);
        m.set_dragging(2, false);
        m.set_dragging(EQ_BANDS, false);
        let v = m.apply(&AudioSettings {
            eq: EqSettings::from_preset("rock").unwrap(),
            skip_silence: false,
            sleep_fade_secs: 20,
        });
        assert_eq!(v.gains[2], rock.gains_db[2]);
        assert_eq!(m.preamp(), rock.preamp_db);
    }

    #[test]
    fn bridge_applies_audio_settings_to_the_model() {
        let m = AudioModel::new();
        let p = find_preset("elektronik").unwrap();
        let v = m.apply(&AudioSettings {
            eq: EqSettings::from_preset("elektronik").unwrap(),
            skip_silence: true,
            sleep_fade_secs: 20,
        });
        assert!(v.skip_silence && v.enabled);
        assert_eq!(v.preset_index, 5);
        assert_eq!(m.gains(), p.gains_db);
        assert_eq!(m.preamp(), -4.0);
        assert_eq!(m.texts.row_data(0).unwrap().as_str(), "+5 dB");
        assert_eq!(m.texts.row_data(4).unwrap().as_str(), "\u{2212}2 dB");
        // Sonraki olay eskiyi ezer; kapalı ekolayzer eğriyi korur.
        let mut eq = EqSettings::from_preset("tiz").unwrap();
        eq.enabled = false;
        let v = m.apply(&AudioSettings {
            eq,
            skip_silence: false,
            sleep_fade_secs: 20,
        });
        assert!(!v.enabled && !v.skip_silence);
        assert_eq!(m.band(9), 6.0);
        assert_eq!(m.band(0), 0.0);
    }
}
