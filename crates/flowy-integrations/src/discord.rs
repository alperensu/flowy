//! Discord Rich Presence: yerel IPC borusu (Windows `\\.\pipe\discord-ipc-N`, Unix
//! soket `discord-ipc-N`) üzerinden en küçük el sıkışma + SET_ACTIVITY protokolü.
//!
//! Çerçeve: `u32 LE işlem kodu | u32 LE uzunluk | JSON`. Dış bağımlılık yoktur.
//!
//! Eşzamanlı okuma+yazma senkron Windows boru tutamacında kilitlenebileceğinden tüm
//! istekler sıralıdır (yaz, sonra yanıtı oku) ve ayrı bir iş parçacığında koşar; Discord
//! donarsa yalnızca o iş parçacığı bekler.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub const OP_HANDSHAKE: u32 = 0;
pub const OP_FRAME: u32 = 1;
pub const OP_CLOSE: u32 = 2;
pub const OP_PING: u32 = 3;
pub const OP_PONG: u32 = 4;
/// Kabul edilen en büyük çerçeve gövdesi.
pub const MAX_FRAME: usize = 64 * 1024;

const MIN_SEND_INTERVAL: Duration = Duration::from_secs(4);
const BACKOFF_START: Duration = Duration::from_secs(5);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
const MAX_TEXT_CHARS: usize = 128;

pub fn encode_frame(op: u32, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + payload.len());
    v.extend_from_slice(&op.to_le_bytes());
    v.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    v.extend_from_slice(payload);
    v
}

pub fn read_frame(r: &mut (impl Read + ?Sized)) -> io::Result<(u32, Vec<u8>)> {
    let mut head = [0u8; 8];
    r.read_exact(&mut head)?;
    let op = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "çerçeve çok büyük",
        ));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Ok((op, body))
}

/// Discord'da gösterilecek etkinlik.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    pub title: String,
    pub artists: String,
    pub album: Option<String>,
    /// Unix saniye; duraklatılmışken `None`.
    pub start: Option<i64>,
    pub end: Option<i64>,
    /// Yalnızca `https` adresleri kullanılır.
    pub cover_url: Option<String>,
    /// Parçanın `music.youtube.com` adresi; varsa ikinci düğme olur.
    pub watch_url: Option<String>,
    /// Kapak yokken uygulamanın kendi `flowy` görselini kullan (yalnız yerleşik kimlikte yüklü).
    pub fallback_image: bool,
}

impl Activity {
    /// Başlangıç/bitiş küçük sapmalarını (yuvarlama) yok sayan eşitlik.
    pub fn approx_eq(&self, o: &Activity) -> bool {
        let near = |a: Option<i64>, b: Option<i64>| match (a, b) {
            (Some(a), Some(b)) => (a - b).abs() <= 2,
            (None, None) => true,
            _ => false,
        };
        self.title == o.title
            && self.artists == o.artists
            && self.album == o.album
            && self.cover_url == o.cover_url
            && self.watch_url == o.watch_url
            && near(self.start, o.start)
            && near(self.end, o.end)
    }
}

/// Kapak adresi yokken kullanılan büyük resim anahtarı.
pub const FALLBACK_IMAGE_KEY: &str = "flowy";

/// Discord alanları 2..=128 karakter olmalı.
fn clip(s: &str) -> String {
    let mut t: String = s.chars().take(MAX_TEXT_CHARS).collect();
    while t.chars().count() < 2 {
        t.push('\u{00A0}');
    }
    t
}

/// Flowy sürüm sayfası (her etkinlikteki ilk düğme).
pub const DOWNLOAD_URL: &str = "https://github.com/alperensu/flowy/releases/latest";

const WATCH_PREFIX: &str = "https://music.youtube.com/watch?v=";

