//! Tanılama: dönen dosya günlüğü, çökme (panik) raporu, arayüz donma bekçisi ve rapor dosyaları.
//!
//! - Günlük: `logs/flowy.log`, en çok 2 MB; dolunca `flowy.1.log`, `flowy.2.log` olarak döner
//!   (toplam 3 dosya). Satırlar zaman damgalıdır (UTC). Yazma hiçbir zaman çağıranı bekletmez:
//!   satır sınırlı bir kanala bırakılır, kanal doluysa atılır.
//! - Maskeleme: kullanıcı klasörü `%USERPROFILE%` olur, `\Users\<ad>` kalıpları ve belirteç,
//!   çerez, parola gibi değerler `<gizli>` olur. Rapora ve sunucuya da aynı maske uygulanır.
//! - Panik kancası: `logs/crash-<zaman>.txt` (sürüm, Windows yapısı, ileti, yığın, son 200 satır).
//! - Donma bekçisi: arayüz 500 ms'de bir kalp atışı bırakır; 5 sn atış yoksa
//!   `logs/hang-<zaman>.txt` (son satırlar, oyun modu durumu, son arayüz eylemi) ve oturum başına
//!   en çok bir küçük döküm (`hang-<zaman>.dmp`, MiniDumpNormal, boyut sınırlı, yalnız yerel).
//! - Raporlar: gönderilmemiş `crash-*.txt` / `hang-*.txt` bir sonraki açılışta sorulur. Gönderilen
//!   `*.gonderildi.txt`, gönderilmeyen `*.gonderilmedi.txt` olur; en çok 20 rapor tutulur.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Tek günlük dosyasının en büyük boyutu.
pub const LOG_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Toplam günlük dosyası sayısı (`flowy.log` + 2 eski).
pub const LOG_FILES: usize = 3;
/// Bellekte tutulan ve rapora eklenen son satır sayısı.
pub const RING_LINES: usize = 200;
/// Saklanan en çok rapor dosyası (`.txt`).
pub const MAX_REPORTS: usize = 20;
/// Kalp atışı aralığı ve donma eşiği.
pub const BEAT_EVERY: Duration = Duration::from_millis(500);
pub const HANG_AFTER: Duration = Duration::from_secs(5);
/// Döküm dosyasının üst sınırı (aşarsa silinir) ve saklanan döküm sayısı.
pub const DUMP_MAX_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_DUMPS: usize = 2;
/// Günlük kanalının kapasitesi (dolunca yeni satırlar atılır).
const QUEUE: usize = 1024;
const LINE_MAX: usize = 2000;

struct Sink {
    dir: PathBuf,
    tx: SyncSender<String>,
}

static SINK: OnceLock<Sink> = OnceLock::new();
static RING: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static GAME_STATE: Mutex<String> = Mutex::new(String::new());
static LAST_ACTION: Mutex<&'static str> = Mutex::new("-");
static INFO: OnceLock<Info> = OnceLock::new();

/// Rapora yazılan sabit bilgiler.
#[derive(Debug, Clone, Default)]
struct Info {
    version: String,
    os: String,
    profile: Option<String>,
}

/// Günlüğü kurar: klasörü oluşturur ve yazıcı iş parçacığını başlatır. Bir kez çağrılır;
/// ikinci çağrı yok sayılır. Klasör yazılamıyorsa günlük yalnız bellekte tutulur.
pub fn init(dir: &Path, version: &str) {
    let _ = INFO.set(Info {
        version: version.to_string(),
        os: os_build(),
        profile: std::env::var("USERPROFILE").ok().filter(|p| p.len() > 3),
    });
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let (tx, rx) = sync_channel::<String>(QUEUE);
    let writer_dir = dir.to_path_buf();
    if std::thread::Builder::new()
        .name("flowy-gunluk".into())
        .spawn(move || writer(&writer_dir, &rx))
        .is_ok()
    {
        let _ = SINK.set(Sink {
            dir: dir.to_path_buf(),
            tx,
        });
    }
}

/// Günlük klasörü (kurulduysa).
pub fn dir() -> Option<&'static Path> {
    SINK.get().map(|s| s.dir.as_path())
}

fn info() -> Info {
    INFO.get_or_init(|| Info {
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: os_build(),
        profile: std::env::var("USERPROFILE").ok().filter(|p| p.len() > 3),
    })
    .clone()
}

/// Bir satır kaydeder (maskelenir, zaman damgası eklenir). Hiçbir zaman beklemez.
pub fn log(tag: &str, msg: impl std::fmt::Display) {
    let mut text = msg.to_string();
    if text.len() > LINE_MAX {
        let cut = floor_char(&text, LINE_MAX);
        text.truncate(cut);
        text.push('…');
    }
    let line = format!(
        "{} [{tag}] {}",
        timestamp(SystemTime::now()),
        redact(&text, info().profile.as_deref())
    );
    if cfg!(debug_assertions) && !STDERR_CAPTURED.load(Ordering::Relaxed) {
        eprintln!("{line}");
    }
    push_ring(&line);
    if let Some(sink) = SINK.get()
        && let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = sink.tx.try_send(line)
    {
        // Atıldı: günlük hiçbir zaman çağıranı bekletmez.
    }
}

