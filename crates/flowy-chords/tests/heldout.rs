//! Bağımsız (held-out) değerlendirme: tanıyıcı ayarına bakılmadan, müzik bilgisinden yazılmış
//! deterministik sentetik miks üreticisi. Her şarkı sabit tohumla yeniden üretilir.
//!
//! Çalıştırma (ağır, `--ignored`):
//! `cargo test --release -p flowy-chords --test heldout -- --ignored --nocapture`

use flowy_chords::{Analysis, Chord, analyze};
use std::f64::consts::TAU;

const SR: u32 = 44_100;
const SONGS: u64 = 48;
const FRAME_MS: u64 = 50;
const BOUNDARY_TOL_MS: u64 = 150;
const SEED: u64 = 0x5E_ED_0F_A4_C0_20_26;
const OFFS: [i64; 7] = [-2, 2, -1, 1, -4, 5, -5];

// ---------------------------------------------------------------- rastgele sayı (splitmix64)

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }

    /// [lo, hi] kapalı aralıkta tam sayı.
    fn int(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next_u64() % ((hi - lo + 1) as u64)) as i64
    }

    fn chance(&mut self, p: f64) -> bool {
        self.unit() < p
    }

    fn pick<T: Copy>(&mut self, xs: &[T]) -> T {
        xs[self.int(0, xs.len() as i64 - 1) as usize]
    }
}

// ---------------------------------------------------------------- akor ve etiket

/// Üretici akor niteliği. Tanıyıcı sürümlerinden bağımsızdır; tanıyıcı çıktısı JSON'dan okunur.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Quality {
    Maj,
    Min,
    Dom7,
    Maj7,
    Min7,
    Dim,
    Aug,
    Sus2,
    Sus4,
    HalfDim7,
    None,
}

/// Akor niteliğine göre yarım ton aralıkları (kökten).
fn intervals(q: Quality) -> &'static [i64] {
    match q {
        Quality::Maj => &[0, 4, 7],
        Quality::Min => &[0, 3, 7],
        Quality::Dom7 => &[0, 4, 7, 10],
        Quality::Maj7 => &[0, 4, 7, 11],
        Quality::Min7 => &[0, 3, 7, 10],
        Quality::Dim => &[0, 3, 6],
        Quality::Aug => &[0, 4, 8],
        Quality::Sus2 => &[0, 2, 7],
        Quality::Sus4 => &[0, 5, 7],
        Quality::HalfDim7 => &[0, 3, 6, 10],
        Quality::None => &[0],
    }
}

fn is_seventh(q: Quality) -> bool {
    matches!(
        q,
        Quality::Dom7 | Quality::Maj7 | Quality::Min7 | Quality::HalfDim7
    )
}

fn seventh(q: Quality, dominant: bool) -> Quality {
    match q {
        Quality::Maj => {
            if dominant {
                Quality::Dom7
            } else {
                Quality::Maj7
            }
        }
        Quality::Min => Quality::Min7,
        Quality::Dim => Quality::HalfDim7,
        other => other,
    }
}

/// Etiket: kök, nitelik ve (varsa) bas. Bas kökten farklıysa slash.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Label {
    root: usize,
    quality: Quality,
    bass: Option<usize>,
}

const NONE_LABEL: Label = Label {
    root: 0,
    quality: Quality::None,
    bass: None,
};

impl Label {
    fn is_slash(&self) -> bool {
        matches!(self.bass, Some(b) if b != self.root)
    }

    /// Akorun perde sınıfları (kök dahil).
    fn tones(&self) -> Vec<usize> {
        intervals(self.quality)
            .iter()
            .map(|i| (self.root as i64 + *i).rem_euclid(12) as usize)
            .collect()
    }
}

/// Tanıyıcı çıktısı. Sürümler arası API farkı nedeniyle kayıt biçiminden (JSON) okunur.
fn from_chord(c: &Chord) -> Label {
    let v = serde_json::to_value(c).expect("akor serileştirilemedi");
    let quality = match v["quality"].as_str().unwrap_or("None") {
        "Maj" => Quality::Maj,
        "Min" => Quality::Min,
        "Dom7" => Quality::Dom7,
        "Maj7" => Quality::Maj7,
        "Min7" => Quality::Min7,
        "Dim" => Quality::Dim,
        "Aug" => Quality::Aug,
        "Sus2" => Quality::Sus2,
        "Sus4" => Quality::Sus4,
        "HalfDim7" => Quality::HalfDim7,
        _ => Quality::None,
    };
    Label {
        root: v["root"].as_u64().unwrap_or(0) as usize,
        quality,
        bass: v["bass"].as_u64().map(|b| b as usize),
    }
}

