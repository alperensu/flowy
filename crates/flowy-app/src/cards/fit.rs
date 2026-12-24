//! Metin sığdırma: satırları böler, kutuya sığan en büyük yazı boyunu seçer. Sözcük ortasından
//! kesmez; yalnız tek başına kutuya sığmayan sözcük "…" ile kısalır. Genişlikler dışarıdan
//! verilen ölçümden gelir ([`Measure`]); ölçüm yoksa [`Average`] yaklaşık değer verir.

/// Yazı boyları (kart birimi), büyükten küçüğe.
pub const LADDER: [f32; 13] = [
    60.0, 54.0, 48.0, 43.0, 38.0, 34.0, 30.0, 27.0, 24.0, 21.0, 19.0, 17.0, 15.0,
];
/// Büyük yazıda harf aralığı (em).
pub const TRACKING: f32 = -0.015;
/// Bu boyda bile sığmayan sözcük kısaltılır.
const WORD_PX: f32 = 19.0;
const ELLIPSIS: char = '…';

/// Metnin `px` boyunda, `weight` ağırlığındaki genişliği (harf aralığı dahil).
pub trait Measure {
    fn width(&self, text: &str, px: f32, weight: i32) -> f32;
}

impl<F: Fn(&str, f32, i32) -> f32> Measure for F {
    fn width(&self, text: &str, px: f32, weight: i32) -> f32 {
        self(text, px, weight)
    }
}

/// Segoe UI 650 harf ortalamaları (+%4 pay): gerçek ölçüm yapılamadığında.
pub struct Average;

impl Measure for Average {
    fn width(&self, text: &str, px: f32, _weight: i32) -> f32 {
        let em: f32 = text
            .chars()
            .map(|c| match c {
                ' ' | '\u{a0}' => 0.22,
                'f' | 'j' | 'r' | 't' | 'k' | 'ı' => 0.372,
                'i' | 'l' | '.' | ',' | ';' | ':' | '\'' | '!' | '|' | '’' => 0.264,
                'm' | 'w' | 'M' | 'W' => 0.90,
                'ж' | 'м' | 'ш' | 'щ' | 'ы' | 'ю' | 'ф' => 0.811,
                c if is_cjk(c) || ('\u{3000}'..='\u{303f}').contains(&c) => 1.0,
                c if ('\u{0400}'..='\u{04ff}').contains(&c) => 0.550,
                c if c.is_ascii_digit() => 0.546,
                c if c.is_uppercase() => 0.619,
                _ => 0.553,
            } + TRACKING)
            .sum();
        em * px * 1.04
    }
}

fn is_hiragana(c: char) -> bool {
    ('\u{3040}'..='\u{309f}').contains(&c)
}

fn is_kanji_or_katakana(c: char) -> bool {
    ('\u{30a0}'..='\u{30ff}').contains(&c) || ('\u{3400}'..='\u{9fff}').contains(&c)
}

fn is_cjk(c: char) -> bool {
    is_hiragana(c) || is_kanji_or_katakana(c)
}

/// Bölünemeyen parçalar ve aralarına giren ayırıcı: sözcükler ya da (Japonca) karakterler.
fn pieces(text: &str) -> (Vec<String>, &'static str) {
    if !text.chars().any(is_cjk) {
        return (text.split(' ').map(str::to_string).collect(), " ");
    }
    let mut out: Vec<String> = Vec::new();
    for c in text.chars() {
        // Satır başına gelemeyen işaretler ve küçük kana öncekine bağlanır.
        let hangs = "、。」』）！？ーっゃゅょッャュョ・…".contains(c);
        match out.last_mut() {
            Some(last) if hangs => last.push(c),
            _ => out.push(c.to_string()),
        }
    }
    (out, "")
}

/// Bir yazı stili ve kutu genişliği.
#[derive(Clone, Copy)]
struct Line<'a> {
    measure: &'a dyn Measure,
    px: f32,
    weight: i32,
    width: f32,
}