fn push_ring(line: &str) {
    // Kilit tutuluyorsa (ör. panik kilidin içinde) satır halkaya eklenmez; beklenmez.
    if let Ok(mut r) = RING.try_lock() {
        if r.len() >= RING_LINES {
            r.pop_front();
        }
        r.push_back(line.to_string());
    }
}

/// Son günlük satırları (en eskisi önce).
pub fn tail() -> Vec<String> {
    match RING.try_lock() {
        Ok(r) => r.iter().cloned().collect(),
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().iter().cloned().collect(),
        Err(std::sync::TryLockError::WouldBlock) => Vec::new(),
    }
}

/// Oyun modunun şu anki durumu (donma raporuna yazılır).
pub fn set_game_state(state: String) {
    if let Ok(mut g) = GAME_STATE.try_lock() {
        *g = state;
    }
}

fn game_state() -> String {
    GAME_STATE
        .try_lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| "?".into())
}

/// Arayüz iş parçacığının son yaptığı iş (donma raporuna yazılır). Sabit bir etiket olmalı.
pub fn note_action(label: &'static str) {
    if let Ok(mut a) = LAST_ACTION.try_lock() {
        *a = label;
    }
}

fn last_action() -> &'static str {
    LAST_ACTION.try_lock().map(|a| *a).unwrap_or("?")
}

fn writer(dir: &Path, rx: &Receiver<String>) {
    let path = dir.join("flowy.log");
    let mut file = open_append(&path);
    let mut size = std::fs::metadata(&path).map_or(0, |m| m.len());
    while let Ok(line) = rx.recv() {
        let bytes = line.len() as u64 + 2;
        if size + bytes > LOG_MAX_BYTES {
            drop(file.take());
            rotate(dir);
            file = open_append(&path);
            size = 0;
        }
        if let Some(f) = file.as_mut()
            && f.write_all(line.as_bytes())
                .and_then(|()| f.write_all(b"\r\n"))
                .is_ok()
        {
            size += bytes;
        }
    }
}

fn open_append(path: &Path) -> Option<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
}

/// `flowy.log` → `flowy.1.log` → `flowy.2.log`; en eskisi silinir.
pub fn rotate(dir: &Path) {
    let name = |i: usize| {
        if i == 0 {
            dir.join("flowy.log")
        } else {
            dir.join(format!("flowy.{i}.log"))
        }
    };
    let _ = std::fs::remove_file(name(LOG_FILES - 1));
    for i in (0..LOG_FILES - 1).rev() {
        let _ = std::fs::rename(name(i), name(i + 1));
    }
}

// --- Maskeleme ---

/// Gizli sayılan anahtar adları (küçük harf): ardından gelen değer maskelenir.
const SECRET_KEYS: &[&str] = &[
    "access_token",
    "refresh_token",
    "id_token",
    "token",
    "api_key",
    "apikey",
    "key",
    "password",
    "passwd",
    "secret",
    "cookie",
    "set-cookie",
    "authorization",
    "bearer",
    "sapisid",
    "__secure-3psid",
    "session",
    "sid",
    "visitor_data",
    "account_id",
    "hesap",
];

/// Kullanıcı klasörünü `%USERPROFILE%` ile, diğer `Users\<ad>` kalıplarını `<kullanıcı>` ile ve
/// gizli anahtarların değerlerini `<gizli>` ile değiştirir.
pub fn redact(text: &str, profile: Option<&str>) -> String {
    let mut s = text.to_string();
    if let Some(p) = profile {
        let p = p.trim_end_matches(['\\', '/']);
        for variant in [p.to_string(), p.replace('\\', "/"), p.replace('\\', "\\\\")] {
            s = replace_ci(&s, &variant, "%USERPROFILE%");
        }
    }
    s = mask_users(&s);
    mask_secrets(&s)
}

fn replace_ci(s: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return s.to_string();
    }
    let lower = s.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while let Some(pos) = lower[i..].find(&n) {
        let at = i + pos;
        out.push_str(&s[i..at]);
        out.push_str(with);
        i = at + n.len();
    }
    out.push_str(&s[i..]);
    out
}

