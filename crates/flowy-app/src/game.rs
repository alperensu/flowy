//! Oyun modu: bir oyun çalışırken Flowy en az kaynakla çalışır, müzik sürer.
//!
//! Bu modül saf mantıktır (test edilir): pencere/süreç sınıflandırması, 3 sn kararlılık
//! beklemesi (debounce), giriş/çıkış eylem planı ve ayarların okunması. Windows'a özgü
//! algılama (ön plan kancası, süreç yolu) ikili dosyada `system/game.rs` içindedir.
//!
//! Etkin geçersiz kılmalar (hareket 0, ön yükleme yalnız adres) hafif moddaki gibi yalnız
//! etkin değerlere uygulanır; kayıtlı tercihler hiçbir zaman değiştirilmez.

use crate::i18n::{t, tf};
use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use flowy_core::PreloadMode;

/// Oyunun girmesi/çıkması için durumun bu kadar süre değişmeden kalması gerekir.
pub const DEBOUNCE: Duration = Duration::from_secs(3);
/// Oyun algılanmışken (izlenen süreç) ya da mod etkinken yeniden değerlendirme: oyunun süreci
/// kapanınca mod kalkar. Yoklamanın kendisi algılayıcı iş parçacığındadır; arayüz yalnız istek
/// bırakır. İzlenen süreç tutamağı tutulabildiyse her tur tek bir `WaitForSingleObject(0)`tır.
pub const ACTIVE_RECHECK: Duration = Duration::from_secs(5);
/// Oyun henüz algılanmamışken ön planda tam ekrana geçebilecek başka bir pencere varsa,
/// odak değişmeden tam ekrana geçen oyunu yakalamak için en sık yeniden değerlendirme.
/// Bu gerçek bir 5 sn'lik yoklamadır (Windows pencere boyutu olayı dinlenmez); yalnız
/// aşağıdaki koşullarda çalışır ve her turu tek ön pencere sorgusudur.
pub const IDLE_RECHECK: Duration = Duration::from_secs(5);

/// Yeniden değerlendirme zamanlayıcısının aralığı; `None` ise zamanlayıcı çalışmaz: mod
/// kapalıyken, Flowy odaktayken ya da ön pencere tam ekrana geçemezken (yok, küçültülmüş,
/// kabuk, hariç tutulmuş; bkz. [`WindowInfo::could_go_fullscreen`]) hiçbir şey kurulmaz.
pub fn recheck_interval(
    mode: Mode,
    engaged_or_detected: bool,
    flowy_focused: bool,
    has_foreground: bool,
) -> Option<Duration> {
    if mode == Mode::Off {
        return None;
    }
    if engaged_or_detected {
        return Some(ACTIVE_RECHECK);
    }
    (has_foreground && !flowy_focused).then_some(IDLE_RECHECK)
}

/// Ayar anahtarları.
pub mod keys {
    /// `"auto" | "on" | "off"`, varsayılan `"auto"`.
    pub const MODE: &str = "game.mode";
    /// `bool`, varsayılan açık: oyun sırasında indirmeleri duraklat.
    pub const PAUSE_DOWNLOADS: &str = "game.pause_downloads";
    /// `Vec<String>`: kullanıcının oyun olarak eklediği exe dosya adları.
    pub const LIST: &str = "game.list";
    /// `Vec<String>`: hiçbir zaman oyun sayılmayan exe dosya adları (her kuralı ezer).
    pub const EXCLUDE: &str = "game.exclude";
}

/// Kullanıcının mod seçimi.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Auto,
    Always,
    Off,
}

impl Mode {
    pub fn parse(s: &str) -> Mode {
        match s {
            "on" => Mode::Always,
            "off" => Mode::Off,
            _ => Mode::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Auto => "auto",
            Mode::Always => "on",
            Mode::Off => "off",
        }
    }

    /// Arayüzdeki çip sırası: 0 Otomatik, 1 Her zaman açık, 2 Kapalı.
    pub fn index(self) -> i32 {
        match self {
            Mode::Auto => 0,
            Mode::Always => 1,
            Mode::Off => 2,
        }
    }

    pub fn from_index(i: i32) -> Mode {
        match i {
            1 => Mode::Always,
            2 => Mode::Off,
            _ => Mode::Auto,
        }
    }
}

/// Oyun modu ayarları.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub mode: Mode,
    pub pause_downloads: bool,
    /// Kullanıcının oyun listesi (exe dosya adları).
    pub games: Vec<String>,
    /// Hariç tutulanlar (exe dosya adları).
    pub excluded: Vec<String>,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            mode: Mode::Auto,
            pause_downloads: true,
            games: Vec::new(),
            excluded: Vec::new(),
        }
    }
}

impl Config {
    pub fn load(st: &flowy_store::Store) -> Config {
        let d = Config::default();
        Config {
            mode: Mode::parse(&st.get::<String>(keys::MODE).unwrap_or_default()),
            pause_downloads: st.get(keys::PAUSE_DOWNLOADS).unwrap_or(d.pause_downloads),
            games: clean_list(st.get(keys::LIST).unwrap_or_default()),
            excluded: clean_list(st.get(keys::EXCLUDE).unwrap_or_default()),
        }
    }
}

/// Boş ve yinelenen (büyük/küçük harf duyarsız) adları atar.
fn clean_list(v: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in v {
        let s = s.trim().to_string();
        if !s.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(&s)) {
            out.push(s);
        }
    }
    out
}

/// Listeye exe adını ekler (yoksa). Değiştiyse `true`.
pub fn list_add(list: &mut Vec<String>, exe: &str) -> bool {
    let exe = exe.trim();
    if exe.is_empty() || list.iter().any(|o| o.eq_ignore_ascii_case(exe)) {
        return false;
    }
    list.push(exe.to_string());
    true
}

/// Yoldan exe dosya adı ("C:\\Oyun\\game.exe" → "game.exe").
pub fn exe_name(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_string()
}

/// Uzantısız, küçük harfli ad ("Game.EXE" → "game").
fn stem_lower(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    match lower.strip_suffix(".exe") {
        Some(s) => s.to_string(),
        None => lower,
    }
}

fn list_has(list: &[String], exe: &str) -> bool {
    let stem = stem_lower(exe);
    list.iter().any(|o| stem_lower(&exe_name(o)) == stem)
}

/// Tam ekranda olsa da oyun sayılmayan bilinen uygulamalar (kural b için).
pub const NON_GAMES: &[&str] = &[
    "explorer",
    "chrome",
    "msedge",
    "firefox",
    "vlc",
    "mpv",
    "potplayer",
    "potplayer64",
    "potplayermini",
    "potplayermini64",
    "teams",
    "ms-teams",
    "zoom",
    "flowy",
    "flowy-app",
];

pub fn builtin_non_game(exe: &str) -> bool {
    let stem = stem_lower(exe);
    NON_GAMES.contains(&stem.as_str())
}

/// Bilinen oyun kitaplığı klasörleri (küçük harf, ters bölü ile).
const GAME_DIRS: &[&str] = &[
    "\\steamapps\\common\\",
    "\\epic games\\",
    "\\riot games\\",
    "\\battle.net\\",
    "\\gog galaxy\\games\\",
    "\\ea games\\",
    "\\ubisoft game launcher\\games\\",
    "\\xboxgames\\",
];

/// Oyun klasörlerinde duran mağaza/başlatıcı uygulamaları: oyun değildir.
const LAUNCHERS: &[&str] = &[
    "battle.net",
    "battle.net launcher",
    "agent",
    "epicgameslauncher",
    "epicwebhelper",
    "riotclientservices",
    "riotclientux",
    "riotclientuxrender",
    "galaxyclient",
    "galaxyclient helper",
    "eadesktop",
    "ealauncher",
    "upc",
    "ubisoftconnect",
    "uplaywebcore",
];

/// Kural (c): exe yolu bilinen bir oyun klasöründe mi. `WindowsApps` altındaki paketler
/// yalnız exe'nin klasöründe oyun bildirimi (`MicrosoftGame.config`) varsa sayılır;
/// `has_game_manifest` bu denetimi yapar (en iyi çaba, yalnız dosya varlığına bakılır).
pub fn game_path(path: &str, has_game_manifest: impl Fn(&Path) -> bool) -> bool {
    let p = path.replace('/', "\\").to_ascii_lowercase();
    if LAUNCHERS.contains(&stem_lower(&exe_name(&p)).as_str())
        || p.contains("\\epic games\\launcher\\")
    {
        return false;
    }
    if GAME_DIRS.iter().any(|d| p.contains(d)) {
        return true;
    }
    if p.contains("\\windowsapps\\") {
        let dir = Path::new(path).parent();
        return dir.is_some_and(has_game_manifest);
    }
    false
}

/// Dikdörtgen (ekran pikseli).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    /// `self`, `other`ı tamamen kaplıyor mu.
    pub fn covers(&self, other: &Rect) -> bool {
        other.right > other.left
            && other.bottom > other.top
            && self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
    }
}

/// `SHQueryUserNotificationState` sonucu (yalnız ilgili durumlar).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quns {
    /// QUNS_RUNNING_D3D_FULL_SCREEN: özel (exclusive) tam ekran Direct3D uygulaması.
    D3dFullScreen,
    /// QUNS_BUSY: tam ekran uygulama ya da sunum.
    Busy,
    #[default]
    Other,
}

