//! Kendi hız ve tonuyla çalan parça: kaynağın önüne gerekirse bir [`TimeStretch`] koyar.
//!
//! Karıştırıcı iki parçayı üst üste bindirirken (crossfade) ya da boşluksuz bağlarken her parça
//! kendi hızında çalar; kalan süre, geçiş ve parça sonu duyulan (çıkış) süresiyle hesaplanır.
//! Hız 1,0 ve ton 0 iken kaynak doğrudan okunur, ek işlem ve gecikme yoktur.

use crate::mixer::{FrameSource, SourceFailure};
use crate::stretch::{TimeStretch, Tune};

/// Hazır tutulan en çok çıkış karesi (hız değişimi en geç bu kadar sonra duyulur).
const READY_FRAMES: usize = 1024;
/// Kaynaktan bir seferde okunan en çok kare.
const CHUNK_FRAMES: usize = 1024;

struct Stretching {
    stretch: TimeStretch,
    /// Hazır çıkış: `ready[at..]`.
    ready: Vec<f32>,
    at: usize,
    chunk: Vec<f32>,
    /// Kaynak bittikten sonra çıkması gereken kareler (uzatıcının içinde kalan ses); bitmediyse
    /// `None`.
    tail: Option<usize>,
}

/// A stretcher built ahead, away from the mixer thread.
pub struct SpareStretch {
    st: Box<Stretching>,
    rate: u32,
    ch: usize,
}

impl SpareStretch {
    pub fn new(rate: u32, channels: usize) -> Self {
        let ch = channels.max(1);
        SpareStretch {
            st: Stretching::new(rate, ch, Tune::default()),
            rate,
            ch,
        }
    }
}

pub struct Tuned<S> {
    src: S,
    ch: usize,
    rate: u32,
    tune: Tune,
    /// A speed off the 0.05 grid while beats are matched; `tune` keeps the user's values.
    exact: Option<f64>,
    /// Used by the first `set_exact_speed` instead of allocating then.
    spare: Option<SpareStretch>,
    st: Option<Box<Stretching>>,
    /// A-B döngüsünde B'ye kadar kaynaktan okunabilecek kare (yalnız uzatma sırasında).
    limit: Option<usize>,
}

impl Stretching {
    fn new(rate: u32, ch: usize, tune: Tune) -> Box<Stretching> {
        let mut stretch = TimeStretch::new(rate, ch);
        stretch.set_tune(tune);
        Box::new(Stretching {
            stretch,
            ready: Vec::with_capacity(READY_FRAMES * ch),
            at: 0,
            chunk: vec![0.0; CHUNK_FRAMES * ch],
            tail: None,
        })
    }

    fn reset(&mut self) {
        self.stretch.reset();
        self.ready.clear();
        self.at = 0;
        self.tail = None;
    }

    fn ready_samples(&self) -> usize {
        self.ready.len() - self.at
    }
}

impl<S: FrameSource> Tuned<S> {
    pub fn new(src: S, rate: u32, channels: usize, tune: Tune) -> Self {
        let mut t = Tuned {
            src,
            ch: channels.max(1),
            rate,
            tune: Tune::default(),
            exact: None,
            spare: None,
            st: None,
            limit: None,
        };
        t.set_tune(tune);
        t
    }

    pub fn source(&self) -> &S {
        &self.src
    }

    /// Kaynağa doğrudan erişim. Konumu değiştiren çağıran ardından [`Tuned::reset`] çağırır
    /// (döngü dönüşü hariç: orada uzatıcıdaki ses çalmaya devam eder).
    pub fn source_mut(&mut self) -> &mut S {
        &mut self.src
    }

    pub fn tune(&self) -> Tune {
        self.tune
    }

    pub fn is_stretching(&self) -> bool {
        self.st.is_some()
    }

    /// Bir çıkış karesine düşen kaynak karesi.
    pub fn speed(&self) -> f64 {
        if self.st.is_some() {
            self.exact.unwrap_or(f64::from(self.tune.speed))
        } else {
            1.0
        }
    }

    /// The off-grid speed in force, if any.
    pub fn exact_speed(&self) -> Option<f64> {
        self.exact
    }