/// `\Users\ad`, `/Users/ad` ve `\\Users\\ad` → `<kullanıcı>`.
fn mask_users(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let bytes = s.as_bytes();
    while i < s.len() {
        let rest = &lower[i..];
        let sep_len = if rest.starts_with("\\\\users\\\\") {
            9
        } else if rest.starts_with("\\users\\") || rest.starts_with("/users/") {
            7
        } else {
            0
        };
        if sep_len > 0 {
            out.push_str(&s[i..i + sep_len]);
            let mut j = i + sep_len;
            while j < s.len() && !matches!(bytes[j], b'\\' | b'/' | b'"' | b'\'' | b' ' | b'\n') {
                j += 1;
            }
            let name = &lower[i + sep_len..j];
            if matches!(name, "public" | "default" | "all users") || name.is_empty() {
                out.push_str(&s[i + sep_len..j]);
            } else {
                out.push_str("<kullanıcı>");
            }
            i = j;
        } else {
            let ch = s[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn mask_secrets(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    'outer: while i < s.len() {
        let word_start = i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_';
        if word_start {
            for key in SECRET_KEYS {
                if !lower[i..].starts_with(key) {
                    continue;
                }
                let mut j = i + key.len();
                // Anahtar tam sözcük olmalı ("keyboard" değil).
                if j < s.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                    continue;
                }
                let key_end = j;
                while j < s.len() && matches!(bytes[j], b'"' | b'\'' | b' ') {
                    j += 1;
                }
                let bearer = *key == "bearer";
                if !bearer {
                    if j < s.len() && matches!(bytes[j], b'=' | b':') {
                        j += 1;
                    } else {
                        continue;
                    }
                    while j < s.len() && matches!(bytes[j], b'"' | b'\'' | b' ') {
                        j += 1;
                    }
                    // "Authorization: Bearer <değer>": şema adı atlanır, değer maskelenir.
                    for scheme in ["bearer ", "basic "] {
                        if lower[j..].starts_with(scheme) {
                            j += scheme.len();
                        }
                    }
                }
                let value_start = j;
                // Çerez ve yetki başlıklarının tamamı (birden çok değer) satır sonuna kadar.
                let whole_line = matches!(*key, "cookie" | "set-cookie" | "authorization");
                while j < s.len()
                    && !(whole_line && matches!(bytes[j], b'\n' | b'\r'))
                    && (whole_line
                        || !matches!(
                            bytes[j],
                            b'"' | b'\'' | b' ' | b'&' | b';' | b',' | b'\n' | b'\r' | b'}' | b')'
                        ))
                {
                    j += 1;
                }
                if j == value_start {
                    continue;
                }
                out.push_str(&s[i..value_start]);
                let _ = key_end;
                out.push_str("<gizli>");
                i = j;
                continue 'outer;
            }
        }
        let ch = s[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn floor_char(s: &str, max: usize) -> usize {
    let mut cut = max.min(s.len());
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    cut
}

// --- Zaman ---

/// `2026-12-12T21:05:09.123Z`.
pub fn timestamp(t: SystemTime) -> String {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let (y, m, day, hh, mm, ss) = civil(d.as_secs());
    format!(
        "{y:04}-{m:02}-{day:02}T{hh:02}:{mm:02}:{ss:02}.{:03}Z",
        d.subsec_millis()
    )
}

/// Dosya adı için: `20261212-210509-123`.
pub fn file_stamp(t: SystemTime) -> String {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let (y, m, day, hh, mm, ss) = civil(d.as_secs());
    format!(
        "{y:04}{m:02}{day:02}-{hh:02}{mm:02}{ss:02}-{:03}",
        d.subsec_millis()
    )
}

/// Unix saniyesinden UTC takvim tarihi (Howard Hinnant'ın algoritması).
fn civil(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        (rem % 3600 / 60) as u32,
        (rem % 60) as u32,
    )
}

// --- Raporlar ---

/// Rapor türü.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Panik.
    Crash,
    /// Arayüz donması.
    Hang,
}

impl Kind {
    /// Dosya adı öneki.
    pub fn prefix(self) -> &'static str {
        match self {
            Kind::Crash => "crash",
            Kind::Hang => "hang",
        }
    }

    /// Sunucuya giden tür.
    pub fn wire(self) -> &'static str {
        match self {
            Kind::Crash => "cokme",
            Kind::Hang => "donma",
        }
    }

    fn parse(s: &str) -> Option<Kind> {
        match s {
            "cokme" => Some(Kind::Crash),
            "donma" => Some(Kind::Hang),
            _ => None,
        }
    }
}

/// Rapor içeriği (dosyaya yazılan ve sunucuya giden alanlar).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub kind: Kind,
    pub version: String,
    pub os: String,
    pub message: String,
    pub backtrace: String,
    pub log_tail: String,
}

const SEC_MESSAGE: &str = "=== ileti ===";
const SEC_BACKTRACE: &str = "=== yığın ===";
const SEC_LOG: &str = "=== son günlük ===";

impl Report {
    /// Okunabilir metin (kullanıcı "Raporu göster" ile açar; gönderilen bu alanlardır).
    pub fn to_text(&self, extra: &[(&str, String)]) -> String {
        let mut t = String::new();
        let _ = writeln!(t, "Flowy {} raporu", self.kind.wire());
        let _ = writeln!(t, "tür: {}", self.kind.wire());
        let _ = writeln!(t, "sürüm: {}", self.version);
        let _ = writeln!(t, "os: {}", self.os);
        for (k, v) in extra {
            let _ = writeln!(t, "{k}: {}", v.replace('\n', " "));
        }
        let _ = writeln!(t, "{SEC_MESSAGE}\n{}", self.message.trim_end());
        let _ = writeln!(t, "{SEC_BACKTRACE}\n{}", self.backtrace.trim_end());
        let _ = writeln!(t, "{SEC_LOG}\n{}", self.log_tail.trim_end());
        t
    }

    pub fn parse(text: &str) -> Option<Report> {
        let mut kind = None;
        let mut version = String::new();
        let mut os = String::new();
        let mut section: Option<&str> = None;
        let (mut message, mut backtrace, mut log_tail) =
            (String::new(), String::new(), String::new());
        for line in text.lines() {
            match line {
                SEC_MESSAGE | SEC_BACKTRACE | SEC_LOG => {
                    section = Some(line);
                    continue;
                }
                _ => {}
            }
            match section {
                None => {
                    if let Some(v) = line.strip_prefix("tür: ") {
                        kind = Kind::parse(v.trim());
                    } else if let Some(v) = line.strip_prefix("sürüm: ") {
                        version = v.trim().to_string();
                    } else if let Some(v) = line.strip_prefix("os: ") {
                        os = v.trim().to_string();
                    }
                }
                Some(sec) => {
                    let buf = match sec {
                        SEC_MESSAGE => &mut message,
                        SEC_BACKTRACE => &mut backtrace,
                        _ => &mut log_tail,
                    };
                    buf.push_str(line);
                    buf.push('\n');
                }
            }
        }
        Some(Report {
            kind: kind?,
            version,
            os,
            message: message.trim_end().to_string(),
            backtrace: backtrace.trim_end().to_string(),
            log_tail: log_tail.trim_end().to_string(),
        })
    }
}

