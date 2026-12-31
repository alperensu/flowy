//! Tanılama: dönen dosya günlüğü, çökme (panik) raporu, arayüz donma bekçisi ve rapor dosyaları.
//!
//! - Günlük: `logs/flowy.log`, en çok 2 MB; dolunca `flowy.1.log`, `flowy.2.log` olarak döner
//!   (toplam 3 dosya). Satırlar zaman damgalıdır (UTC). Yazma hiçbir zaman çağıranı bekletmez:
//!   satır sınırlı bir kanala bırakılır, kanal doluysa atılır.
//! - Maskeleme: kullanıcı klasörü `%USERPROFILE%` olur, `\Users\<ad>` kalıpları ve belirteç,
//!   çerez, parola gibi değerler `<gizli>` olur. Rapora ve sunucuya da aynı maske uygulanır.
//! - Panik kancası: `logs/crash-<zaman>.txt` (sürüm, Windows yapısı, ileti, ham yığın çerçeveleri,
//!   son günlük satırları). Kanca tahsis yapmaz, kilit beklemez ve sembol çözmez: yığındaki sabit
//!   bir tampona yazar ve dosyayı doğrudan `CreateFileW` ile açar. Maskeleme sonraki açılışta
//!   (`sanitize_pending`) ve gönderim sınırında uygulanır.
//! - Donma bekçisi: arayüz 500 ms'de bir kalp atışı bırakır; 5 sn atış yoksa
//!   `logs/hang-<zaman>.txt` (son satırlar, oyun modu durumu, son arayüz eylemi) ve oturum başına
//!   en çok bir küçük döküm (`%LOCALAPPDATA%\\Flowy\\dumps\\hang-<zaman>.dmp`, MiniDumpNormal,
//!   boyut sınırlı). Döküm veri klasörü geçersiz kılınsa da yerel kullanıcı klasöründe kalır,
//!   rapor klasöründen ayrıdır (gönderim kodu o klasöre hiç bakmaz) ve rapor tercihi "Asla" ise
//!   yazılmaz.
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
/// "Asla" seçilmediyse (varsayılan) küçük döküm yazılabilir.
static DUMPS_ALLOWED: AtomicBool = AtomicBool::new(true);

/// Küçük dökümün yazılıp yazılmayacağı (rapor tercihi "Asla" ise `false`).
pub fn set_dumps_allowed(allowed: bool) {
    DUMPS_ALLOWED.store(allowed, Ordering::Relaxed);
}

/// Rapora yazılan sabit bilgiler.
#[derive(Debug, Clone, Default)]
struct Info {
    version: String,
    os: String,
    profile: Option<String>,
}

#[cfg(target_os = "linux")]
static REAL_HOME: OnceLock<Option<String>> = OnceLock::new();

fn profile() -> Option<String> {
    let profile = std::env::var(if cfg!(target_os = "linux") {
        "HOME"
    } else {
        "USERPROFILE"
    })
    .ok()
    .filter(|p| p.len() > 3);
    #[cfg(target_os = "linux")]
    REAL_HOME.get_or_init(|| profile.as_deref().and_then(canonical_home));
    profile
}

#[cfg(target_os = "linux")]
fn canonical_home(home: &str) -> Option<String> {
    let path = std::fs::canonicalize(home).ok()?;
    let real = path.to_str()?;
    (real != "/" && real != home).then(|| real.to_owned())
}

/// Günlüğü kurar: klasörü oluşturur ve yazıcı iş parçacığını başlatır. Bir kez çağrılır;
/// ikinci çağrı yok sayılır. Klasör yazılamıyorsa günlük yalnız bellekte tutulur.
pub fn init(dir: &Path, version: &str) {
    let _ = INFO.set(Info {
        version: version.to_string(),
        os: os_build(),
        profile: profile(),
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
        profile: profile(),
    })
    .clone()
}