    /// Keeps `spare` for [`Tuned::set_exact_speed`], if it fits this source's format.
    pub fn give_spare(&mut self, spare: SpareStretch) {
        if (spare.rate, spare.ch) == (self.rate, self.ch) {
            self.spare = Some(spare);
        }
    }

    /// Whether [`Tuned::set_exact_speed`] has a stretcher to use.
    pub fn can_set_exact_speed(&self) -> bool {
        self.st.is_some() || self.spare.is_some()
    }

    /// Plays at `speed` (pitch kept) without touching the user's values; 1.0 ends it and the
    /// user's own speed is back in force. Only used while that speed is 1.0. Called on the
    /// mixer thread, so it allocates nothing: without a stretcher or a spare it does nothing.
    pub fn set_exact_speed(&mut self, speed: f64) {
        if speed != 1.0 && self.st.is_none() {
            let Some(SpareStretch { mut st, .. }) = self.spare.take() else {
                return;
            };
            st.stretch.set_tune(self.tune);
            self.st = Some(st);
        }
        self.exact = (speed != 1.0).then_some(speed);
        if let Some(st) = &mut self.st {
            match self.exact {
                Some(speed) => st.stretch.set_exact_speed(speed),
                None => st.stretch.set_tune(self.tune),
            }
        }
    }

    /// Hız normale dönse de uzatıcı sonraki [`Tuned::reset`]'e kadar kalır: akışın ortasında
    /// çıkarmak sesi keser.
    pub fn set_tune(&mut self, tune: Tune) {
        let tune = tune.sanitized();
        // A speed the user changes wins over beat matching; the same speed leaves it alone.
        if tune.speed != self.tune.speed {
            self.exact = None;
        }
        self.tune = tune;
        match &mut self.st {
            Some(st) => {
                st.stretch.set_tune(self.tune);
                if let Some(speed) = self.exact {
                    st.stretch.set_exact_speed(speed);
                }
            }
            None if !self.tune.is_identity() => {
                self.st = Some(Stretching::new(self.rate, self.ch, self.tune));
            }
            None => {}
        }
    }

    /// Kaynağın konumu değişti: eski yerin sesi atılır.
    pub fn reset(&mut self) {
        self.limit = None;
        if self.tune.is_identity() && self.exact.is_none() {
            self.st = None;
        } else if let Some(st) = &mut self.st {
            st.reset();
        }
    }

    pub fn set_format(&mut self, rate: u32, channels: usize) {
        self.rate = rate;
        self.ch = channels.max(1);
        self.st = None;
        self.spare = None;
        // The spare was for the old format: back to the user's speed.
        self.exact = None;
        self.limit = None;
        self.set_tune(self.tune);
    }

    /// Uzatma sırasında kaynaktan en çok bu kadar kare okunur (döngü B'yi geçmez).
    pub fn set_limit(&mut self, frames: Option<usize>) {
        self.limit = frames;
    }

    /// Döngünün B noktasına gelindi: kaynaktan okunmuyor.
    pub fn at_limit(&self) -> bool {
        self.limit == Some(0)
    }

    /// Kaynaktan okunmuş ama henüz verilmemiş ses, kaynak karesi olarak.
    pub fn held_source_frames(&self) -> f64 {
        self.st.as_ref().map_or(0.0, |st| {
            let ready = (st.ready_samples() / self.ch) as f64;
            let inside = match st.tail {
                // Kuyrukta uzatıcıya dolgu da girildi; kalan ses çıkacak kare kadardır.
                Some(left) => left as f64 * self.speed(),
                None => st.stretch.lag_source_frames(),
            };
            inside + ready * self.speed()
        })
    }

    /// Aygıt değişse de bekleyen kareler eski örnekleme hızındadır.
    pub(crate) fn held_source_ms(&self) -> u64 {
        (self.held_source_frames() * 1000.0 / f64::from(self.rate.max(1))) as u64
    }

    /// Kaynak bittiğinde uzatıcıda kalan çıkış kareleri.
    pub(crate) fn draining_frames(&self) -> Option<usize> {
        let st = self.st.as_ref()?;
        Some(st.tail? + st.ready_samples() / self.ch)
    }

    /// Aynı ses, çıkış karesi olarak.
    pub fn held_output_frames(&self) -> u64 {
        (self.held_source_frames() / self.speed()) as u64
    }

