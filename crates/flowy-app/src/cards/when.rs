//! Kartlardaki tarih, süre ve sayılar, arayüz diline göre.

use crate::i18n::{active, mark, t, tf, tn};

/// Adlar tek dizgededir: "Ara" gibi kısaltmalar kataloğun başka metinleriyle karışmaz.
const MONTHS: &str =
    mark("Ocak Şubat Mart Nisan Mayıs Haziran Temmuz Ağustos Eylül Ekim Kasım Aralık");
const MONTHS_SHORT: &str = mark("Oca Şub Mar Nis May Haz Tem Ağu Eyl Eki Kas Ara");
const WEEKDAYS_SHORT: &str = mark("Pzt Sal Çar Per Cum Cmt Paz");

fn pick(list: &str, i: usize) -> String {
    t(list)
        .split_whitespace()
        .nth(i)
        .unwrap_or_default()
        .to_string()
}

/// Ay adı (0 ocak), tek başına ya da başlıkta.
pub fn month(m: usize) -> String {
    pick(MONTHS, m)
}

pub fn month_short(m: usize) -> String {
    pick(MONTHS_SHORT, m)
}

/// Ayın tek harflik adı; adı sayıyla başlayan dillerde sayının tamamı.
pub fn month_letter(m: usize) -> String {
    let name = month(m);
    let digits: String = name.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        name.chars().take(1).collect()
    } else {
        digits
    }
}

/// Gün adının kısası (0 pazartesi).
pub fn weekday(d: usize) -> String {
    pick(WEEKDAYS_SHORT, d)
}

/// Ay adının tarih içindeki hâli.
fn month_in_date(m: usize) -> String {
    let name = month(m);
    match active() {
        "es" | "fr" | "pt-BR" => name.to_lowercase(),
        // Rusçada tarihte ay adı iyelik biçimindedir: март → марта, июль → июля.
        "ru" => {
            let mut s = name.to_lowercase();
            if s.ends_with(['ь', 'й']) {
                s.pop();
                s.push('я');
            } else {
                s.push('а');
            }
            s
        }
        _ => name,
    }
}

/// Yılın günü: ay (0 ocak) ve ayın günü (1'den).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Date {
    pub month: usize,
    pub day: u32,
}

pub fn date(d: Date) -> String {
    tf(
        "{day} {month}",
        &[("day", &d.day), ("month", &month_in_date(d.month))],
    )
}

/// "14 – 20 Aralık" ya da "29 Haziran – 5 Temmuz".
pub fn span(a: Date, b: Date) -> String {
    if a.month == b.month {
        tf(
            "{from} – {to} {month}",
            &[
                ("from", &a.day),
                ("to", &b.day),
                ("month", &month_in_date(b.month)),
            ],
        )
    } else {
        between(a, b)
    }
}

/// Aynı ayda bile iki ucu tam yazılan aralık.
pub fn between(a: Date, b: Date) -> String {
    format!("{} – {}", date(a), date(b))
}

/// "Temmuz 2026"
pub fn month_year(m: usize, year: i32) -> String {
    tf("{month} {year}", &[("month", &month(m)), ("year", &year)])
}

/// Unix gününün takvimi: yıl, ay (0 ocak), ayın günü.
fn civil(days: i64) -> (i64, usize, i64) {
    // Howard Hinnant'ın civil_from_days algoritması.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 2 } else { mp - 10 };
    (
        yoe + era * 400 + i64::from(month < 2),
        month as usize,
        doy - (153 * mp + 2) / 5 + 1,
    )
}

/// Listeye eklenme zamanı: yakın günler sözle, dört haftadan eskisi tarihle ("12 Ara 2026").
/// Zamanlar unix saniyesi; `offset_min` yerel saatin UTC farkı.
pub fn added(at: i64, now: i64, offset_min: i32) -> String {
    let day = |secs: i64| (secs + i64::from(offset_min) * 60).div_euclid(86_400);
    match day(now) - day(at) {
        // Saati ileri alınmış cihazdan kalan kayıt da bugün sayılır.
        i64::MIN..=0 => t("Bugün").to_string(),
        1 => t("Dün").to_string(),
        n @ 2..=6 => tn("{n} gün önce", n as usize),
        n @ 7..=27 => tn("{n} hafta önce", (n / 7) as usize),
        _ => {
            let (year, month, day) = civil(day(at));
            tf(
                "{day} {month} {year}",
                &[
                    ("day", &day),
                    ("month", &month_short(month)),
                    ("year", &year),
                ],
            )
        }
    }
}