impl Line<'_> {
    fn of(&self, text: &str) -> f32 {
        self.measure.width(text, self.px, self.weight)
    }

    fn fits(&self, text: &str) -> bool {
        self.of(text) <= self.width
    }

    fn greedy(&self, text: &str) -> Vec<String> {
        let (words, sep) = pieces(text);
        let mut lines = Vec::new();
        let mut current = String::new();
        for w in words {
            if current.is_empty() {
                current = w;
                continue;
            }
            let joined = format!("{current}{sep}{w}");
            if self.fits(&joined) {
                current = joined;
            } else {
                lines.push(std::mem::replace(&mut current, w));
            }
        }
        lines.push(current);
        lines
    }

    /// Açgözlü bölmenin satır sayısıyla, satırları en eşit yapan kırılma yerleri.
    fn balanced(&self, text: &str) -> Vec<String> {
        let greedy = self.greedy(text);
        let n = greedy.len();
        if n < 2 {
            return greedy;
        }
        let (words, sep) = pieces(text);
        let m = words.len();
        let target = greedy.iter().map(|l| self.of(l)).sum::<f32>() / n as f32;
        // best[k][j]: ilk j parça k satırda; (ceza, önceki kırılma).
        let mut best = vec![vec![(f32::INFINITY, 0usize); m + 1]; n + 1];
        best[0][0].0 = 0.0;
        for k in 1..=n {
            for j in k..=m {
                let mut line = String::new();
                for i in (k - 1..j).rev() {
                    line = if line.is_empty() {
                        words[i].clone()
                    } else {
                        format!("{}{sep}{line}", words[i])
                    };
                    let w = self.of(&line);
                    if w > self.width {
                        break;
                    }
                    if best[k - 1][i].0.is_infinite() {
                        continue;
                    }
                    let off = (w - target) / self.width;
                    let cost = best[k - 1][i].0 + off * off + break_cost(&words, sep, j);
                    if cost < best[k][j].0 {
                        best[k][j] = (cost, i);
                    }
                }
            }
        }
        if best[n][m].0.is_infinite() {
            return greedy;
        }
        let mut lines = Vec::with_capacity(n);
        let mut j = m;
        for k in (1..=n).rev() {
            let i = best[k][j].1;
            lines.push(words[i..j].join(sep));
            j = i;
        }
        lines.reverse();
        lines
    }

    /// Tek başına sığmayan satır (dev sözcük) "…" ile kısalır.
    fn clip(&self, text: String) -> String {
        if self.fits(&text) {
            return text;
        }
        let mut chars: Vec<char> = text.chars().collect();
        while chars.len() > 1 {
            chars.pop();
            let cut: String = chars.iter().chain([&ELLIPSIS]).collect();
            if self.fits(&cut) {
                return cut;
            }
        }
        chars.iter().chain([&ELLIPSIS]).collect()
    }
}

/// `j`. parçadan önce kırmanın cezası (eksi: ödül).
fn break_cost(words: &[String], sep: &str, j: usize) -> f32 {
    if j >= words.len() {
        return 0.0;
    }
    let (Some(before), Some(after)) = (words[j - 1].chars().last(), words[j].chars().next()) else {
        return 0.0;
    };
    if !sep.is_empty() {
        return if ",.;:!?".contains(before) {
            -0.03
        } else {
            0.0
        };
    }
    if "、。".contains(before) {
        -0.12
    } else if is_hiragana(before) && is_kanji_or_katakana(after) {
        0.0
    } else {
        0.35
    }
}

/// Kutu ve yazı kuralları.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rules {
    pub width: f32,
    pub height: f32,
    pub max_px: f32,
    pub min_px: f32,
    pub weight: i32,
    /// Satır yüksekliği (em).
    pub line: f32,
    /// Söz satırları arasındaki ek boşluk (em).
    pub gap: f32,
}

impl Rules {
    pub fn new(width: f32, height: f32) -> Rules {
        Rules {
            width,
            height,
            max_px: LADDER[0],
            min_px: LADDER[LADDER.len() - 1],
            weight: 650,
            line: 1.14,
            gap: 0.46,
        }
    }
}

/// Yerleşen metin.
#[derive(Debug, Clone, PartialEq)]
pub struct Fitted {
    pub px: f32,
    pub weight: i32,
    /// Her söz satırının ekran satırları.
    pub lines: Vec<Vec<String>>,
    pub line_height: f32,
    pub gap: f32,
    pub height: f32,
    /// Kutuya hiçbir şey kesilmeden sığdı.
    pub fits: bool,
}

impl Fitted {
    fn measure_height(&mut self) {
        let rows: usize = self.lines.iter().map(Vec::len).sum();
        self.height =
            rows as f32 * self.line_height + self.lines.len().saturating_sub(1) as f32 * self.gap;
    }
}

/// Kart biriminin üçte birine (dışa aktarmada tam piksele) yuvarlar.
fn third(v: f32) -> f32 {
    (v * 3.0).round() / 3.0
}