    /// Hazır çıkışı doldurur; karıştırıcıdan önce çağrılır. Uzatma yoksa bir şey yapmaz.
    pub fn pump(&mut self) {
        let ch = self.ch;
        let speed = self.speed();
        let Some(st) = &mut self.st else { return };
        if st.at > 0 {
            st.ready.copy_within(st.at.., 0);
            let left = st.ready.len() - st.at;
            st.ready.truncate(left);
            st.at = 0;
        }
        loop {
            let have = st.ready.len();
            let mut room = READY_FRAMES - have / ch;
            if let Some(left) = st.tail {
                room = room.min(left);
            }
            if room == 0 {
                return;
            }
            st.ready.resize(have + room * ch, 0.0);
            let got = st.stretch.pull(&mut st.ready[have..]);
            st.ready.truncate(have + got * ch);
            if let Some(left) = &mut st.tail {
                *left -= got;
            }
            if got == room {
                return;
            }
            // Uzatıcı girdi istiyor.
            if st.tail.is_some() {
                if st.stretch.push_mirrored_end() == 0 {
                    st.tail = Some(0);
                    return;
                }
                continue;
            }
            let space = st.stretch.input_space().min(CHUNK_FRAMES);
            let want = space
                .min(self.src.available() / ch)
                .min(self.limit.unwrap_or(usize::MAX));
            if want > 0 {
                let n = self.src.read(&mut st.chunk[..want * ch]) / ch;
                st.stretch.push(&st.chunk[..n * ch]);
                if let Some(l) = &mut self.limit {
                    *l -= n;
                }
                if n > 0 {
                    continue;
                }
            }
            if !self.src.finished() {
                return;
            }
            st.tail = Some((st.stretch.lag_source_frames() / speed).round() as usize);
        }
    }
}

impl<S: FrameSource> FrameSource for Tuned<S> {
    fn read(&mut self, out: &mut [f32]) -> usize {
        if self.st.is_none() {
            return self.src.read(out);
        }
        let want = out.len() - out.len() % self.ch;
        let mut done = 0;
        loop {
            self.pump();
            let Some(st) = &mut self.st else { return done };
            let n = st.ready_samples().min(want - done);
            if n == 0 {
                return done;
            }
            out[done..done + n].copy_from_slice(&st.ready[st.at..st.at + n]);
            st.at += n;
            done += n;
            if done == want {
                // Sonraki `available` ve `finished` doğru olsun.
                self.pump();
                return done;
            }
        }
    }

    fn available(&self) -> usize {
        match &self.st {
            Some(st) => st.ready_samples(),
            None => self.src.available(),
        }
    }

    fn finished(&self) -> bool {
        self.src.finished()
            && self
                .st
                .as_ref()
                .is_none_or(|st| st.ready_samples() == 0 && st.tail == Some(0))
    }

    fn remaining_frames(&self) -> Option<u64> {
        let left = self.src.remaining_frames()?;
        if self.st.is_none() {
            return Some(left);
        }
        Some(((left as f64 + self.held_source_frames()) / self.speed()) as u64)
    }

    fn take_failure(&mut self) -> Option<SourceFailure> {
        self.src.take_failure()
    }

    fn primed(&self) -> bool {
        match &self.st {
            Some(st) => st.ready_samples() > 0,
            None => self.src.primed(),
        }
    }

