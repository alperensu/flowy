//! "YouTube Music ile giriş" (Windows): Google'ın kendi giriş sayfası, sistemdeki WebView2 ile
//! ve **ayrı bir süreçte** açılır.
//!
//! Neden ayrı süreç: aynı süreçte ikinci bir pencere döngüsü (winit'in yanında) çökebiliyor;
//! ayrıca giriş bitince tarayıcı belleği tümüyle geri verilir. Giriş dışında WebView2'ye ait
//! hiçbir şey yüklenmez.
//!
//! Güvenlik sınırları:
//! - Çocuk süreç sayfaya betik eklemez, sayfa içeriğini ya da form alanlarını okumaz.
//! - Gezinme yalnız `https` ve [`host_allowed`] listesindeki konaklara açıktır.
//! - Çerezler yalnız çocuğun standart çıktısına bağlı adsız borudan geçer; argümana, ortam
//!   değişkenine, dosyaya ya da günlüğe yazılmaz. Yalnız `youtube.com`'un izin listesindeki
//!   çerezleri taşınır ([`flowy_ytmusic::auth::cookie_wanted`]) ve ana süreç yeniden süzer.
//! - Çocuk, ana süreçten "başla" baytı gelmeden tarayıcı açmaz; o sırada bir Windows işine
//!   bağlanır ve tarayıcı süreçleri takılmada ya da ana süreç çöktüğünde de sonlanır.
//! - Tarayıcı profili geçicidir: başarıda, iptalde ve hatada silinir; kalan olursa sonraki
//!   açılışta [`sweep`] siler.

mod google_domains;
#[cfg(windows)]
mod job;
#[cfg(windows)]
mod window;

use std::ffi::OsString;
use std::fmt;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Uygulamayı yalnız giriş penceresi olarak çalıştıran bayrak. Yanında tam olarak profil
/// klasörü ve dil etiketi bulunur; `flowy://` bağlantısıyla birlikte kullanılamaz.
pub const FLAG: &str = "--web-giris";
/// Geçici profillerin bulunduğu klasörün adı (önbellek klasörünün altında).
const PROFILES_DIR: &str = "web-giris";

/// İlk satır: iki süreç aynı exe olsa da biçim sürümü açıkça doğrulanır.
const HEADER: &str = "FLOWY-GIRIS 1";
const COOKIES: &str = "cookies";
const CANCELLED: &str = "cancelled";
const FAILED: &str = "failed ";
/// Çerçevenin son satırı. Tarayıcı süreçleri boruyu açık tutabilir; dosya sonu beklenmez.
const END: &str = ".";
/// Borudan okunan en çok bayt (izin listesindeki çerezler birkaç KiB tutar).
const MAX_FRAME: u64 = 128 * 1024;

/// Giriş penceresi en çok bu kadar açık kalır.
#[cfg(windows)]
const MAX_OPEN: Duration = Duration::from_secs(15 * 60);
/// Kapanması istenen çocuk bu sürede çıkmazsa sonlandırılır.
#[cfg(windows)]
const EXIT_GRACE: Duration = Duration::from_secs(10);

/// Oturum çerezleri (Netscape satırları). `Debug` çıktısı değer içermez.
pub struct Cookies(String);

impl Cookies {
    /// `YtMusic::import_cookie` için metin.
    pub fn as_text(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Cookies {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Cookies(..)")
    }
}

/// Girişin neden tamamlanamadığı (sayfa metni ya da adres taşımaz).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// WebView2 çalışma zamanı bu bilgisayarda yok.
    Runtime,
    /// Giriş, izin verilmeyen bir siteye yönlendi (ör. kurumun kendi giriş sayfası).
    Blocked,
    /// Pencere ya da tarayıcı açılamadı, çöktü ya da beklenmedik biçimde kapandı.
    Window,
    /// Pencere süre sınırına ulaştı.
    TimedOut,
}

impl Failure {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn code(self) -> &'static str {
        match self {
            Failure::Runtime => "runtime",
            Failure::Blocked => "blocked",
            Failure::Window => "window",
            Failure::TimedOut => "timeout",
        }
    }

    fn parse(code: &str) -> Failure {
        match code {
            "runtime" => Failure::Runtime,
            "blocked" => Failure::Blocked,
            "timeout" => Failure::TimedOut,
            _ => Failure::Window,
        }
    }
}

#[derive(Debug)]
pub enum Outcome {
    Cookies(Cookies),
    Cancelled,
    Failed(Failure),
}