/// Ön plandaki pencere hakkında bilinenler. Hepsi algılayıcı iş parçacığında toplanır; arayüz
/// iş parçacığı yabancı bir pencereye ya da sürece hiç dokunmaz.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WindowInfo {
    /// Flowy'nin kendi penceresi.
    pub own: bool,
    /// Kabuk ya da masaüstü (Progman/WorkerW, GetShellWindow, GetDesktopWindow).
    pub shell: bool,
    pub visible: bool,
    pub minimized: bool,
    /// Başlık çubuğu (WS_CAPTION) var mı: büyütülmüş sıradan pencereler kenarlıksız tam ekran
    /// sayılmasın (görev çubuğu otomatik gizliyken büyütülmüş pencere de ekranı kaplar).
    pub caption: bool,
    pub rect: Rect,
    pub monitor: Rect,
    /// Sürecin exe dosya adı (Toolhelp anlık görüntüsünden; süreç açılmaz). Bilinmiyorsa `None`.
    pub exe: Option<String>,
    /// Sürecin tam exe yolu; yalnız ad kuralları karar veremediyse (`needs_path`) sorgulanır.
    /// Süreç açılamadıysa (yükseltilmiş, hile koruması) `None`.
    pub path: Option<String>,
    /// Pencere sınıfı (`GetClassNameW`).
    pub class: String,
    /// Pencere başlığı: yalnız Java süreçlerinde (Minecraft) okunur, başka yerde `None`.
    pub title: Option<String>,
}

impl WindowInfo {
    /// Ön plandaki bu pencere odak değişmeden tam ekrana geçip oyun sayılabilir mi (5 sn'lik
    /// yeniden değerlendirme yalnız bu durumda gerekir): görünür, küçültülmemiş, Flowy'nin
    /// kendisi ya da kabuk değil ve kullanıcının hariç tuttuğu bir uygulama değil.
    pub fn could_go_fullscreen(&self, cfg: &Config) -> bool {
        if self.own || self.shell || !self.visible || self.minimized {
            return false;
        }
        !self
            .exe
            .as_deref()
            .is_some_and(|n| list_has(&cfg.excluded, n))
    }

    /// Kural (b): kenarlıksız tam ekran (bulunduğu ekranı tamamen kaplar, başlık yok).
    pub fn borderless_fullscreen(&self) -> bool {
        self.visible && !self.minimized && !self.caption && self.rect.covers(&self.monitor)
    }

    /// Pencere ekranının en az %75 genişliğini ve yüksekliğini kaplıyor mu (sınıf sezgisi).
    pub fn large(&self) -> bool {
        let (w, h) = (
            i64::from(self.rect.right) - i64::from(self.rect.left),
            i64::from(self.rect.bottom) - i64::from(self.rect.top),
        );
        let (mw, mh) = (
            i64::from(self.monitor.right) - i64::from(self.monitor.left),
            i64::from(self.monitor.bottom) - i64::from(self.monitor.top),
        );
        mw > 0 && mh > 0 && w * 4 >= mw * 3 && h * 4 >= mh * 3
    }
}

/// Exe adı bilinmeyen tam ekran pencere için gösterilen ad.
pub const UNKNOWN_APP: &str = "tam ekran uygulama";

/// Yerleşik oyun listesi: (uzantısız küçük harfli exe adı, gösterilen ad). Süreç açılmadan, yalnız
/// exe adından tanınır; hile korumalı (Vanguard, EAC) oyunlar da böylece bulunur.
pub const BUILTIN_GAMES: &[(&str, &str)] = &[
    ("valorant-win64-shipping", "VALORANT"),
    ("leagueoflegends", "League of Legends"),
    ("league of legends", "League of Legends"),
    ("cs2", "Counter-Strike 2"),
    ("fortniteclient-win64-shipping", "Fortnite"),
    ("r5apex", "Apex Legends"),
    ("r5apex_dx12", "Apex Legends"),
    ("gta5", "GTA V"),
    ("gta5_enhanced", "GTA V"),
    ("rocketleague", "Rocket League"),
    ("overwatch", "Overwatch"),
    ("eldenring", "ELDEN RING"),
    ("minecraft.windows", "Minecraft"),
];

/// Minecraft Java sürümü `javaw.exe` (ya da `java.exe`) ile çalışır: yalnız pencere başlığı
/// "Minecraft" ile başlıyorsa ya da pencere sınıfı GLFW/LWJGL ise oyun sayılır.
const JAVA_STEMS: &[&str] = &["javaw", "java"];
const MINECRAFT_CLASSES: &[&str] = &["GLFW30", "LWJGL"];

/// Unreal ve Unity oyun pencerelerinin sınıfları (büyük pencerede oyun sayılır).
const ENGINE_CLASSES: &[&str] = &["UnrealWindow", "UnityWndClass"];

/// Aynı pencere sınıfını kullanan ama oyun olmayan araçlar (düzenleyiciler).
const ENGINE_TOOLS: &[&str] = &[
    "unrealeditor",
    "ue4editor",
    "ue5editor",
    "unity",
    "unity hub",
    "unrealinsights",
];

/// Yerleşik listede ya da Minecraft kuralında eşleşen oyunun gösterilen adı.
pub fn builtin_game(exe: &str, class: &str, title: Option<&str>) -> Option<&'static str> {
    let stem = stem_lower(exe);
    if let Some((_, label)) = BUILTIN_GAMES.iter().find(|(s, _)| *s == stem) {
        return Some(label);
    }
    if JAVA_STEMS.contains(&stem.as_str()) {
        let titled = title.is_some_and(|t| {
            t.trim_start()
                .get(..9)
                .is_some_and(|p| p.eq_ignore_ascii_case("minecraft"))
        });
        if titled || MINECRAFT_CLASSES.contains(&class) {
            return Some("Minecraft");
        }
    }
    None
}

fn is_launcher(exe: &str) -> bool {
    LAUNCHERS.contains(&stem_lower(exe).as_str())
}

/// Ad kuralları karar veremedi mi; öyleyse algılayıcı exe yolunu (OpenProcess) sorgular.
/// Hariç tutulan, listedeki, yerleşik, başlatıcı ya da Flowy olan süreç hiç açılmaz.
pub fn needs_path(win: &WindowInfo, cfg: &Config) -> bool {
    if win.own || win.shell {
        return false;
    }
    let Some(n) = win.exe.as_deref() else {
        return true;
    };
    !(list_has(&cfg.excluded, n)
        || list_has(&cfg.games, n)
        || stem_lower(n).starts_with("flowy")
        || is_launcher(n)
        || builtin_game(n, &win.class, win.title.as_deref()).is_some())
}

/// Ön plandaki pencere bir oyun mu; oyunsa durum satırında gösterilecek ad.
///
/// Öncelik: Flowy/kabuk hiçbir zaman → kullanıcının hariç tuttukları → kullanıcının oyun
/// listesi → yerleşik oyun listesi (exe adı; Minecraft için başlık/sınıf) → başlatıcılar hiçbir
/// zaman → (c) bilinen oyun klasörü (yol) → Unreal/Unity pencere sınıfı (büyük pencere,
/// düzenleyiciler hariç) → (a) QUNS özel tam ekran Direct3D → (b) kenarlıksız tam ekran (bilinen
/// oyun olmayanlar hariç). Adı bilinmeyen kenarlıksız tam ekran pencere oyun sayılır.
pub fn classify(
    win: Option<&WindowInfo>,
    quns: Quns,
    cfg: &Config,
    has_game_manifest: impl Fn(&Path) -> bool,
) -> Option<String> {
    classify_detail(win, quns, cfg, has_game_manifest).map(|(label, _)| label)
}

/// `classify` ile aynı; ikinci değer eşleşmenin süreç takibine uygun olup olmadığı (kullanıcı
/// listesi, yerleşik liste, oyun klasörü ya da motor pencere sınıfı: evet; yalnız QUNS ya da
/// kenarlıksız tam ekran: hayır).
pub fn classify_detail(
    win: Option<&WindowInfo>,
    quns: Quns,
    cfg: &Config,
    has_game_manifest: impl Fn(&Path) -> bool,
) -> Option<(String, bool)> {
    let w = win?;
    if w.own || w.shell {
        return None;
    }
    let name = w.exe.clone().or_else(|| w.path.as_deref().map(exe_name));
    let label = || name.clone().unwrap_or_else(|| UNKNOWN_APP.to_string());
    if let Some(n) = &name {
        if list_has(&cfg.excluded, n) {
            return None;
        }
        if list_has(&cfg.games, n) {
            return Some((n.clone(), true));
        }
        if stem_lower(n).starts_with("flowy") {
            return None;
        }
        if let Some(game) = builtin_game(n, &w.class, w.title.as_deref()) {
            return Some((game.to_string(), true));
        }
        if is_launcher(n) {
            return None;
        }
    }
    if let Some(path) = w.path.as_deref()
        && game_path(path, &has_game_manifest)
    {
        return Some((label(), true));
    }
    let engine_tool = name
        .as_deref()
        .is_some_and(|n| ENGINE_TOOLS.contains(&stem_lower(n).as_str()));
    if ENGINE_CLASSES.contains(&w.class.as_str())
        && !engine_tool
        && w.visible
        && !w.minimized
        && w.large()
    {
        return Some((label(), true));
    }
    if quns == Quns::D3dFullScreen {
        return Some((label(), false));
    }
    let known_non_game = name.as_deref().is_some_and(builtin_non_game);
    if w.borderless_fullscreen() && !known_non_game {
        return Some((label(), false));
    }
    None
}

// --- Oyun süreci takibi (oyun çalıştığı sürece mod sürer) ---

/// Bir süreci kimliğiyle tanımlar: pid yeniden kullanılsa da başka süreç aynı sayılmaz.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcId {
    pub pid: u32,
    /// Exe dosya adı (Toolhelp).
    pub exe: String,
    /// Üst süreç (Toolhelp; süreç ömrü boyunca değişmez).
    pub parent: u32,
    /// Oluşturulma zamanı (`GetProcessTimes`, FILETIME); süreç açılamadıysa `None`.
    pub created: Option<u64>,
}