/// `lines` için kutuya sığan en büyük yazı boyu; sığmazsa en küçük boydaki hâli (`fits` false).
pub fn fit(measure: &dyn Measure, lines: &[String], rules: &Rules) -> Fitted {
    let at = |px: f32| Line {
        measure,
        px,
        weight: rules.weight,
        width: rules.width,
    };
    let word = at(WORD_PX);
    let words: Vec<String> = lines.iter().flat_map(|l| pieces(l).0).collect();
    let huge_word = words.iter().any(|w| !word.fits(w));
    let max_px = if huge_word {
        rules.max_px.min(24.0)
    } else {
        rules.max_px
    };
    let mut last = None;
    for px in LADDER
        .into_iter()
        .filter(|p| *p <= max_px && *p >= rules.min_px)
    {
        let line = at(px);
        let rows: Vec<Vec<String>> = lines
            .iter()
            .map(|t| line.balanced(t).into_iter().map(|r| line.clip(r)).collect())
            .collect();
        let max_rows = if lines.len() > 2 { 4 } else { 6 };
        let calm = rows.iter().all(|r| r.len() <= max_rows);
        let whole = words.iter().all(|w| line.fits(w) || !word.fits(w));
        let mut f = Fitted {
            px,
            weight: rules.weight,
            lines: rows,
            line_height: third(px * rules.line),
            gap: third(px * rules.gap),
            height: 0.0,
            fits: false,
        };
        f.measure_height();
        f.fits = f.height <= rules.height && calm && whole;
        if f.fits {
            return f;
        }
        last = Some(f);
    }
    last.unwrap_or(Fitted {
        px: rules.min_px,
        weight: rules.weight,
        lines: Vec::new(),
        line_height: third(rules.min_px * rules.line),
        gap: 0.0,
        height: 0.0,
        fits: false,
    })
}

/// Merdivende olmayan sabit boyda metin: satırları dengeler, boy seçmez.
pub fn set(
    measure: &dyn Measure,
    text: &str,
    px: f32,
    weight: i32,
    width: f32,
    line: f32,
) -> Fitted {
    let l = Line {
        measure,
        px,
        weight,
        width,
    };
    let mut f = Fitted {
        px,
        weight,
        lines: vec![l.balanced(text).into_iter().map(|r| l.clip(r)).collect()],
        line_height: third(px * line),
        gap: 0.0,
        height: 0.0,
        fits: true,
    };
    f.measure_height();
    f
}

/// Son çare: en küçük yazıda da sığmayan metin tam sözcükte biter. En çok satır tutan söz
/// satırı (eşitlikte sonuncusu) birer satır kısalır, sonuna "…" gelir.
pub fn truncate(measure: &dyn Measure, mut f: Fitted, lines: &[String], rules: &Rules) -> Fitted {
    let gaps = lines.len().saturating_sub(1) as f32 * f.gap;
    let room = ((rules.height - gaps) / f.line_height + 1e-4)
        .floor()
        .max(0.0) as usize;
    let mut keep: Vec<usize> = f.lines.iter().map(Vec::len).collect();
    while keep.iter().sum::<usize>() > room {
        let top = keep.iter().copied().max().unwrap_or(0);
        if top < 2 {
            break;
        }
        if let Some(i) = keep.iter().rposition(|k| *k == top) {
            keep[i] -= 1;
        }
    }
    let line = Line {
        measure,
        px: f.px,
        weight: f.weight,
        width: rules.width,
    };
    for ((rows, keep), text) in f.lines.iter_mut().zip(keep).zip(lines) {
        if rows.len() <= keep {
            continue;
        }
        let (words, sep) = pieces(text);
        let first: usize = line
            .greedy(text)
            .iter()
            .take(keep)
            .map(|l| pieces(l).0.len())
            .sum();
        let shorter = (1..=first.min(words.len())).rev().find_map(|n| {
            let cut = words[..n].join(sep);
            let cut = cut
                .trim_end_matches(|c: char| c.is_whitespace() || ",.;:…–-、。".contains(c))
                .to_string()
                + "…";
            (line.greedy(&cut).len() <= keep).then(|| line.balanced(&cut))
        });
        match shorter {
            Some(s) => *rows = s.into_iter().map(|r| line.clip(r)).collect(),
            None => rows.truncate(keep),
        }
    }
    f.measure_height();
    f.fits = true;
    f
}