/// Raporu `dir` içine `<önek>-<zaman>.txt` olarak yazar ve eski raporları budar.
pub fn write_report(dir: &Path, report: &Report, extra: &[(&str, String)]) -> Option<PathBuf> {
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!(
        "{}-{}.txt",
        report.kind.prefix(),
        file_stamp(SystemTime::now())
    ));
    std::fs::write(&path, report.to_text(extra)).ok()?;
    prune_reports(dir, MAX_REPORTS);
    Some(path)
}

/// Rapor dosyası mı (`crash-*.txt` / `hang-*.txt`); gönderilmemişse `true` ikinci değer.
fn report_state(name: &str) -> Option<bool> {
    if !(name.starts_with("crash-") || name.starts_with("hang-")) || !name.ends_with(".txt") {
        return None;
    }
    let handled = name.ends_with(".gonderildi.txt") || name.ends_with(".gonderilmedi.txt");
    Some(!handled)
}

/// Gönderilmemiş raporlar (eskiden yeniye).
pub fn pending_reports(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .and_then(report_state)
                == Some(true)
        })
        .collect();
    v.sort();
    v
}

/// Raporu gönderildi ya da gönderilmeyecek olarak işaretler (yeniden adlandırır).
pub fn mark_report(path: &Path, sent: bool) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    if report_state(name) != Some(true) {
        return None;
    }
    let stem = name.strip_suffix(".txt")?;
    let suffix = if sent { "gonderildi" } else { "gonderilmedi" };
    let to = path.with_file_name(format!("{stem}.{suffix}.txt"));
    std::fs::rename(path, &to).ok()?;
    Some(to)
}

/// En çok `keep` rapor dosyası tutar (en eskiler silinir).
pub fn prune_reports(dir: &Path, keep: usize) {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .and_then(report_state)
                .is_some()
        })
        .collect();
    // Ad zaman damgasıyla sıralanır; önek farkı için yalnız damga kısmına bakılır.
    v.sort_by_key(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.split_once('-').map_or(n, |(_, r)| r).to_string())
    });
    while v.len() > keep {
        let _ = std::fs::remove_file(v.remove(0));
    }
}

fn tail_text() -> String {
    tail().join("\n")
}

// --- Panik kancası ---

static IN_HOOK: AtomicBool = AtomicBool::new(false);
/// Oturum başına en çok bu kadar çökme ve donma dosyası yazılır (`catch_unwind` ile yutulan
/// ve tekrar eden bir panik klasörü doldurmasın).
pub const MAX_REPORTS_PER_SESSION: usize = 3;
static CRASHES_WRITTEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static HANGS_WRITTEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Panik kancası: önce `logs/crash-<zaman>.txt` yazar, sonra önceki kancayı çağırır. Yığın her
/// zaman yakalanır (`RUST_BACKTRACE` gerekmez). `dir` verilmezse `init` klasörü kullanılır.
pub fn install_panic_hook(dir: Option<PathBuf>) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Kanca içinde yeniden panik olursa ikinci rapor yazılmaz.
        if !IN_HOOK.swap(true, Ordering::AcqRel) {
            let payload = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "(ileti yok)".into());
            let at = info
                .location()
                .map(|l| format!("{}:{}", l.file(), l.line()))
                .unwrap_or_else(|| "?".into());
            let thread = std::thread::current().name().unwrap_or("adsız").to_string();
            let message = format!("{payload}\nkonum: {at}\niş parçacığı: {thread}");
            log("panik", format!("beklenmeyen hata ({at}, {thread})"));
            if CRASHES_WRITTEN.fetch_add(1, Ordering::AcqRel) < MAX_REPORTS_PER_SESSION {
                // Sembol yoksa (dağıtım derlemesi) yığın `<unknown>` olur: ham çerçeveler
                // modül+uzaklık olarak, modül tabanıyla birlikte gönderilen metne eklenir.
                let bt = format!(
                    "modül tabanı: {}\n--- ham çerçeveler (modül+uzaklık) ---\n{}--- yığın ---\n{:#}",
                    module_base(),
                    raw_frames(),
                    std::backtrace::Backtrace::force_capture()
                );
                if let Some(dir) = dir.clone().or_else(|| self::dir().map(Path::to_path_buf)) {
                    let _ = write_crash(&dir, &message, &bt);
                }
            }
            IN_HOOK.store(false, Ordering::Release);
        }
        if cfg!(debug_assertions) {
            previous(info);
        }
    }));
}