/// Binlik ayraçlı sayı.
pub fn number(n: u64) -> String {
    let sep = match active() {
        "en" | "ja" => ',',
        "fr" => '\u{202f}',
        "ru" => '\u{a0}',
        _ => '.',
    };
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

/// Çoğulu doğru metindeki sayıyı binlik ayraçlı yazar.
fn grouped(text: String, n: u64) -> String {
    text.replacen(&n.to_string(), &number(n), 1)
}

pub fn times(n: u64) -> String {
    grouped(tn("{n} kez", n as usize), n)
}

pub fn songs(n: u64) -> String {
    grouped(tn("{n} şarkı", n as usize), n)
}

pub fn days(n: u64) -> String {
    grouped(tn("{n} gün", n as usize), n)
}

/// Toplam dinleme: iki saatten azı dakika, fazlası en yakın saat. (sayı, birimli metin)
pub fn total(minutes: u64) -> (u64, String) {
    if minutes < 120 {
        let text = tn("{n} dakika", minutes as usize);
        (minutes, grouped(text, minutes))
    } else {
        let h = (minutes + 30) / 60;
        (h, grouped(tn("{n} saat", h as usize), h))
    }
}

/// [`total`]'in kartta ayrı yazılan iki parçası: sayı ve birim.
pub fn total_parts(minutes: u64) -> (String, String) {
    let (n, text) = total(minutes);
    let n = number(n);
    let unit = text.replacen(&n, "", 1).trim().to_string();
    (n, unit)
}

/// "5 sa 12 dk", bir saatten azsa "42 dk".
pub fn length(minutes: u64) -> String {
    if minutes >= 60 {
        tf(
            "{h} sa {m} dk",
            &[("h", &number(minutes / 60)), ("m", &(minutes % 60))],
        )
    } else {
        tf("{n} dk", &[("n", &minutes)])
    }
}

/// Günün saati: "22.00".
pub fn hour(h: usize) -> String {
    tf("{hour}.00", &[("hour", &format!("{h:02}"))])
}

/// Yüzde ile yanındaki sözcük ayrı satırlara düşmesin.
pub fn keep_percent(text: &str) -> String {
    let words: Vec<&str> = text.split(' ').collect();
    let mut out = String::new();
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            let glued = words[i - 1].contains('%') || w.starts_with("% ") || *w == "%";
            out.push(if glued { '\u{a0}' } else { ' ' });
        }
        out.push_str(w);
    }
    out
}

/// Ayın gün sayısı (0 ocak).
pub fn month_days(year: i32, month: usize) -> u32 {
    match month {
        1 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        1 => 28,
        3 | 5 | 8 | 10 => 30,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turkish_dates_numbers_and_lengths() {
        let d = |month, day| Date { month, day };
        assert_eq!(date(d(2, 14)), "14 Mart");
        assert_eq!(span(d(11, 14), d(11, 20)), "14 – 20 Aralık");
        assert_eq!(span(d(5, 29), d(6, 5)), "29 Haziran – 5 Temmuz");
        assert_eq!(between(d(0, 13), d(0, 20)), "13 Ocak – 20 Ocak");
        assert_eq!(month_year(6, 2026), "Temmuz 2026");
        assert_eq!(
            (month_letter(1), month_short(11)),
            ("Ş".into(), "Ara".into())
        );
        assert_eq!(weekday(6), "Paz");
        assert_eq!(number(1_234_567), "1.234.567");
        assert_eq!((number(999), number(1000)), ("999".into(), "1.000".into()));
        // Birim yuvarlaması: 119 dakika dakikadır, 209 dakika "3 saat" olur.
        assert_eq!(total(119).1, "119 dakika");
        assert_eq!(total(209).1, "3 saat");
        assert_eq!(total_parts(63_540), ("1.059".into(), "saat".into()));
        assert_eq!(length(312), "5 sa 12 dk");
        assert_eq!(length(42), "42 dk");
        assert_eq!(hour(4), "04.00");
        assert_eq!(
            keep_percent("Dinlemenin %18 kadarı onunla"),
            "Dinlemenin %18\u{a0}kadarı onunla"
        );
        assert_eq!((month_days(2028, 1), month_days(2100, 1)), (29, 28));
    }

    #[test]
    fn added_dates_are_words_for_four_weeks_then_a_date() {
        // 1 Ocak 2027 00.30, UTC+3.
        let now = 1_798_752_600;
        let ago = |days: i64| added(now - days * 86_400, now, 180);
        assert_eq!(added(now + 9_999, now, 180), "Bugün");
        assert_eq!((ago(0), ago(1)), ("Bugün".into(), "Dün".into()));
        // Bir saat önce ama yerel saatle dün.
        assert_eq!(added(now - 3_600, now, 180), "Dün");
        assert_eq!((ago(3), ago(6)), ("3 gün önce".into(), "6 gün önce".into()));
        assert_eq!(
            (ago(7), ago(27)),
            ("1 hafta önce".into(), "3 hafta önce".into())
        );
        assert_eq!(ago(28), "4 Ara 2026");
        assert_eq!(ago(366), "31 Ara 2025");
        assert_eq!(civil(0), (1970, 0, 1));
        assert_eq!(civil(11_016), (2000, 1, 29));
    }
}