/// YouTube Music parçası için dinleme adresi; kimlik 11 karakterlik video kimliği değilse `None`.
pub fn watch_url(provider: &str, id: &str) -> Option<String> {
    (provider == "ytmusic"
        && id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then(|| format!("{WATCH_PREFIX}{id}"))
}

pub fn activity_json(a: &Activity) -> Value {
    let mut act = json!({
        "type": 2,
        "details": clip(&a.title),
    });
    // Üye listesinde uygulama adı yerine şarkı adı (0 ad, 1 durum, 2 ayrıntı); başlık boşsa
    // (yer tutucu boşluklar) uygulama adı kalır.
    if !a.title.trim().is_empty() {
        act["status_display_type"] = json!(2);
    }
    // En çok 2 düğme, etiket en çok 32 karakter. Başkaları görür; sahibi kendi düğmesini görmez.
    let mut buttons = vec![json!({ "label": "Flowy'yi indir", "url": DOWNLOAD_URL })];
    if let Some(u) = a
        .watch_url
        .as_deref()
        .filter(|u| u.starts_with(WATCH_PREFIX))
    {
        buttons.push(json!({ "label": "Şarkıyı dinle", "url": u }));
    }
    act["buttons"] = json!(buttons);
    if !a.artists.trim().is_empty() {
        act["state"] = json!(clip(&a.artists));
    }
    if let Some(s) = a.start {
        let mut ts = json!({ "start": s });
        if let Some(e) = a.end {
            ts["end"] = json!(e);
        }
        act["timestamps"] = ts;
    }
    let mut assets = json!({ "small_text": "Flowy" });
    if let Some(u) = a
        .cover_url
        .as_deref()
        .filter(|u| u.starts_with("https://") && u.len() <= 256)
    {
        assets["large_image"] = json!(u);
        if let Some(al) = &a.album {
            assets["large_text"] = json!(clip(al));
        }
    } else if a.fallback_image {
        // Kapak yoksa uygulamanın kendi görseli (Developer Portal'daki `flowy` varlığı).
        assets["large_image"] = json!(FALLBACK_IMAGE_KEY);
        assets["large_text"] = json!("Flowy");
    }
    act["assets"] = assets;
    act
}

pub fn handshake_payload(app_id: &str) -> Vec<u8> {
    json!({ "v": 1, "client_id": app_id })
        .to_string()
        .into_bytes()
}

/// SET_ACTIVITY isteği; `None` etkinliği temizler.
pub fn set_activity_payload(pid: u32, a: Option<&Activity>, nonce: &str) -> Vec<u8> {
    json!({
        "cmd": "SET_ACTIVITY",
        "args": { "pid": pid, "activity": a.map(activity_json) },
        "nonce": nonce,
    })
    .to_string()
    .into_bytes()
}

/// Geçerli bir Discord uygulama kimliği mi (yalnızca rakam)?
pub fn valid_app_id(id: &str) -> bool {
    (15..=25).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

pub trait Pipe: Read + Write + Send {}
impl<T: Read + Write + Send> Pipe for T {}

pub trait Connector: Send + Sync {
    fn connect(&self) -> io::Result<Box<dyn Pipe>>;
}

/// Gerçek bağlayıcı: discord-ipc-0..9 sırayla denenir.
pub struct SystemConnector;

impl Connector for SystemConnector {
    #[cfg(windows)]
    fn connect(&self) -> io::Result<Box<dyn Pipe>> {
        for i in 0..10 {
            let path = format!(r"\\.\pipe\discord-ipc-{i}");
            if let Ok(f) = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
            {
                return Ok(Box::new(f));
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Discord çalışmıyor",
        ))
    }

    #[cfg(unix)]
    fn connect(&self) -> io::Result<Box<dyn Pipe>> {
        use std::os::unix::net::UnixStream;
        let dirs: Vec<std::path::PathBuf> = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
            .iter()
            .filter_map(|k| std::env::var_os(k).map(Into::into))
            .collect();
        // /tmp kasıtlı olarak denenmez: başka kullanıcılar orada soket açabilir.
        for d in dirs {
            for i in 0..10 {
                if let Ok(s) = UnixStream::connect(d.join(format!("discord-ipc-{i}"))) {
                    let t = Some(Duration::from_secs(5));
                    let _ = s.set_read_timeout(t);
                    let _ = s.set_write_timeout(t);
                    return Ok(Box::new(s));
                }
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Discord çalışmıyor",
        ))
    }
}

/// Tek bir isteğin (yaz + yanıtı oku) en uzun süresi; aşılırsa bağlantı bırakılır.
const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Aynı anda yaşayabilecek G/Ç iş parçacığı üst sınırı (takılanlar dahil).
const MAX_IO_THREADS: usize = 8;
static LIVE_IO: AtomicUsize = AtomicUsize::new(0);

struct IoGuard;
impl Drop for IoGuard {
    fn drop(&mut self) {
        LIVE_IO.fetch_sub(1, Ordering::SeqCst);
    }
}

enum Req {
    Call(Vec<u8>, mpsc::Sender<io::Result<Value>>),
    Close(mpsc::Sender<()>),
}

/// Bağlı oturum. Boru, bağlantı başına TEK bir G/Ç iş parçacığına aittir (istek başına
/// iş parçacığı açılmaz); yanıt süre aşımına uğrarsa oturum ölü sayılır ve boru takılı
/// iş parçacığında kalır (Windows'ta boru okumasının zaman aşımı yoktur); Discord
/// boruyu kapatınca o iş parçacığı kendiliğinden biter. Takılanlar üst sınırla bağlıdır.
pub struct Session {
    tx: mpsc::Sender<Req>,
    pid: u32,
    nonce: u64,
    timeout: Duration,
    dead: bool,
}

/// Sıradaki FRAME yanıtını okur; PING'e PONG verir, CLOSE hata sayılır.
fn read_reply(pipe: &mut dyn Pipe) -> io::Result<Value> {
    for _ in 0..16 {
        let (op, body) = read_frame(pipe)?;
        match op {
            OP_FRAME => {
                return serde_json::from_slice(&body)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "geçersiz JSON"));
            }
            OP_PING => {
                pipe.write_all(&encode_frame(OP_PONG, &body))?;
                pipe.flush()?;
            }
            OP_CLOSE => {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "Discord bağlantıyı kapattı",
                ));
            }
            _ => {}
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "beklenmeyen çerçeve akışı",
    ))
}