/// Bu sistemde giriş penceresi var mı. Android WebView'de Google girişi desteklenmez; orada
/// ve diğer sistemlerde kodla giriş kalır.
pub const fn available() -> bool {
    cfg!(windows)
}

/// Geçici profillerin kök klasörü; `cache`: uygulamanın önbellek klasörü. Göreli klasör
/// (ör. göreli `FLOWY_DATA_DIR`) çalışma klasörüne göre tam yola çevrilir: tarayıcıya yalnız
/// tam yol verilir.
pub fn profiles_root(cache: &Path) -> PathBuf {
    let root = cache.join(PROFILES_DIR);
    std::path::absolute(&root).unwrap_or(root)
}

/// Ana sürecin, çocuk işe bağlandıktan sonra yazdığı bayt.
#[cfg_attr(not(windows), allow(dead_code))]
const GO: &[u8] = b"\n";

/// Çocuk: "başla" gelene kadar bekler. `false`: ana süreç vazgeçti ya da kapandı.
#[cfg_attr(not(windows), allow(dead_code))]
fn wait_for_go(input: &mut impl Read) -> bool {
    let mut byte = [0u8; 1];
    input.read_exact(&mut byte).is_ok()
}

/// Yalnız bizim açtığımız bir profil klasörü mü: `<tam yol>/web-giris/<uuid>`. Silme ve
/// tarayıcıya verme bundan geçmeden yapılmaz.
fn is_profile_dir(path: &Path) -> bool {
    path.is_absolute()
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == PROFILES_DIR)
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| uuid::Uuid::parse_str(name).is_ok())
}

/// Profili siler. Tarayıcı süreçleri dosyaları pencere kapandıktan sonra kısa süre tutabilir;
/// `pause` denemeler arasında çağrılır. Klasör kalmadıysa `true`.
fn remove_profile(path: &Path, tries: u32, mut pause: impl FnMut()) -> bool {
    if !is_profile_dir(path) {
        return false;
    }
    for attempt in 0..tries {
        if attempt > 0 {
            pause();
        }
        match std::fs::remove_dir_all(path) {
            Ok(()) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => {}
        }
    }
    false
}

/// Önceki çalışmadan kalan profilleri siler (açılışta, arka planda).
pub fn sweep(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        remove_profile(&entry.path(), 5, || {
            std::thread::sleep(Duration::from_millis(500));
        });
    }
    // Yalnız boşsa silinir.
    let _ = std::fs::remove_dir(root);
}

/// Girişin ihtiyaç duyduğu konaklar; tam ad eşleşir.
const HOSTS: &[&str] = &[
    "accounts.google.com",
    // Giriş sonrası kurtarma bilgisi ve geçiş anahtarı önerileri.
    "gds.google.com",
    "myaccount.google.com",
    "consent.google.com",
    // Robot doğrulaması (çerçeve).
    "www.google.com",
    "www.recaptcha.net",
    "accounts.youtube.com",
    "consent.youtube.com",
    "www.youtube.com",
    "m.youtube.com",
    "music.youtube.com",
];

fn host_allowed(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    HOSTS.contains(&host.as_str())
        || host
            .strip_prefix("accounts.google.")
            .is_some_and(|suffix| google_domains::GOOGLE_SUFFIXES.contains(&suffix))
}

/// Adrese gidilebilir mi: `https`, varsayılan kapı, kullanıcı bilgisi yok, izinli konak.
/// Çerçevelerde ayrıca boş sayfa (`about:blank`, `about:srcdoc`) olur.
#[cfg_attr(not(windows), allow(dead_code))]
fn url_allowed(url: &str, frame: bool) -> bool {
    if frame && matches!(url, "about:blank" | "about:srcdoc") {
        return true;
    }
    parse_https(url).is_some_and(|host| host_allowed(&host))
}

/// Girişin bittiği yer: YouTube Music'in kendisi.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_landing(url: &str) -> bool {
    parse_https(url).is_some_and(|host| host == "music.youtube.com")
}

/// `https://` adresinin konağı; kapı, kullanıcı bilgisi ya da başka şema varsa `None`.
fn parse_https(url: &str) -> Option<String> {
    let url = reqwest::Url::parse(url).ok()?;
    (url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.host_str().map(str::to_ascii_lowercase))
    .flatten()
}