/// Üretimde kullanılan kategori. Ölçüm kategoriye göre yapılır.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cat {
    /// Kök bas, üçlü, geçiş değil.
    Duz,
    /// Yedili akor, kök bas.
    Yedili,
    /// İkincil dominant (V/x), kök bas.
    Gecis,
    /// Akor içi ters (C/E): slash doğru.
    Ters,
    /// Akor dışı bas (D/C, Am/G, F/G): slash doğru.
    Disari,
    /// Yürüyen bas / dolgu: etiket düz, bas geçiş notaları çalar.
    Yuruyen,
    /// Kök bas, oktav sıçramalı: etiket düz.
    Oktav,
}

const ALL_CATS: [Cat; 7] = [
    Cat::Duz,
    Cat::Yedili,
    Cat::Gecis,
    Cat::Ters,
    Cat::Disari,
    Cat::Yuruyen,
    Cat::Oktav,
];

impl Cat {
    fn name(self) -> &'static str {
        match self {
            Cat::Duz => "duz (kök bas)",
            Cat::Yedili => "yedili (kök bas)",
            Cat::Gecis => "geçiş V/x (kök bas)",
            Cat::Ters => "ters C/E (içeride bas)",
            Cat::Disari => "dışarıda bas D/C Am/G F/G",
            Cat::Yuruyen => "yürüyen bas/dolgu (düz)",
            Cat::Oktav => "oktav sıçrama (düz)",
        }
    }

    fn index(self) -> usize {
        ALL_CATS.iter().position(|c| *c == self).unwrap()
    }
}