/// Çökme raporunu yazar (panik kancası ve kanıt testi).
pub fn write_crash(dir: &Path, message: &str, backtrace: &str) -> Option<PathBuf> {
    let i = info();
    let profile = i.profile.as_deref();
    let report = Report {
        kind: Kind::Crash,
        version: i.version.clone(),
        os: i.os.clone(),
        message: redact(message, profile),
        backtrace: redact(backtrace, profile),
        log_tail: tail_text(),
    };
    write_report(
        dir,
        &report,
        &[
            ("zaman", timestamp(SystemTime::now())),
            ("modül tabanı", module_base()),
        ],
    )
}

// --- Donma bekçisi ---

static START: OnceLock<Instant> = OnceLock::new();
/// Son kalp atışı (`START`tan ms; 0: henüz atış yok).
static BEAT: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    let start = *START.get_or_init(Instant::now);
    (start.elapsed().as_millis() as u64).max(1)
}

/// Arayüz iş parçacığı çağırır (500 ms'de bir).
pub fn beat() {
    BEAT.store(now_ms(), Ordering::Relaxed);
}

/// Bekçiyi bir sonraki atışa kadar susturur (olay döngüsü bitti, kapanış işleri sürüyor).
pub fn disarm() {
    BEAT.store(0, Ordering::Relaxed);
}

/// Bekçinin kararı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Ok,
    /// Eşik aşıldı: rapor yazılmalı (her duraklama için bir kez).
    Hang {
        stalled_ms: u64,
    },
}

/// Saf bekçi mantığı: ilk atıştan sonra kurulur, her duraklama için tek rapor verir; bekçinin
/// kendi uyanmaları arasında beklenenden çok uzun boşluk varsa (uyku/hazırda bekleme) sayaç
/// sıfırlanır, rapor verilmez.
#[derive(Debug, Clone, Default)]
pub struct Watch {
    last_tick: Option<u64>,
    ignore_before: u64,
    reported_beat: Option<u64>,
}

impl Watch {
    pub fn check(&mut self, now: u64, beat: u64, threshold: u64, poll: u64) -> Verdict {
        let prev = self.last_tick.replace(now);
        if beat == 0 {
            return Verdict::Ok;
        }
        if let Some(prev) = prev
            && now.saturating_sub(prev) > poll * 3 + 1000
        {
            self.ignore_before = now;
        }
        let since = beat.max(self.ignore_before);
        let stalled = now.saturating_sub(since);
        if stalled < threshold {
            return Verdict::Ok;
        }
        if self.reported_beat == Some(beat) {
            return Verdict::Ok;
        }
        self.reported_beat = Some(beat);
        Verdict::Hang {
            stalled_ms: now.saturating_sub(beat),
        }
    }
}

impl Watch {
    /// Son rapor geri alınır: aynı duraklama sonraki turda yeniden değerlendirilir.
    pub fn forgive(&mut self) {
        self.reported_beat = None;
    }
}

static UI_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Ana pencerenin tutamağı (donma doğrulaması için).
pub fn set_ui_window(hwnd: isize) {
    UI_HWND.store(hwnd, Ordering::Relaxed);
}

/// Ana pencere `WM_NULL`a 500 ms içinde yanıt veriyor mu. Pencere bilinmiyorsa `false`.
#[cfg(windows)]
fn ui_window_responds() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_NULL,
    };
    let h = UI_HWND.load(Ordering::Relaxed);
    if h == 0 {
        return false;
    }
    let mut result = 0usize;
    // SAFETY: yalnız boş ileti; pencere kapanmışsa çağrı hata döner.
    let r = unsafe {
        SendMessageTimeoutW(
            h as windows_sys::Win32::Foundation::HWND,
            WM_NULL,
            0,
            0,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            500,
            &mut result,
        )
    };
    r != 0
}

#[cfg(not(windows))]
fn ui_window_responds() -> bool {
    false
}

/// Bekçi ayarları (testlerde kısaltılır).
#[derive(Debug, Clone)]
pub struct WatchdogConfig {
    pub dir: PathBuf,
    pub threshold: Duration,
    pub poll: Duration,
    /// Küçük döküm yazılsın mı (oturum başına en çok bir).
    pub minidump: bool,
}

static DUMPED: AtomicBool = AtomicBool::new(false);

/// Bekçi iş parçacığını başlatır. Kalp atışı `beat` ile gelir.
pub fn start_watchdog(cfg: WatchdogConfig) -> bool {
    std::thread::Builder::new()
        .name("flowy-bekci".into())
        .spawn(move || {
            raise_thread_priority();
            let mut watch = Watch::default();
            loop {
                std::thread::sleep(cfg.poll);
                let verdict = watch.check(
                    now_ms(),
                    BEAT.load(Ordering::Relaxed),
                    cfg.threshold.as_millis() as u64,
                    cfg.poll.as_millis() as u64,
                );
                if let Verdict::Hang { stalled_ms } = verdict {
                    // Arayüz iş parçacığı iletileri işliyorsa (pencere sürükleme ya da tepsi
                    // menüsü gibi bir kip döngüsü) donma sayılmaz; bir sonraki turda yeniden
                    // bakılır.
                    if ui_window_responds() {
                        watch.forgive();
                    } else {
                        let _ = write_hang(&cfg.dir, stalled_ms, cfg.minidump);
                    }
                }
            }
        })
        .is_ok()
}