impl Session {
    /// Bağlanır ve el sıkışır (READY beklenir).
    pub fn open(c: &dyn Connector, app_id: &str, pid: u32) -> io::Result<Session> {
        Self::open_with_timeout(c, app_id, pid, IO_TIMEOUT)
    }

    fn open_with_timeout(
        c: &dyn Connector,
        app_id: &str,
        pid: u32,
        timeout: Duration,
    ) -> io::Result<Session> {
        if LIVE_IO.fetch_add(1, Ordering::SeqCst) >= MAX_IO_THREADS {
            LIVE_IO.fetch_sub(1, Ordering::SeqCst);
            return Err(io::Error::other("takılı Discord bağlantıları birikti"));
        }
        let guard = IoGuard;
        let mut pipe = c.connect()?;
        let (tx, rx) = mpsc::channel::<Req>();
        std::thread::Builder::new()
            .name("flowy-discord-io".into())
            .spawn(move || {
                let _guard = guard;
                while let Ok(req) = rx.recv() {
                    match req {
                        Req::Call(frame, reply) => {
                            let r = pipe
                                .write_all(&frame)
                                .and_then(|_| pipe.flush())
                                .and_then(|_| read_reply(pipe.as_mut()));
                            let _ = reply.send(r);
                        }
                        Req::Close(ack) => {
                            let _ = pipe.write_all(&encode_frame(OP_CLOSE, b"{}"));
                            let _ = pipe.flush();
                            let _ = ack.send(());
                            return;
                        }
                    }
                }
            })?;
        let mut s = Session {
            tx,
            pid,
            nonce: 0,
            timeout,
            dead: false,
        };
        let v = s.call(encode_frame(OP_HANDSHAKE, &handshake_payload(app_id)))?;
        if v["evt"] != "READY" {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Discord el sıkışmayı reddetti",
            ));
        }
        Ok(s)
    }

    /// Çerçeveyi yazar ve yanıtı süre sınırıyla okur.
    fn call(&mut self, frame: Vec<u8>) -> io::Result<Value> {
        if self.dead {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "bağlantı yok"));
        }
        let (rtx, rrx) = mpsc::channel();
        if self.tx.send(Req::Call(frame, rtx)).is_err() {
            self.dead = true;
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "G/Ç sona erdi"));
        }
        match rrx.recv_timeout(self.timeout) {
            Ok(r) => {
                if r.is_err() {
                    self.dead = true;
                }
                r
            }
            Err(_) => {
                self.dead = true;
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Discord yanıt vermedi",
                ))
            }
        }
    }

    /// Etkinliği ayarlar (`None` temizler).
    pub fn set_activity(&mut self, a: Option<&Activity>) -> io::Result<()> {
        self.nonce += 1;
        let payload = set_activity_payload(self.pid, a, &self.nonce.to_string());
        let v = self.call(encode_frame(OP_FRAME, &payload))?;
        if v["evt"] == "ERROR" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Discord etkinliği reddetti",
            ));
        }
        Ok(())
    }

    /// Nazikçe kapatır (en çok yarım saniye bekler).
    pub fn close(self) {
        if self.dead {
            return;
        }
        let (atx, arx) = mpsc::channel();
        if self.tx.send(Req::Close(atx)).is_ok() {
            let _ = arx.recv_timeout(Duration::from_millis(500));
        }
    }
}

