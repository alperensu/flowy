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
    BAND_GAIN_MAX_DB, BAND_GAIN_MIN_DB, CUSTOM_PRESET_ID, CUSTOM_PRESET_NAME, CrossfeedLevel,
    EQ_BANDS, EQ_FREQUENCIES_HZ, EQ_PRESETS, EffectKind, EqParams, EqSettings, PREAMP_MAX_DB,
    PREAMP_MIN_DB, SPECTRUM_BARS, SpectrumShared, USER_PRESET_PREFIX, UserEqPreset,
};
use flowy_core::{AppCommand, AudioSettings, TunePreset};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::sync::{Arc, OnceLock};

use crate::bridge::with_shell;
use crate::{AppWindow, AudioState};

/// Kaydırıcı adımı (dB): ekranda ve çekirdekte yarım desibel.
const STEP_DB: f32 = 0.5;

pub const OUTPUT_DEVICE_KEY: &str = flowy_store::keys::AUDIO_OUTPUT_DEVICE;

pub fn watch_outputs(
    ui: &AppWindow,
    store: &flowy_store::Store,
    store_tx: crossbeam_channel::Sender<crate::StoreJob>,
) -> Timer {
    type Devices = Vec<(String, String)>;
    let state = Rc::new(RefCell::new((
        store.get::<String>(OUTPUT_DEVICE_KEY),
        None::<Devices>,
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
            && state.1.as_ref() != Some(&devices)
        {
            let preferred_pos =
                |rows: &Devices| rows.iter().position(|(id, _)| Some(id) == state.0.as_ref());
            // Açılışta çekirdek kayıtlı aygıtı kullanır. İlk taramada aygıt yoksa
            // varsayılan çıkışın profiline geç.
            let previous = state
                .1
                .as_ref()
                .map_or(state.0.is_some(), |rows| preferred_pos(rows).is_some());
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
            state.1 = Some(devices);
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
            } else if let Some((id, _)) = usize::try_from(index - 1)
                .ok()
                .and_then(|i| state.1.as_ref()?.get(i))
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

/// "Özel"in seçici dizini; kayıtlı ayarlar bundan sonra gelir.
pub fn custom_index() -> usize {
    EQ_PRESETS.len()
}

/// Seçicideki tüm adlar: hazır ayarlar, "Özel", kayıtlı ayarlar.
pub fn preset_names_with(users: &[UserEqPreset]) -> Vec<String> {
    preset_names()
        .into_iter()
        .chain(users.iter().map(|u| u.name.clone()))
        .collect()
}

/// Seçici dizininin kayıtlı ayar sırası (`custom_index() + 1` sonrası); yoksa `None`.
pub fn user_slot(index: usize) -> Option<usize> {
    index.checked_sub(custom_index() + 1)
}

/// Seçici dizininin çekirdek kimliği; kayıtlı ayarlar `user:<kimlik>` olur.
pub fn preset_id_for(index: usize, users: &[UserEqPreset]) -> Option<String> {
    if let Some(id) = preset_id_at(index) {
        return Some(id.to_string());
    }
    users.get(user_slot(index)?).map(UserEqPreset::settings_id)
}

/// Seçicide işaretlenecek dizin (kayıtlı ayarlar dâhil).
pub fn preset_index_with(eq: &EqSettings, users: &[UserEqPreset]) -> usize {
    if let Some(id) = eq.preset.strip_prefix(USER_PRESET_PREFIX)
        && let Some(pos) = users.iter().position(|u| u.id == id)
    {
        return custom_index() + 1 + pos;
    }
    preset_index(eq)
}

/// "1×", "1,25×", "0,5×".
pub fn format_speed(v: f32) -> String {
    let v = flowy_audio::snap_speed(v);
    let text = if (v * 20.0).round() as i32 % 20 == 0 {
        format!("{}", v.round() as i32)
    } else if ((v * 100.0).round() as i32) % 10 == 0 {
        format!("{:.1}", v).replace('.', ",")
    } else {
        format!("{:.2}", v).replace('.', ",")
    };
    format!("{text}×")
}

/// "0", "+2", "−3" (yarım ton).
pub fn format_pitch(semitones: f32) -> String {
    let v = flowy_audio::snap_pitch(semitones).round() as i32;
    match v {
        0 => "0".to_string(),
        v if v > 0 => format!("+{v}"),
        v => format!("\u{2212}{}", -v),
    }
}

/// "A 0:30", "A 0:30 → B 1:12".
pub fn loop_label(a_ms: Option<u64>, b_ms: Option<u64>) -> String {
    let fmt = |ms: u64| {
        let s = ms / 1000;
        if s >= 3600 {
            format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
        } else {
            format!("{}:{:02}", s / 60, s % 60)
        }
    };
    match (a_ms, b_ms) {
        (Some(a), Some(b)) => format!("A {} \u{2192} B {}", fmt(a), fmt(b)),
        (Some(a), None) => format!("A {}", fmt(a)),
        (None, Some(b)) => format!("B {}", fmt(b)),
        (None, None) => String::new(),
    }
}

/// 40 spektrum çubuğunu `out.len()` gruba indirir (her grubun en yükseği; bas solda).
pub fn fold_bars(bars: &[f32], out: &mut [f32]) {
    let n = out.len().max(1);
    for (i, o) in out.iter_mut().enumerate() {
        let lo = i * bars.len() / n;
        let hi = ((i + 1) * bars.len() / n).max(lo + 1).min(bars.len());
        *o = bars[lo.min(bars.len().saturating_sub(1))..hi]
            .iter()
            .fold(0.0f32, |m, v| m.max(*v));
    }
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
    pub eq_per_device: bool,
    pub preset_names: Vec<String>,
    pub crossfeed: i32,
    pub smart_transitions: bool,
    pub beat_match: bool,
    pub speed: f32,
    pub pitch: f32,
    pub preserve_pitch: bool,
    pub remember_tune: bool,
    /// Çalan şarkının kendi hızı/tonu var.
    pub song_tune: bool,
    pub effect: i32,
    pub effect_amount: f32,
    /// Etkin kısayol: 0 yok, 1 "Yavaş + reverb", 2 "Hızlı".
    pub tune_preset: i32,
    pub loop_a_ms: Option<u64>,
    pub loop_b_ms: Option<u64>,
    pub song_trim_start_ms: u64,
    pub song_trim_end_ms: Option<u64>,
    pub song_trim_active: bool,
    pub song_trim_allowed: bool,
}

pub fn view_of(s: &AudioSettings) -> AudioView {
    let c: EqParams = s.eq.curve().sanitized();
    AudioView {
        enabled: s.eq.enabled,
        preset_index: preset_index_with(&s.eq, &s.eq_user_presets),
        gains: c.gains_db,
        preamp_db: c.preamp_db,
        skip_silence: s.skip_silence,
        sleep_fade_secs: s.sleep_fade_secs,
        eq_per_device: s.eq_per_device,
        preset_names: preset_names_with(&s.eq_user_presets),
        crossfeed: s.crossfeed.index() as i32,
        smart_transitions: s.smart_transitions,
        beat_match: s.beat_match,
        speed: s.tune.speed,
        pitch: s.tune.pitch_semitones,
        preserve_pitch: s.tune.preserve_pitch,
        remember_tune: s.remember_tune,
        song_tune: s.song_tune,
        effect: i32::from(s.effect.kind.index()),
        effect_amount: s.effect.amount,
        tune_preset: TunePreset::matching(&s.tune, &s.effect)
            .and_then(|p| TunePreset::ALL.iter().position(|x| *x == p))
            .map_or(0, |i| i as i32 + 1),
        loop_a_ms: s.loop_a_ms,
        loop_b_ms: s.loop_b_ms,
        song_trim_start_ms: s.song_trim.map_or(0, |t| t.start_ms),
        song_trim_end_ms: s.song_trim.and_then(|t| t.end_ms),
        song_trim_active: s.song_trim.is_some(),
        song_trim_allowed: s.song_trim_allowed,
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
    /// Kayıtlı ayarlar (seçici dizini → kimlik/ad eşlemesi için son durum).
    static USERS: RefCell<Vec<UserEqPreset>> = const { RefCell::new(Vec::new()) };
    static SPECTRUM_TIMER: Timer = Timer::default();
    static SPECTRUM_MODEL: Rc<VecModel<f32>> =
        Rc::new(VecModel::from(vec![0.0; SPECTRUM_SHOWN]));
}

/// Satır göstergesindeki spektrum çubuğu sayısı.
pub const SPECTRUM_SHOWN: usize = 5;
static SPECTRUM: OnceLock<Arc<SpectrumShared>> = OnceLock::new();

/// Ses motoru açılınca spektrum kaynağını bağlar (bir kez).
pub fn set_spectrum_source(source: Arc<SpectrumShared>) {
    let _ = SPECTRUM.set(source);
}

fn write_view(st: &AudioState<'_>, v: &AudioView, m: &AudioModel) {
    st.set_eq_enabled(v.enabled);
    st.set_preset_index(v.preset_index as i32);
    st.set_preamp(v.preamp_db);
    st.set_preamp_text(format_db(v.preamp_db).into());
    st.set_skip_silence(v.skip_silence);
    st.set_sleep_fade_secs(v.sleep_fade_secs as i32);
    st.set_curve(m.curve().into());
    st.set_eq_per_device(v.eq_per_device);
    st.set_crossfeed(v.crossfeed);
    st.set_smart_transitions(v.smart_transitions);
    st.set_beat_match(v.beat_match);
    st.set_speed(v.speed);
    st.set_speed_text(format_speed(v.speed).into());
    st.set_pitch(v.pitch);
    st.set_pitch_text(format_pitch(v.pitch).into());
    st.set_preserve_pitch(v.preserve_pitch);
    st.set_remember_tune(v.remember_tune);
    let speed_tuned = flowy_audio::snap_speed(v.speed) != 1.0
        || flowy_audio::snap_pitch(v.pitch) != 0.0
        || !v.preserve_pitch;
    st.set_tuned(speed_tuned || v.effect != 0 || v.song_tune);
    st.set_song_tune(v.song_tune);
    st.set_song_tune_offered(speed_tuned || v.song_tune);
    st.set_effect(v.effect);
    st.set_effect_amount(v.effect_amount);
    st.set_effect_text(format!("%{:.0}", v.effect_amount * 100.0).into());
    st.set_tune_preset(v.tune_preset);
    st.set_loop_a_ms(v.loop_a_ms.map_or(-1, |m| m.min(i32::MAX as u64) as i32));
    st.set_loop_b_ms(v.loop_b_ms.map_or(-1, |m| m.min(i32::MAX as u64) as i32));
    st.set_loop_text(loop_label(v.loop_a_ms, v.loop_b_ms).into());
    st.set_loop_active(v.loop_a_ms.is_some() && v.loop_b_ms.is_some());
    st.set_song_trim_start_text(crate::bridge::format_ms(v.song_trim_start_ms));
    st.set_song_trim_end_text(
        v.song_trim_end_ms
            .map(crate::bridge::format_ms)
            .unwrap_or_default(),
    );
    st.set_song_trim_active(v.song_trim_active);
    st.set_song_trim_allowed(v.song_trim_allowed);
    // Seçici adları yalnız değiştiyse yeniden kurulur (kaydırıcı sürüklerken boşuna yenilenmez).
    let same = st
        .get_presets()
        .iter()
        .map(|n| n.to_string())
        .eq(v.preset_names.iter().cloned());
    if !same {
        let names: Vec<SharedString> = v.preset_names.iter().map(|n| n.as_str().into()).collect();
        st.set_presets(ModelRc::new(VecModel::from(names)));
    }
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
    crate::headphones::apply_event(ui, s);
    USERS.with(|u| u.borrow_mut().clone_from(&s.eq_user_presets));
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
    st.set_custom_index(custom_index() as i32);
    st.set_spectrum(ModelRc::from(SPECTRUM_MODEL.with(Rc::clone)));
    st.set_band_min(BAND_GAIN_MIN_DB);
    st.set_band_max(BAND_GAIN_MAX_DB);
    st.set_preamp_min(PREAMP_MIN_DB);
    st.set_preamp_max(PREAMP_MAX_DB);

    st.on_set_eq_enabled(|on| {
        with_shell(|sh| sh.send(AppCommand::SetEqEnabled(on)));
    });
    st.on_select_preset(|i| {
        let id = usize::try_from(i)
            .ok()
            .and_then(|i| USERS.with(|u| preset_id_for(i, &u.borrow())));
        if let Some(id) = id {
            with_shell(|sh| sh.send(AppCommand::SetEqPreset(id)));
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
    st.on_set_eq_per_device(|on| {
        with_shell(|sh| sh.send(AppCommand::SetEqPerDevice(on)));
    });
    st.on_set_crossfeed(|i| {
        with_shell(|sh| {
            sh.send(AppCommand::SetCrossfeed(CrossfeedLevel::from_index(
                i64::from(i),
            )))
        });
    });
    st.on_set_smart_transitions(|on| {
        with_shell(|sh| sh.send(AppCommand::SetSmartTransitions(on)));
    });
    st.on_set_beat_match(|on| {
        // Before the setting: nothing is measured where it should stay quiet.
        crate::pages::controller::with_pages(|p| p.refresh_beat_quiet());
        with_shell(|sh| sh.send(AppCommand::SetBeatMatch(on)));
    });
    st.on_set_speed(|v| with_shell(|sh| sh.send(AppCommand::SetSpeed(v))));
    st.on_set_pitch(|v| with_shell(|sh| sh.send(AppCommand::SetPitch(v))));
    st.on_set_preserve_pitch(|on| with_shell(|sh| sh.send(AppCommand::SetPreservePitch(on))));
    st.on_set_song_tune(|on| with_shell(|sh| sh.send(AppCommand::SetSongTune(on))));
    st.on_set_song_trim_start_now(|| {
        with_shell(|sh| sh.send(AppCommand::SetSongTrimStartNow));
    });
    st.on_set_song_trim_end_now(|| {
        with_shell(|sh| sh.send(AppCommand::SetSongTrimEndNow));
    });
    st.on_listen_to_song_trim(|| {
        with_shell(|sh| sh.send(AppCommand::ListenToSongTrim));
    });
    st.on_reset_song_trim(|| {
        with_shell(|sh| sh.send(AppCommand::ResetSongTrim));
    });
    st.on_set_effect(|i| {
        with_shell(|sh| sh.send(AppCommand::SetEffect(EffectKind::from_index(i64::from(i)))));
    });
    st.on_set_effect_amount(|v| with_shell(|sh| sh.send(AppCommand::SetEffectAmount(v))));
    st.on_apply_tune_preset(|i| {
        let preset = usize::try_from(i - 1)
            .ok()
            .and_then(|i| TunePreset::ALL.get(i));
        if let Some(p) = preset {
            with_shell(|sh| sh.send(AppCommand::ApplyTunePreset(*p)));
        }
    });
    st.on_reset_tune(|| with_shell(|sh| sh.send(AppCommand::ResetTune)));
    st.on_set_remember_tune(|on| with_shell(|sh| sh.send(AppCommand::SetRememberTune(on))));
    st.on_set_loop_a(|| with_shell(|sh| sh.send(AppCommand::SetLoopA)));
    st.on_set_loop_b(|| with_shell(|sh| sh.send(AppCommand::SetLoopB)));
    st.on_clear_loop(|| with_shell(|sh| sh.send(AppCommand::ClearLoop)));
    // Kayıtlı ayarlar: ad sorulur, kayıt çekirdekte.
    st.on_save_preset(|| {
        crate::pages::controller::with_pages(|p| {
            p.eq_preset_dialog(crate::pages::controller::EqPresetAction::Save, "", "");
        });
    });
    st.on_rename_preset(|| {
        if let Some((id, name)) = selected_user_preset() {
            crate::pages::controller::with_pages(|p| {
                p.eq_preset_dialog(crate::pages::controller::EqPresetAction::Rename, &id, &name);
            });
        }
    });
    st.on_delete_preset(|| {
        if let Some((id, name)) = selected_user_preset() {
            crate::pages::controller::with_pages(|p| {
                p.eq_preset_dialog(crate::pages::controller::EqPresetAction::Delete, &id, &name);
            });
        }
    });
    st.on_spectrum_wanted(set_spectrum_wanted);
}

/// Seçili kayıtlı ayar (kimlik, ad).
fn selected_user_preset() -> Option<(String, String)> {
    let ui = ui_handle()?;
    let slot = user_slot(usize::try_from(ui.global::<AudioState>().get_preset_index()).ok()?)?;
    USERS.with(|u| u.borrow().get(slot).map(|p| (p.id.clone(), p.name.clone())))
}

/// Spektrum görünür olunca (kip "Spektrum", müzik çalıyor, pencere açık, ritim nabzı açık)
/// çözümleme iş parçacığı ve 30 Hz arayüz zamanlayıcısı başlar; aksi halde ikisi de durur.
fn set_spectrum_wanted(on: bool) {
    let Some(source) = SPECTRUM.get().cloned() else {
        return;
    };
    source.set_enabled(on);
    SPECTRUM_TIMER.with(|timer| {
        if !on {
            timer.stop();
            if let Some(ui) = ui_handle() {
                ui.global::<crate::Hifi>().set_bantlar(ModelRc::default());
            }
            SPECTRUM_MODEL.with(|m| (0..SPECTRUM_SHOWN).for_each(|i| m.set_row_data(i, 0.0)));
            return;
        }
        let mut bars = [0.0f32; SPECTRUM_BARS];
        let mut hifi = [0u8; SPECTRUM_BARS];
        let mut shown = [0.0f32; SPECTRUM_SHOWN];
        timer.start(TimerMode::Repeated, Duration::from_millis(34), move || {
            source.bars_into(&mut bars);
            if let Some(ui) = ui_handle()
                && ui.global::<crate::Theme>().get_kind() == 3
            {
                // Camda yalnız tam kareler görünür. Sessiz karede modele yazma.
                let levels = bars.map(|v| (v * 14.0).round().max(1.0) as u8);
                if levels != hifi {
                    hifi = levels;
                    let values = levels.map(|v| f32::from(v) / 14.0);
                    ui.global::<crate::Hifi>()
                        .set_bantlar(ModelRc::new(VecModel::from(values.to_vec())));
                }
                return;
            }
            let mut next = [0.0f32; SPECTRUM_SHOWN];
            fold_bars(&bars, &mut next);
            if next != shown {
                shown = next;
                SPECTRUM_MODEL.with(|m| {
                    for (i, v) in shown.iter().enumerate() {
                        m.set_row_data(i, *v);
                    }
                });
            }
        });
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
                ..AudioSettings::default()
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
                ..AudioSettings::default()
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
            ..AudioSettings::default()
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
            ..AudioSettings::default()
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
            ..AudioSettings::default()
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
            ..AudioSettings::default()
        });
        assert!(!v.enabled && !v.skip_silence);
        assert_eq!(m.band(9), 6.0);
        assert_eq!(m.band(0), 0.0);
    }

    fn user(id: &str, name: &str) -> UserEqPreset {
        UserEqPreset {
            id: id.into(),
            name: name.into(),
            ..UserEqPreset::default()
        }
    }

    #[test]
    fn saved_presets_follow_the_builtin_ones_in_the_selector() {
        let users = [user("u1", "Akşam"), user("u4", "Koşu")];
        let names = preset_names_with(&users);
        assert_eq!(names.len(), EQ_PRESETS.len() + 1 + 2);
        assert_eq!(names[custom_index()], "Özel");
        assert_eq!(names[custom_index() + 1], "Akşam");
        assert_eq!(names[custom_index() + 2], "Koşu");
        assert_eq!(preset_id_for(1, &users).as_deref(), Some("bas"));
        assert_eq!(
            preset_id_for(custom_index(), &users).as_deref(),
            Some(CUSTOM_PRESET_ID)
        );
        assert_eq!(
            preset_id_for(custom_index() + 2, &users).as_deref(),
            Some("user:u4")
        );
        assert_eq!(preset_id_for(custom_index() + 3, &users), None);
        assert_eq!(user_slot(custom_index()), None);
        assert_eq!(user_slot(custom_index() + 2), Some(1));
        // Seçili kayıtlı ayar seçicide işaretlenir; silinmişse "Özel"e düşer.
        let mut curve = EqSettings::from_preset("bas").unwrap().curve();
        curve.gains_db[2] += 1.5;
        let mut eq = EqSettings::custom(curve);
        eq.preset = "user:u4".into();
        assert_eq!(preset_index_with(&eq, &users), custom_index() + 2);
        assert_eq!(preset_index_with(&eq, &users[..1]), custom_index());
    }

    #[test]
    fn speed_pitch_and_loop_texts() {
        assert_eq!(format_speed(1.0), "1×");
        assert_eq!(format_speed(1.25), "1,25×");
        assert_eq!(format_speed(0.5), "0,5×");
        assert_eq!(format_speed(1.5), "1,5×");
        assert_eq!(format_speed(2.0), "2×");
        assert_eq!(format_speed(9.0), "2×");
        assert_eq!(format_pitch(0.0), "0");
        assert_eq!(format_pitch(2.0), "+2");
        assert_eq!(format_pitch(-3.0), "\u{2212}3");
        assert_eq!(format_pitch(40.0), "+6");
        assert_eq!(loop_label(None, None), "");
        assert_eq!(loop_label(Some(30_000), None), "A 0:30");
        assert_eq!(
            loop_label(Some(30_000), Some(72_000)),
            "A 0:30 \u{2192} B 1:12"
        );
        assert_eq!(loop_label(Some(3_725_000), None), "A 1:02:05");
    }

    #[test]
    fn spectrum_bars_fold_into_groups_keeping_the_peak() {
        let mut bars = [0.0f32; SPECTRUM_BARS];
        bars[0] = 0.4;
        bars[7] = 0.9; // ilk grup (0..8)
        bars[8] = 0.2; // ikinci grup
        bars[39] = 0.7; // son grup
        let mut out = [0.0f32; SPECTRUM_SHOWN];
        fold_bars(&bars, &mut out);
        assert_eq!(out, [0.9, 0.2, 0.0, 0.0, 0.7]);
        // Boş girdi çökmez, sessizlik sessiz kalır.
        let mut out = [1.0f32; SPECTRUM_SHOWN];
        fold_bars(&[0.0; SPECTRUM_BARS], &mut out);
        assert_eq!(out, [0.0; SPECTRUM_SHOWN]);
    }

    #[test]
    fn the_view_carries_the_new_audio_settings() {
        let s = AudioSettings {
            eq_per_device: true,
            crossfeed: CrossfeedLevel::Strong,
            tune: flowy_audio::Tune {
                speed: 1.25,
                pitch_semitones: -2.0,
                preserve_pitch: false,
            },
            loop_a_ms: Some(1000),
            loop_b_ms: Some(9000),
            eq_user_presets: vec![user("u1", "Akşam")],
            effect: flowy_audio::Effect {
                kind: EffectKind::Reverb,
                amount: 0.35,
            },
            ..AudioSettings::default()
        };
        let v = view_of(&s);
        assert_eq!((v.effect, v.effect_amount, v.tune_preset), (5, 0.35, 0));
        let (tune, effect) = TunePreset::Fast.values();
        let fast = view_of(&AudioSettings {
            tune,
            effect,
            ..AudioSettings::default()
        });
        assert_eq!(fast.tune_preset, 2);
        assert!(v.eq_per_device && !v.preserve_pitch && !v.smart_transitions);
        assert_eq!((v.crossfeed, v.speed, v.pitch), (3, 1.25, -2.0));
        assert_eq!((v.loop_a_ms, v.loop_b_ms), (Some(1000), Some(9000)));
        assert_eq!(v.preset_names.last().unwrap(), "Akşam");
    }
}