/// Bir satır kaydeder (maskelenir, zaman damgası eklenir). Hiçbir zaman beklemez.
pub fn log(tag: &str, msg: impl std::fmt::Display) {
    let line = log_line(tag, msg, info().profile.as_deref());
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

fn log_line(tag: &str, msg: impl std::fmt::Display, profile: Option<&str>) -> String {
    let mut text = msg.to_string();
    if text.len() > LINE_MAX {
        let cut = floor_char(&text, LINE_MAX);
        text.truncate(cut);
        text.push('…');
    }
    // Maskeleme önce gerçek satır sınırlarını görsün. Halkaya, dosyaya ve
    // stderr'e giden tek satırda denetim karakterlerini görünür kıl.
    let line = format!(
        "{} [{tag}] {}",
        timestamp(SystemTime::now()),
        redact(&text, profile)
    );
    escape(line)
}

/// Satırı bozabilecek karakterleri görünür yazar (bkz. `needs_escape`).
fn escape(line: String) -> String {
    if !line.chars().any(needs_escape) {
        return line;
    }
    let mut escaped = String::with_capacity(line.len());
    for ch in line.chars() {
        if ch.is_control() {
            escaped.extend(ch.escape_debug());
        } else if needs_escape(ch) {
            escaped.extend(ch.escape_unicode());
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

/// Çok satırlı metnin her satırını kaçışlar; satır sonları (`\n`, `\r\n`) olduğu gibi kalır.
fn escape_lines(text: &str) -> String {
    text.split('\n')
        .map(|line| match line.strip_suffix('\r') {
            Some(line) => escape(line.into()) + "\r",
            None => escape(line.into()),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Denetim karakterleri, Unicode satır ayırıcıları ve metin sırasını değiştiren (bidi)
/// karakterler.
fn needs_escape(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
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
    while let Ok(mut line) = rx.recv() {
        // Satır ve satır sonu tek yazımda gider (eşzamanlı yazıcılarda satırlar karışmasın).
        line.push_str("\r\n");
        let bytes = line.len() as u64;
        if size + bytes > LOG_MAX_BYTES {
            drop(file.take());
            rotate(dir);
            file = open_append(&path);
            size = std::fs::metadata(&path).map_or(0, |m| m.len());
            if size + bytes > LOG_MAX_BYTES {
                // Döndürme başarısız (dosya kilitli): dosya sınırı aşmasın, satır atılır.
                continue;
            }
        }
        // Açılış başarısızsa her satırda yeniden denenir.
        if file.is_none() {
            file = open_append(&path);
        }
        if let Some(f) = file.as_mut()
            && f.write_all(line.as_bytes()).is_ok()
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
    "login_info",
    "visitor_info1_live",
    "datasyncid",
    "sapisidhash",
    "email",
    "gaia",
    "visitordata",
    "account_id",
    "accountid",
    "accesstoken",
    "refreshtoken",
    "idtoken",
    "authtoken",
    "auth_token",
    "client_secret",
    "clientsecret",
    "hesap",
];

/// Bileşik tanımlayıcıların gizli sayıldığı sonekler (`po_token_session` değil ama `oauth_token`,
/// `session_id`, `csrf-token`, `poToken`, `secret_key`): sonekten önce `_`/`-` ya da camelCase
/// büyük harf sınırı olmalı ("monkey" ya da "keyboard" eşleşmez).
const SECRET_SUFFIXES: &[&str] = &[
    "token",
    "key",
    "secret",
    "password",
    "passwd",
    "session",
    "sessionid",
    "visitor-id",
    "visitor_id",
    "session_id",
    "sid",
    "cookie",
    "psid",
    "apisid",
    "psidts",
    "psidcc",
];

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

/// Tanımlayıcı gizli bir anahtar adı mı (tam eşleşme ya da sınırlı sonek).
fn secret_ident(orig: &str) -> bool {
    let lower = orig.to_ascii_lowercase();
    if SECRET_KEYS.contains(&lower.as_str()) {
        return true;
    }
    let ob = orig.as_bytes();
    SECRET_SUFFIXES.iter().any(|suf| {
        let Some(pos) = lower.len().checked_sub(suf.len()) else {
            return false;
        };
        if !lower.ends_with(suf) {
            return false;
        }
        pos == 0
            || matches!(ob[pos - 1], b'_' | b'-')
            || (ob[pos].is_ascii_uppercase() && !ob[pos - 1].is_ascii_uppercase())
    })
}

/// Kullanıcı klasörünü `%USERPROFILE%` ile, diğer `Users\<ad>` kalıplarını `<kullanıcı>` ile ve
/// gizli anahtarların değerlerini `<gizli>` ile değiştirir.
pub fn redact(text: &str, profile: Option<&str>) -> String {
    #[cfg(target_os = "linux")]
    let real = REAL_HOME.get().and_then(Option::as_deref);
    #[cfg(not(target_os = "linux"))]
    let real = None;
    redact_profiles(text, profile, real)
}

fn redact_profiles(text: &str, profile: Option<&str>, real: Option<&str>) -> String {
    let mut s = text.to_string();
    if let Some(p) = profile {
        let p = p.trim_end_matches(['\\', '/']);
        for variant in [p.to_string(), p.replace('\\', "/"), p.replace('\\', "\\\\")] {
            s = replace_ci(&s, &variant, "%USERPROFILE%");
        }
    }
    if let Some(real) = real {
        s = replace_ci(&s, real, "%USERPROFILE%");
    }
    s = mask_users(&s);
    s = mask_audio_device(&s);
    mask_secrets(&s)
}

/// Ses aygıtı adı sahibinin adını içerebilir ("Ali'nin AirPods'u"): günlükteki
/// `çıkış aygıtı="..."` değeri `<aygıt>` olur. Ad çıkışta `"` içermez (temizlenir).
fn mask_audio_device(s: &str) -> String {
    const KEY: &str = "çıkış aygıtı=\"";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find(KEY) {
        let value = pos + KEY.len();
        out.push_str(&rest[..value]);
        out.push_str("<aygıt>");
        rest = &rest[value..];
        // Değer, kapanış tırnağına ya da (kapanmamışsa) satır sonuna kadardır.
        let end = rest
            .find(['"', '\n'])
            .filter(|&i| rest.as_bytes()[i] == b'"')
            .unwrap_or_else(|| rest.find('\n').unwrap_or(rest.len()));
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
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
        let linux_prefix = if cfg!(target_os = "linux") {
            ["/home/", "/run/media/", "/media/"]
                .into_iter()
                .find(|prefix| rest.starts_with(*prefix))
        } else {
            None
        };
        let sep_len = if let Some(prefix) = linux_prefix {
            prefix.len()
        } else if rest.starts_with("\\\\users\\\\") {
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
            // Boşluklu kullanıcı adı ("Ali Veli"): ad bir ayraçla (`\` ya da `/`) bitiyorsa boşluklar
            // da addan sayılır (en çok 64 bayt); aksi hâlde ilk boşlukta durulur.
            if j < s.len() && bytes[j] == b' ' {
                let mut k = j;
                while k < s.len()
                    && k - (i + sep_len) <= 64
                    && !matches!(bytes[k], b'\\' | b'/' | b'"' | b'\'' | b'\n')
                {
                    k += 1;
                }
                if k < s.len()
                    && matches!(bytes[k], b'\\' | b'/')
                    && k - (i + sep_len) <= 64
                    && (linux_prefix.is_none() || k > j + 1)
                {
                    j = k;
                }
            }
            let name = &lower[i + sep_len..j];
            if name.is_empty()
                || (linux_prefix.is_none() && matches!(name, "public" | "default" | "all users"))
            {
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

/// Kaçışlı JSON'daki `\"` kapanışı: `i` konumundaki `\`, ardından gelen `quote` ile birlikte
/// bir kaçışlı tırnaktır.
fn escaped_quote_at(bytes: &[u8], i: usize, quote: u8) -> bool {
    bytes[i] == b'\\' && bytes.get(i + 1) == Some(&quote)
}

fn mask_secrets(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    'outer: while i < s.len() {
        let word_start = i == 0 || !is_ident(bytes[i - 1]);
        if word_start && is_ident(bytes[i]) {
            let mut e = i;
            while e < s.len() && is_ident(bytes[e]) {
                e += 1;
            }
            let key: &str = &lower[i..e];
            if secret_ident(&s[i..e]) {
                'try_mask: {
                    let mut j = e;
                    // Anahtardan sonra tırnak, kaçış ve boşluklar atlanır (`"k"`, `\"k\"`, `k :`).
                    while j < s.len() && matches!(bytes[j], b'"' | b'\'' | b' ' | b'\\') {
                        j += 1;
                    }
                    let bearer = key == "bearer";
                    let mut quote = None;
                    if !bearer {
                        if j < s.len() && matches!(bytes[j], b'=' | b':') {
                            j += 1;
                        } else {
                            break 'try_mask;
                        }
                        while j < s.len() && matches!(bytes[j], b'"' | b'\'' | b' ' | b'\\') {
                            if matches!(bytes[j], b'"' | b'\'') {
                                quote = Some(bytes[j]);
                            }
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
                    let whole_line = matches!(key, "cookie" | "set-cookie" | "authorization");
                    while j < s.len() {
                        let b = bytes[j];
                        if matches!(b, b'\n' | b'\r') {
                            break;
                        }
                        if whole_line {
                            j += 1;
                            continue;
                        }
                        if let Some(q) = quote {
                            // Tırnaklı değer boşluk içerebilir: kapanış tırnağına kadar.
                            if b == q || escaped_quote_at(bytes, j, q) {
                                break;
                            }
                        } else if matches!(
                            b,
                            b'"' | b'\'' | b' ' | b'&' | b';' | b',' | b'}' | b')'
                        ) || escaped_quote_at(bytes, j, b'"')
                        {
                            break;
                        }
                        j += 1;
                    }
                    if j == value_start {
                        break 'try_mask;
                    }
                    out.push_str(&s[i..value_start]);
                    out.push_str("<gizli>");
                    i = j;
                    continue 'outer;
                }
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
    let mut s = String::with_capacity(24);
    let _ = write_timestamp(&mut s, t);
    s
}

/// `timestamp`ın tahsissiz biçimi (panik kancası için).
fn write_timestamp(w: &mut impl std::fmt::Write, t: SystemTime) -> std::fmt::Result {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let (y, m, day, hh, mm, ss) = civil(d.as_secs());
    write!(
        w,
        "{y:04}-{m:02}-{day:02}T{hh:02}:{mm:02}:{ss:02}.{:03}Z",
        d.subsec_millis()
    )
}

/// Dosya adı için: `20261212-210509-123`.
pub fn file_stamp(t: SystemTime) -> String {
    let mut s = String::with_capacity(20);
    let _ = write_file_stamp(&mut s, t);
    s
}

fn write_file_stamp(w: &mut impl std::fmt::Write, t: SystemTime) -> std::fmt::Result {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let (y, m, day, hh, mm, ss) = civil(d.as_secs());
    write!(
        w,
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

/// İletiyi yazar. Bölüm başlığına benzeyen satır bir boşlukla girintilenir; yoksa dış metin
/// yığın ya da günlük bölümü gibi okunurdu. Tahsis yapmaz (panik kancası da kullanır).
fn write_message(w: &mut impl std::fmt::Write, message: &str) {
    for line in message.split('\n') {
        if matches!(
            line.trim_end_matches('\r'),
            SEC_MESSAGE | SEC_BACKTRACE | SEC_LOG
        ) {
            let _ = w.write_char(' ');
        }
        let _ = writeln!(w, "{line}");
    }
}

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
        let _ = writeln!(t, "{SEC_MESSAGE}");
        write_message(&mut t, self.message.trim_end());
        let _ = writeln!(t, "{SEC_BACKTRACE}\n{}", self.backtrace.trim_end());
        let _ = writeln!(t, "{SEC_LOG}\n{}", self.log_tail.trim_end());
        t
    }

    /// Tüm alanları maskelenmiş kopya (idempotent). Yazım ve gönderim sınırlarında uygulanır.
    pub fn redacted(&self) -> Report {
        let profile = info().profile;
        let profile = profile.as_deref();
        Report {
            kind: self.kind,
            version: self.version.clone(),
            os: redact(&self.os, profile),
            // İleti çok satırlı olabilir; her satırı günlük gibi kaçışlanır.
            message: escape_lines(&redact(&self.message, profile)),
            backtrace: redact(&self.backtrace, profile),
            log_tail: redact(&self.log_tail, profile),
        }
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
    std::fs::write(&path, report.redacted().to_text(extra)).ok()?;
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

/// Önceki oturumda panik kancasının maskesiz yazdığı bekleyen raporları maskeler (kanca tahsis
/// yapamadığı için maskeleme ve kaçışlama burada yapılır) ve rapor sayısını sınırlar. Açılışta, raporlar
/// sorulmadan ya da gösterilmeden önce çağrılır.
pub fn sanitize_pending(dir: &Path) {
    let profile = info().profile;
    for path in pending_reports(dir) {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        // "Raporu göster" dosyayı olduğu gibi açar.
        let clean = escape_lines(&redact(&text, profile.as_deref()));
        if clean != text {
            let _ = std::fs::write(&path, clean);
        }
    }
    prune_reports(dir, MAX_REPORTS);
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

/// Panik kancasının yığındaki tamponu (tahsis yok, kilit yok).
const HOOK_BUF: usize = 32 * 1024;
/// Kancanın en çok kaç yığın çerçevesi yazacağı.
const HOOK_FRAMES: usize = 62;

/// Yığında duran, taşınca sessizce kesen sabit boyutlu yazıcı.
struct FixedBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> FixedBuf<N> {
    fn new() -> Self {
        FixedBuf {
            buf: [0; N],
            len: 0,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl<const N: usize> std::fmt::Write for FixedBuf<N> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let mut n = s.len().min(N - self.len);
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// Kancanın başlangıçta hazırladığı, çökme anında yalnız okunan bilgiler.
struct HookCtx {
    #[cfg(not(windows))]
    dir: PathBuf,
    /// `dir`in UTF-16 hâli (çökme anında yol kurmak için tahsis gerekmesin).
    #[cfg(windows)]
    dir_wide: Vec<u16>,
    exe: String,
    /// Exe imajının tabanı ve boyutu (0: bilinmiyor).
    base: usize,
    size: usize,
}

/// Panik kancası: önce `logs/crash-<zaman>.txt` yazar, sonra (yalnız hata ayıklama
/// derlemesinde) önceki kancayı çağırır. `dir` verilmezse `init` klasörü kullanılır.
///
/// Kanca kilit ve tahsis yapmaz (panik, bellek yöneticisinin ya da yükleyicinin kilidi
/// tutulurken de olabilir): metin yığındaki sabit bir tampona yazılır, günlük halkası yalnız
/// `try_lock` ile okunur, yığın `RtlCaptureStackBackTrace` ile ham adres olarak alınır (sembol
/// çözümü yok; çözüm modül tabanı ve uzaklıkla çevrimdışı yapılır) ve dosya doğrudan
/// `CreateFileW` ile açılır. Maskeleme tahsis gerektirdiği için burada değil, sonraki açılışta
/// (`sanitize_pending`) ve gönderim sınırında yapılır. dbghelp'e dokunulmadığından bekçinin
/// `MiniDumpWriteDump` çağrısıyla yarışmaz.
pub fn install_panic_hook(dir: Option<PathBuf>) {
    let previous = std::panic::take_hook();
    let dir = dir.or_else(|| self::dir().map(Path::to_path_buf));
    let (base, size) = exe_image();
    let ctx = dir.map(|dir| HookCtx {
        #[cfg(windows)]
        dir_wide: {
            use std::os::windows::ffi::OsStrExt;
            dir.as_os_str().encode_wide().collect()
        },
        #[cfg(not(windows))]
        dir,
        exe: std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "flowy.exe".into()),
        base,
        size,
    });
    std::panic::set_hook(Box::new(move |info| {
        // Kanca içinde yeniden panik olursa ikinci rapor yazılmaz.
        if !IN_HOOK.swap(true, Ordering::AcqRel) {
            if let Some(ctx) = &ctx
                && CRASHES_WRITTEN.fetch_add(1, Ordering::AcqRel) < MAX_REPORTS_PER_SESSION
            {
                write_crash_record(ctx, info);
            }
            IN_HOOK.store(false, Ordering::Release);
        }
        if cfg!(debug_assertions) {
            previous(info);
        }
    }));
}

/// Çökme kaydını yığındaki tampona kurar ve dosyaya yazar (tahsis ve kilit yok).
fn write_crash_record(ctx: &HookCtx, info: &std::panic::PanicHookInfo<'_>) {
    use std::fmt::Write as _;
    let mut b = FixedBuf::<HOOK_BUF>::new();
    let payload = info
        .payload()
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
        .unwrap_or("(ileti yok)");
    let now = SystemTime::now();
    let (version, os) = INFO.get().map_or((env!("CARGO_PKG_VERSION"), "?"), |i| {
        (i.version.as_str(), i.os.as_str())
    });
    let _ = write!(
        b,
        "Flowy cokme raporu\ntür: cokme\nsürüm: {version}\nos: {os}\nzaman: "
    );
    let _ = write_timestamp(&mut b, now);
    let _ = writeln!(b, "\nmodül tabanı: {:#x}\n{SEC_MESSAGE}", ctx.base);
    let end = payload
        .char_indices()
        .nth(1500)
        .map_or(payload.len(), |(i, _)| i);
    write_message(&mut b, &payload[..end]);
    if let Some(l) = info.location() {
        let _ = writeln!(b, "konum: {}:{}", l.file(), l.line());
    }
    let thread = std::thread::current();
    let _ = writeln!(b, "iş parçacığı: {}", thread.name().unwrap_or("adsız"));
    let _ = writeln!(
        b,
        "{SEC_BACKTRACE}\nmodül tabanı: {:#x}\n--- ham çerçeveler (modül+uzaklık) ---",
        ctx.base
    );
    let mut frames = [std::ptr::null_mut::<std::ffi::c_void>(); HOOK_FRAMES];
    let n = capture_frames(&mut frames);
    for (i, &addr) in frames[..n].iter().enumerate() {
        let addr = addr as usize;
        if ctx.base != 0 && addr >= ctx.base && addr < ctx.base + ctx.size {
            let _ = writeln!(b, "{i:2}: {}+{:#x}", ctx.exe, addr - ctx.base);
        } else {
            let _ = writeln!(b, "{i:2}: {addr:#x}");
        }
    }
    let _ = writeln!(b, "{SEC_LOG}");
    write_ring_tail(&mut b);
    let mut stamp = FixedBuf::<32>::new();
    let _ = write_file_stamp(&mut stamp, now);
    persist_crash(ctx, &stamp, b.as_bytes());
}

/// Günlük halkasının en yeni satırlarını (sığdığı kadar) tampona yazar; kilit tutuluyorsa
/// beklemez, hiçbir şey yazmaz.
fn write_ring_tail<const N: usize>(b: &mut FixedBuf<N>) {
    let guard = match RING.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    write_tail_of(b, &guard);
}

/// `lines`ın en yeni satırlarını, tampona sığdığı kadar, eskiden yeniye yazar.
fn write_tail_of<const N: usize>(b: &mut FixedBuf<N>, lines: &VecDeque<String>) {
    use std::fmt::Write as _;
    let mut room = N - b.len;
    let mut take = 0;
    for line in lines.iter().rev() {
        let need = line.len() + 1;
        if need > room {
            break;
        }
        room -= need;
        take += 1;
    }
    for line in lines.iter().skip(lines.len() - take) {
        let _ = writeln!(b, "{line}");
    }
}

#[cfg(windows)]
fn persist_crash(ctx: &HookCtx, stamp: &FixedBuf<32>, bytes: &[u8]) {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ,
    };
    let mut path = [0u16; 600];
    let name = ctx
        .dir_wide
        .iter()
        .copied()
        .chain(std::iter::once(u16::from(b'\\')))
        .chain("crash-".bytes().map(u16::from))
        .chain(stamp.as_bytes().iter().map(|&c| u16::from(c)))
        .chain(".txt".bytes().map(u16::from));
    let mut len = 0;
    for (n, unit) in name.enumerate() {
        if n >= path.len() - 1 {
            return;
        }
        path[n] = unit;
        len = n + 1;
    }
    path[len] = 0;
    // SAFETY: sıfırla biten yerel yol; güvenlik özniteliği ve şablon boş.
    let h = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ,
            std::ptr::null(),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return;
    }
    // SAFETY: yeni açılan, yalnız bu dosya nesnesine ait tutamak; düşünce kapanır.
    let mut file = unsafe { std::fs::File::from_raw_handle(h) };
    let _ = file.write_all(bytes);
}

#[cfg(not(windows))]
fn persist_crash(ctx: &HookCtx, stamp: &FixedBuf<32>, bytes: &[u8]) {
    let name = format!(
        "crash-{}.txt",
        std::str::from_utf8(stamp.as_bytes()).unwrap_or("x")
    );
    let _ = std::fs::write(ctx.dir.join(name), bytes);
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

/// Ana pencere `WM_NULL`a 500 ms içinde yanıt veriyor mu. Pencere bilinmiyorsa `None`.
#[cfg(windows)]
fn ui_window_responds() -> Option<bool> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_NULL,
    };
    let h = UI_HWND.load(Ordering::Relaxed);
    if h == 0 {
        return None;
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
    Some(r != 0)
}

#[cfg(not(windows))]
fn ui_window_responds() -> Option<bool> {
    None
}

/// Bekçi duraklamayı rapora çevirmeli mi. Pencere yanıt veriyorsa (kip döngüsü) hayır, yanıt
/// vermiyorsa evet. Pencere tutamağı hiç alınamadıysa doğrulama yapılamaz: yalnız eşiğin üç
/// katı duraklamada (uzun sürükleme ya da menü yanlış pozitifi olamayacak kadar uzun) rapor yazılır.
fn should_report_hang(responds: Option<bool>, stalled_ms: u64, threshold_ms: u64) -> bool {
    match responds {
        Some(r) => !r,
        None => stalled_ms >= threshold_ms.saturating_mul(3),
    }
}

/// Bekçi ayarları (testlerde kısaltılır).
#[derive(Debug, Clone)]
pub struct WatchdogConfig {
    pub dir: PathBuf,
    pub threshold: Duration,
    pub poll: Duration,
    /// Küçük dökümün yazılacağı yerel klasör (oturum başına en çok bir döküm); `None`: döküm
    /// yok. Rapor klasöründen ayrı olmalıdır (bkz. `local_dump_dir`).
    pub dump_dir: Option<PathBuf>,
}

static DUMPED: AtomicBool = AtomicBool::new(false);

/// Bekçi iş parçacığını başlatır. Kalp atışı `beat` ile gelir.
pub fn start_watchdog(cfg: WatchdogConfig) -> bool {
    std::thread::Builder::new()
        .name("flowy-bekci".into())
        .spawn(move || {
            raise_thread_priority();
            // Önceki oturumda yazılırken kesilen yarım dökümler silinir.
            if let Some(d) = &cfg.dump_dir {
                prune_dumps(d, MAX_DUMPS);
            }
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
                    if should_report_hang(
                        ui_window_responds(),
                        stalled_ms,
                        cfg.threshold.as_millis() as u64,
                    ) {
                        let _ = write_hang(&cfg.dir, cfg.dump_dir.as_deref(), stalled_ms);
                    } else {
                        watch.forgive();
                    }
                }
            }
        })
        .is_ok()
}

/// Donma raporunu (ve izin varsa oturumun tek dökümünü) yazar. Önce metin, sonra döküm.
pub fn write_hang(dir: &Path, dump_dir: Option<&Path>, stalled_ms: u64) -> Option<PathBuf> {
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
            redact(&game_state(), info().profile.as_deref()),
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
    if let Some(dump_dir) = dump_dir
        && is_local_path(dump_dir)
        && DUMPS_ALLOWED.load(Ordering::Relaxed)
        && std::fs::create_dir_all(dump_dir).is_ok()
        && !DUMPED.swap(true, Ordering::AcqRel)
    {
        // Önce geçici adla yazılır: yarım döküm hiçbir zaman `.dmp` olarak görünmez.
        let stem = path.file_stem()?.to_os_string();
        let dump = dump_dir.join(&stem).with_extension("dmp");
        let partial = dump_dir.join(&stem).with_extension("dmp.yaziliyor");
        let ok = write_minidump(&partial)
            && std::fs::metadata(&partial).is_ok_and(|m| m.len() > 0 && m.len() <= DUMP_MAX_BYTES)
            && std::fs::rename(&partial, &dump).is_ok();
        if ok {
            prune_dumps(dump_dir, MAX_DUMPS);
        } else {
            let _ = std::fs::remove_file(&partial);
        }
    }
    Some(path)
}

/// Dökümün yazılacağı yerel klasör: `%LOCALAPPDATA%\Flowy\dumps`. `FLOWY_DATA_DIR` ya da
/// paylaşılan/eşitlenen bir klasör kullanılmaz; kullanıcı profili klasörü varsayılan olarak yalnız
/// kullanıcıya, sistem ve yöneticilere açıktır. Yerel yol bulunamazsa `None` (döküm yazılmaz).
pub fn local_dump_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
        .join(if option_env!("FLOWY_DENEME").is_some() {
            "Flowy Deneme"
        } else {
            "Flowy"
        })
        .join("dumps");
    is_local_path(&dir).then_some(dir)
}

/// Yol ağ paylaşımı (UNC) ya da cihaz yolu değil, sürücü harfli yerel bir yol mu.
fn is_local_path(p: &Path) -> bool {
    let s = p.to_string_lossy();
    if s.starts_with("\\\\") || s.starts_with("//") {
        return false;
    }
    let b = s.as_bytes();
    cfg!(not(windows)) || (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

/// Yarım kalmış `.dmp.yaziliyor` dosyalarını siler ve en çok `keep` döküm tutar.
fn prune_dumps(dir: &Path, keep: usize) {
    let entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    for p in &entries {
        if p.to_string_lossy().ends_with(".dmp.yaziliyor") {
            let _ = std::fs::remove_file(p);
        }
    }
    let mut v: Vec<PathBuf> = entries
        .into_iter()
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

/// Çağıranın yığınındaki dönüş adreslerini yazar (tahsis yok); yazılan sayıyı döndürür.
#[cfg(windows)]
fn capture_frames(frames: &mut [*mut std::ffi::c_void]) -> usize {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    // SAFETY: yerel dizi ve boyutu verilir; karma çıktısı istenmez.
    let n = unsafe {
        RtlCaptureStackBackTrace(
            0,
            frames.len() as u32,
            frames.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    };
    usize::from(n)
}

#[cfg(not(windows))]
fn capture_frames(_frames: &mut [*mut std::ffi::c_void]) -> usize {
    0
}

/// Çalışan exe'nin imaj tabanı ve boyutu (PE başlığından); bilinmiyorsa `(0, 0)`.
#[cfg(windows)]
fn exe_image() -> (usize, usize) {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    // SAFETY: boş ad: çağıran exe'nin kendi imajı; başlık okumaları imaj sınırları içindedir
    // (DOS başlığı + NT başlığı, `SizeOfImage` NT başlığının 80. baytı).
    unsafe {
        let base = GetModuleHandleW(std::ptr::null()) as usize;
        if base == 0 || *(base as *const u16) != 0x5A4D {
            return (0, 0);
        }
        let nt = base + *((base + 0x3c) as *const u32) as usize;
        if *(nt as *const u32) != 0x0000_4550 {
            return (0, 0);
        }
        (base, *((nt + 80) as *const u32) as usize)
    }
}

#[cfg(not(windows))]
fn exe_image() -> (usize, usize) {
    (0, 0)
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
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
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
        // SAFETY: yeni açılan, kimseye verilmemiş iki boru ucu.
        unsafe {
            CloseHandle(read);
            CloseHandle(write);
        }
        return false;
    }
    STDERR_CAPTURED.store(true, Ordering::Relaxed);
    let original_ok = original != INVALID_HANDLE_VALUE && !original.is_null();
    let tee = (cfg!(debug_assertions) && original_ok).then_some(original as usize);
    // Okuyucu biterse eski stderr geri konur (yoksa geçersiz tutamak: Rust bunu yutar); aksi
    // hâlde boru kapanmış bir `eprintln!` her çağrıda panikler.
    let restore = if original_ok {
        original as usize
    } else {
        INVALID_HANDLE_VALUE as usize
    };
    // SAFETY: okuma ucu yalnız bu dosya nesnesine aittir.
    let mut reader = unsafe { std::fs::File::from_raw_handle(read) };
    let write_u = write as usize;
    let spawned = std::thread::Builder::new()
        .name("flowy-stderr".into())
        .spawn(move || {
            let mut console = tee.map(|h| {
                // SAFETY: eski stderr tutamağı süreç boyunca geçerlidir; kapatılmaması için
                // dosya nesnesi `ManuallyDrop` içinde tutulur.
                std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_handle(h as HANDLE) })
            });
            let mut buf = [0u8; 4096];
            let mut pending: Vec<u8> = Vec::new();
            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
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
            STDERR_CAPTURED.store(false, Ordering::Relaxed);
            // SAFETY: eski (ya da geçersiz) tutamak süreç boyunca geçerlidir.
            unsafe {
                SetStdHandle(STD_ERROR_HANDLE, restore as HANDLE);
                // Artık kimse stderr olarak kullanmıyor: boru yazma ucu kapatılır.
                CloseHandle(write_u as HANDLE);
            }
        });
    if spawned.is_err() {
        // Okuyucu başlamadı: stderr eski hâline döner, boru ucu kapatılır (kırık boru yok).
        STDERR_CAPTURED.store(false, Ordering::Relaxed);
        // SAFETY: eski tutamak geçerli; yazma ucunu başka kimse tutmuyor.
        unsafe {
            SetStdHandle(STD_ERROR_HANDLE, restore as HANDLE);
            CloseHandle(write);
        }
        return false;
    }
    true
}

#[cfg(not(windows))]
pub fn capture_stderr() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_values_cannot_start_a_log_line_or_send_control_codes() {
        let controls: String = (0..=0x9f)
            .filter_map(char::from_u32)
            .filter(|ch| ch.is_control())
            .collect();
        let line = log_line("a\r\nb", format!("yayın: {controls} token=GIZLI"), None);
        assert!(!line.chars().any(char::is_control));
        assert!(line.contains(r"[a\r\nb] yayın: "));
        assert!(line.contains(r"\u{1b}") && line.contains(r"\u{9f}"));
        assert!(!line.contains("GIZLI"));

        let marks = "\u{61c}\u{200e}\u{200f}\u{2028}\u{2029}\u{202a}\u{202e}\u{2066}\u{2069}";
        let line = log_line("t", format!("Türkçe 日本 {marks}"), None);
        assert!(line.contains("Türkçe 日本 "));
        assert!(!line.chars().any(|ch| marks.contains(ch)));
        assert!(line.contains(r"\u{2028}") && line.contains(r"\u{202e}"));
    }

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
        #[cfg(not(target_os = "linux"))]
        assert_eq!(s, "/home/x /Users/<kullanıcı>/Music");
        #[cfg(target_os = "linux")]
        assert_eq!(s, "/home/<kullanıcı> /Users/<kullanıcı>/Music");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_paths_and_linked_home_are_masked() {
        let text = "/home/public/a /media/Ali Veli/disk /run/media/ışık/disk";
        assert_eq!(
            redact(text, None),
            "/home/<kullanıcı>/a /media/<kullanıcı>/disk /run/media/<kullanıcı>/disk"
        );
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("private");
        let link = dir.path().join("alias");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let canonical = canonical_home(link.to_str().unwrap()).unwrap();
        let text = format!("{canonical}/song {}/song", link.display());
        assert_eq!(
            redact_profiles(&text, link.to_str(), Some(&canonical)),
            "%USERPROFILE%/song %USERPROFILE%/song"
        );
    }

    #[test]
    fn audio_device_name_is_masked_in_reports() {
        let line = "[uyarı] flowy-audio: çıkış aygıtı=\"Ali'nin AirPods'u\", biçim=F32, hız=48000";
        let s = redact(line, None);
        assert!(!s.contains("Ali") && !s.contains("AirPods"), "{s}");
        assert!(s.contains("çıkış aygıtı=\"<aygıt>\", biçim=F32"), "{s}");
        // İdempotent; iki satır; kapanmamış değer satır sonunda biter.
        assert_eq!(redact(&s, None), s);
        let s = redact("çıkış aygıtı=\"Ayşe\nbaşka satır", None);
        assert_eq!(s, "çıkış aygıtı=\"<aygıt>\nbaşka satır");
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
    fn a_message_cannot_imitate_a_section_header() {
        let r = Report {
            kind: Kind::Crash,
            version: "1".into(),
            os: "w".into(),
            message: "a\n=== yığın ===\nb\n=== son günlük ===\r\n=== ileti ===".into(),
            backtrace: "0: gerçek".into(),
            log_tail: "asıl".into(),
        };
        let parsed = Report::parse(&r.to_text(&[])).unwrap();
        assert_eq!(
            (parsed.backtrace.as_str(), parsed.log_tail.as_str()),
            ("0: gerçek", "asıl")
        );
        assert!(parsed.message.contains("\n === son günlük ===\n"));
        // Yeniden yazım aynı kalır.
        assert_eq!(Report::parse(&parsed.to_text(&[])), Some(parsed));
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

    #[test]
    fn escaped_json_camel_case_and_spaced_values_are_masked() {
        let s = redact(r#"{\"access_token\":\"DUMMY_TOKEN\",\"ok\":1}"#, None);
        assert!(!s.contains("DUMMY_TOKEN"), "{s}");
        assert!(s.contains(r#"\"ok\":1"#), "{s}");
        let s = redact(
            r#"{"visitorData":"CgtDUMMYvisitor","accountId":"123456","x":"y"}"#,
            None,
        );
        assert!(!s.contains("DUMMYvisitor") && !s.contains("123456"), "{s}");
        assert!(s.contains(r#""x":"y""#), "{s}");
        let s = redact(r#""access_token" : "abc def ghi" sonra"#, None);
        assert!(!s.contains("abc") && !s.contains("ghi"), "{s}");
        assert!(s.ends_with("sonra"), "{s}");
        let s = redact(r"{'refreshToken': 'DUMMY refresh'}", None);
        assert!(!s.contains("DUMMY"), "{s}");
        // İdempotent: ikinci maskeleme değeri değiştirmez.
        let once = redact(r#"{\"access_token\":\"DUMMY\"} C:\Users\ali\a"#, None);
        assert_eq!(redact(&once, None), once);
    }

    #[test]
    fn compound_and_camel_case_secret_keys_are_masked() {
        for text in [
            "po_token_session=ABCSECRET1",
            "oauth_token=ABCSECRET1",
            "session_id=ABCSECRET1",
            "sessionid=ABCSECRET1",
            "csrf_token: ABCSECRET1",
            "secret_key=ABCSECRET1",
            "private_key=ABCSECRET1",
            "poToken=ABCSECRET1",
            r#"{"poToken":"ABCSECRET1"}"#,
            r#"{\"clientSecret\":\"ABCSECRET1\"}"#,
            "X-Goog-Visitor-Id=ABCSECRET1 login_info=ABCSECRET1",
            "dataSyncId: ABCSECRET1",
            "__Secure-1PSID=ABCSECRET1",
            "VISITOR_INFO1_LIVE=ABCSECRET1 SAPISIDHASH=ABCSECRET1",
        ] {
            let s = redact(text, None);
            assert!(!s.contains("ABCSECRET1"), "{text} -> {s}");
        }
        // Sözcüklerin ortasında geçen sonekler maskelenmez.
        for text in [
            "monkey=ok",
            "keyboard: ok",
            "hotkey_count=3 tokens: 5",
            "sessions=4",
        ] {
            assert_eq!(redact(text, None), text);
        }
    }

    #[test]
    fn user_names_with_spaces_are_masked_whole() {
        let s = redact(r"C:\Users\Ali Veli\AppData\x ve D:\Users\Ayse\y", None);
        assert!(
            !s.contains("Ali") && !s.contains("Veli") && !s.contains("Ayse"),
            "{s}"
        );
        assert!(s.ends_with("y"), "{s}");
        // Ayraçla bitmeyen yol eski davranışı korur: ilk boşlukta durulur.
        assert_eq!(
            redact("/Users/mehmet açtı", None),
            "/Users/<kullanıcı> açtı"
        );
    }

    #[test]
    fn written_reports_and_the_hang_message_are_masked_centrally() {
        let dir = tempfile::tempdir().unwrap();
        set_game_state(r"oyun: C:\Users\gizlikisi\Games\x token=ABCDEF".into());
        let path = write_hang(dir.path(), None, 5000).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(
            !text.contains("gizlikisi") && !text.contains("ABCDEF"),
            "{text}"
        );
        let r = Report {
            kind: Kind::Crash,
            version: "0.2.3".into(),
            os: "w".into(),
            message: "cookie: SAPISID=zzzz\nikinci\u{1b}[31m\u{202e}satır".into(),
            backtrace: String::new(),
            log_tail: "password=hunter2".into(),
        };
        let p = write_report(dir.path(), &r, &[]).unwrap();
        let text = std::fs::read_to_string(p).unwrap();
        assert!(
            !text.contains("zzzz") && !text.contains("hunter2"),
            "{text}"
        );
        // İletideki denetim karakterleri günlükteki gibi görünür yazılır, satırlar korunur.
        assert!(!text.contains(['\u{1b}', '\u{202e}']), "{text}");
        assert!(text.contains("\nikinci"), "{text}");
    }

    #[test]
    fn hook_buffer_truncates_on_char_boundaries_without_overflow() {
        use std::fmt::Write as _;
        let mut b = FixedBuf::<8>::new();
        let _ = write!(b, "abcşşş");
        assert_eq!(std::str::from_utf8(b.as_bytes()).unwrap(), "abcşş");
        let _ = write!(b, "toolong");
        assert_eq!(b.as_bytes().len(), 8);
    }

    #[test]
    fn ring_tail_writes_the_newest_lines_that_fit() {
        let lines: VecDeque<String> = (0..5).map(|i| format!("satir-{i}")).collect();
        let mut b = FixedBuf::<20>::new();
        write_tail_of(&mut b, &lines);
        // Her satır 7 bayt + satır sonu = 8; 20 baytlık yer iki satır alır, en yenileri.
        assert_eq!(
            std::str::from_utf8(b.as_bytes()).unwrap(),
            "satir-3\nsatir-4\n"
        );
        let mut b = FixedBuf::<4>::new();
        write_tail_of(&mut b, &lines);
        assert!(b.as_bytes().is_empty());
    }

    #[test]
    fn unknown_ui_window_needs_a_triple_length_stall_to_report() {
        assert!(!should_report_hang(Some(true), 60_000, 5000));
        assert!(should_report_hang(Some(false), 5000, 5000));
        assert!(!should_report_hang(None, 6000, 5000));
        assert!(!should_report_hang(None, 14_999, 5000));
        assert!(should_report_hang(None, 15_000, 5000));
    }

    #[test]
    fn dump_dir_must_be_local_and_stale_partials_are_pruned() {
        assert!(!is_local_path(Path::new(r"\\sunucu\paylasim\Flowy\dumps")));
        assert!(!is_local_path(Path::new("//sunucu/paylasim/x")));
        if cfg!(windows) {
            assert!(is_local_path(Path::new(
                r"C:\Users\x\AppData\Local\Flowy\dumps"
            )));
            assert!(!is_local_path(Path::new(r"dumps")));
        }
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for n in [
            "hang-1.dmp",
            "hang-2.dmp",
            "hang-3.dmp",
            "hang-4.dmp.yaziliyor",
        ] {
            std::fs::write(d.join(n), "x").unwrap();
        }
        prune_dumps(d, MAX_DUMPS);
        let mut left: Vec<_> = std::fs::read_dir(d)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["hang-2.dmp", "hang-3.dmp"]);
    }

    #[test]
    fn startup_sanitizing_masks_an_unredacted_crash_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crash-20261212-000000-000.txt");
        std::fs::write(
            &path,
            "Flowy cokme raporu\ntür: cokme\nsürüm: 0.2.3\nos: w\n=== ileti ===\nC:\\Users\\kimse\\a token=SIR123\n\x1b[2J\u{202e}ters\r\n=== yığın ===\n=== son günlük ===\n",
        )
        .unwrap();
        sanitize_pending(dir.path());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("kimse") && !text.contains("SIR123"),
            "{text}"
        );
        assert!(!text.contains(['\x1b', '\u{202e}']), "{text:?}");
        assert!(text.contains("ters\r\n=== yığın ===\n"), "{text:?}");
        assert!(Report::parse(&text).is_some());
        sanitize_pending(dir.path());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn writer_retries_a_missing_file_and_keeps_lines_whole() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_path_buf();
        let (tx, rx) = sync_channel::<String>(4);
        let wd = d.clone();
        let h = std::thread::spawn(move || writer(&wd, &rx));
        tx.send("bir".into()).unwrap();
        tx.send("iki".into()).unwrap();
        drop(tx);
        h.join().unwrap();
        assert_eq!(
            std::fs::read(d.join("flowy.log")).unwrap(),
            b"bir\r\niki\r\n"
        );
    }
}