/// Donma raporunu (ve izin varsa oturumun tek dökümünü) yazar. Önce metin, sonra döküm.
pub fn write_hang(dir: &Path, stalled_ms: u64, minidump: bool) -> Option<PathBuf> {
    if HANGS_WRITTEN.fetch_add(1, Ordering::AcqRel) >= MAX_REPORTS_PER_SESSION {
        log(
            "bekçi",
            format!("arayüz {stalled_ms} ms yanıt vermedi (rapor sınırı doldu)"),
        );
        return None;
    }
    let i = info();
    log("bekçi", format!("arayüz {stalled_ms} ms yanıt vermedi"));
    let report = Report {
        kind: Kind::Hang,
        version: i.version.clone(),
        os: i.os.clone(),
        message: format!(
            "arayüz iş parçacığı {stalled_ms} ms yanıt vermedi\noyun modu: {}\nson arayüz eylemi: {}",
            game_state(),
            last_action()
        ),
        backtrace: String::new(),
        log_tail: tail_text(),
    };
    let path = write_report(
        dir,
        &report,
        &[
            ("zaman", timestamp(SystemTime::now())),
            ("modül tabanı", module_base()),
        ],
    )?;
    if minidump && !DUMPED.swap(true, Ordering::AcqRel) {
        // Önce geçici adla yazılır: yarım döküm hiçbir zaman `.dmp` olarak görünmez.
        let dump = path.with_extension("dmp");
        let partial = path.with_extension("dmp.yaziliyor");
        let ok = write_minidump(&partial)
            && std::fs::metadata(&partial).is_ok_and(|m| m.len() > 0 && m.len() <= DUMP_MAX_BYTES)
            && std::fs::rename(&partial, &dump).is_ok();
        if ok {
            prune_dumps(dir, MAX_DUMPS);
        } else {
            let _ = std::fs::remove_file(&partial);
        }
    }
    Some(path)
}

fn prune_dumps(dir: &Path, keep: usize) {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "dmp"))
        .collect();
    v.sort();
    while v.len() > keep {
        let _ = std::fs::remove_file(v.remove(0));
    }
}

// --- Windows'a özgü parçalar ---

#[cfg(windows)]
fn write_minidump(path: &Path) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::{MiniDumpNormal, MiniDumpWriteDump};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId};
    let Ok(file) = std::fs::File::create(path) else {
        return false;
    };
    // SAFETY: kendi sürecimizin sahte tutamağı ve açık bir dosya tutamağı; isteğe bağlı
    // parametreler boş.
    let ok = unsafe {
        MiniDumpWriteDump(
            GetCurrentProcess(),
            GetCurrentProcessId(),
            file.as_raw_handle(),
            MiniDumpNormal,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    ok != 0
}

#[cfg(not(windows))]
fn write_minidump(_path: &Path) -> bool {
    false
}

#[cfg(windows)]
fn raise_thread_priority() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    // SAFETY: kendi iş parçacığımızın sahte tutamağı.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
}

#[cfg(not(windows))]
fn raise_thread_priority() {}

/// Yığın adreslerini çözmek için exe'nin yüklendiği taban adresi.
#[cfg(windows)]
fn module_base() -> String {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    // SAFETY: boş ad: çağıran exe'nin modül tutamağı (taban adresi); serbest bırakılmaz.
    let h = unsafe { GetModuleHandleW(std::ptr::null()) };
    format!("{:#x}", h as usize)
}

#[cfg(not(windows))]
fn module_base() -> String {
    "?".into()
}

/// Çağıranın yığınındaki dönüş adresleri, `modül.exe+0x...` olarak (yalnız dosya adı, yol yok).
#[cfg(windows)]
fn raw_frames() -> String {
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut frames = [std::ptr::null_mut::<std::ffi::c_void>(); 62];
    // SAFETY: yerel dizi ve boyutu verilir; karma çıktısı istenmez.
    let n = unsafe {
        RtlCaptureStackBackTrace(
            0,
            frames.len() as u32,
            frames.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    };
    let mut out = String::new();
    for (i, &addr) in frames[..usize::from(n)].iter().enumerate() {
        let mut module: HMODULE = std::ptr::null_mut();
        // SAFETY: adres bir kod adresidir; başvuru sayısı değişmez, tutamak bırakılmaz.
        let found = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                addr as *const u16,
                &mut module,
            )
        } != 0;
        if found {
            let mut buf = [0u16; 260];
            // SAFETY: yerel tampon ve boyutu.
            let len = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) };
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            let name = path.rsplit(['\\', '/']).next().unwrap_or("?");
            let _ = writeln!(out, "{i:2}: {name}+{:#x}", addr as usize - module as usize);
        } else {
            let _ = writeln!(out, "{i:2}: {:#x}", addr as usize);
        }
    }
    out
}

#[cfg(not(windows))]
fn raw_frames() -> String {
    String::new()
}

/// "Windows 10.0.26300.1234 (25H2)".
#[cfg(windows)]
fn os_build() -> String {
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
    };
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let read_sz = |name: &str| -> Option<String> {
        let name = wide(name);
        let mut buf = [0u16; 64];
        let mut len = (buf.len() * 2) as u32;
        // SAFETY: sıfırla biten dizgiler ve boyutu verilen yerel tampon.
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut len,
            )
        };
        (r == 0).then(|| {
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..n])
        })
    };
    let ubr = {
        let name = wide("UBR");
        let mut v = 0u32;
        let mut len = 4u32;
        // SAFETY: 4 baytlık yerel çıktı.
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&raw mut v).cast(),
                &mut len,
            )
        };
        (r == 0).then_some(v)
    };
    let build = read_sz("CurrentBuildNumber").unwrap_or_else(|| "?".into());
    let display = read_sz("DisplayVersion").unwrap_or_default();
    let mut s = format!("Windows 10.0.{build}");
    if let Some(u) = ubr {
        let _ = write!(s, ".{u}");
    }
    if !display.is_empty() {
        let _ = write!(s, " ({display})");
    }
    s
}