/// Metni en çok `max` karaktere indirir: son tam sözcükte biter, "…" öncesindeki noktalama
/// atılır. Tek sözcük sınırı aşıyorsa (ya da Japonca gibi boşluksuz metinde) karakterden kesilir.
pub fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max.saturating_sub(1)).collect();
    let ends_on_word = text[head.len()..].starts_with(char::is_whitespace);
    let cut = match head.rfind(char::is_whitespace) {
        Some(at) if !ends_on_word => &head[..at],
        _ => &head,
    };
    let cut = cut.trim_end_matches(|c: char| c.is_whitespace() || ",.;:…–-、。".contains(c));
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Her harf 0,5 em: sonuçlar elle hesaplanabilir.
    fn half(text: &str, px: f32, _w: i32) -> f32 {
        text.chars().count() as f32 * px * 0.5
    }

    fn own(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn joined(f: &Fitted, i: usize) -> String {
        f.lines[i].join(" ")
    }

    #[test]
    fn short_text_is_large_and_long_text_is_small() {
        let rules = Rules::new(304.0, 200.0);
        let big = fit(&half, &own(&["Gel"]), &rules);
        assert_eq!((big.px, big.fits), (60.0, true));
        let long = "Sokak lambaları tek tek sönerken senin mahallenden geçtim yine";
        let small = fit(&half, &own(&[long, long, long]), &rules);
        assert!(small.px < big.px);
        assert!(small.height <= 200.0 || !small.fits);
        assert_eq!(joined(&small, 0), long, "sözcük kaybolmaz");
    }

    #[test]
    fn lines_are_balanced_without_a_lonely_last_word() {
        let line = Line {
            measure: &half,
            px: 20.0,
            weight: 650,
            width: 200.0,
        };
        // Açgözlü bölme son satırda tek sözcük bırakır; dengeli bölme bırakmaz.
        let text = "bir iki üç dört beş altı";
        assert_eq!(line.greedy(text).last().unwrap(), "altı");
        let rows = line.balanced(text);
        assert_eq!(rows.len(), 2);
        assert!(rows[1].contains(' '), "{rows:?}");
        assert!(rows.iter().all(|r| line.fits(r)));
    }

    #[test]
    fn overflowing_text_ends_on_a_whole_word() {
        let source =
            "kar yağıyor, sokaklar bomboş, uzaktan bir tren sesi geliyor ve ben hâlâ buradayım";
        let lines = own(&[source, source, source]);
        let rules = Rules {
            min_px: 19.0,
            ..Rules::new(160.0, 150.0)
        };
        let f = fit(&half, &lines, &rules);
        assert!(!f.fits);
        let f = truncate(&half, f, &lines, &rules);
        assert!(f.fits && f.height <= 150.0 + 0.5, "{}", f.height);
        for i in 0..3 {
            let text = joined(&f, i);
            let Some(body) = text.strip_suffix('…') else {
                assert_eq!(text, source);
                continue;
            };
            assert!(source.starts_with(body), "{text}");
            assert!(!body.ends_with([',', '.', ' ']), "{text}");
            let next = source[body.len()..].chars().next().unwrap();
            assert!(!next.is_alphanumeric(), "sözcük ortasından kesildi: {text}");
        }
    }

    #[test]
    fn a_single_giant_word_is_clipped() {
        let lines = own(&["Donaudampfschifffahrtsgesellschaftskapitän"]);
        let f = fit(&half, &lines, &Rules::new(150.0, 100.0));
        assert!(f.fits && f.px <= 24.0);
        assert!(f.lines[0][0].ends_with('…'));
        assert!(half(&f.lines[0][0], f.px, 650) <= 150.0);
    }

    #[test]
    fn japanese_breaks_between_characters_but_not_before_marks() {
        let full = |t: &str, px: f32, _w: i32| t.chars().count() as f32 * px;
        let text = "窓の外を見ていた、遠い灯りが消えるまで。";
        let f = fit(&full, &own(&[text]), &Rules::new(130.0, 200.0));
        assert!(f.lines[0].len() > 1);
        assert_eq!(f.lines[0].concat(), text);
        for row in &f.lines[0] {
            assert!(!row.starts_with(['、', '。', 'っ', 'ー']), "{row}");
        }
    }

    #[test]
    fn empty_input_and_zero_boxes_do_not_panic() {
        assert!(fit(&half, &[], &Rules::new(100.0, 100.0)).fits);
        let lines = own(&["", "bir iki"]);
        let rules = Rules::new(0.0, 0.0);
        let f = fit(&half, &lines, &rules);
        let _ = truncate(&half, f, &lines, &rules);
    }

    #[test]
    fn average_widths_are_close_to_the_measured_font() {
        // Segoe UI Variable Display 650, 100 px: "Belki bu gece dönerim".
        let w = Average.width("Belki bu gece dönerim", 100.0, 650);
        assert!((850.0..1100.0).contains(&w), "{w}");
        assert!(Average.width("мимо шумных", 20.0, 650) > Average.width("nehir kıyısı", 20.0, 650));
        assert_eq!(Average.width("", 20.0, 650), 0.0);
    }

    #[test]
    fn shorten_never_cuts_inside_a_word() {
        assert_eq!(shorten("kısa satır", 120), "kısa satır");
        assert_eq!(shorten("bir iki üç dört", 9), "bir iki…");
        // Sınır tam sözcük sonuna denk gelirse sözcük kalır.
        assert_eq!(shorten("bir iki üç", 8), "bir iki…");
        assert_eq!(shorten("bir iki, üç dört", 10), "bir iki…");
        // Tek dev sözcük ya da boşluksuz metin karakterden kesilir.
        assert_eq!(shorten("aaaaaaaaaa", 5), "aaaa…");
        for max in 1..40 {
            assert!(
                shorten("Sokak lambaları tek tek sönerken", max)
                    .chars()
                    .count()
                    <= max.max(1)
            );
        }
    }
}