/// `now` (yeni anlık görüntüdeki aynı pid) izlenen süreçle aynı mı: pid, exe adı ve üst süreç
/// eşit olmalı; iki tarafta da oluşturulma zamanı biliniyorsa o da eşit olmalı.
pub fn same_process(tracked: &ProcId, now: &ProcId) -> bool {
    tracked.pid == now.pid
        && tracked.exe.eq_ignore_ascii_case(&now.exe)
        && tracked.parent == now.parent
        && match (tracked.created, now.created) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
}

/// İzlenen oyun.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tracked {
    pub id: ProcId,
    pub label: String,
}

/// Ön plandaki oyunun süreci: izlenebilir mi (`latch`). Yalnız adla, yolla ya da motor pencere
/// sınıfıyla tanınan oyunlar izlenir; yalnız QUNS ya da kenarlıksız tam ekranla tanınanlar
/// (video, ekran alıntısı, F11) ön plandan çıkınca sayılmaz.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Foreground {
    pub id: ProcId,
    pub label: String,
    pub latch: bool,
}

/// Oyun takibi: ön planda `DEBOUNCE` boyunca kesintisiz oyun olarak algılanan süreç, kapanana
/// kadar algılanmış kalır (Alt+Tab ile Flowy'ye ya da başka uygulamaya geçmek modu kaldırmaz).
/// Daha kısa bir görünme (bir anlık tam ekran) takibe girmez; oyun ön plandayken yine sayılır.
/// Mod kapatılır ya da oyunun exe'si hariç tutulursa takip hemen biter.
#[derive(Debug, Clone, Default)]
pub struct Sticky {
    tracked: Option<Tracked>,
    /// Takibe aday süreç ve ön planda oyun olarak ilk görüldüğü an.
    candidate: Option<(u32, Instant)>,
}

impl Sticky {
    pub fn tracked(&self) -> Option<&Tracked> {
        self.tracked.as_ref()
    }

    /// `foreground`: ön plandaki pencere oyunsa. `alive`: izlenen süreç hâlâ çalışıyor ve aynı
    /// süreç mi (algılayıcı tutamak ya da anlık görüntüyle denetler). Dönen değer: algılanmış
    /// sayılan oyunun adı (ön plandaki oyun önce gelir, yoksa izlenen).
    pub fn update(
        &mut self,
        foreground: Option<Foreground>,
        cfg: &Config,
        now: Instant,
        alive: impl FnOnce(&ProcId) -> bool,
    ) -> Option<String> {
        if cfg.mode == Mode::Off {
            // Mod kapalı: hiçbir şey izlenmez; gösterge yalnız ön plandaki oyunu söyler.
            self.tracked = None;
            self.candidate = None;
            return foreground.map(|f| f.label);
        }
        if let Some(t) = &self.tracked
            && (list_has(&cfg.excluded, &t.id.exe) || !alive(&t.id))
        {
            self.tracked = None;
        }
        let Some(fg) = foreground else {
            self.candidate = None;
            return self.tracked.as_ref().map(|t| t.label.clone());
        };
        let same = self.tracked.as_ref().is_some_and(|t| t.id.pid == fg.id.pid);
        if same {
            self.candidate = None;
        } else if fg.latch && !fg.id.exe.is_empty() && !list_has(&cfg.excluded, &fg.id.exe) {
            match self.candidate {
                Some((pid, since)) if pid == fg.id.pid => {
                    if now.saturating_duration_since(since) >= DEBOUNCE {
                        self.candidate = None;
                        self.tracked = Some(Tracked {
                            id: fg.id,
                            label: fg.label.clone(),
                        });
                    }
                }
                _ => self.candidate = Some((fg.id.pid, now)),
            }
        } else {
            self.candidate = None;
        }
        Some(fg.label)
    }

    pub fn clear(&mut self) {
        self.tracked = None;
    }

    /// İzlenen sürecin oluşturulma zamanını kaydeder (algılayıcı süreci açabildiyse).
    pub fn set_created(&mut self, pid: u32, created: Option<u64>) {
        if let Some(t) = &mut self.tracked
            && t.id.pid == pid
        {
            t.id.created = created;
        }
    }
}

// --- Arayüz ile algılayıcı iş parçacığı arasında el değiştirme ---

/// Tek yuvalı posta kutusu: bekleyen en son istek tutulur, eskisi ezilir (olay fırtınası tek
/// yoklamaya iner). `put` yuva boşken `true` döner: algılayıcı uyandırılmalı.
#[derive(Debug)]
pub struct Slot<T>(std::sync::Mutex<Option<T>>);

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Slot(std::sync::Mutex::new(None))
    }
}

impl<T> Slot<T> {
    pub fn put(&self, v: T) -> bool {
        let mut g = self.0.lock().unwrap_or_else(|p| p.into_inner());
        g.replace(v).is_none()
    }

    pub fn take(&self) -> Option<T> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).take()
    }
}

/// İstek sıra numaraları: arayüz yalnız son uygulanandan yeni ve hâlâ geçerli (algılayıcı
/// yeniden kurulmadan önce istenmiş) sonuçları kabul eder.
#[derive(Debug, Clone, Default)]
pub struct Handoff {
    next: u64,
    applied: u64,
    floor: u64,
}

impl Handoff {
    /// Yeni istek numarası.
    pub fn request(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Sonuç uygulanmalı mı.
    pub fn accept(&mut self, seq: u64) -> bool {
        if seq > self.applied && seq > self.floor && seq <= self.next {
            self.applied = seq;
            true
        } else {
            false
        }
    }

    /// Bu ana kadar istenen her şeyin sonucu geçersiz (ayar değişti ya da durduruldu).
    pub fn invalidate(&mut self) {
        self.floor = self.next;
    }
}

/// 3 sn kararlılık beklemesi: ham değer değişince hemen değil, aynı değer `DEBOUNCE` boyunca
/// sürünce kabul edilir.
#[derive(Debug, Clone, Default)]
pub struct Debounce {
    active: bool,
    pending: Option<(bool, Instant)>,
}

/// `Debounce::observe` sonucu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Kabul edilen durum değişmedi, beklenen bir şey yok.
    Stable,
    /// Ham durum farklı; bu süre sonra yeniden değerlendirilmeli.
    Wait(Duration),
    /// Kabul edilen durum değişti.
    Changed(bool),
}

impl Debounce {
    pub fn active(&self) -> bool {
        self.active
    }

    pub fn observe(&mut self, raw: bool, now: Instant) -> Step {
        if raw == self.active {
            self.pending = None;
            return Step::Stable;
        }
        match self.pending {
            Some((v, since)) if v == raw => {
                let elapsed = now.saturating_duration_since(since);
                if elapsed >= DEBOUNCE {
                    self.active = raw;
                    self.pending = None;
                    Step::Changed(raw)
                } else {
                    Step::Wait(DEBOUNCE - elapsed)
                }
            }
            _ => {
                self.pending = Some((raw, now));
                Step::Wait(DEBOUNCE)
            }
        }
    }
}

/// Uygulanan oyun modu durumu: hangi kısıtlar açık.
///
/// İki katman vardır:
/// - **Oyun katmanı** (`engaged`): oyun çalıştığı sürece, Flowy odakta olsa da sürer. İndirmeler
///   (ayara göre) ve ana sayfa yenilemesi gibi arka plan işleri bekler, ön yükleme en çok "yalnız
///   adres" olur, süreç önceliği düşer (arayüz iş parçacığı normal
///   önceliğe yükseltilir), tepsi ipucuna ek gelir; girişte bir kez görsel önbellek bırakılıp
///   çalışma kümesi küçültülür (arka planda).
/// - **Arayüz katmanı** (`ui_quiet`): yalnız oyun katmanı açık ve Flowy odakta değilken. Hareket
///   0, konuma bağlı yeniden çizimler durur, bildirimler gösterilmez, akor çözümlemesi başlamaz. Flowy'ye geçince bu katman
///   hemen kalkar: arayüz tam hareketli ve duyarlı olur, oyun katmanı sürer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Applied {
    /// Oyun katmanı açık.
    pub engaged: bool,
    /// Arayüz katmanı açık (`engaged` ve Flowy odakta değil).
    pub ui_quiet: bool,
    /// İndirmeler bekletiliyor.
    pub hold_downloads: bool,
}

/// Modun etkin olup olmadığı (algılanan oyuna ve seçime göre). "Her zaman açık" oyun yokken
/// yalnız Flowy arka plandayken uygulanır.
pub fn mode_active(mode: Mode, detected: bool, flowy_focused: bool) -> bool {
    match mode {
        Mode::Off => false,
        Mode::Always => detected || !flowy_focused,
        Mode::Auto => detected,
    }
}

/// Hedef durum.
pub fn target(mode: Mode, detected: bool, flowy_focused: bool, cfg: &Config) -> Applied {
    let engaged = mode_active(mode, detected, flowy_focused);
    Applied {
        engaged,
        ui_quiet: engaged && !flowy_focused,
        hold_downloads: engaged && cfg.pause_downloads,
    }
}