#[cfg(not(windows))]
fn os_build() -> String {
    std::env::consts::OS.to_string()
}

static STDERR_CAPTURED: AtomicBool = AtomicBool::new(false);

/// Sürecin stderr'ini bir boruya yönlendirir ve satırlarını günlüğe yazar: tüm crate'lerdeki
/// `eprintln!` çıktısı dosya günlüğüne düşer. Hata ayıklama derlemesinde satırlar ayrıca eski
/// stderr'e (konsol) yazılır. Okuyucu iş parçacığı yalnız `log` çağırır, hiç beklemez.
#[cfg(windows)]
pub fn capture_stderr() -> bool {
    use std::io::Read;
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, SetStdHandle};
    use windows_sys::Win32::System::Pipes::CreatePipe;
    let mut read: HANDLE = std::ptr::null_mut();
    let mut write: HANDLE = std::ptr::null_mut();
    // SAFETY: çıktı tutamakları yerel değişkenlere yazılır; güvenlik öznitelikleri boş.
    if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 64 * 1024) } == 0 {
        return false;
    }
    // SAFETY: yalnız sorgu.
    let original = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    // SAFETY: yeni yazma ucu sürecin stderr'i olur; boru süreç boyunca açık kalır.
    if unsafe { SetStdHandle(STD_ERROR_HANDLE, write) } == 0 {
        return false;
    }
    STDERR_CAPTURED.store(true, Ordering::Relaxed);
    let tee = (cfg!(debug_assertions) && original != INVALID_HANDLE_VALUE && !original.is_null())
        .then_some(original as usize);
    // SAFETY: okuma ucu yalnız bu dosya nesnesine aittir.
    let mut reader = unsafe { std::fs::File::from_raw_handle(read) };
    std::thread::Builder::new()
        .name("flowy-stderr".into())
        .spawn(move || {
            let mut console = tee.map(|h| {
                // SAFETY: eski stderr tutamağı süreç boyunca geçerlidir; kapatılmaması için
                // dosya nesnesi `ManuallyDrop` içinde tutulur.
                std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_handle(h as HANDLE) })
            });
            let mut buf = [0u8; 4096];
            let mut pending: Vec<u8> = Vec::new();
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if let Some(c) = console.as_mut() {
                    let _ = c.write_all(&buf[..n]);
                }
                pending.extend_from_slice(&buf[..n]);
                while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = pending.drain(..=pos).collect();
                    let text = String::from_utf8_lossy(&line);
                    let text = text.trim_end();
                    if !text.is_empty() {
                        log("stderr", text);
                    }
                }
                if pending.len() > LINE_MAX {
                    log("stderr", String::from_utf8_lossy(&pending));
                    pending.clear();
                }
            }
        })
        .is_ok()
}