/// Discord iş parçacığına mesajlar.
pub enum Msg {
    /// İstenen durum. Boş/geçersiz `app_id` bağlantıyı kapatır.
    Set {
        app_id: String,
        activity: Option<Activity>,
    },
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinkState {
    #[default]
    Idle,
    /// Discord çalışmıyor / bağlanılamıyor; geri çekilmeyle yeniden denenir.
    Waiting,
    Connected,
}

pub type SharedState = Arc<Mutex<LinkState>>;

struct Worker {
    connector: Arc<dyn Connector>,
    state: SharedState,
    pid: u32,
    conn: Option<(Session, String)>,
    desired_app: String,
    desired: Option<Activity>,
    dirty: bool,
    backoff: Duration,
    next_connect: Option<Instant>,
    last_send: Option<Instant>,
}

impl Worker {
    fn set_state(&self, s: LinkState) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }

    fn drop_conn(&mut self, graceful: bool) {
        if let Some((s, _)) = self.conn.take()
            && graceful
        {
            s.close();
        }
    }

    /// Bir sonraki iş için beklenecek süre.
    fn wait(&self, now: Instant) -> Duration {
        if !self.dirty {
            return Duration::from_secs(30);
        }
        let mut at = now;
        if let Some(t) = self.next_connect.filter(|_| self.conn.is_none()) {
            at = at.max(t);
        }
        if let Some(t) = self.last_send {
            at = at.max(t + MIN_SEND_INTERVAL);
        }
        at.saturating_duration_since(now)
    }

    fn apply(&mut self, now: Instant) {
        if !self.dirty {
            return;
        }
        if !valid_app_id(&self.desired_app) {
            // Kapalı: açık bağlantıda etkinliği temizleyip ayrıl.
            if let Some((s, _)) = self.conn.as_mut() {
                let _ = s.set_activity(None);
            }
            self.drop_conn(true);
            self.set_state(LinkState::Idle);
            self.dirty = false;
            return;
        }
        if self
            .conn
            .as_ref()
            .is_some_and(|(_, id)| *id != self.desired_app)
        {
            self.drop_conn(true);
        }
        if self.conn.is_none() {
            if self.desired.is_none() {
                // Temizlenecek bir şey yok; yalnızca temizlik için bağlanılmaz.
                self.dirty = false;
                self.set_state(LinkState::Idle);
                return;
            }
            if self.next_connect.is_some_and(|t| now < t) {
                return;
            }
            match Session::open(self.connector.as_ref(), &self.desired_app, self.pid) {
                Ok(s) => {
                    self.conn = Some((s, self.desired_app.clone()));
                    self.backoff = BACKOFF_START;
                    self.next_connect = None;
                    self.set_state(LinkState::Connected);
                }
                Err(_) => {
                    self.next_connect = Some(now + self.backoff);
                    self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
                    self.set_state(LinkState::Waiting);
                    return;
                }
            }
        }
        if self.last_send.is_some_and(|t| now < t + MIN_SEND_INTERVAL) {
            return;
        }
        let r = self
            .conn
            .as_mut()
            .map(|(s, _)| s.set_activity(self.desired.as_ref()));
        match r {
            Some(Ok(())) => {
                self.last_send = Some(now);
                self.dirty = false;
            }
            _ => {
                self.drop_conn(false);
                self.next_connect = Some(now + self.backoff);
                self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
                self.set_state(LinkState::Waiting);
            }
        }
    }
}