// ---------------------------------------------------------------- şarkı planı

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Style {
    Pop,
    Rock,
    Jazz,
    Rnb,
    Chill,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BassKind {
    Elektrik,
    Sub808,
    Synth,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Inst {
    Piyano,
    Pad,
    Gitar,
}

/// Derece dizisi (diatonik derece indeksleri, 0 = tonik).
fn style_prog(s: Style) -> [usize; 4] {
    match s {
        Style::Pop => [0, 4, 5, 3],
        Style::Rock => [0, 3, 4, 0],
        Style::Jazz => [1, 4, 0, 5],
        Style::Rnb => [0, 2, 3, 4],
        Style::Chill => [5, 3, 0, 4],
    }
}

/// Bir akor olayı; süre ve başlangıç vuruş cinsinden.
#[derive(Clone, Copy, Debug)]
struct Ev {
    beat: f64,
    len: f64,
    label: Label,
    cat: Cat,
    /// Sonraki olayın kökü (yürüyen bas yaklaşma notası için).
    next_root: usize,
}

struct Plan {
    beat_s: f64,
    swing: f64,
    bass: BassKind,
    inst: Inst,
    dur_s: f64,
    db: f64,
    kick_extra: bool,
    events: Vec<Ev>,
}

fn build_events(rng: &mut Rng, minor: bool, key: usize, style: Style, total: f64) -> Vec<Ev> {
    let scale: [i64; 7] = if minor {
        [0, 2, 3, 5, 7, 8, 10]
    } else {
        [0, 2, 4, 5, 7, 9, 11]
    };
    let diat: [Quality; 7] = if minor {
        [
            Quality::Min,
            Quality::Dim,
            Quality::Maj,
            Quality::Min,
            Quality::Min,
            Quality::Maj,
            Quality::Maj,
        ]
    } else {
        [
            Quality::Maj,
            Quality::Min,
            Quality::Min,
            Quality::Maj,
            Quality::Maj,
            Quality::Min,
            Quality::Dim,
        ]
    };
    let prog = style_prog(style);
    let mut evs: Vec<Ev> = Vec::new();
    let mut beat = 0.0f64;
    let mut s = 0usize;
    while beat < total - 1e-9 {
        let d = if rng.chance(0.2) {
            rng.int(0, 6) as usize
        } else {
            prog[s % 4]
        };
        let root = (key as i64 + scale[d]).rem_euclid(12) as usize;
        let jazzy = matches!(style, Style::Jazz | Style::Rnb) || rng.chance(0.25);
        let q = if jazzy {
            seventh(diat[d], d == 4)
        } else {
            diat[d]
        };
        let len = rng.pick(&[2.0_f64, 4.0, 4.0]).min(total - beat);
        let mut label = Label {
            root,
            quality: q,
            bass: None,
        };
        let mut cat = if is_seventh(q) { Cat::Yedili } else { Cat::Duz };
        let r = rng.unit();
        if s > 0 && rng.chance(0.15) {
            label = Label {
                root: (root + 7) % 12,
                quality: Quality::Dom7,
                bass: None,
            };
            cat = Cat::Gecis;
        } else if r < 0.08 {
            cat = Cat::Yuruyen;
        } else if r < 0.16 {
            cat = Cat::Oktav;
        } else if r < 0.26 {
            let t = label.tones();
            label.bass = Some(t[rng.int(1, 2) as usize]);
            cat = Cat::Ters;
        } else if r < 0.31 {
            for _ in 0..12 {
                let off = rng.pick(&OFFS);
                let b = (root as i64 + off).rem_euclid(12) as usize;
                if !label.tones().contains(&b) {
                    label.bass = Some(b);
                    cat = Cat::Disari;
                    break;
                }
            }
        }
        evs.push(Ev {
            beat,
            len,
            label,
            cat,
            next_root: root,
        });
        beat += len;
        s += 1;
    }
    let n = evs.len();
    for i in 0..n.saturating_sub(1) {
        evs[i].next_root = evs[i + 1].label.root;
    }
    evs
}

/// Şarkı i için plan ve aynı tohumdan devam eden rastgele sayı üreteci.
fn make_plan(i: u64) -> (Plan, Rng) {
    let mut rng = Rng::new(master_seed() ^ (i + 1).wrapping_mul(0xA24B_AED4_963E_E407));
    let style = [
        Style::Pop,
        Style::Rock,
        Style::Jazz,
        Style::Rnb,
        Style::Chill,
    ][(i % 5) as usize];
    let bass = [BassKind::Elektrik, BassKind::Sub808, BassKind::Synth][(i % 3) as usize];
    let inst = [Inst::Piyano, Inst::Pad, Inst::Gitar][((i / 3) % 3) as usize];
    let minor = rng.chance(0.35);
    let key = rng.int(0, 11) as usize;
    let bpm = rng.range(70.0, 160.0);
    let swing = if rng.chance(0.35) {
        rng.range(0.6, 0.67)
    } else {
        0.5
    };
    let dur_s = rng.range(20.0, 40.0);
    let db = rng.range(-24.0, 0.0);
    let kick_extra = rng.chance(0.5);
    let beat_s = 60.0 / bpm;
    let events = build_events(&mut rng, minor, key, style, dur_s / beat_s);
    (
        Plan {
            beat_s,
            swing,
            bass,
            inst,
            dur_s,
            db,
            kick_extra,
            events,
        },
        rng,
    )
}

// ---------------------------------------------------------------- ses sentezi

fn midi_hz(m: i64) -> f64 {
    440.0 * 2f64.powf((m as f64 - 69.0) / 12.0)
}

/// Zarflı, harmonikli ton. `sat` > 0 ise hafif doygunluk (808).
#[allow(clippy::too_many_arguments)]
fn add_tone(
    buf: &mut [f32],
    start_s: f64,
    len_s: f64,
    f0: f64,
    amp: f64,
    harm: &[f64],
    decay: f64,
    attack: f64,
    sat: f64,
) {
    let sr = SR as f64;
    let i0 = (start_s * sr) as usize;
    let end = (((start_s + len_s + 0.25) * sr) as usize).min(buf.len());
    for (idx, sample) in buf
        .iter_mut()
        .enumerate()
        .skip(i0)
        .take(end.saturating_sub(i0))
    {
        let t = (idx - i0) as f64 / sr;
        let mut env = (t / attack).min(1.0) * (-decay * t).exp();
        if t > len_s {
            env *= (1.0 - (t - len_s) / 0.25).max(0.0);
        }
        if t > attack && env < 1e-4 {
            break;
        }
        let mut y = 0.0;
        for (k, a) in harm.iter().enumerate() {
            y += a * (TAU * f0 * (k as f64 + 1.0) * t).sin();
        }
        if sat > 0.0 {
            y = (sat * y).tanh() / sat.tanh();
        }
        *sample += (amp * env * y) as f32;
    }
}

/// Kick: 2.6 kat yukarıdan `f_end`'e düşen sinüs.
fn add_kick(buf: &mut [f32], t0: f64, f_end: f64, amp: f64) {
    let sr = SR as f64;
    let i0 = (t0 * sr) as usize;
    let len = (0.45 * sr) as usize;
    let mut phase = 0.0f64;
    for i in 0..len {
        let idx = i0 + i;
        if idx >= buf.len() {
            break;
        }
        let t = i as f64 / sr;
        let f = f_end * (1.0 + 1.6 * (-t * 35.0).exp());
        phase += TAU * f / sr;
        buf[idx] += (amp * (-t * 9.0).exp() * phase.sin()) as f32;
    }
}

fn add_snare(buf: &mut [f32], rng: &mut Rng, t0: f64, amp: f64) {
    let sr = SR as f64;
    let i0 = (t0 * sr) as usize;
    let len = (0.2 * sr) as usize;
    for i in 0..len {
        let idx = i0 + i;
        if idx >= buf.len() {
            break;
        }
        let t = i as f64 / sr;
        let noise = rng.unit() * 2.0 - 1.0;
        let y = 0.7 * noise * (-t * 22.0).exp() + 0.5 * (TAU * 190.0 * t).sin() * (-t * 35.0).exp();
        buf[idx] += (amp * y) as f32;
    }
}

fn add_hat(buf: &mut [f32], rng: &mut Rng, t0: f64, amp: f64) {
    let sr = SR as f64;
    let i0 = (t0 * sr) as usize;
    let len = (0.05 * sr) as usize;
    let mut prev = 0.0f64;
    for i in 0..len {
        let idx = i0 + i;
        if idx >= buf.len() {
            break;
        }
        let t = i as f64 / sr;
        let x = rng.unit() * 2.0 - 1.0;
        let y = x - prev;
        prev = x;
        buf[idx] += (amp * (-t * 110.0).exp() * y) as f32;
    }
}

/// Akor sesi: 48 civarı perdede, rastgele çevrim ve tersleme, sıyırma gecikmeli.
fn voicing(rng: &mut Rng, label: &Label) -> Vec<i64> {
    let iv = intervals(label.quality);
    let n = iv.len() as i64;
    let k = rng.int(0, n - 1);
    let mut out = Vec::new();
    for i in 0..n {
        let idx = k + i;
        let semis = iv[(idx % n) as usize] + if idx >= n { 12 } else { 0 };
        let mut m = 48 + label.root as i64 + semis;
        while m > 76 {
            m -= 12;
        }
        while m < 45 {
            m += 12;
        }
        if m + 12 <= 76 && rng.chance(0.3) {
            m += 12;
        }
        out.push(m);
    }
    out
}

#[derive(Default, Clone, Copy)]
struct Stats {
    n808: u64,
    dev808: u64,
}

fn bass_note(
    buf: &mut [f32],
    p: &Plan,
    beat: f64,
    len_beats: f64,
    pc: usize,
    up: bool,
    st: &mut Stats,
) {
    let pc = pc as i64;
    let (m, harm, decay, attack, sat, amp): (i64, &[f64], f64, f64, f64, f64) = match p.bass {
        // Elektrik bas: E1 (41.2 Hz) ve üstü, pizzicato zarf.
        BassKind::Elektrik => (
            28 + (pc - 28).rem_euclid(12),
            &[1.0, 0.45, 0.25, 0.1],
            3.5,
            0.003,
            0.0,
            0.5,
        ),
        // 808: sinüs + hafif doygunluk; perde 40-60 Hz'e düşen pc için o oktav.
        BassKind::Sub808 => (28 + (pc - 28).rem_euclid(12), &[1.0], 0.5, 0.01, 1.8, 0.6),
        // Synth bas: testere benzeri harmonik.
        BassKind::Synth => (
            36 + (pc - 36).rem_euclid(12),
            &[1.0, 0.5, 0.33, 0.25, 0.2],
            2.0,
            0.02,
            0.0,
            0.35,
        ),
    };
    let m = if up { m + 12 } else { m };
    let f = midi_hz(m);
    if p.bass == BassKind::Sub808 {
        st.n808 += 1;
        if !(40.0..=60.0).contains(&f) {
            st.dev808 += 1;
        }
    }
    add_tone(
        buf,
        beat * p.beat_s,
        len_beats * p.beat_s * 0.95,
        f,
        amp,
        harm,
        decay,
        attack,
        sat,
    );
}

fn render_bass(buf: &mut [f32], p: &Plan, ev: &Ev, st: &mut Stats) {
    let root = ev.label.root;
    match ev.cat {
        Cat::Ters | Cat::Disari => {
            let pc = ev.label.bass.unwrap_or(root);
            bass_note(buf, p, ev.beat, ev.len, pc, false, st);
        }
        Cat::Yuruyen => {
            let tones = ev.label.tones();
            let mut j = 0usize;
            while (j as f64) < ev.len {
                // 1: kök, 2: ikinci (geçiş), 3: üçlü/beşli, 4: bir yarım ton alttan yaklaşma.
                let pc = match j % 4 {
                    0 => root,
                    1 => (root + 2) % 12,
                    2 => tones[1],
                    _ => (ev.next_root + 11) % 12,
                };
                bass_note(buf, p, ev.beat + j as f64, 0.9, pc, false, st);
                j += 1;
            }
        }
        Cat::Oktav => {
            let mut j = 0usize;
            while (j as f64) < ev.len {
                bass_note(buf, p, ev.beat + j as f64, 0.9, root, j % 2 == 1, st);
                j += 1;
            }
        }
        _ => {
            let first = if ev.len >= 4.0 { 1.8 } else { ev.len * 0.9 };
            bass_note(buf, p, ev.beat, first, root, false, st);
            if ev.len >= 4.0 {
                bass_note(buf, p, ev.beat + 2.0, 1.8, root, false, st);
            }
        }
    }
}

fn render_chords(buf: &mut [f32], rng: &mut Rng, p: &Plan, ev: &Ev) {
    let (harm, decay, attack, amp): (&[f64], f64, f64, f64) = match p.inst {
        Inst::Piyano => (&[1.0, 0.5, 0.25, 0.12], 2.0, 0.004, 0.12),
        Inst::Pad => (&[1.0, 0.6, 0.35, 0.2], 0.25, 0.25, 0.1),
        Inst::Gitar => (&[1.0, 0.7, 0.45, 0.25, 0.12], 4.0, 0.003, 0.1),
    };
    let strum = rng.range(0.005, 0.03);
    let notes = voicing(rng, &ev.label);
    let mut k = 0.0f64;
    while k < ev.len {
        let seg = (ev.len - k).min(2.0);
        for (i, m) in notes.iter().enumerate() {
            let t = (ev.beat + k) * p.beat_s + i as f64 * strum;
            add_tone(
                buf,
                t,
                seg * p.beat_s,
                midi_hz(*m),
                amp,
                harm,
                decay,
                attack,
                0.0,
            );
        }
        k += 2.0;
    }
}

/// Bir şarkıyı sentezler; tepe seviyesi `db` dBFS'e normalize edilir (kırpma yok).
fn render(rng: &mut Rng, p: &Plan, st: &mut Stats) -> Vec<f32> {
    let n = (p.dur_s * SR as f64) as usize;
    let mut buf = vec![0f32; n];
    let bs = p.beat_s;
    let total = p.dur_s / bs;

    let mut b = 0usize;
    while (b as f64) < total {
        let t = b as f64 * bs;
        let pos = b % 4;
        if pos == 0 || pos == 2 {
            let f = rng.range(45.0, 90.0);
            add_kick(&mut buf, t, f, 0.6);
        }
        if pos == 3 && p.kick_extra {
            let f = rng.range(45.0, 90.0);
            add_kick(&mut buf, t + 0.5 * bs, f, 0.4);
        }
        if pos == 1 || pos == 3 {
            add_snare(&mut buf, rng, t, 0.25);
        }
        b += 1;
    }

    // Sekizlikler; ikinci sekizlik `swing` konumunda (düz = 0.5).
    let mut hb = 0usize;
    while (hb as f64) < total {
        add_hat(&mut buf, rng, hb as f64 * bs, 0.06);
        let off = hb as f64 + p.swing;
        if off < total {
            add_hat(&mut buf, rng, off * bs, 0.04);
        }
        hb += 1;
    }

    for ev in &p.events {
        render_chords(&mut buf, rng, p, ev);
        render_bass(&mut buf, p, ev, st);
    }

    let peak = buf.iter().fold(0f32, |m, x| m.max(x.abs())) as f64;
    if peak > 0.0 {
        let target = 10f64.powf(p.db / 20.0);
        let g = target / peak;
        for x in buf.iter_mut() {
            *x = (*x as f64 * g) as f32;
        }
    }
    buf
}

// ---------------------------------------------------------------- ölçüm

/// Kare kare doğruluk; slash ölçümleri ayrı sayılır.
#[derive(Default, Clone, Copy)]
struct Acc {
    frames: u64,
    ok: u64,
    slash_gt: u64,
    slash_exact: u64,
    pred_slash: u64,
    false_slash: u64,
    no_slash_gt: u64,
}

#[derive(Default)]
struct Bnd {
    gt_b: u64,
    gt_hit: u64,
    pr_b: u64,
    pr_hit: u64,
}

struct Gt {
    start_ms: u64,
    end_ms: u64,
    label: Label,
    cat: Cat,
}

fn gt_segments(p: &Plan) -> Vec<Gt> {
    let dur_ms = (p.dur_s * 1000.0).round() as u64;
    p.events
        .iter()
        .map(|e| Gt {
            start_ms: ((e.beat * p.beat_s) * 1000.0).round() as u64,
            end_ms: (((e.beat + e.len) * p.beat_s) * 1000.0)
                .round()
                .min(dur_ms as f64) as u64,
            label: e.label,
            cat: e.cat,
        })
        .collect()
}

fn evaluate(p: &Plan, gt: &[Gt], an: &Analysis, acc: &mut [Acc; 7], bnd: &mut Bnd) {
    let dur_ms = (p.dur_s * 1000.0).round() as u64;
    let mut cur = 0usize;
    let mut ms = 0u64;
    while ms < dur_ms {
        while cur < gt.len() && gt[cur].end_ms <= ms {
            cur += 1;
        }
        if cur < gt.len() && gt[cur].start_ms <= ms {
            let g = &gt[cur];
            let pred = match an.index_at(ms) {
                Some(i) => from_chord(&an.segments[i].chord),
                None => NONE_LABEL,
            };
            let a = &mut acc[g.cat.index()];
            a.frames += 1;
            let ok = pred.root == g.label.root && pred.quality == g.label.quality;
            if ok {
                a.ok += 1;
            }
            let gs = g.label.is_slash();
            let ps = pred.is_slash();
            if gs {
                a.slash_gt += 1;
                if ok && pred.bass == g.label.bass {
                    a.slash_exact += 1;
                }
            } else {
                a.no_slash_gt += 1;
            }
            if ps {
                a.pred_slash += 1;
                if !gs {
                    a.false_slash += 1;
                }
            }
        }
        ms += FRAME_MS;
    }

    // Sınırlar: etiket değişim noktaları; ardışık aynı etiketler birleştirilmiş sayılır.
    let gb: Vec<u64> = gt
        .windows(2)
        .filter(|w| w[0].label != w[1].label)
        .map(|w| w[1].start_ms)
        .collect();
    let segs = &an.segments;
    let pb: Vec<u64> = segs
        .windows(2)
        .filter(|w| from_chord(&w[0].chord) != from_chord(&w[1].chord) && w[1].start_ms > 0)
        .map(|w| w[1].start_ms)
        .collect();
    bnd.gt_b += gb.len() as u64;
    bnd.gt_hit += gb
        .iter()
        .filter(|b| pb.iter().any(|p| p.abs_diff(**b) <= BOUNDARY_TOL_MS))
        .count() as u64;
    bnd.pr_b += pb.len() as u64;
    bnd.pr_hit += pb
        .iter()
        .filter(|p| gb.iter().any(|b| b.abs_diff(**p) <= BOUNDARY_TOL_MS))
        .count() as u64;
}

fn pct(num: u64, den: u64) -> String {
    if den == 0 {
        "-".to_string()
    } else {
        format!("{:.1}", 100.0 * num as f64 / den as f64)
    }
}

// ---------------------------------------------------------------- testler

#[test]
fn uretici_sanity() {
    assert!((midi_hz(28) - 41.2).abs() < 0.05, "E1 41.2 Hz olmalı");
    assert!((midi_hz(69) - 440.0).abs() < 1e-9);
    for i in 0..SONGS {
        let (p, _) = make_plan(i);
        assert!(p.dur_s >= 20.0 && p.dur_s <= 40.0);
        assert!((-24.0..=0.0).contains(&p.db));
        let gt = gt_segments(&p);
        assert_eq!(gt[0].start_ms, 0);
        for w in gt.windows(2) {
            assert_eq!(w[0].end_ms, w[1].start_ms, "olaylar boşluksuz olmalı");
        }
        for g in &gt {
            match g.cat {
                Cat::Ters | Cat::Disari => assert!(g.label.is_slash()),
                _ => assert!(
                    !g.label.is_slash(),
                    "düz etiketli kategoride slash olmamalı"
                ),
            }
        }
    }
}

#[test]
#[ignore = "ağır: 48 şarkı sentezi ve analiz"]
fn heldout_olcum() {
    let mut acc = [Acc::default(); 7];
    let mut bnd = Bnd::default();
    let mut st = Stats::default();
    let mut total_s = 0.0;
    for i in 0..SONGS {
        let (p, mut rng) = make_plan(i);
        let audio = render(&mut rng, &p, &mut st);
        assert!(
            audio.iter().all(|x| x.is_finite()),
            "NaN/inf sentez çıktısı"
        );
        let peak = audio.iter().fold(0f32, |m, x| m.max(x.abs())) as f64;
        assert!(peak <= 1.0 + 1e-4, "kırpma olmamalı");
        total_s += p.dur_s;
        let gt = gt_segments(&p);
        let an = analyze(&audio, SR);
        evaluate(&p, &gt, &an, &mut acc, &mut bnd);
    }

    println!();
    println!("Held-out: {SONGS} şarkı, toplam {total_s:.0} sn, kare adımı {FRAME_MS} ms");
    println!("808 notaları: {} (40-60 Hz dışı: {})", st.n808, st.dev808);
    println!();
    println!(
        "| Kategori | kare | Akor doğru % | Slash tam % | Slash işaretli % | Yanlış slash kare | FALSE SLASH % (yanlış/işaretli) | Yanlış/GT-düz % |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|---:|");
    let mut tot = Acc::default();
    for c in ALL_CATS {
        let a = acc[c.index()];
        tot.frames += a.frames;
        tot.ok += a.ok;
        tot.slash_gt += a.slash_gt;
        tot.slash_exact += a.slash_exact;
        tot.pred_slash += a.pred_slash;
        tot.false_slash += a.false_slash;
        tot.no_slash_gt += a.no_slash_gt;
        println!(
            "| {} | {} | {} | {} | {} | {} | {} | {} |",
            c.name(),
            a.frames,
            pct(a.ok, a.frames),
            pct(a.slash_exact, a.slash_gt),
            pct(a.pred_slash, a.frames),
            a.false_slash,
            pct(a.false_slash, a.pred_slash),
            pct(a.false_slash, a.no_slash_gt),
        );
    }
    println!(
        "| TOPLAM | {} | {} | {} | {} | {} | {} | {} |",
        tot.frames,
        pct(tot.ok, tot.frames),
        pct(tot.slash_exact, tot.slash_gt),
        pct(tot.pred_slash, tot.frames),
        tot.false_slash,
        pct(tot.false_slash, tot.pred_slash),
        pct(tot.false_slash, tot.no_slash_gt),
    );
    println!();
    println!(
        "Sınır (±{BOUNDARY_TOL_MS} ms): geri çağırma {}/{} = {}%, kesinlik {}/{} = {}%",
        bnd.gt_hit,
        bnd.gt_b,
        pct(bnd.gt_hit, bnd.gt_b),
        bnd.pr_hit,
        bnd.pr_b,
        pct(bnd.pr_hit, bnd.pr_b),
    );
}

/// Ana tohum: `HELDOUT_SEED` ortam değişkeni (ondalık) verilmezse varsayılan `SEED`.
fn master_seed() -> u64 {
    std::env::var("HELDOUT_SEED")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(SEED)
}