/// Tek tek uygulanacak eylemler (sıra önemlidir).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Bildirimleri (toast) bastır / serbest bırak (arayüz katmanı).
    MuteToasts(bool),
    /// Etkin hareket 0 (kayıtlı seviye korunur) / geri (arayüz katmanı).
    MotionOff(bool),
    /// Gerekmeyen yeniden çizimleri (konum, kapak geçişleri) durdur / bekleyenleri uygula
    /// (arayüz katmanı).
    QuietRedraws(bool),
    /// Ön yükleme en çok "yalnız adres" / kullanıcının seçimi.
    LimitPreload(bool),
    /// Ana sayfa yenileme gibi arka plan işlerini beklet / sürdür.
    HoldBackground(bool),
    /// İndirmeleri beklet / sürdür.
    HoldDownloads(bool),
    /// Bellekteki görsel önbellekleri bırak (çıkışta tembelce yeniden dolar).
    DropImageCaches,
    /// `SetProcessWorkingSetSize(-1, -1)`: çalışma kümesini bir kez küçült (arka planda).
    TrimWorkingSet,
    /// Süreç önceliği BELOW_NORMAL (arayüz iş parçacığı yükseltilir) / önceki değer.
    LowerPriority(bool),
    /// Tepsi ipucuna " · Oyun modu" eki.
    TraySuffix(bool),
}

/// `prev` durumundan `next` durumuna geçiş eylemleri. Girişte önce arayüz susturulur, sonra
/// oyun katmanı: işler bekletilir, bellek bırakılıp çalışma kümesi küçültülür, en son öncelik
/// düşürülür. Çıkışta tersine: önce öncelik geri gelir, sonra hareket ve bekleyen işler.
pub fn transition(prev: Applied, next: Applied) -> Vec<Action> {
    let mut v = Vec::new();
    let leaving = prev.engaged && !next.engaged;
    if leaving {
        v.push(Action::LowerPriority(false));
    }
    if !prev.ui_quiet && next.ui_quiet {
        v.extend([
            Action::MuteToasts(true),
            Action::MotionOff(true),
            Action::QuietRedraws(true),
        ]);
    } else if prev.ui_quiet && !next.ui_quiet {
        v.extend([Action::MotionOff(false), Action::QuietRedraws(false)]);
    }
    if !prev.engaged && next.engaged {
        v.extend([Action::LimitPreload(true), Action::HoldBackground(true)]);
        if next.hold_downloads {
            v.push(Action::HoldDownloads(true));
        }
        v.extend([
            Action::DropImageCaches,
            Action::TrimWorkingSet,
            Action::LowerPriority(true),
            Action::TraySuffix(true),
        ]);
    } else if leaving {
        v.extend([Action::LimitPreload(false), Action::HoldBackground(false)]);
        if prev.hold_downloads {
            v.push(Action::HoldDownloads(false));
        }
        v.push(Action::TraySuffix(false));
    } else if prev.hold_downloads != next.hold_downloads {
        // Mod sürerken "indirmeleri duraklat" değişti.
        v.push(Action::HoldDownloads(next.hold_downloads));
    }
    if prev.ui_quiet && !next.ui_quiet {
        v.push(Action::MuteToasts(false));
    }
    v
}

/// Oyun sırasında ön yükleme en çok "yalnız adres"; kapalıysa kapalı kalır.
pub fn preload_cap(user: PreloadMode, engaged: bool) -> PreloadMode {
    match (engaged, user) {
        (true, PreloadMode::FirstChunk | PreloadMode::TwoTracks) => PreloadMode::UrlOnly,
        (_, m) => m,
    }
}

/// Durum satırı metni.
pub fn status_text(detected: Option<&str>) -> String {
    match detected {
        Some(name) => tf("Şu an: {name} algılandı", &[("name", &name)]),
        None => t("Oyun algılanmadı").to_string(),
    }
}

/// Tepsi ipucu eki.
pub const TRAY_SUFFIX: &str = " · Oyun modu";

// --- Süreç geneli durum (UI iş parçacığı yazar, her yerden okunur) ---

static ENGAGED: AtomicBool = AtomicBool::new(false);
static UI_QUIET: AtomicBool = AtomicBool::new(false);
static HOLD_BACKGROUND: AtomicBool = AtomicBool::new(false);
static HOLD_DOWNLOADS: AtomicBool = AtomicBool::new(false);

/// Oyun katmanı şu an uygulanıyor mu (oyun çalışıyor; Flowy odakta olsa da).
pub fn engaged() -> bool {
    ENGAGED.load(Ordering::Relaxed)
}

pub fn set_engaged(on: bool) {
    ENGAGED.store(on, Ordering::Relaxed);
}

/// Arayüz katmanı şu an uygulanıyor mu (oyun çalışıyor ve Flowy odakta değil): hareket 0,
/// bildirim yok, akor çözümlemesi yok.
pub fn ui_quiet() -> bool {
    UI_QUIET.load(Ordering::Relaxed)
}

pub fn set_ui_quiet(on: bool) {
    UI_QUIET.store(on, Ordering::Relaxed);
}

/// Arka plan yenilemeleri (ana sayfa) bekletiliyor mu.
pub fn background_held() -> bool {
    HOLD_BACKGROUND.load(Ordering::Relaxed)
}

pub fn set_background_held(on: bool) {
    HOLD_BACKGROUND.store(on, Ordering::Relaxed);
}

/// İndirmeler bekletiliyor mu (çekirdek yeniden kurulunca yeniden gönderilir).
pub fn downloads_held() -> bool {
    HOLD_DOWNLOADS.load(Ordering::Relaxed)
}

pub fn set_downloads_held(on: bool) {
    HOLD_DOWNLOADS.store(on, Ordering::Relaxed);
}

type ConfigListener = Box<dyn Fn(&Config)>;

thread_local! {
    static CONFIG: RefCell<Config> = RefCell::new(Config::default());
    static LISTENER: RefCell<Option<ConfigListener>> = const { RefCell::new(None) };
}

/// Geçerli ayarlar (UI iş parçacığı).
pub fn config() -> Config {
    CONFIG.with_borrow(Clone::clone)
}

/// Ayarlar değişince çağrılacak işlev (ikili dosyadaki algılayıcı kaydeder).
pub fn set_config_listener(f: ConfigListener) {
    LISTENER.with_borrow_mut(|l| *l = Some(f));
}

/// Ayarları değiştirir; dinleyici bir sonraki olay döngüsü turunda çağrılır (çağıranın
/// tuttuğu `RefCell` ödünçleriyle çakışmasın).
pub fn update_config(f: impl FnOnce(&mut Config)) -> Config {
    let cfg = CONFIG.with_borrow_mut(|c| {
        f(c);
        c.clone()
    });
    let notify = cfg.clone();
    slint::Timer::single_shot(Duration::ZERO, move || {
        LISTENER.with_borrow(|l| {
            if let Some(l) = l {
                l(&notify);
            }
        });
    });
    cfg
}

/// Açılışta kayıtlı ayarları yükler (dinleyici çağrılmaz).
pub fn init_config(cfg: Config) {
    CONFIG.with_borrow_mut(|c| *c = cfg);
}

/// `WaitForSingleObject(h, 0)` sonucundan izlenen sürecin durumu: `Some(true)` çalışıyor
/// (`WAIT_TIMEOUT`), `Some(false)` bitti (`WAIT_OBJECT_0`). Başka her sonuç (`WAIT_FAILED`;
/// hile koruması sürücüleri tutamaktan `SYNCHRONIZE` hakkını silebilir) belirsizdir: `None`,
/// çağıran anlık görüntü karşılaştırmasına döner. Belirsizlik "çalışıyor" sayılmaz: yoksa oyun
/// kapansa da mod hiç kalkmaz.
pub fn wait_result_alive(code: u32) -> Option<bool> {
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 0x102;
    match code {
        WAIT_TIMEOUT => Some(true),
        WAIT_OBJECT_0 => Some(false),
        _ => None,
    }
}

/// pid → (exe adı, exe yolu) önbelleği. Giriş yalnız aynı exe adı için geçerlidir: pid başka bir
/// sürece geçtiyse eski yol kullanılmaz.
#[derive(Debug, Default)]
pub struct PathCache(std::collections::HashMap<u32, (String, Option<String>)>);

impl PathCache {
    /// Önbellekteki yol (`Some(None)`: yol açılamadı); exe adı farklıysa `None`.
    pub fn get(&self, pid: u32, exe: &str) -> Option<Option<String>> {
        self.0
            .get(&pid)
            .filter(|(cached, _)| cached == exe)
            .map(|(_, path)| path.clone())
    }

    pub fn put(&mut self, pid: u32, exe: &str, path: Option<String>) {
        self.0.insert(pid, (exe.to_string(), path));
    }

    /// Süreç listesinde artık olmayan ya da başka exe'ye geçen pid'leri atar.
    pub fn retain_known<V>(&mut self, names: &std::collections::HashMap<u32, (String, V)>) {
        self.0
            .retain(|pid, (exe, _)| names.get(pid).is_some_and(|(n, _)| n == exe));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recheck_runs_only_while_a_foreign_window_may_turn_into_a_game() {
        let idle = |mode, focused, fg| recheck_interval(mode, false, focused, fg);
        // Odak değişmeden tam ekrana geçen oyun için seyrek yeniden değerlendirme.
        assert_eq!(idle(Mode::Auto, false, true), Some(IDLE_RECHECK));
        assert!(IDLE_RECHECK >= Duration::from_secs(5));
        // Flowy odaktayken, ön pencere yokken ya da mod kapalıyken zamanlayıcı yok.
        assert_eq!(idle(Mode::Auto, true, true), None);
        assert_eq!(idle(Mode::Auto, false, false), None);
        assert_eq!(idle(Mode::Off, false, true), None);
        // Etkin ya da algılanmış oyunda eski 30 sn.
        assert_eq!(
            recheck_interval(Mode::Auto, true, false, true),
            Some(ACTIVE_RECHECK)
        );
        assert_eq!(recheck_interval(Mode::Off, true, false, true), None);
    }

    #[test]
    fn only_windows_that_could_go_fullscreen_need_the_recheck() {
        let cfg = Config {
            excluded: vec!["Notepad.exe".into()],
            ..Config::default()
        };
        assert!(win(Some("C:\\Apps\\app.exe")).could_go_fullscreen(&cfg));
        assert!(win(None).could_go_fullscreen(&cfg));
        let mut w = win(Some("C:\\Apps\\app.exe"));
        w.minimized = true;
        assert!(!w.could_go_fullscreen(&cfg));
        let mut w = win(Some("C:\\Apps\\app.exe"));
        w.visible = false;
        assert!(!w.could_go_fullscreen(&cfg));
        let mut w = win(None);
        w.shell = true;
        assert!(!w.could_go_fullscreen(&cfg));
        let mut w = win(None);
        w.own = true;
        assert!(!w.could_go_fullscreen(&cfg));
        assert!(!win(Some("C:\\Windows\\notepad.exe")).could_go_fullscreen(&cfg));
    }

    const MON: Rect = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };

    fn win(exe: Option<&str>) -> WindowInfo {
        WindowInfo {
            own: false,
            shell: false,
            visible: true,
            minimized: false,
            caption: true,
            rect: Rect {
                left: 100,
                top: 100,
                right: 900,
                bottom: 700,
            },
            monitor: MON,
            exe: exe.map(exe_name),
            path: exe.filter(|p| p.contains(['\\', '/'])).map(str::to_string),
            class: String::new(),
            title: None,
        }
    }

    fn fullscreen(exe: Option<&str>) -> WindowInfo {
        WindowInfo {
            caption: false,
            rect: MON,
            ..win(exe)
        }
    }

    fn no_manifest(_: &Path) -> bool {
        false
    }

    fn cls(w: &WindowInfo, q: Quns, cfg: &Config) -> Option<String> {
        classify(Some(w), q, cfg, no_manifest)
    }

    #[test]
    fn borderless_fullscreen_window_is_a_game() {
        let cfg = Config::default();
        let w = fullscreen(Some("D:\\Oyunlar\\Bir\\game.exe"));
        assert_eq!(cls(&w, Quns::Other, &cfg).as_deref(), Some("game.exe"));
        // Ekranı taşan pencere de kaplar sayılır.
        let big = WindowInfo {
            rect: Rect {
                left: -8,
                top: -8,
                right: 1928,
                bottom: 1088,
            },
            ..w.clone()
        };
        assert!(cls(&big, Quns::Other, &cfg).is_some());
        // QUNS_BUSY ile birlikte (b) yine oyun.
        assert!(cls(&w, Quns::Busy, &cfg).is_some());
    }

    #[test]
    fn windowed_maximized_minimized_or_partial_is_not() {
        let cfg = Config::default();
        assert_eq!(cls(&win(Some("C:\\x\\game.exe")), Quns::Other, &cfg), None);
        // Büyütülmüş (başlıklı) pencere ekranı kaplasa da tam ekran sayılmaz.
        let maxed = WindowInfo {
            caption: true,
            ..fullscreen(Some("C:\\x\\word.exe"))
        };
        assert_eq!(cls(&maxed, Quns::Other, &cfg), None);
        // QUNS_BUSY tek başına yetmez.
        assert_eq!(cls(&maxed, Quns::Busy, &cfg), None);
        let mini = WindowInfo {
            minimized: true,
            ..fullscreen(Some("C:\\x\\game.exe"))
        };
        assert_eq!(cls(&mini, Quns::Other, &cfg), None);
        let partial = WindowInfo {
            caption: false,
            rect: Rect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
            ..win(Some("C:\\x\\game.exe"))
        };
        assert_eq!(cls(&partial, Quns::Other, &cfg), None);
        // Ekran boyutu bilinmiyorsa (boş) kaplama yok.
        let zero = WindowInfo {
            monitor: Rect::default(),
            ..fullscreen(Some("C:\\x\\game.exe"))
        };
        assert_eq!(cls(&zero, Quns::Other, &cfg), None);
    }

    #[test]
    fn browsers_and_players_in_fullscreen_are_excluded() {
        let cfg = Config::default();
        for exe in [
            "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
            "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
            "C:\\Program Files\\Mozilla Firefox\\firefox.exe",
            "C:\\Program Files\\VideoLAN\\VLC\\vlc.exe",
            "C:\\mpv\\mpv.exe",
            "C:\\Program Files\\DAUM\\PotPlayer\\PotPlayerMini64.exe",
            "C:\\Users\\a\\AppData\\Local\\Microsoft\\Teams\\current\\Teams.exe",
            "C:\\Program Files\\WindowsApps\\MSTeams\\ms-teams.exe",
            "C:\\Users\\a\\AppData\\Roaming\\Zoom\\bin\\Zoom.exe",
            "C:\\Windows\\explorer.exe",
        ] {
            assert_eq!(cls(&fullscreen(Some(exe)), Quns::Busy, &cfg), None, "{exe}");
        }
    }

    #[test]
    fn flowy_shell_and_desktop_are_never_games() {
        let mut cfg = Config::default();
        let own = WindowInfo {
            own: true,
            ..fullscreen(Some("C:\\Flowy\\flowy-app.exe"))
        };
        assert_eq!(cls(&own, Quns::D3dFullScreen, &cfg), None);
        let shell = WindowInfo {
            shell: true,
            ..fullscreen(None)
        };
        assert_eq!(cls(&shell, Quns::D3dFullScreen, &cfg), None);
        // Başka bir Flowy kopyası (ör. portable) da sayılmaz; kullanıcı listesine eklense bile
        // Flowy kendi penceresiyse yok sayılır.
        assert_eq!(
            cls(&fullscreen(Some("D:\\Flowy\\Flowy.exe")), Quns::Other, &cfg),
            None
        );
        cfg.games.push("flowy-app.exe".into());
        assert_eq!(cls(&own, Quns::Other, &cfg), None);
        assert_eq!(classify(None, Quns::D3dFullScreen, &cfg, no_manifest), None);
    }

    #[test]
    fn exclusive_d3d_counts_even_windowed_or_unknown() {
        let cfg = Config::default();
        assert_eq!(
            cls(&win(Some("C:\\x\\old.exe")), Quns::D3dFullScreen, &cfg).as_deref(),
            Some("old.exe")
        );
        assert_eq!(
            cls(&win(None), Quns::D3dFullScreen, &cfg).as_deref(),
            Some(UNKNOWN_APP)
        );
        assert_eq!(cls(&win(None), Quns::Other, &cfg), None);
    }

    #[test]
    fn unknown_process_in_borderless_fullscreen_is_a_game() {
        // Yükseltilmiş ya da hile korumalı süreç açılamaz: tam ekransa oyun sayılır.
        let cfg = Config::default();
        assert_eq!(
            cls(&fullscreen(None), Quns::Other, &cfg).as_deref(),
            Some(UNKNOWN_APP)
        );
    }

    // Windows yolları: ters eğik çizgi yalnız orada ayırıcıdır.
    #[cfg(windows)]
    #[test]
    fn library_paths_are_games_even_windowed() {
        let cfg = Config::default();
        for exe in [
            "C:\\Program Files (x86)\\Steam\\steamapps\\common\\Hades\\x64\\Hades.exe",
            "D:\\SteamLibrary\\steamapps\\common\\Game\\game.exe",
            "C:\\Program Files\\Epic Games\\Fortnite\\FortniteClient.exe",
            "C:\\Riot Games\\VALORANT\\live\\VALORANT.exe",
            "C:\\Program Files (x86)\\Battle.net\\Overwatch\\Overwatch.exe",
            "C:\\Program Files (x86)\\GOG Galaxy\\Games\\Witcher 3\\witcher3.exe",
            "C:\\Program Files\\EA Games\\Battlefield\\bf.exe",
            "C:\\Program Files (x86)\\Ubisoft\\Ubisoft Game Launcher\\games\\AC\\ac.exe",
            "E:\\XboxGames\\Starfield\\Content\\Starfield.exe",
        ] {
            assert!(cls(&win(Some(exe)), Quns::Other, &cfg).is_some(), "{exe}");
        }
        // Mağaza paketi: yalnız oyun bildirimi varsa.
        let store_app = "C:\\Program Files\\WindowsApps\\Pkg_1.0_x64\\App.exe";
        assert_eq!(cls(&win(Some(store_app)), Quns::Other, &cfg), None);
        let with_manifest = classify(Some(&win(Some(store_app))), Quns::Other, &cfg, |d| {
            d.ends_with("Pkg_1.0_x64")
        });
        assert_eq!(with_manifest.as_deref(), Some("App.exe"));
        // Başlatıcılar oyun değildir.
        for exe in [
            "C:\\Program Files (x86)\\Battle.net\\Battle.net.exe",
            "C:\\Program Files (x86)\\Epic Games\\Launcher\\Portal\\Binaries\\Win64\\EpicGamesLauncher.exe",
            "C:\\Riot Games\\Riot Client\\RiotClientServices.exe",
            "C:\\Program Files (x86)\\Ubisoft\\Ubisoft Game Launcher\\games\\upc.exe",
        ] {
            assert_eq!(cls(&win(Some(exe)), Quns::Other, &cfg), None, "{exe}");
        }
        // Steam'in kendisi oyun değildir.
        assert_eq!(
            cls(
                &win(Some("C:\\Program Files (x86)\\Steam\\steam.exe")),
                Quns::Other,
                &cfg
            ),
            None
        );
    }