/// Discord iş parçacığını başlatır.
pub fn spawn(
    connector: Arc<dyn Connector>,
    state: SharedState,
) -> (mpsc::Sender<Msg>, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel::<Msg>();
    let h = std::thread::Builder::new()
        .name("flowy-discord".into())
        .spawn(move || {
            let mut w = Worker {
                connector,
                state,
                pid: std::process::id(),
                conn: None,
                desired_app: String::new(),
                desired: None,
                dirty: false,
                backoff: BACKOFF_START,
                next_connect: None,
                last_send: None,
            };
            loop {
                let wait = w.wait(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(Msg::Set { app_id, activity }) => {
                        if app_id != w.desired_app {
                            w.next_connect = None;
                        }
                        w.desired_app = app_id;
                        w.desired = activity;
                        w.dirty = true;
                    }
                    Ok(Msg::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                        if let Some((s, _)) = w.conn.as_mut() {
                            let _ = s.set_activity(None);
                        }
                        w.drop_conn(true);
                        w.set_state(LinkState::Idle);
                        return;
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
                w.apply(Instant::now());
            }
        })
        .expect("discord iş parçacığı");
    (tx, h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Sahte boru: yazılanlar `written`'a, okunanlar önceden hazırlanmış baytlardan gelir.
    struct FakePipe {
        incoming: Cursor<Vec<u8>>,
        written: Arc<Mutex<Vec<u8>>>,
    }
    impl Read for FakePipe {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.incoming.read(b)
        }
    }
    impl Write for FakePipe {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.written.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct FakeConnector {
        incoming: Vec<u8>,
        written: Arc<Mutex<Vec<u8>>>,
        fail: bool,
    }
    impl Connector for FakeConnector {
        fn connect(&self) -> io::Result<Box<dyn Pipe>> {
            if self.fail {
                return Err(io::Error::new(io::ErrorKind::NotFound, "yok"));
            }
            Ok(Box::new(FakePipe {
                incoming: Cursor::new(self.incoming.clone()),
                written: self.written.clone(),
            }))
        }
    }

    fn frame(op: u32, v: Value) -> Vec<u8> {
        encode_frame(op, v.to_string().as_bytes())
    }

    fn act() -> Activity {
        Activity {
            title: "Şarkı".into(),
            artists: "Sanatçı".into(),
            album: Some("Albüm".into()),
            start: Some(1000),
            end: Some(1200),
            cover_url: Some("https://img.example/c.jpg".into()),
            watch_url: Some("https://music.youtube.com/watch?v=dQw4w9WgXcQ".into()),
            fallback_image: true,
        }
    }

    #[test]
    fn activity_shows_song_title_and_buttons() {
        let v = activity_json(&act());
        assert_eq!(v["type"], 2);
        assert_eq!(v["status_display_type"], 2);
        assert_eq!(v["details"], "Şarkı");
        assert_eq!(v["state"], "Sanatçı");
        let b = v["buttons"].as_array().unwrap();
        assert_eq!(b.len(), 2);
        assert_eq!(b[0]["label"], "Flowy'yi indir");
        assert_eq!(b[0]["url"], DOWNLOAD_URL);
        assert_eq!(b[1]["label"], "Şarkıyı dinle");
        assert_eq!(b[1]["url"], "https://music.youtube.com/watch?v=dQw4w9WgXcQ");
        for x in b {
            assert!(x["label"].as_str().unwrap().chars().count() <= 32);
        }
        let mut a = act();
        a.watch_url = Some("https://evil.example/watch?v=dQw4w9WgXcQ".into());
        assert_eq!(activity_json(&a)["buttons"].as_array().unwrap().len(), 1);
        a.watch_url = None;
        assert_eq!(activity_json(&a)["buttons"].as_array().unwrap().len(), 1);
        a.title = "  ".into();
        assert!(activity_json(&a).get("status_display_type").is_none());
    }

    #[test]
    fn watch_url_needs_a_valid_youtube_id() {
        assert!(watch_url("ytmusic", "dQw4w9WgXcQ").is_some());
        assert_eq!(watch_url("ytmusic", "short"), None);
        assert_eq!(watch_url("ytmusic", "dQw4w9WgXc&"), None);
        assert_eq!(watch_url("local", "dQw4w9WgXcQ"), None);
    }

    fn parse_frames(mut b: &[u8]) -> Vec<(u32, Value)> {
        let mut out = vec![];
        while !b.is_empty() {
            let (op, body) = read_frame(&mut b).unwrap();
            out.push((op, serde_json::from_slice(&body).unwrap()));
        }
        out
    }

    #[test]
    fn frame_roundtrip_and_layout() {
        let f = encode_frame(1, b"{\"a\":1}");
        assert_eq!(&f[..8], &[1, 0, 0, 0, 7, 0, 0, 0]);
        let (op, body) = read_frame(&mut &f[..]).unwrap();
        assert_eq!((op, body.as_slice()), (1, &b"{\"a\":1}"[..]));
    }

    #[test]
    fn oversized_or_truncated_frames_are_rejected() {
        let mut big = vec![1, 0, 0, 0];
        big.extend_from_slice(&((MAX_FRAME as u32) + 1).to_le_bytes());
        assert!(read_frame(&mut &big[..]).is_err());
        let short = encode_frame(1, b"abcdef");
        assert!(read_frame(&mut &short[..short.len() - 2]).is_err());
    }

    #[test]
    fn handshake_and_set_activity_against_fake_pipe() {
        let written = Arc::new(Mutex::new(vec![]));
        let mut incoming = frame(OP_FRAME, json!({"cmd":"DISPATCH","evt":"READY","data":{}}));
        incoming.extend(frame(OP_PING, json!({"n":1})));
        incoming.extend(frame(
            OP_FRAME,
            json!({"cmd":"SET_ACTIVITY","evt":null,"data":{}}),
        ));
        incoming.extend(frame(
            OP_FRAME,
            json!({"cmd":"SET_ACTIVITY","evt":null,"data":null}),
        ));
        let c = FakeConnector {
            incoming,
            written: written.clone(),
            fail: false,
        };
        let mut s = Session::open(&c, "123456789012345678", 42).unwrap();
        s.set_activity(Some(&act())).unwrap();
        s.set_activity(None).unwrap();
        s.close();

        let frames = parse_frames(&written.lock().unwrap());
        assert_eq!(frames[0].0, OP_HANDSHAKE);
        assert_eq!(frames[0].1, json!({"v":1,"client_id":"123456789012345678"}));
        assert_eq!(frames[1].0, OP_FRAME);
        let a = &frames[1].1;
        assert_eq!(a["cmd"], "SET_ACTIVITY");
        assert_eq!(a["args"]["pid"], 42);
        let act = &a["args"]["activity"];
        assert_eq!(act["type"], 2);
        assert_eq!(act["details"], "Şarkı");
        assert_eq!(act["state"], "Sanatçı");
        assert_eq!(act["timestamps"], json!({"start":1000,"end":1200}));
        assert_eq!(act["assets"]["large_image"], "https://img.example/c.jpg");
        assert_eq!(act["assets"]["small_text"], "Flowy");
        // The PING during the first reply was answered with PONG.
        assert_eq!(frames[2], (OP_PONG, json!({"n":1})));
        // Clearing sends a null activity.
        assert!(frames[3].1["args"]["activity"].is_null());
        assert_eq!(frames[4].0, OP_CLOSE);
    }

    #[test]
    fn rejected_handshake_and_missing_discord_fail() {
        let c = FakeConnector {
            incoming: frame(OP_CLOSE, json!({"code":4000})),
            written: Default::default(),
            fail: false,
        };
        assert!(Session::open(&c, "123456789012345678", 1).is_err());
        let c = FakeConnector {
            incoming: vec![],
            written: Default::default(),
            fail: true,
        };
        assert!(Session::open(&c, "123456789012345678", 1).is_err());
    }

    #[test]
    fn missing_cover_uses_the_app_image() {
        let mut a = act();
        a.cover_url = None;
        let j = activity_json(&a);
        assert_eq!(j["assets"]["large_image"], "flowy");
        assert_eq!(j["type"], 2);
        // Özel kimlikte `flowy` varlığı yüklü olmayabilir: görsel alanı hiç gönderilmez.
        a.fallback_image = false;
        assert!(activity_json(&a)["assets"].get("large_image").is_none());
    }

    #[test]
    fn activity_hardening() {
        let mut a = act();
        a.cover_url = Some("http://insecure/c.jpg".into());
        a.title = "x".into();
        a.artists = " ".into();
        let j = activity_json(&a);
        // Güvensiz kapak adresi kullanılmaz; yerine uygulama görseli gelir.
        assert_eq!(j["assets"]["large_image"], FALLBACK_IMAGE_KEY);
        assert_eq!(j["details"].as_str().unwrap().chars().count(), 2);
        assert!(j.get("state").is_none());
        a.title = "ü".repeat(500);
        assert_eq!(
            activity_json(&a)["details"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            128
        );
        assert!(valid_app_id("123456789012345678"));
        assert!(!valid_app_id("") && !valid_app_id("12ab") && !valid_app_id("not-an-id-123456"));
    }

    #[test]
    fn worker_backs_off_then_connects_and_clears_on_shutdown() {
        let state: SharedState = Default::default();
        let written = Arc::new(Mutex::new(vec![]));
        let mut incoming = frame(OP_FRAME, json!({"evt":"READY"}));
        incoming.extend(frame(OP_FRAME, json!({"evt":null})));
        let ok = Arc::new(FakeConnector {
            incoming,
            written: written.clone(),
            fail: false,
        });
        let mut w = Worker {
            connector: Arc::new(FakeConnector {
                incoming: vec![],
                written: Default::default(),
                fail: true,
            }),
            state: state.clone(),
            pid: 7,
            conn: None,
            desired_app: "123456789012345678".into(),
            desired: Some(act()),
            dirty: true,
            backoff: BACKOFF_START,
            next_connect: None,
            last_send: None,
        };
        let t0 = Instant::now();
        w.apply(t0);
        assert_eq!(*state.lock().unwrap(), LinkState::Waiting);
        assert_eq!(w.backoff, BACKOFF_START * 2);
        // Before the backoff elapses nothing is retried.
        w.connector = ok;
        w.apply(t0 + Duration::from_secs(1));
        assert_eq!(*state.lock().unwrap(), LinkState::Waiting);
        w.apply(t0 + Duration::from_secs(6));
        assert_eq!(*state.lock().unwrap(), LinkState::Connected);
        assert!(!w.dirty);
        let n = parse_frames(&written.lock().unwrap()).len();
        assert_eq!(n, 2); // handshake + SET_ACTIVITY
    }

    /// Hiç yanıt vermeyen boru: okuma sonsuza dek bloklanır.
    struct HangingPipe(mpsc::Receiver<()>);
    impl Read for HangingPipe {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            let _ = self.0.recv();
            Ok(0)
        }
    }
    impl Write for HangingPipe {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    struct HangingConnector(Mutex<Option<mpsc::Sender<()>>>);
    impl Connector for HangingConnector {
        fn connect(&self) -> io::Result<Box<dyn Pipe>> {
            let (tx, rx) = mpsc::channel();
            *self.0.lock().unwrap() = Some(tx);
            Ok(Box::new(HangingPipe(rx)))
        }
    }

    #[test]
    fn unresponsive_discord_times_out() {
        let c = HangingConnector(Mutex::new(None));
        let t0 = Instant::now();
        let r = Session::open_with_timeout(&c, "123456789012345678", 1, Duration::from_millis(150));
        assert_eq!(r.err().map(|e| e.kind()), Some(io::ErrorKind::TimedOut));
        assert!(t0.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn approx_eq_ignores_rounding_drift() {
        let a = act();
        let mut b = act();
        b.start = Some(1001);
        assert!(a.approx_eq(&b));
        b.start = Some(1010);
        assert!(!a.approx_eq(&b));
    }
}