/// Çerezi Netscape satırına çevirir; saklanmayacak ya da satırı bozacak olan `None`.
#[cfg_attr(not(windows), allow(dead_code))]
fn cookie_line(domain: &str, name: &str, value: &str) -> Option<String> {
    let clean = |text: &str| !text.is_empty() && !text.chars().any(char::is_control);
    (flowy_ytmusic::auth::cookie_wanted(domain, name) && clean(domain) && clean(value))
        .then(|| format!("{domain}\tTRUE\t/\tTRUE\t0\t{name}\t{value}"))
}

/// Çocuğun boruya yazdığı çerçeve.
#[cfg_attr(not(windows), allow(dead_code))]
fn encode(outcome: &Outcome) -> String {
    let body = match outcome {
        Outcome::Cookies(cookies) => format!("{COOKIES}\n{}", cookies.0.trim_end_matches('\n')),
        Outcome::Cancelled => CANCELLED.to_string(),
        Outcome::Failed(why) => format!("{FAILED}{}", why.code()),
    };
    format!("{HEADER}\n{body}\n{END}\n")
}

/// Çerçeveyi son satırına kadar okur; eksik, bozuk ya da çok büyükse `None`.
#[cfg_attr(not(windows), allow(dead_code))]
fn decode(input: impl Read) -> Option<Outcome> {
    let mut input = BufReader::new(input.take(MAX_FRAME));
    let mut next = || -> Option<String> {
        let mut line = String::new();
        input.read_line(&mut line).ok()?;
        line.strip_suffix('\n').map(str::to_string)
    };
    if next()? != HEADER {
        return None;
    }
    let status = next()?;
    let mut body = String::new();
    loop {
        let line = next()?;
        if line == END {
            break;
        }
        body.push_str(&line);
        body.push('\n');
    }
    match status.as_str() {
        COOKIES if !body.is_empty() => Some(Outcome::Cookies(Cookies(body))),
        CANCELLED if body.is_empty() => Some(Outcome::Cancelled),
        failed if body.is_empty() => failed
            .strip_prefix(FAILED)
            .map(|code| Outcome::Failed(Failure::parse(code))),
        _ => None,
    }
}

/// Çocuk sürecin komut satırı.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
struct ChildArgs {
    profile: PathBuf,
    language: String,
}