    #[test]
    fn user_lists_win_and_exclusion_beats_everything() {
        // Kullanıcı listesi pencere modunu da ve yerleşik dışlamayı da geçer.
        let mut cfg = Config {
            games: vec!["Emulator.EXE".into(), "chrome.exe".into()],
            ..Config::default()
        };
        assert_eq!(
            cls(&win(Some("C:\\emu\\emulator.exe")), Quns::Other, &cfg).as_deref(),
            Some("emulator.exe")
        );
        assert!(cls(&win(Some("C:\\g\\chrome.exe")), Quns::Other, &cfg).is_some());
        // Hariç tutulanlar her kuralı ezer: liste, klasör, QUNS ve tam ekran.
        cfg.excluded = vec!["emulator".into(), "hades.exe".into(), "tool.exe".into()];
        assert_eq!(
            cls(&win(Some("C:\\emu\\emulator.exe")), Quns::Other, &cfg),
            None
        );
        let steam = "C:\\Steam\\steamapps\\common\\Hades\\Hades.exe";
        assert_eq!(
            cls(&fullscreen(Some(steam)), Quns::D3dFullScreen, &cfg),
            None
        );
        assert_eq!(
            cls(&fullscreen(Some("C:\\t\\TOOL.exe")), Quns::Busy, &cfg),
            None
        );
    }

    #[test]
    fn list_helpers() {
        let mut l = vec![];
        assert!(list_add(&mut l, "Game.exe"));
        assert!(!list_add(&mut l, "game.EXE"));
        assert!(!list_add(&mut l, "  "));
        assert_eq!(l, vec!["Game.exe".to_string()]);
        assert_eq!(exe_name("C:\\a\\b\\c.exe"), "c.exe");
        assert_eq!(exe_name("c.exe"), "c.exe");
        assert_eq!(
            clean_list(vec![
                "a.exe".into(),
                " A.EXE ".into(),
                "".into(),
                "b.exe".into()
            ]),
            vec!["a.exe".to_string(), "b.exe".to_string()]
        );
    }

    #[test]
    fn debounce_needs_three_stable_seconds_both_ways() {
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_millis(n);
        let mut d = Debounce::default();
        assert_eq!(d.observe(false, s(0)), Step::Stable);
        assert_eq!(d.observe(true, s(0)), Step::Wait(DEBOUNCE));
        assert_eq!(
            d.observe(true, s(1000)),
            Step::Wait(Duration::from_millis(2000))
        );
        assert!(!d.active());
        assert_eq!(d.observe(true, s(3000)), Step::Changed(true));
        assert!(d.active());
        assert_eq!(d.observe(true, s(3500)), Step::Stable);
        // Kısa bir ayrılış (alt-tab) sayılmaz: değer geri gelince bekleme sıfırlanır.
        assert_eq!(d.observe(false, s(4000)), Step::Wait(DEBOUNCE));
        assert_eq!(d.observe(true, s(5000)), Step::Stable);
        assert_eq!(d.observe(false, s(6000)), Step::Wait(DEBOUNCE));
        assert_eq!(
            d.observe(false, s(8999)),
            Step::Wait(Duration::from_millis(1))
        );
        assert_eq!(d.observe(false, s(9000)), Step::Changed(false));
        assert!(!d.active());
    }

    #[test]
    fn flapping_never_commits() {
        let t0 = Instant::now();
        let mut d = Debounce::default();
        for i in 0..20u64 {
            let step = d.observe(i % 2 == 0, t0 + Duration::from_millis(i * 1500));
            assert!(!matches!(step, Step::Changed(_)), "{i}");
        }
        assert!(!d.active());
    }

    #[test]
    fn mode_and_focus_decide_engagement() {
        let cfg = Config::default();
        let t = target(Mode::Auto, true, false, &cfg);
        assert!(t.engaged && t.ui_quiet);
        assert!(!target(Mode::Auto, false, false, &cfg).engaged);
        // Flowy odaktayken oyun katmanı sürer, arayüz katmanı kalkar.
        let t = target(Mode::Auto, true, true, &cfg);
        assert!(t.engaged && !t.ui_quiet && t.hold_downloads);
        assert!(target(Mode::Always, false, false, &cfg).engaged);
        assert!(!target(Mode::Always, false, true, &cfg).engaged);
        // "Her zaman açık" ile oyun varken Flowy odakta olsa da oyun katmanı sürer.
        assert!(target(Mode::Always, true, true, &cfg).engaged);
        assert!(!target(Mode::Off, true, false, &cfg).engaged);
        assert!(target(Mode::Auto, true, false, &cfg).hold_downloads);
        let keep = Config {
            pause_downloads: false,
            ..Config::default()
        };
        let t = target(Mode::Auto, true, false, &keep);
        assert!(t.engaged && !t.hold_downloads);
        // Kısıt yokken indirme de bekletilmez.
        assert!(!target(Mode::Off, true, false, &cfg).hold_downloads);
    }

    #[test]
    fn entering_and_leaving_with_downloads_paused() {
        let off = Applied::default();
        let on = Applied {
            engaged: true,
            ui_quiet: true,
            hold_downloads: true,
        };
        let enter = transition(off, on);
        assert_eq!(
            enter,
            vec![
                Action::MuteToasts(true),
                Action::MotionOff(true),
                Action::QuietRedraws(true),
                Action::LimitPreload(true),
                Action::HoldBackground(true),
                Action::HoldDownloads(true),
                Action::DropImageCaches,
                Action::TrimWorkingSet,
                Action::LowerPriority(true),
                Action::TraySuffix(true),
            ]
        );
        // Önbellekler çalışma kümesi küçültülmeden önce bırakılır; öncelik en son düşer.
        let pos = |a: Action| enter.iter().position(|x| *x == a).unwrap();
        assert!(pos(Action::DropImageCaches) < pos(Action::TrimWorkingSet));
        assert!(pos(Action::TrimWorkingSet) < pos(Action::LowerPriority(true)));
        let leave = transition(on, off);
        assert_eq!(leave.first(), Some(&Action::LowerPriority(false)));
        for a in [
            Action::MotionOff(false),
            Action::QuietRedraws(false),
            Action::LimitPreload(false),
            Action::HoldBackground(false),
            Action::HoldDownloads(false),
            Action::MuteToasts(false),
            Action::TraySuffix(false),
        ] {
            assert!(leave.contains(&a), "{a:?}");
        }
        // Çıkışta önbellek bırakma ya da küçültme yok (tembelce dolar).
        assert!(!leave.contains(&Action::DropImageCaches));
        assert!(!leave.contains(&Action::TrimWorkingSet));
        // Her giriş eyleminin çıkışta karşılığı var.
        for a in &enter {
            let undo = match *a {
                Action::MuteToasts(_) => Some(Action::MuteToasts(false)),
                Action::MotionOff(_) => Some(Action::MotionOff(false)),
                Action::QuietRedraws(_) => Some(Action::QuietRedraws(false)),
                Action::LimitPreload(_) => Some(Action::LimitPreload(false)),
                Action::HoldBackground(_) => Some(Action::HoldBackground(false)),
                Action::HoldDownloads(_) => Some(Action::HoldDownloads(false)),
                Action::LowerPriority(_) => Some(Action::LowerPriority(false)),
                Action::TraySuffix(_) => Some(Action::TraySuffix(false)),
                Action::DropImageCaches | Action::TrimWorkingSet => None,
            };
            if let Some(u) = undo {
                assert!(leave.contains(&u), "{a:?}");
            }
        }
    }

    #[test]
    fn entering_and_leaving_without_pausing_downloads() {
        let off = Applied::default();
        let on = Applied {
            engaged: true,
            ui_quiet: true,
            hold_downloads: false,
        };
        let enter = transition(off, on);
        assert!(!enter.iter().any(|a| matches!(a, Action::HoldDownloads(_))));
        assert!(enter.contains(&Action::LowerPriority(true)));
        let leave = transition(on, off);
        assert!(!leave.iter().any(|a| matches!(a, Action::HoldDownloads(_))));
        // Değişmeyen durumda eylem yok.
        assert!(transition(on, on).is_empty());
        assert!(transition(off, off).is_empty());
        // Mod sürerken seçenek değişirse yalnız indirmeler.
        let held = Applied {
            engaged: true,
            ui_quiet: true,
            hold_downloads: true,
        };
        assert_eq!(transition(on, held), vec![Action::HoldDownloads(true)]);
        assert_eq!(transition(held, on), vec![Action::HoldDownloads(false)]);
    }

    #[test]
    fn preload_is_capped_only_while_engaged() {
        use PreloadMode::*;
        assert_eq!(preload_cap(TwoTracks, true), UrlOnly);
        assert_eq!(preload_cap(FirstChunk, true), UrlOnly);
        assert_eq!(preload_cap(UrlOnly, true), UrlOnly);
        assert_eq!(preload_cap(Off, true), Off);
        for m in [Off, UrlOnly, FirstChunk, TwoTracks] {
            assert_eq!(preload_cap(m, false), m);
        }
    }

    #[test]
    fn mode_round_trip_and_texts() {
        for m in [Mode::Auto, Mode::Always, Mode::Off] {
            assert_eq!(Mode::parse(m.as_str()), m);
            assert_eq!(Mode::from_index(m.index()), m);
        }
        assert_eq!(Mode::parse("?"), Mode::Auto);
        assert_eq!(status_text(Some("VALORANT")), "Şu an: VALORANT algılandı");
        assert_eq!(status_text(None), "Oyun algılanmadı");
    }