    fn tail_envelope(&self, tail_frames: usize, block_frames: usize, out: &mut Vec<f32>) -> bool {
        let scale = |n: usize| (n as f64 * self.speed()).round() as usize;
        self.src
            .tail_envelope(scale(tail_frames), scale(block_frames).max(1), out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mixer::Mixer;

    const RATE: u32 = 48_000;

    /// Tek kanallı sinüs; `ready` kadar karesi okunabilir.
    struct Tone {
        hz: f32,
        amp: f32,
        at: usize,
        total: usize,
        ready: usize,
    }

    impl Tone {
        fn new(hz: f32, total: usize) -> Tone {
            Tone {
                hz,
                amp: 0.5,
                at: 0,
                total,
                ready: total,
            }
        }
    }

    impl FrameSource for Tone {
        fn read(&mut self, out: &mut [f32]) -> usize {
            let n = out.len().min(self.available());
            for (i, o) in out[..n].iter_mut().enumerate() {
                let t = (self.at + i) as f32 / RATE as f32;
                *o = self.amp * (std::f32::consts::TAU * self.hz * t).sin();
            }
            self.at += n;
            n
        }
        fn available(&self) -> usize {
            self.ready.min(self.total) - self.at
        }
        fn finished(&self) -> bool {
            self.at == self.total
        }
        fn remaining_frames(&self) -> Option<u64> {
            Some((self.total - self.at) as u64)
        }
        fn take_failure(&mut self) -> Option<SourceFailure> {
            None
        }
    }

    fn speed(v: f32) -> Tune {
        Tune {
            speed: v,
            ..Tune::default()
        }
    }

    #[test]
    fn an_exact_speed_is_not_snapped_and_gives_way_to_the_users_speed() {
        let mut t = Tuned::new(Tone::new(440.0, 96_000), RATE, 1, Tune::default());
        t.give_spare(SpareStretch::new(RATE, 1));
        t.set_exact_speed(0.97);
        assert_eq!(t.speed(), 0.97);
        // The same user values again (the core resends them) leave it alone.
        t.set_tune(Tune::default());
        assert_eq!(t.speed(), 0.97);
        let out = drain(&mut t, 480);
        let want = 96_000.0 / 0.97;
        assert!((out.len() as f64 - want).abs() < 1_500.0, "{}", out.len());
        t.set_exact_speed(0.98);
        t.set_tune(speed(1.25));
        assert_eq!((t.exact_speed(), t.speed()), (None, 1.25));
    }

    #[test]
    fn without_a_prepared_stretcher_an_exact_speed_is_ignored() {
        let mut t = Tuned::new(Tone::new(440.0, 96_000), RATE, 1, Tune::default());
        // A spare of another format is not kept either.
        t.give_spare(SpareStretch::new(RATE, 2));
        assert!(!t.can_set_exact_speed());
        t.set_exact_speed(0.98);
        assert_eq!((t.exact_speed(), t.speed()), (None, 1.0));
        assert!(!t.is_stretching());
    }

    #[test]
    fn ending_a_beat_speed_gives_the_stretcher_the_users_speed_back() {
        let mut t = Tuned::new(Tone::new(440.0, 96_000), RATE, 1, Tune::default());
        t.give_spare(SpareStretch::new(RATE, 1));
        t.set_exact_speed(0.98);
        assert!(t.spare.is_none() && t.is_stretching());
        t.set_tune(speed(1.25));
        t.set_exact_speed(1.0);
        assert_eq!(t.speed(), 1.25);
        assert_eq!(t.st.as_ref().map(|s| s.stretch.speed()), Some(1.25));
    }

    /// Frames of the outgoing song left when the crossfade starts, and whether the beat
    /// moment was reported missed.
    fn fade_start(left: usize, beat: u64) -> (u64, bool) {
        let mut m: Mixer<Tone> = Mixer::new(RATE, 1);
        m.set_crossfade_ms(1_000);
        m.set_current(Some(Tone::new(440.0, left)));
        m.set_next(Some(Tone::new(440.0, 96_000)));
        m.set_beat_fade(Some(beat));
        let mut buf = vec![0.0; 480];
        let mut missed = false;
        loop {
            m.mix(&mut buf);
            missed |= m.take_beat_missed();
            if m.take_crossfade_started() {
                let mixed = m.fade_elapsed_frames().unwrap_or(0);
                let now = m.current().and_then(|c| c.remaining_frames()).unwrap();
                return (now + mixed, missed);
            }
        }
    }

    #[test]
    fn the_beat_length_replaces_the_set_one_unless_its_moment_has_passed() {
        assert_eq!(fade_start(192_000, 52_000), (52_000, false));
        assert_eq!(fade_start(30_000, 52_000), (30_000, true));
    }

    fn drain(t: &mut Tuned<Tone>, block: usize) -> Vec<f32> {
        let mut all = Vec::new();
        let mut buf = vec![0.0; block];
        loop {
            let n = t.read(&mut buf);
            all.extend_from_slice(&buf[..n]);
            if n < block {
                return all;
            }
        }
    }

    /// Baskın frekans, sıfır geçişlerinden.
    fn pitch(x: &[f32]) -> f32 {
        let up = x.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        up as f32 * RATE as f32 / x.len() as f32
    }

    #[test]
    fn normal_speed_reads_the_source_untouched() {
        let mut a = Tone::new(440.0, 9_600);
        let mut b = Tuned::new(Tone::new(440.0, 9_600), RATE, 1, Tune::default());
        assert!(!b.is_stretching());
        let mut x = vec![0.0; 9_600];
        a.read(&mut x);
        assert_eq!(drain(&mut b, 512), x);
        assert!(b.finished());
        assert_eq!(b.held_source_frames(), 0.0);
    }

    #[test]
    fn length_pitch_and_end_follow_the_speed() {
        for v in [0.5, 0.75, 1.25, 2.0] {
            let total = RATE as usize * 2;
            let mut t = Tuned::new(Tone::new(440.0, total), RATE, 1, speed(v));
            let want = (total as f64 / f64::from(v)) as usize;
            t.pump();
            assert!(t.remaining_frames().unwrap().abs_diff(want as u64) < 4);
            let out = drain(&mut t, 700);
            assert!(t.finished() && t.remaining_frames() == Some(0));
            assert!(out.len().abs_diff(want) < 100, "{v}: {} {want}", out.len());
            let hz = pitch(&out[4_800..out.len() - 4_800]);
            assert!((hz - 440.0).abs() < 8.0, "{v}: {hz}");
            // Son da duyulur: uzatıcıda kalan ses atılmaz ve kısılmaz.
            for part in out[out.len() - 2_400..].chunks(240) {
                let peak = part.iter().fold(0.0f32, |m, x| m.max(x.abs()));
                assert!(peak > 0.3 && peak < 0.6, "{v}: {peak}");
            }
        }
    }

    #[test]
    fn a_device_retry_rewinds_using_the_rate_of_the_held_audio() {
        for rate in [44_100, 96_000] {
            let mut t = Tuned::new(Tone::new(300.0, rate as usize * 4), rate, 1, speed(1.5));
            t.pump();
            let held = t.held_source_frames();
            assert!(held > 0.0);
            assert_eq!(t.held_source_ms(), (held * 1000.0 / f64::from(rate)) as u64);
            assert_ne!(t.held_source_ms(), (held * 1000.0 / 48_000.0) as u64);
        }
    }

    #[test]
    fn the_heard_position_is_source_time() {
        let total = RATE as usize * 4;
        let mut t = Tuned::new(Tone::new(300.0, total), RATE, 1, speed(1.5));
        let mut buf = vec![0.0; RATE as usize];
        assert_eq!(t.read(&mut buf), buf.len());
        let heard = t.source().at as f64 - t.held_source_frames();
        assert!((heard - 1.5 * f64::from(RATE)).abs() < 8.0, "{heard}");
        // Konum değişince eski yerin sesi kalmaz.
        t.source_mut().at = 0;
        t.reset();
        assert_eq!(t.held_source_frames(), 0.0);
        t.set_tune(Tune::default());
        assert!(t.is_stretching(), "akışın ortasında çıkarılmaz");
        t.reset();
        assert!(!t.is_stretching());
    }

    #[test]
    fn a_starved_source_is_not_an_end() {
        let mut t = Tuned::new(Tone::new(300.0, 48_000), RATE, 1, speed(0.8));
        t.source_mut().ready = 10_000;
        let mut buf = vec![0.0; 48_000];
        let n = t.read(&mut buf);
        assert!(n > 5_000 && n < 13_000, "{n}");
        assert!(!t.finished());
        t.source_mut().ready = 48_000;
        t.pump();
        assert!(t.primed());
    }

    #[test]
    fn the_loop_limit_is_never_passed() {
        let mut t = Tuned::new(Tone::new(300.0, 48_000), RATE, 1, speed(1.3));
        t.set_limit(Some(9_000));
        let mut buf = vec![0.0; 48_000];
        t.read(&mut buf);
        assert_eq!(t.source().at, 9_000);
        t.set_limit(Some(0));
        t.pump();
        assert_eq!(t.source().at, 9_000);
    }

    fn mix_all(m: &mut Mixer<Tuned<Tone>>) -> Vec<f32> {
        let mut all = Vec::new();
        let mut buf = vec![0.0; 1_000];
        while m.current().is_some() || m.has_next() {
            for s in [m.current_mut()].into_iter().flatten() {
                s.pump();
            }
            if let Some(s) = m.next_mut() {
                s.pump();
            }
            let r = m.mix(&mut buf);
            assert!(!r.starved && !r.next_unprimed);
            all.extend_from_slice(&buf[..r.samples]);
        }
        all
    }

    #[test]
    fn a_gapless_successor_starts_at_its_own_speed() {
        // 440 Hz normal hızda, ardından 1000 Hz, tonu da değişen 1,5 hızda (1500 Hz duyulur).
        let fast = Tune {
            speed: 1.5,
            pitch_semitones: 0.0,
            preserve_pitch: false,
        };
        let half = Tune {
            speed: 0.5,
            ..Tune::default()
        };
        let second = RATE as usize;
        for (first, next, a_len, a_hz, b_len, b_hz) in [
            (
                Tune::default(),
                fast,
                second,
                440.0,
                second * 2 / 3,
                1_500.0,
            ),
            (
                fast,
                Tune::default(),
                second * 2 / 3,
                660.0,
                second,
                1_000.0,
            ),
            (half, half, second * 2, 440.0, second * 2, 1_000.0),
        ] {
            let mut m = Mixer::new(RATE, 1);
            m.set_current(Some(Tuned::new(Tone::new(440.0, second), RATE, 1, first)));
            m.set_next(Some(Tuned::new(Tone::new(1_000.0, second), RATE, 1, next)));
            let out = mix_all(&mut m);
            assert!(out.len().abs_diff(a_len + b_len) < 100, "{}", out.len());
            let a = pitch(&out[2_000..a_len - 2_000]);
            let b = pitch(&out[a_len + 2_000..out.len() - 2_000]);
            assert!((a - a_hz).abs() < 15.0, "{a}");
            assert!((b - b_hz).abs() < 25.0, "{b}");
            // Birleşme yerinde boşluk yok.
            for w in out[a_len - 480..a_len + 480].chunks(96) {
                assert!(w.iter().any(|x| x.abs() > 0.2));
            }
        }
    }

    #[test]
    fn both_sides_of_a_crossfade_keep_their_own_speed() {
        let slow = Tune {
            speed: 0.5,
            pitch_semitones: 0.0,
            preserve_pitch: false,
        };
        let mut m = Mixer::new(RATE, 1);
        m.set_crossfade_ms(1_000);
        // 2 saniyelik kaynak yarı hızda 4 saniye duyulur; geçiş son saniyededir.
        let mut a = Tone::new(400.0, 2 * RATE as usize);
        a.amp = 0.5;
        let mut b = Tone::new(3_000.0, 3 * RATE as usize);
        b.amp = 0.5;
        m.set_current(Some(Tuned::new(a, RATE, 1, slow)));
        m.set_next(Some(Tuned::new(b, RATE, 1, Tune::default())));
        let out = mix_all(&mut m);
        let s = RATE as usize;
        assert!(out.len().abs_diff(6 * s) < 200, "{}", out.len());
        // Belirli frekansın gücü (Goertzel).
        let power = |x: &[f32], hz: f32| {
            let (mut re, mut im) = (0.0f64, 0.0f64);
            for (i, v) in x.iter().enumerate() {
                let p = std::f64::consts::TAU * f64::from(hz) * i as f64 / f64::from(RATE);
                re += f64::from(*v) * p.cos();
                im += f64::from(*v) * p.sin();
            }
            (re * re + im * im).sqrt() * 2.0 / x.len() as f64
        };
        let before = &out[2 * s..2 * s + 9_600];
        assert!(power(before, 200.0) > 0.4 && power(before, 3_000.0) < 0.05);
        let middle = &out[3 * s + 19_200..3 * s + 28_800];
        assert!(power(middle, 200.0) > 0.2, "giden kendi hızında");
        assert!(power(middle, 3_000.0) > 0.2, "gelen kendi hızında");
        let after = &out[4 * s + 9_600..4 * s + 19_200];
        assert!(power(after, 3_000.0) > 0.4 && power(after, 200.0) < 0.05);
    }
}