#[cfg(not(windows))]
pub fn capture_stderr() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_and_user_paths_are_masked() {
        let p = Some("C:\\Users\\Alperen");
        let s = redact(
            "açılamadı: C:\\Users\\Alperen\\AppData\\Roaming\\Flowy\\flowy.db ve c:/users/alperen/x ve \"C:\\\\Users\\\\Alperen\\\\y\"",
            p,
        );
        assert!(!s.to_lowercase().contains("alperen"), "{s}");
        assert!(
            s.contains("%USERPROFILE%\\AppData\\Roaming\\Flowy\\flowy.db"),
            "{s}"
        );
        // Başka bir kullanıcı klasörü de maskelenir; Public kalır.
        let s = redact("D:\\Users\\Baska\\a.txt C:\\Users\\Public\\b", p);
        assert_eq!(s, "D:\\Users\\<kullanıcı>\\a.txt C:\\Users\\Public\\b");
        let s = redact("/home/x /Users/mehmet/Music", None);
        assert_eq!(s, "/home/x /Users/<kullanıcı>/Music");
    }

    #[test]
    fn secrets_are_masked_but_words_are_not() {
        let s = redact(
            "url?token=abc123&x=1 Cookie: SAPISID=zzz\nAuthorization: Bearer eyJhbGci\napi_key=\"k1\" keyboard ok key: v",
            None,
        );
        assert!(!s.contains("abc123"), "{s}");
        assert!(!s.contains("zzz"), "{s}");
        assert!(!s.contains("eyJhbGci"), "{s}");
        assert!(!s.contains("k1"), "{s}");
        assert!(s.contains("keyboard ok"), "{s}");
        assert!(s.contains("x=1"), "{s}");
        assert!(!s.ends_with(" v"), "{s}");
        assert_eq!(redact("sıradan metin: tamam", None), "sıradan metin: tamam");
        // Çerezin tüm değerleri ve Bearer dışı yetki değerleri de maskelenir.
        let s = redact(
            "Cookie: a=1; HSID=hsid9; SSID=ssid9\nAuthorization: SAPISIDHASH 123_abc\nsonraki satır",
            None,
        );
        assert!(!s.contains("hsid9") && !s.contains("ssid9"), "{s}");
        assert!(!s.contains("123_abc"), "{s}");
        assert!(s.ends_with("\nsonraki satır"), "{s}");
    }

    #[test]
    fn timestamps_are_utc_and_sortable() {
        let t = UNIX_EPOCH + Duration::from_millis(1_765_573_509_123);
        assert_eq!(timestamp(t), "2025-12-12T21:05:09.123Z");
        assert_eq!(file_stamp(t), "20251212-210509-123");
        assert_eq!(timestamp(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(timestamp(leap), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn report_round_trips_through_text() {
        let r = Report {
            kind: Kind::Hang,
            version: "0.2.3".into(),
            os: "Windows 10.0.26300.1".into(),
            message: "ilk satır\nikinci".into(),
            backtrace: "0: a\n1: b".into(),
            log_tail: "x\ny".into(),
        };
        let text = r.to_text(&[("zaman", "t".into())]);
        assert_eq!(Report::parse(&text), Some(r));
        assert_eq!(Report::parse("çöp"), None);
    }

    #[test]
    fn rotation_keeps_three_files() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for i in 0..5 {
            std::fs::write(d.join("flowy.log"), format!("{i}")).unwrap();
            rotate(d);
        }
        assert!(!d.join("flowy.log").exists());
        assert_eq!(std::fs::read_to_string(d.join("flowy.1.log")).unwrap(), "4");
        assert_eq!(std::fs::read_to_string(d.join("flowy.2.log")).unwrap(), "3");
        assert!(!d.join("flowy.3.log").exists());
    }

    #[test]
    fn writer_rotates_at_the_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_path_buf();
        let (tx, rx) = sync_channel::<String>(16);
        let wd = d.clone();
        let h = std::thread::spawn(move || writer(&wd, &rx));
        let line = "a".repeat(700 * 1024);
        for _ in 0..4 {
            tx.send(line.clone()).unwrap();
        }
        drop(tx);
        h.join().unwrap();
        let size = |n: &str| std::fs::metadata(d.join(n)).map_or(0, |m| m.len());
        assert!(size("flowy.log") <= LOG_MAX_BYTES);
        assert!(size("flowy.1.log") > 0);
        assert!(size("flowy.1.log") <= LOG_MAX_BYTES);
    }

    #[test]
    fn pending_marking_and_pruning() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for i in 0..25 {
            std::fs::write(
                d.join(format!("crash-2026010{}-0000{i:02}-000.txt", i % 10)),
                "x",
            )
            .unwrap();
        }
        std::fs::write(d.join("flowy.log"), "log").unwrap();
        prune_reports(d, MAX_REPORTS);
        assert_eq!(pending_reports(d).len(), MAX_REPORTS);
        assert!(d.join("flowy.log").exists());
        let first = pending_reports(d)[0].clone();
        let sent = mark_report(&first, true).unwrap();
        assert!(sent.to_str().unwrap().ends_with(".gonderildi.txt"));
        assert_eq!(pending_reports(d).len(), MAX_REPORTS - 1);
        let second = pending_reports(d)[0].clone();
        mark_report(&second, false).unwrap();
        assert_eq!(pending_reports(d).len(), MAX_REPORTS - 2);
        // İşaretli rapor yeniden işaretlenmez.
        assert_eq!(mark_report(&sent, true), None);
    }

    #[test]
    fn watch_reports_once_per_stall_and_ignores_sleep() {
        let mut w = Watch::default();
        // Atış yokken kurulmaz.
        assert_eq!(w.check(10_000, 0, 5000, 1000), Verdict::Ok);
        assert_eq!(w.check(11_000, 10_500, 5000, 1000), Verdict::Ok);
        assert_eq!(w.check(15_000, 10_500, 5000, 1000), Verdict::Ok);
        assert_eq!(
            w.check(16_000, 10_500, 5000, 1000),
            Verdict::Hang { stalled_ms: 5500 }
        );
        // Aynı duraklama için ikinci rapor yok.
        assert_eq!(w.check(17_000, 10_500, 5000, 1000), Verdict::Ok);
        // Atış geri gelir, sonra yeniden donar: yeni rapor.
        assert_eq!(w.check(18_000, 17_900, 5000, 1000), Verdict::Ok);
        for t in [19_000, 20_000, 21_000, 22_000] {
            assert_eq!(w.check(t, 17_900, 5000, 1000), Verdict::Ok);
        }
        assert_eq!(
            w.check(23_000, 17_900, 5000, 1000),
            Verdict::Hang { stalled_ms: 5100 }
        );
        // Uyku: bekçinin kendi uyanmaları arasında uzun boşluk → sayaç sıfırlanır.
        let mut w = Watch::default();
        assert_eq!(w.check(1_000, 900, 5000, 1000), Verdict::Ok);
        assert_eq!(w.check(600_000, 900, 5000, 1000), Verdict::Ok);
        for t in [601_000, 602_000, 603_000, 604_000] {
            assert_eq!(w.check(t, 900, 5000, 1000), Verdict::Ok);
        }
        assert!(matches!(
            w.check(605_000, 900, 5000, 1000),
            Verdict::Hang { .. }
        ));
    }
}