    #[test]
    fn config_defaults_and_load() {
        let st = flowy_store::Store::open_in_memory().unwrap();
        let c = Config::load(&st);
        assert_eq!(c, Config::default());
        assert_eq!(c.mode, Mode::Auto);
        assert!(c.pause_downloads);
        st.set(keys::MODE, &"off").unwrap();
        st.set(keys::PAUSE_DOWNLOADS, &false).unwrap();
        st.set(keys::LIST, &vec!["a.exe", "A.exe", "b.exe"])
            .unwrap();
        st.set(keys::EXCLUDE, &vec!["x.exe"]).unwrap();
        let c = Config::load(&st);
        assert_eq!(c.mode, Mode::Off);
        assert!(!c.pause_downloads);
        assert_eq!(c.games, vec!["a.exe".to_string(), "b.exe".to_string()]);
        assert_eq!(c.excluded, vec!["x.exe".to_string()]);
    }

    // --- Yerleşik liste, sınıf sezgisi, takip ve el değiştirme ---

    fn named(exe: &str) -> WindowInfo {
        WindowInfo {
            path: None,
            ..win(Some(exe))
        }
    }

    #[test]
    fn builtin_games_are_known_by_exe_name_alone_even_windowed() {
        let cfg = Config::default();
        for (exe, label) in [
            ("VALORANT-Win64-Shipping.exe", "VALORANT"),
            ("LeagueofLegends.exe", "League of Legends"),
            ("League of Legends.exe", "League of Legends"),
            ("cs2.exe", "Counter-Strike 2"),
            ("FortniteClient-Win64-Shipping.exe", "Fortnite"),
            ("r5apex.exe", "Apex Legends"),
            ("GTA5.exe", "GTA V"),
            ("RocketLeague.exe", "Rocket League"),
            ("Overwatch.exe", "Overwatch"),
            ("eldenring.exe", "ELDEN RING"),
        ] {
            // Süreç yolu yok (Vanguard korumalı süreç açılamaz), pencere modunda.
            let w = named(exe);
            assert_eq!(cls(&w, Quns::Other, &cfg).as_deref(), Some(label), "{exe}");
            // Yol sorgusu hiç gerekmez.
            assert!(!needs_path(&w, &cfg), "{exe}");
        }
    }

    #[test]
    fn javaw_is_minecraft_only_with_matching_title_or_class() {
        let cfg = Config::default();
        let mut w = named("javaw.exe");
        assert_eq!(cls(&w, Quns::Other, &cfg), None);
        w.title = Some("Minecraft 1.21.4".into());
        assert_eq!(cls(&w, Quns::Other, &cfg).as_deref(), Some("Minecraft"));
        w.title = Some("IntelliJ IDEA".into());
        assert_eq!(cls(&w, Quns::Other, &cfg), None);
        w.class = "GLFW30".into();
        assert_eq!(cls(&w, Quns::Other, &cfg).as_deref(), Some("Minecraft"));
        // Başka bir exe, Minecraft başlığı taşısa da yerleşik kurala girmez.
        let mut other = named("notepad.exe");
        other.title = Some("Minecraft notları".into());
        assert_eq!(cls(&other, Quns::Other, &cfg), None);
    }

    #[test]
    fn engine_window_class_counts_when_large() {
        let cfg = Config::default();
        let mut w = named("SomeIndieGame.exe");
        w.class = "UnrealWindow".into();
        // Küçük pencere: sayılmaz.
        assert_eq!(cls(&w, Quns::Other, &cfg), None);
        w.rect = Rect {
            left: 0,
            top: 0,
            right: 1600,
            bottom: 900,
        };
        assert_eq!(
            cls(&w, Quns::Other, &cfg).as_deref(),
            Some("SomeIndieGame.exe")
        );
        w.class = "UnityWndClass".into();
        assert!(cls(&w, Quns::Other, &cfg).is_some());
        // Küçültülmüş ya da düzenleyici değil.
        let mut mini = w.clone();
        mini.minimized = true;
        assert_eq!(cls(&mini, Quns::Other, &cfg), None);
        let mut editor = w.clone();
        editor.exe = Some("Unity.exe".into());
        assert_eq!(cls(&editor, Quns::Other, &cfg), None);
        editor.exe = Some("UnrealEditor.exe".into());
        editor.class = "UnrealWindow".into();
        assert_eq!(cls(&editor, Quns::Other, &cfg), None);
        // Başlatıcı aynı sınıfı kullansa da oyun değildir.
        let mut launcher = w.clone();
        launcher.exe = Some("EpicGamesLauncher.exe".into());
        launcher.class = "UnrealWindow".into();
        assert_eq!(cls(&launcher, Quns::D3dFullScreen, &cfg), None);
        // Başka sınıf büyük pencerede sayılmaz.
        let mut plain = w.clone();
        plain.class = "Chrome_WidgetWin_1".into();
        assert_eq!(cls(&plain, Quns::Other, &cfg), None);
    }

    #[test]
    fn exclusion_beats_builtin_list_class_and_minecraft() {
        let mut cfg = Config {
            excluded: vec![
                "VALORANT-Win64-Shipping.exe".into(),
                "indie.exe".into(),
                "javaw.exe".into(),
            ],
            ..Config::default()
        };
        let val = fullscreen(Some("VALORANT-Win64-Shipping.exe"));
        assert_eq!(cls(&val, Quns::D3dFullScreen, &cfg), None);
        assert!(!needs_path(&val, &cfg));
        let mut indie = named("indie.exe");
        indie.class = "UnityWndClass".into();
        indie.rect = MON;
        assert_eq!(cls(&indie, Quns::Other, &cfg), None);
        let mut mc = named("javaw.exe");
        mc.title = Some("Minecraft".into());
        assert_eq!(cls(&mc, Quns::Other, &cfg), None);
        // Kullanıcı listesi yerleşik adı geçer (exe adı gösterilir).
        cfg.excluded.clear();
        cfg.games = vec!["cs2.exe".into()];
        assert_eq!(
            cls(&named("cs2.exe"), Quns::Other, &cfg).as_deref(),
            Some("cs2.exe")
        );
    }

    #[test]
    fn path_is_needed_only_when_name_rules_do_not_decide() {
        let cfg = Config {
            games: vec!["emu.exe".into()],
            excluded: vec!["tool.exe".into()],
            ..Config::default()
        };
        assert!(needs_path(&named("Hades.exe"), &cfg));
        assert!(needs_path(&win(None), &cfg));
        for exe in [
            "emu.exe",
            "tool.exe",
            "Flowy.exe",
            "RiotClientServices.exe",
            "cs2.exe",
        ] {
            assert!(!needs_path(&named(exe), &cfg), "{exe}");
        }
        let own = WindowInfo {
            own: true,
            ..named("x.exe")
        };
        assert!(!needs_path(&own, &cfg));
    }

    fn pid(pid: u32, exe: &str) -> ProcId {
        ProcId {
            pid,
            exe: exe.into(),
            parent: 4,
            created: None,
        }
    }

    fn fg(pid_: u32, exe: &str, label: &str, latch: bool) -> Option<Foreground> {
        Some(Foreground {
            id: pid(pid_, exe),
            label: label.into(),
            latch,
        })
    }

    /// Oyunu `DEBOUNCE` boyunca ön planda tutup takibe aldırır.
    fn latch(s: &mut Sticky, cfg: &Config, t0: Instant, pid_: u32, exe: &str, label: &str) {
        s.update(fg(pid_, exe, label, true), cfg, t0, |_| true);
        s.update(fg(pid_, exe, label, true), cfg, t0 + DEBOUNCE, |_| true);
        assert_eq!(s.tracked().map(|t| t.id.pid), Some(pid_));
    }

    #[test]
    fn detection_is_sticky_across_foreground_changes_until_exit() {
        let cfg = Config::default();
        let t0 = Instant::now();
        let mut s = Sticky::default();
        let label = "VALORANT";
        let exe = "VALORANT-Win64-Shipping.exe";
        // Ön plandayken hemen sayılır, ama 3 sn dolmadan takibe girmez.
        assert_eq!(
            s.update(fg(100, exe, label, true), &cfg, t0, |_| true)
                .as_deref(),
            Some(label)
        );
        assert!(s.tracked().is_none());
        latch(&mut s, &cfg, t0, 100, exe, label);
        // Alt+Tab: ön plan Flowy ya da başka uygulama, oyun sürüyor.
        for i in 1..4u64 {
            let t = t0 + Duration::from_secs(10 * i);
            assert_eq!(s.update(None, &cfg, t, |_| true).as_deref(), Some(label));
        }
        // Süreç kapandı: takip biter.
        assert_eq!(s.update(None, &cfg, t0, |_| false), None);
        assert!(s.tracked().is_none());
        // Ön plana gelen ve 3 sn kalan başka bir oyun takibi devralır.
        latch(&mut s, &cfg, t0, 100, exe, label);
        let t1 = t0 + Duration::from_secs(60);
        assert_eq!(
            s.update(
                fg(200, "cs2.exe", "Counter-Strike 2", true),
                &cfg,
                t1,
                |_| true
            )
            .as_deref(),
            Some("Counter-Strike 2")
        );
        assert_eq!(s.tracked().map(|t| t.id.pid), Some(100));
        latch(&mut s, &cfg, t1, 200, "cs2.exe", "Counter-Strike 2");
    }