/// `args`: program adı olmadan komut satırı. `None`: giriş penceresi istenmiyor.
/// `Some(None)`: bayrak var ama biçim yanlış; süreç hiçbir şey yapmadan çıkar.
fn child_args(args: &[OsString]) -> Option<Option<ChildArgs>> {
    if args.first().is_none_or(|flag| flag != FLAG) {
        return None;
    }
    let [_, profile, language] = args else {
        return Some(None);
    };
    let profile = PathBuf::from(profile);
    let language = language.to_str().filter(|tag| {
        !tag.is_empty()
            && tag.len() <= 16
            && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    Some(match language {
        Some(language) if is_profile_dir(&profile) => Some(ChildArgs {
            profile,
            language: language.to_string(),
        }),
        _ => None,
    })
}

/// `main`'in ilk işi: süreç giriş penceresi için başlatıldıysa onu çalıştırır ve `true`
/// döner. Günlük, çökme raporu, tek örnek kilidi ve veritabanından önce çağrılır; böylece
/// oturum verisi bunların hiçbirine düşmez.
pub fn run_child_if_requested() -> bool {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match child_args(&args) {
        None => false,
        Some(None) => true,
        Some(Some(args)) => {
            #[cfg(windows)]
            window::child_main(&args.profile, &args.language);
            #[cfg(not(windows))]
            drop(args);
            true
        }
    }
}

/// Giriş penceresini açar ve sonucunu bekler (engelleyen iş parçacığında çağrılır). `stop`
/// `true` dönünce pencere kapatılır.
#[cfg(windows)]
pub fn run(root: &Path, language: &str, stop: impl Fn() -> bool) -> Outcome {
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Instant;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    let failed = || Outcome::Failed(Failure::Window);
    let profile = root.join(uuid::Uuid::new_v4().to_string());
    if !is_profile_dir(&profile) {
        return failed();
    }
    let Ok(exe) = std::env::current_exe() else {
        return failed();
    };
    if std::fs::create_dir_all(&profile).is_err() {
        return failed();
    }
    let mut command = Command::new(exe);
    command
        .arg(FLAG)
        .arg(&profile)
        .arg(language)
        // Çocuk ilk baytla başlar; borunun kapanmasından ana sürecin kapandığını ya da
        // vazgeçildiğini anlar.
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Tarayıcı satırları adres ya da çerez içerebilir: hiç okunmaz.
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    // Dışarıdan tarayıcı argümanı, başka profil ya da hata ayıklama kapısı verilemesin.
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("WEBVIEW2_")
        {
            command.env_remove(name);
        }
    }
    let Ok(mut child) = command.spawn() else {
        remove_profile(&profile, 1, || {});
        return failed();
    };
    // Bağlama çocuk tarayıcı açmadan yapılır. Olmazsa giriş yine çalışır; temizlik alttaki
    // bekleme ve sonlandırmaya kalır.
    let job = job::Job::contain(&child)
        .map_err(|e| crate::warn(format!("giriş penceresi işe bağlanamadı: {e}")))
        .ok();
    let mut keep_open = child.stdin.take();
    if let Some(pipe) = &mut keep_open {
        // Yazılamadıysa çocuk zaten kapanmıştır; aşağıda sonucu gelmez.
        let _ = pipe.write_all(GO);
    }
    let (tx, rx) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            let _ = tx.send(decode(out));
        });
    }
    let started = Instant::now();
    let outcome = loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Some(outcome)) => break outcome,
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => break failed(),
            Err(mpsc::RecvTimeoutError::Timeout) if stop() => break Outcome::Cancelled,
            Err(mpsc::RecvTimeoutError::Timeout) if started.elapsed() > MAX_OPEN => {
                break Outcome::Failed(Failure::TimedOut);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    };
    drop(keep_open);
    // Sonuç beklemez: çocuğun kapanması ve profilin silinmesi arka planda biter.
    std::thread::spawn(move || {
        let asked = Instant::now();
        while matches!(child.try_wait(), Ok(None)) {
            if asked.elapsed() > EXIT_GRACE {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // Takılan ya da sahipsiz kalan tarayıcı süreçleri profili tutmasın.
        drop(job);
        if !remove_profile(&profile, 20, || {
            std::thread::sleep(Duration::from_millis(500));
        }) {
            crate::warn("giriş penceresinin geçici profili silinemedi; sonraki açılışta silinecek");
        }
    });
    outcome
}

/// Giriş penceresi olmayan sistemler (bkz. [`available`]).
#[cfg(not(windows))]
pub fn run(_root: &Path, _language: &str, _stop: impl Fn() -> bool) -> Outcome {
    Outcome::Failed(Failure::Runtime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_sign_in_hosts_are_reachable() {
        for ok in [
            "https://accounts.google.com/ServiceLogin?service=youtube",
            "https://accounts.google.com.tr/accounts/SetSID",
            "https://ACCOUNTS.youtube.com/accounts/SetSID",
            "https://music.youtube.com/",
        ] {
            assert!(url_allowed(ok, false), "{ok}");
        }
        for bad in [
            "http://accounts.google.com/",
            "https://accounts.google.com:8443/",
            "https://user@accounts.google.com/",
            "https://accounts.google.com.evil.example/",
            "https://accounts.google.evil/",
            "https://accounts-google.com/",
            "https://evilyoutube.com/",
            "https://mail.google.com/",
            "https://idp.example/login",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
            "data:text/html,x",
            "about:blank",
            "",
        ] {
            assert!(!url_allowed(bad, false), "{bad}");
        }
        assert!(url_allowed("about:blank", true));
        assert!(!url_allowed("data:text/html,x", true));
    }

    #[test]
    fn landing_is_youtube_music_itself() {
        assert!(is_landing("https://music.youtube.com/?cbrd=1"));
        assert!(!is_landing(
            "https://accounts.google.com/?continue=https://music.youtube.com/"
        ));
        assert!(!is_landing("https://music.youtube.com.evil.example/"));
        assert!(!is_landing("http://music.youtube.com/"));
    }

    #[test]
    fn only_wanted_youtube_cookies_leave_the_window() {
        // Uydurma değerler.
        let line = cookie_line(".youtube.com", "SAPISID", "ornek").unwrap();
        assert_eq!(
            flowy_ytmusic::filter_cookies(&line).unwrap(),
            "SAPISID=ornek"
        );
        assert!(cookie_line(".google.com", "SAPISID", "ornek").is_none());
        assert!(cookie_line(".youtube.com", "_ga", "ornek").is_none());
        assert!(cookie_line(".youtube.com", "SID", "a\tb").is_none());
        assert!(cookie_line(".youtube.com", "SID", "a\n.").is_none());
        assert!(cookie_line(".youtube.com", "SID", "").is_none());
    }

    #[test]
    fn frame_round_trips_and_does_not_wait_for_the_end_of_the_pipe() {
        /// Çerçeveden sonra okunursa testi düşürür: tarayıcı boruyu açık tutabilir.
        struct NoMore;
        impl Read for NoMore {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                panic!("çerçeveden sonra okundu");
            }
        }
        let line = cookie_line(".youtube.com", "SAPISID", "ornek").unwrap();
        let sent = encode(&Outcome::Cookies(Cookies(line.clone())));
        let Some(Outcome::Cookies(got)) = decode(sent.as_bytes().chain(NoMore)) else {
            panic!("çerez bekleniyordu");
        };
        assert_eq!(got.as_text().trim_end(), line);
        assert!(!format!("{got:?}").contains("ornek"), "Debug değer yazmaz");

        assert!(matches!(
            decode(encode(&Outcome::Cancelled).as_bytes()),
            Some(Outcome::Cancelled)
        ));
        for why in [
            Failure::Runtime,
            Failure::Blocked,
            Failure::Window,
            Failure::TimedOut,
        ] {
            let sent = encode(&Outcome::Failed(why));
            assert!(
                matches!(decode(sent.as_bytes()), Some(Outcome::Failed(got)) if got == why),
                "{why:?}"
            );
        }
    }

    #[test]
    fn broken_or_oversized_frames_are_refused() {
        for bad in [
            "",
            "cookies\nx\n.\n",
            "FLOWY-GIRIS 1\ncookies\n.\n",
            "FLOWY-GIRIS 1\ncookies\nx\n",
            "FLOWY-GIRIS 1\ncancelled\nx\n.\n",
            "FLOWY-GIRIS 1\nbaska\n.\n",
        ] {
            assert!(decode(bad.as_bytes()).is_none(), "{bad:?}");
        }
        let endless = std::io::repeat(b'a');
        assert!(decode("FLOWY-GIRIS 1\ncookies\n".as_bytes().chain(endless)).is_none());
    }

    #[test]
    fn child_starts_only_with_its_exact_command_line() {
        let dir = tempfile::tempdir().unwrap();
        let profile = profiles_root(dir.path()).join(uuid::Uuid::new_v4().to_string());
        let args = |list: &[&OsString]| list.iter().map(|a| (*a).clone()).collect::<Vec<_>>();
        let (flag, tr) = (OsString::from(FLAG), OsString::from("pt-BR"));
        let good = profile.clone().into_os_string();
        assert_eq!(child_args(&[]), None);
        assert_eq!(child_args(&args(&[&tr, &flag])), None);
        assert_eq!(
            child_args(&args(&[&flag, &good, &tr])),
            Some(Some(ChildArgs {
                profile: profile.clone(),
                language: "pt-BR".into(),
            }))
        );
        assert_eq!(child_args(&args(&[&flag])), Some(None));
        assert_eq!(child_args(&args(&[&flag, &good, &tr, &tr])), Some(None));
        let elsewhere = dir.path().as_os_str().to_owned();
        assert_eq!(child_args(&args(&[&flag, &elsewhere, &tr])), Some(None));
        let odd = OsString::from("tr --remote-debugging-port=1");
        assert_eq!(child_args(&args(&[&flag, &good, &odd])), Some(None));
    }

    #[test]
    fn a_relative_cache_folder_still_gives_an_absolute_profile_root() {
        let root = profiles_root(Path::new("portable-data"));
        assert!(root.is_absolute());
        assert!(is_profile_dir(&root.join(uuid::Uuid::new_v4().to_string())));
    }

    #[test]
    fn child_waits_for_the_parent_before_starting() {
        assert!(wait_for_go(&mut &GO[..]));
        assert!(!wait_for_go(&mut std::io::empty()));
    }

    #[test]
    fn leftover_profiles_are_swept_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let root = profiles_root(dir.path());
        let stale = root.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(stale.join("EBWebView")).unwrap();
        std::fs::write(stale.join("EBWebView").join("x"), b"x").unwrap();
        let other = root.join("baska");
        std::fs::create_dir_all(&other).unwrap();
        sweep(&root);
        assert!(!stale.exists());
        assert!(other.exists());
        std::fs::remove_dir(&other).unwrap();
        sweep(&root);
        assert!(!root.exists());
        assert!(!remove_profile(dir.path(), 1, || {}));
        assert!(dir.path().exists());
    }
}