    #[test]
    fn brief_fullscreen_flash_never_latches() {
        let cfg = Config::default();
        let t0 = Instant::now();
        let mut s = Sticky::default();
        // Bir anlık oyun sayılan pencere (1 sn), sonra Alt+Tab: takip yok.
        s.update(fg(100, "indie.exe", "indie.exe", true), &cfg, t0, |_| true);
        let t = t0 + Duration::from_secs(1);
        s.update(fg(100, "indie.exe", "indie.exe", true), &cfg, t, |_| true);
        assert_eq!(s.update(None, &cfg, t, |_| true), None);
        // Geri gelince süre baştan başlar.
        let t = t0 + Duration::from_secs(5);
        s.update(fg(100, "indie.exe", "indie.exe", true), &cfg, t, |_| true);
        assert!(s.tracked().is_none());
        // Yalnız QUNS/kenarlıksız tam ekranla tanınan (video, F11) hiç takibe girmez.
        let mut s = Sticky::default();
        for i in 0..10u64 {
            let t = t0 + Duration::from_secs(i);
            let label = s.update(fg(300, "mpvx.exe", "mpvx.exe", false), &cfg, t, |_| true);
            assert_eq!(label.as_deref(), Some("mpvx.exe"));
        }
        assert!(s.tracked().is_none());
        assert_eq!(s.update(None, &cfg, t0, |_| true), None);
        // Exe adı bilinmeyen süreç izlenemez.
        let mut s = Sticky::default();
        s.update(fg(400, "", UNKNOWN_APP, true), &cfg, t0, |_| true);
        s.update(fg(400, "", UNKNOWN_APP, true), &cfg, t0 + DEBOUNCE, |_| {
            true
        });
        assert!(s.tracked().is_none());
    }

    #[test]
    fn user_override_releases_tracking_immediately() {
        let mut cfg = Config::default();
        let t0 = Instant::now();
        let mut s = Sticky::default();
        latch(&mut s, &cfg, t0, 100, "cs2.exe", "Counter-Strike 2");
        cfg.excluded.push("CS2.EXE".into());
        assert_eq!(s.update(None, &cfg, t0, |_| true), None);
        assert!(s.tracked().is_none());
        cfg.excluded.clear();
        latch(&mut s, &cfg, t0, 100, "cs2.exe", "Counter-Strike 2");
        cfg.mode = Mode::Off;
        assert_eq!(s.update(None, &cfg, t0, |_| true), None);
        assert!(s.tracked().is_none());
        // Mod kapalıyken gösterge ön plandaki oyunu yine söyler, ama takip yok.
        assert_eq!(
            s.update(
                fg(100, "cs2.exe", "Counter-Strike 2", true),
                &cfg,
                t0,
                |_| true
            )
            .as_deref(),
            Some("Counter-Strike 2")
        );
        assert!(s.tracked().is_none());
    }

    #[test]
    fn pid_reuse_is_not_the_same_process() {
        let mut t = pid(100, "cs2.exe");
        // Aynı pid, başka exe.
        assert!(!same_process(&t, &pid(100, "notepad.exe")));
        // Aynı pid ve exe, başka üst süreç.
        let mut other_parent = pid(100, "cs2.exe");
        other_parent.parent = 9;
        assert!(!same_process(&t, &other_parent));
        assert!(same_process(&t, &pid(100, "CS2.exe")));
        // Oluşturulma zamanı iki tarafta biliniyorsa karşılaştırılır.
        t.created = Some(10);
        let mut later = pid(100, "cs2.exe");
        later.created = Some(11);
        assert!(!same_process(&t, &later));
        later.created = Some(10);
        assert!(same_process(&t, &later));
        later.created = None;
        assert!(same_process(&t, &later));
        // Sticky, canlılık denetimi pid yeniden kullanımını yakalarsa takibi bırakır.
        let cfg = Config::default();
        let t0 = Instant::now();
        let mut s = Sticky::default();
        latch(&mut s, &cfg, t0, 100, "cs2.exe", "CS2");
        s.set_created(100, Some(10));
        assert_eq!(s.tracked().unwrap().id.created, Some(10));
        let reused = ProcId {
            created: Some(99),
            ..pid(100, "cs2.exe")
        };
        assert_eq!(
            s.update(None, &cfg, t0, |id| same_process(id, &reused)),
            None
        );
    }

    #[test]
    fn only_name_path_and_engine_matches_latch() {
        let cfg = Config::default();
        let d = |w: &WindowInfo, q| classify_detail(Some(w), q, &cfg, no_manifest);
        assert_eq!(d(&named("cs2.exe"), Quns::Other).map(|x| x.1), Some(true));
        let steam = win(Some("C:\\S\\steamapps\\common\\G\\g.exe"));
        assert_eq!(d(&steam, Quns::Other).map(|x| x.1), Some(true));
        let mut engine = named("indie.exe");
        engine.class = "UnityWndClass".into();
        engine.rect = MON;
        assert_eq!(d(&engine, Quns::Other).map(|x| x.1), Some(true));
        assert_eq!(
            d(&fullscreen(Some("C:\\v\\video.exe")), Quns::Other).map(|x| x.1),
            Some(false)
        );
        assert_eq!(d(&win(None), Quns::D3dFullScreen).map(|x| x.1), Some(false));
    }

    #[test]
    fn handoff_coalesces_requests_and_drops_stale_results() {
        // Tek yuva: arka arkaya istekler tek yoklamaya iner, en sonuncusu kalır.
        let slot = Slot::default();
        assert!(slot.put(1));
        assert!(!slot.put(2));
        assert!(!slot.put(3));
        assert_eq!(slot.take(), Some(3));
        assert_eq!(slot.take(), None);
        assert!(slot.put(4));
        // İş parçacıkları arasında: üretici çok istek bırakır, tüketici en çok her uyanmada bir.
        let slot = std::sync::Arc::new(Slot::default());
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        let consumer = {
            let slot = std::sync::Arc::clone(&slot);
            std::thread::spawn(move || {
                let mut seen = Vec::new();
                while rx.recv().is_ok() {
                    while let Some(v) = slot.take() {
                        seen.push(v);
                    }
                }
                seen
            })
        };
        for i in 1..=100u32 {
            if slot.put(i) {
                let _ = tx.try_send(());
            }
        }
        drop(tx);
        let seen = consumer.join().unwrap();
        let rest = slot.take();
        let last = rest.or(seen.last().copied());
        assert_eq!(last, Some(100), "son istek hiçbir zaman kaybolmaz");
        assert!(seen.windows(2).all(|w| w[0] < w[1]));
        // Sıra numaraları: eski ya da geçersiz kılınmış sonuçlar uygulanmaz.
        let mut h = Handoff::default();
        let a = h.request();
        let b = h.request();
        assert!(h.accept(b));
        assert!(!h.accept(a), "eski sonuç");
        assert!(!h.accept(b), "aynı sonuç iki kez");
        let c = h.request();
        h.invalidate();
        assert!(!h.accept(c), "ayar değişmeden önce istenmiş");
        let d = h.request();
        assert!(h.accept(d));
        assert!(!h.accept(d + 5), "istenmemiş numara");
    }

    #[test]
    fn focusing_flowy_lifts_only_the_ui_layer() {
        let cfg = Config::default();
        let bg = target(Mode::Auto, true, false, &cfg);
        let fg = target(Mode::Auto, true, true, &cfg);
        let to_flowy = transition(bg, fg);
        assert_eq!(
            to_flowy,
            vec![
                Action::MotionOff(false),
                Action::QuietRedraws(false),
                Action::MuteToasts(false),
            ]
        );
        let back = transition(fg, bg);
        assert_eq!(
            back,
            vec![
                Action::MuteToasts(true),
                Action::MotionOff(true),
                Action::QuietRedraws(true),
            ]
        );
        // Oyun Flowy odaktayken kapanır: yalnız oyun katmanı kalkar, önce öncelik.
        let none = target(Mode::Auto, false, true, &cfg);
        let exit = transition(fg, none);
        assert_eq!(exit.first(), Some(&Action::LowerPriority(false)));
        assert!(exit.contains(&Action::HoldDownloads(false)));
        assert!(!exit.iter().any(|a| matches!(a, Action::MotionOff(_))));
        // Flowy odaktayken başlayan oyun: arayüz hareketli kalır.
        let start = transition(none, fg);
        assert!(start.contains(&Action::LowerPriority(true)));
        assert!(!start.iter().any(|a| matches!(a, Action::MotionOff(_))));
    }

    #[test]
    fn only_wait_timeout_counts_as_alive() {
        assert_eq!(wait_result_alive(0x102), Some(true));
        assert_eq!(wait_result_alive(0), Some(false));
        // WAIT_FAILED (0xFFFFFFFF), WAIT_ABANDONED (0x80) ve bilinmeyen: belirsiz.
        assert_eq!(wait_result_alive(0xFFFF_FFFF), None);
        assert_eq!(wait_result_alive(0x80), None);
    }

    #[test]
    fn path_cache_is_not_reused_after_pid_reuse() {
        let mut c = PathCache::default();
        c.put(7, "valorant.exe", Some("C:\\Games\\valorant.exe".into()));
        assert_eq!(
            c.get(7, "valorant.exe"),
            Some(Some("C:\\Games\\valorant.exe".into()))
        );
        // Aynı pid başka bir sürece verildi: eski yol dönmez.
        assert_eq!(c.get(7, "chrome.exe"), None);
        c.put(8, "x.exe", None);
        assert_eq!(c.get(8, "x.exe"), Some(None));
        let mut names = std::collections::HashMap::new();
        names.insert(7u32, ("chrome.exe".to_string(), 0u32));
        names.insert(8u32, ("x.exe".to_string(), 0u32));
        c.retain_known(&names);
        assert_eq!(c.get(7, "valorant.exe"), None);
        assert_eq!(c.get(8, "x.exe"), Some(None));
        names.remove(&8);
        c.retain_known(&names);
        assert_eq!(c.get(8, "x.exe"), None);
    }
}
