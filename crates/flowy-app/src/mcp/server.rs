//! MCP boru sunucusunun güven sınırı: anahtar denetimi, boyut ve hız sınırları, eşzamanlı
//! bağlantı sayısı ve istek doğrulaması. Akış türünden bağımsızdır (testte bellek içi boru).
//!
//! Bu katman, köprüye (`flowy-mcp.exe`) güvenmez: anahtarı bilen herkes boruyla doğrudan
//! konuşabileceğinden her sınır ve doğrulama burada yeniden uygulanır.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flowy_mcp::framing::Line;
use flowy_mcp::limits::{
    ADDS_PER_MINUTE, CALL_TIMEOUT_SECS, CREATES_PER_MINUTE, GLOBAL_REQUESTS_PER_SECOND,
    HELLO_MAX_BYTES, HELLO_TIMEOUT_SECS, IDLE_TIMEOUT_SECS, LIBRARY_EDITS_PER_MINUTE,
    MAX_BAD_LINES, MAX_CONNECTIONS, MAX_MESSAGE_BYTES, MAX_RATE_STRIKES, MAX_REPLY_BYTES,
    MAX_REQUESTS_PER_SECOND, MAX_UNAUTH_CONNECTIONS, MUTATIONS_PER_MINUTE_CONN,
    REMOVALS_PER_MINUTE, WIRE_VERSION,
};
use flowy_mcp::tools::{Call, parse_call};
use flowy_mcp::wire::{ACK_LINE, Hello, Request, Response};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

/// Sabit zamanlı eşitlik: uzunluk ve içerik farkı, ilk farkta durmadan toplanır.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let n = a.len().max(b.len());
    let mut diff = a.len() ^ b.len();
    for i in 0..n {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(std::hint::black_box(x ^ y));
    }
    std::hint::black_box(diff) == 0
}

/// Bağlantı anahtarı. `Debug` anahtarı göstermez.
pub struct Auth {
    token: Vec<u8>,
}

impl Auth {
    pub fn new(token: &str) -> Auth {
        Auth {
            token: token.as_bytes().to_vec(),
        }
    }

    pub fn check(&self, presented: &[u8]) -> bool {
        ct_eq(&self.token, presented)
    }
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Auth(<gizli>)")
    }
}

/// Kayan pencereli hız sınırı: `max` istek / `window`.
pub struct RateLimiter {
    max: usize,
    window: Duration,
    hits: VecDeque<Instant>,
}

impl RateLimiter {
    pub fn new(max: usize, window: Duration) -> RateLimiter {
        RateLimiter {
            max,
            window,
            hits: VecDeque::new(),
        }
    }

    pub fn allow(&mut self, now: Instant) -> bool {
        self.allow_n(now, 1)
    }

    /// `n` birimlik ağırlıklı istek (ör. listeden çıkarılan şarkı sayısı).
    pub fn allow_n(&mut self, now: Instant, n: usize) -> bool {
        while let Some(front) = self.hits.front() {
            if now.saturating_duration_since(*front) >= self.window {
                self.hits.pop_front();
            } else {
                break;
            }
        }
        if self.hits.len() + n > self.max {
            return false;
        }
        for _ in 0..n {
            self.hits.push_back(now);
        }
        true
    }
}

/// Eşzamanlı bağlantı sınırı.
pub struct Gate {
    active: AtomicUsize,
    max: usize,
}

pub struct Permit(Arc<Gate>);

impl Gate {
    pub fn new(max: usize) -> Arc<Gate> {
        Arc::new(Gate {
            active: AtomicUsize::new(0),
            max,
        })
    }

    pub fn try_enter(self: &Arc<Gate>) -> Option<Permit> {
        let mut cur = self.active.load(Ordering::Acquire);
        loop {
            if cur >= self.max {
                return None;
            }
            match self
                .active
                .compare_exchange(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return Some(Permit(self.clone())),
                Err(now) => cur = now,
            }
        }
    }

    pub fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Tüm bağlantılar için ortak bütçeler: kitaplığı değiştiren çağrılar sınırlıdır; böylece anahtarı
/// ele geçiren ya da şaşıran bir ajan kitaplığı toplu silemez ya da ağı boğamaz.
pub struct Budgets {
    inner: Mutex<BudgetState>,
}

struct BudgetState {
    edits: RateLimiter,
    removals: RateLimiter,
    adds: RateLimiter,
    creates: RateLimiter,
}

impl Budgets {
    pub fn new() -> Budgets {
        Budgets::with_caps(
            LIBRARY_EDITS_PER_MINUTE,
            REMOVALS_PER_MINUTE,
            ADDS_PER_MINUTE,
            CREATES_PER_MINUTE,
        )
    }

    pub fn with_caps(edits: usize, removals: usize, adds: usize, creates: usize) -> Budgets {
        let minute = Duration::from_secs(60);
        Budgets {
            inner: Mutex::new(BudgetState {
                edits: RateLimiter::new(edits, minute),
                removals: RateLimiter::new(removals, minute),
                adds: RateLimiter::new(adds, minute),
                creates: RateLimiter::new(creates, minute),
            }),
        }
    }

    /// Çağrı bütçeye sığıyorsa harcar; sığmıyorsa ajana gösterilecek hatayı verir.
    pub fn check(&self, call: &Call, now: Instant) -> Result<(), String> {
        if !call.is_library_edit() {
            return Ok(());
        }
        let mut b = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let wait = "wait a minute and try again";
        if !b.edits.allow(now) {
            return Err(format!(
                "budget exceeded: at most {LIBRARY_EDITS_PER_MINUTE} playlist or like changes per minute; {wait}"
            ));
        }
        let n = call.id_count();
        match call {
            Call::CreatePlaylist { .. } if !b.creates.allow(now) => Err(format!(
                "budget exceeded: at most {CREATES_PER_MINUTE} new playlists per minute; {wait}"
            )),
            Call::RemoveFromPlaylist { .. } if !b.removals.allow_n(now, n) => Err(format!(
                "budget exceeded: at most {REMOVALS_PER_MINUTE} tracks removed from playlists per minute; {wait}"
            )),
            Call::AddToPlaylist { .. } if !b.adds.allow_n(now, n) => Err(format!(
                "budget exceeded: at most {ADDS_PER_MINUTE} tracks added to playlists per minute; {wait}"
            )),
            _ => Ok(()),
        }
    }
}

impl Default for Budgets {
    fn default() -> Budgets {
        Budgets::new()
    }
}

pub type CallFuture = Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>;

/// Doğrulanmış çağrıyı çalıştırır (Flowy'de gerçek iş, testte sahte).
pub trait Executor: Send + Sync {
    fn run(&self, call: Call) -> CallFuture;
}

#[derive(Clone, Copy)]
pub struct Timeouts {
    pub hello: Duration,
    pub call: Duration,
    pub idle: Duration,
}

impl Default for Timeouts {
    fn default() -> Timeouts {
        Timeouts {
            hello: Duration::from_secs(HELLO_TIMEOUT_SECS),
            call: Duration::from_secs(CALL_TIMEOUT_SECS),
            idle: Duration::from_secs(IDLE_TIMEOUT_SECS),
        }
    }
}

pub struct ConnCtx {
    pub auth: Auth,
    pub exec: Arc<dyn Executor>,
    pub timeouts: Timeouts,
    pub max_per_second: usize,
    /// Anahtarı henüz doğrulanmamış bağlantılar (küçük, ayrı sınır).
    pub pre_gate: Arc<Gate>,
    /// Doğrulanmış bağlantılar.
    pub gate: Arc<Gate>,
    /// Tüm bağlantıların toplam istek hızı.
    pub global: Mutex<RateLimiter>,
    pub budgets: Budgets,
}

impl ConnCtx {
    pub fn new(auth: Auth, exec: Arc<dyn Executor>) -> ConnCtx {
        ConnCtx {
            auth,
            exec,
            timeouts: Timeouts::default(),
            max_per_second: MAX_REQUESTS_PER_SECOND,
            pre_gate: Gate::new(MAX_UNAUTH_CONNECTIONS),
            gate: Gate::new(MAX_CONNECTIONS),
            global: Mutex::new(RateLimiter::new(
                GLOBAL_REQUESTS_PER_SECOND,
                Duration::from_secs(1),
            )),
            budgets: Budgets::new(),
        }
    }
}

/// `{"id":N,...}` ile başlayan satırdan N'yi ayrıştırmadan alır (hız sınırı yanıtı için).
fn quick_id(line: &str) -> u64 {
    line.strip_prefix(r#"{"id":"#)
        .map(|r| {
            r.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .and_then(|d| d.parse().ok())
        .unwrap_or(0)
}

/// Bir satırı en çok `cap` bayt saklayarak okur (`flowy_mcp::framing` ile aynı kurallar).
pub async fn read_capped_line<R: AsyncBufRead + Unpin>(r: &mut R, cap: usize) -> io::Result<Line> {
    let mut buf: Vec<u8> = Vec::new();
    let mut too_long = false;
    let mut any = false;
    loop {
        let chunk = r.fill_buf().await?;
        if chunk.is_empty() {
            break;
        }
        any = true;
        let (take, found) = match chunk.iter().position(|b| *b == b'\n') {
            Some(i) => (i + 1, true),
            None => (chunk.len(), false),
        };
        if !too_long {
            if buf.len() + take > cap + 2 {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&chunk[..take]);
            }
        }
        r.consume(take);
        if found {
            break;
        }
    }
    if !any {
        return Ok(Line::Eof);
    }
    if too_long {
        return Ok(Line::TooLong);
    }
    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    if buf.len() > cap {
        return Ok(Line::TooLong);
    }
    Ok(Line::Text(String::from_utf8_lossy(&buf).into_owned()))
}

async fn send<W: AsyncWrite + Unpin>(w: &mut W, line: &str) -> io::Result<()> {
    w.write_all(line.as_bytes()).await?;
    w.write_all(b"\n").await?;
    w.flush().await
}

/// Bir bağlantıyı baştan sona yürütür. Anahtar yanlışsa ya da ilk ileti zamanında gelmezse
/// yanıtsız kapatır.
pub async fn handle_connection<S>(stream: S, ctx: Arc<ConnCtx>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    // Doğrulanmamış bağlantılar kendi küçük sınırlarını kullanır; böylece anahtarsız bir istemci
    // gerçek köprünün yerini dolduramaz.
    let Some(pre) = ctx.pre_gate.try_enter() else {
        return;
    };
    let (r, mut w) = tokio::io::split(stream);
    let mut r = BufReader::new(r);
    let _ = serve(&mut r, &mut w, &ctx, pre).await;
    let _ = w.shutdown().await;
}

async fn serve<R, W>(r: &mut R, w: &mut W, ctx: &ConnCtx, pre: Permit) -> io::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    // 1. İlk ileti: anahtar.
    let hello = match tokio::time::timeout(ctx.timeouts.hello, read_capped_line(r, HELLO_MAX_BYTES))
        .await
    {
        Ok(Ok(Line::Text(t))) => t,
        _ => return Ok(()),
    };
    let Ok(hello) = serde_json::from_str::<Hello>(&hello) else {
        return Ok(());
    };
    if hello.v > WIRE_VERSION || !ctx.auth.check(hello.token.as_bytes()) {
        return Ok(());
    }
    // Doğrulandı: doğrulanmamışlar havuzundan çıkıp doğrulanmışlar havuzuna girer.
    drop(pre);
    let Some(_permit) = ctx.gate.try_enter() else {
        return Ok(());
    };
    send(w, ACK_LINE).await?;

    // 2. İstekler.
    let mut limiter = RateLimiter::new(ctx.max_per_second, Duration::from_secs(1));
    let mut mutations = RateLimiter::new(MUTATIONS_PER_MINUTE_CONN, Duration::from_secs(60));
    let (mut bad_lines, mut rate_strikes) = (0usize, 0usize);
    loop {
        let line =
            match tokio::time::timeout(ctx.timeouts.idle, read_capped_line(r, MAX_MESSAGE_BYTES))
                .await
            {
                Err(_) | Ok(Err(_)) | Ok(Ok(Line::Eof)) => return Ok(()),
                Ok(Ok(Line::TooLong)) => {
                    // Satırın sonuna kadar okunup atıldı; ama istemci hatalı davranıyor: kapat.
                    let msg = Response::failure(0, "message too large (limit 256 KiB)");
                    send(w, &msg.to_line()).await?;
                    return Ok(());
                }
                Ok(Ok(Line::Text(t))) => t,
            };
        if line.trim().is_empty() {
            continue;
        }
        // Hız sınırları, satır ayrıştırılmadan ÖNCE uygulanır (ayrıştırma da bir maliyettir).
        let now = Instant::now();
        let global_ok = ctx
            .global
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .allow(now);
        if !limiter.allow(now) || !global_ok {
            rate_strikes += 1;
            if rate_strikes >= MAX_RATE_STRIKES {
                return Ok(());
            }
            let msg = Response::failure(
                quick_id(&line),
                format!(
                    "rate limit exceeded: at most {MAX_REQUESTS_PER_SECOND} requests per second; slow down"
                ),
            );
            send(w, &msg.to_line()).await?;
            continue;
        }
        let Ok(req) = serde_json::from_str::<Request>(&line) else {
            bad_lines += 1;
            if bad_lines >= MAX_BAD_LINES {
                return Ok(());
            }
            send(w, &Response::failure(0, "malformed request").to_line()).await?;
            continue;
        };
        let resp = match parse_call(&req.tool, &req.args) {
            Err(e) => Response::failure(req.id, e),
            Ok(call) => {
                let budget = if call.is_mutating() && !mutations.allow(now) {
                    Err(format!(
                        "budget exceeded: at most {MUTATIONS_PER_MINUTE_CONN} changing calls per minute on one connection; wait and try again"
                    ))
                } else {
                    ctx.budgets.check(&call, now)
                };
                match budget {
                    Err(e) => Response::failure(req.id, e),
                    Ok(()) => {
                        match tokio::time::timeout(ctx.timeouts.call, ctx.exec.run(call)).await {
                            Err(_) => Response::failure(req.id, "Flowy did not answer in time"),
                            Ok(Err(e)) => Response::failure(req.id, e),
                            Ok(Ok(v)) => Response::success(req.id, v),
                        }
                    }
                }
            }
        };
        let mut out = resp.to_line();
        if out.len() > MAX_REPLY_BYTES {
            out = Response::failure(req.id, "result too large").to_line();
        }
        send(w, &out).await?;
    }
}

/// Windows adlandırılmış borusu: yalnız geçerli kullanıcı, uzak istemciler reddedilir. İlk boru
/// örneği oluşturulunca (ya da oluşturulamayınca) `ready` ile haber verilir.
#[cfg(windows)]
pub async fn serve_pipe_ready(
    name: &str,
    ctx: Arc<ConnCtx>,
    ready: std::sync::mpsc::Sender<io::Result<()>>,
) -> io::Result<()> {
    use tokio::net::windows::named_pipe::ServerOptions;

    let setup = (|| {
        let acl = super::winsec::UserOnlyAcl::new()?;
        Ok::<_, io::Error>(acl)
    })();
    let mut acl = match setup {
        Ok(a) => a,
        Err(e) => {
            let _ = ready.send(Err(io::Error::new(e.kind(), e.to_string())));
            return Err(e);
        }
    };
    let path = format!(r"\\.\pipe\{name}");
    let mut create = |first: bool| -> io::Result<_> {
        let mut options = ServerOptions::new();
        options
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .max_instances(MAX_CONNECTIONS + MAX_UNAUTH_CONNECTIONS + 4);
        // SAFETY: `acl` bu işlev boyunca yaşar; işaretçi geçerli bir SECURITY_ATTRIBUTES'tır.
        unsafe { options.create_with_security_attributes_raw(&path, acl.attributes_ptr()) }
    };
    let mut server = match create(true) {
        Ok(s) => {
            let _ = ready.send(Ok(()));
            s
        }
        Err(e) => {
            let _ = ready.send(Err(io::Error::new(e.kind(), e.to_string())));
            return Err(e);
        }
    };
    // Tek bir kabul hatası (ör. istemci tam bağlanırken düştü) sunucuyu öldürmez; yalnız art arda
    // hatalar sürerse vazgeçilir ve çağıran haberdar edilir.
    let mut failures = 0u32;
    loop {
        if let Err(e) = server.connect().await {
            failures += 1;
            if failures >= MAX_ACCEPT_FAILURES {
                return Err(e);
            }
            tokio::time::sleep(ACCEPT_RETRY).await;
            if let Ok(s) = create(false) {
                server = s;
            }
            continue;
        }
        failures = 0;
        let connected = server;
        server = loop {
            match create(false) {
                Ok(s) => break s,
                Err(e) => {
                    failures += 1;
                    if failures >= MAX_ACCEPT_FAILURES {
                        return Err(e);
                    }
                    tokio::time::sleep(ACCEPT_RETRY).await;
                }
            }
        };
        let ctx = ctx.clone();
        tokio::spawn(handle_connection(connected, ctx));
    }
}

/// Art arda kaç kabul hatasından sonra boru kapatılır.
const MAX_ACCEPT_FAILURES: u32 = 10;
const ACCEPT_RETRY: Duration = Duration::from_millis(250);

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_mcp::wire::hello_line;
    use tokio::io::{AsyncReadExt, DuplexStream};

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    struct Echo;

    impl Executor for Echo {
        fn run(&self, call: Call) -> CallFuture {
            Box::pin(async move { Ok(serde_json::json!({ "action": call.action_name() })) })
        }
    }

    struct Slow;

    impl Executor for Slow {
        fn run(&self, _call: Call) -> CallFuture {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(Value::Null)
            })
        }
    }

    fn ctx(exec: Arc<dyn Executor>) -> Arc<ConnCtx> {
        Arc::new(ConnCtx::new(Auth::new(TOKEN), exec))
    }

    struct Client {
        r: BufReader<tokio::io::ReadHalf<DuplexStream>>,
        w: tokio::io::WriteHalf<DuplexStream>,
    }

    impl Client {
        fn connect(ctx: Arc<ConnCtx>) -> Client {
            let (a, b) = tokio::io::duplex(1 << 20);
            tokio::spawn(handle_connection(b, ctx));
            let (r, w) = tokio::io::split(a);
            Client {
                r: BufReader::new(r),
                w,
            }
        }

        async fn send(&mut self, line: &str) {
            self.w.write_all(line.as_bytes()).await.unwrap();
            self.w.write_all(b"\n").await.unwrap();
        }

        async fn recv(&mut self) -> Option<Value> {
            let mut s = String::new();
            let n = self.r.read_line(&mut s).await.ok()?;
            (n > 0).then(|| serde_json::from_str(&s).unwrap())
        }

        async fn login(&mut self) {
            self.send(&hello_line(TOKEN)).await;
            assert_eq!(self.recv().await.unwrap()["ok"], true);
        }

        async fn call(&mut self, id: u64, tool: &str, args: Value) -> Value {
            let req = serde_json::json!({ "id": id, "tool": tool, "args": args });
            self.send(&req.to_string()).await;
            self.recv().await.unwrap()
        }
    }

    #[test]
    fn constant_time_compare_is_correct() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(ct_eq(b"", b""));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"abcd"));
        assert!(!ct_eq(b"abcd", b"abc"));
        assert!(!ct_eq(b"abc", b""));
        assert!(!ct_eq(b"a\0", b"a"));
    }

    #[test]
    fn auth_accepts_only_the_exact_token_and_hides_it() {
        let a = Auth::new(TOKEN);
        assert!(a.check(TOKEN.as_bytes()));
        assert!(!a.check(b"wrong"));
        assert!(!a.check(&TOKEN.as_bytes()[..63]));
        assert!(!a.check(format!("{TOKEN}0").as_bytes()));
        assert!(!format!("{a:?}").contains(TOKEN));
    }

    #[test]
    fn rate_limiter_allows_the_burst_then_blocks_then_recovers() {
        let mut l = RateLimiter::new(20, Duration::from_secs(1));
        let t0 = Instant::now();
        for i in 0..20 {
            assert!(l.allow(t0 + Duration::from_millis(i)), "{i}");
        }
        assert!(!l.allow(t0 + Duration::from_millis(500)));
        assert!(!l.allow(t0 + Duration::from_millis(999)));
        assert!(l.allow(t0 + Duration::from_millis(1001)));
    }

    #[test]
    fn gate_caps_concurrent_connections() {
        let g = Gate::new(MAX_CONNECTIONS);
        let permits: Vec<_> = (0..MAX_CONNECTIONS)
            .map(|_| g.try_enter().unwrap())
            .collect();
        assert!(g.try_enter().is_none());
        assert_eq!(g.active(), MAX_CONNECTIONS);
        drop(permits);
        assert_eq!(g.active(), 0);
        assert!(g.try_enter().is_some());
        assert_eq!(MAX_CONNECTIONS, 4);
    }

    #[tokio::test]
    async fn wrong_token_closes_the_connection_without_a_reply() {
        let mut c = Client::connect(ctx(Arc::new(Echo)));
        c.send(&hello_line("nope")).await;
        assert!(c.recv().await.is_none());
    }

    #[tokio::test]
    async fn garbage_or_missing_hello_is_closed() {
        let mut c = Client::connect(ctx(Arc::new(Echo)));
        c.send("hello there").await;
        assert!(c.recv().await.is_none());
        // Anahtardan önce istek göndermek anahtar sayılmaz.
        let mut c = Client::connect(ctx(Arc::new(Echo)));
        c.send(r#"{"id":1,"tool":"play","args":{}}"#).await;
        assert!(c.recv().await.is_none());
    }

    #[tokio::test]
    async fn silent_client_is_dropped_after_the_hello_timeout() {
        let mut cx = ConnCtx::new(Auth::new(TOKEN), Arc::new(Echo));
        cx.timeouts.hello = Duration::from_millis(50);
        let mut c = Client::connect(Arc::new(cx));
        assert!(c.recv().await.is_none());
    }

    #[tokio::test]
    async fn valid_calls_are_validated_then_executed() {
        let mut c = Client::connect(ctx(Arc::new(Echo)));
        c.login().await;
        let r = c.call(1, "pause", serde_json::json!({})).await;
        assert_eq!((r["id"].as_u64(), r["ok"].as_bool()), (Some(1), Some(true)));
        assert_eq!(r["result"]["action"], "pause");
        // Geçersiz argüman ve bilinmeyen/yasak araç yürütücüye hiç ulaşmaz.
        let r = c
            .call(2, "set_volume", serde_json::json!({"volume": 500}))
            .await;
        assert_eq!(r["ok"], false);
        let r = c
            .call(3, "delete_playlist", serde_json::json!({"id": 1}))
            .await;
        assert_eq!(r["ok"], false);
        assert!(r["error"].as_str().unwrap().contains("unknown tool"));
        let r = c
            .call(
                4,
                "set_setting",
                serde_json::json!({"key": "integrations.mcp", "value": false}),
            )
            .await;
        assert_eq!(r["ok"], false);
        c.send("not json").await;
        assert_eq!(c.recv().await.unwrap()["ok"], false);
        // Bağlantı hâlâ çalışır.
        assert_eq!(c.call(5, "play", serde_json::json!({})).await["ok"], true);
    }

    #[tokio::test]
    async fn rate_limit_rejects_the_excess_but_keeps_the_connection() {
        let mut c = Client::connect(ctx(Arc::new(Echo)));
        c.login().await;
        let mut ok = 0;
        let mut limited = 0;
        for i in 0..40 {
            let r = c.call(i, "now_playing", serde_json::json!({})).await;
            if r["ok"] == true {
                ok += 1;
            } else {
                assert!(r["error"].as_str().unwrap().contains("rate limit"));
                limited += 1;
            }
        }
        assert_eq!(ok, MAX_REQUESTS_PER_SECOND);
        assert_eq!(limited, 40 - MAX_REQUESTS_PER_SECOND);
    }

    #[tokio::test]
    async fn oversize_message_is_rejected_and_the_connection_closed() {
        let mut c = Client::connect(ctx(Arc::new(Echo)));
        c.login().await;
        let big = format!(
            r#"{{"id":1,"tool":"search","args":{{"query":"{}"}}}}"#,
            "a".repeat(MAX_MESSAGE_BYTES)
        );
        c.send(&big).await;
        let r = c.recv().await.unwrap();
        assert_eq!(r["ok"], false);
        assert!(r["error"].as_str().unwrap().contains("too large"));
        assert!(c.recv().await.is_none());
    }

    #[tokio::test]
    async fn slow_tools_time_out() {
        let mut cx = ConnCtx::new(Auth::new(TOKEN), Arc::new(Slow));
        cx.timeouts.call = Duration::from_millis(50);
        let mut c = Client::connect(Arc::new(cx));
        c.login().await;
        let r = c.call(1, "now_playing", serde_json::json!({})).await;
        assert_eq!(r["ok"], false);
        assert!(r["error"].as_str().unwrap().contains("in time"));
    }

    #[test]
    fn weighted_rate_limiter_counts_units() {
        let mut l = RateLimiter::new(10, Duration::from_secs(60));
        let t = Instant::now();
        assert!(l.allow_n(t, 7));
        assert!(!l.allow_n(t, 4));
        assert!(l.allow_n(t, 3));
        assert!(!l.allow(t));
        assert!(!RateLimiter::new(5, Duration::from_secs(1)).allow_n(t, 6));
    }

    #[test]
    fn quick_id_reads_the_id_without_parsing() {
        assert_eq!(quick_id(r#"{"id":42,"tool":"x","args":{}}"#), 42);
        assert_eq!(quick_id("garbage"), 0);
        assert_eq!(quick_id(r#"{"tool":"x","id":7}"#), 0);
    }

    fn parse(tool: &str, args: Value) -> Call {
        parse_call(tool, &args).unwrap()
    }

    #[test]
    fn budgets_limit_library_edits_removals_adds_and_creates() {
        let t = Instant::now();
        let ids = |n: usize| -> Vec<String> { (0..n).map(|i| format!("{i:011}")).collect() };
        let rm = |n: usize| {
            parse(
                "remove_from_playlist",
                serde_json::json!({"id": 1, "video_ids": ids(n)}),
            )
        };
        let b = Budgets::with_caps(100, 10, 10, 2);
        assert!(b.check(&rm(6), t).is_ok());
        let e = b.check(&rm(6), t).unwrap_err();
        assert!(e.contains("removed"), "{e}");
        assert!(b.check(&rm(4), t).is_ok());
        let add = parse(
            "add_to_playlist",
            serde_json::json!({"id": 1, "video_ids": ids(11)}),
        );
        assert!(b.check(&add, t).is_err());
        let create = |n: &str| parse("create_playlist", serde_json::json!({"name": n}));
        assert!(b.check(&create("a"), t).is_ok());
        assert!(b.check(&create("b"), t).is_ok());
        assert!(
            b.check(&create("c"), t)
                .unwrap_err()
                .contains("new playlists")
        );
        // Okuma ve çalma çağrıları bütçeye girmez.
        assert!(b.check(&parse("next", serde_json::json!({})), t).is_ok());
        // Toplam kitaplık düzenlemesi sınırı.
        let b = Budgets::with_caps(2, 100, 100, 100);
        let like = parse("like", serde_json::json!({"video_id": "aaaaaaaaaaa"}));
        assert!(b.check(&like, t).is_ok() && b.check(&like, t).is_ok());
        assert!(b.check(&like, t).is_err());
        // Bir dakika sonra yenilenir.
        assert!(b.check(&like, t + Duration::from_secs(61)).is_ok());
    }

    #[tokio::test]
    async fn bulk_removal_over_the_wire_hits_the_budget() {
        let mut cx = ConnCtx::new(Auth::new(TOKEN), Arc::new(Echo));
        cx.budgets = Budgets::with_caps(100, 30, 100, 100);
        let mut c = Client::connect(Arc::new(cx));
        c.login().await;
        let ids = |n: usize| -> Vec<String> { (0..n).map(|i| format!("{i:011}")).collect() };
        let args = |n| serde_json::json!({"id": 1, "video_ids": ids(n)});
        assert_eq!(
            c.call(1, "remove_from_playlist", args(25)).await["ok"],
            true
        );
        let r = c.call(2, "remove_from_playlist", args(25)).await;
        assert_eq!(r["ok"], false);
        assert!(r["error"].as_str().unwrap().contains("budget exceeded"));
    }

    #[tokio::test]
    async fn per_connection_mutation_budget_applies_to_playback_too() {
        let mut c = Client::connect(ctx(Arc::new(Echo)));
        c.login().await;
        let mut ok = 0;
        for i in 0..MUTATIONS_PER_MINUTE_CONN + 5 {
            // Hız sınırına takılmamak için aralıklı gönderilir.
            if i % 15 == 14 {
                tokio::time::sleep(Duration::from_millis(1100)).await;
            }
            let r = c.call(i as u64, "next", serde_json::json!({})).await;
            if r["ok"] == true {
                ok += 1;
            } else {
                assert!(r["error"].as_str().unwrap().contains("budget"), "{r}");
            }
        }
        assert_eq!(ok, MUTATIONS_PER_MINUTE_CONN);
    }

    #[tokio::test]
    async fn unauthenticated_connections_cannot_fill_the_authenticated_pool() {
        let cx = ctx(Arc::new(Echo));
        // Anahtarsız (sessiz) bağlantılar kendi havuzlarını doldurur...
        let mut idle = Vec::new();
        for _ in 0..MAX_UNAUTH_CONNECTIONS {
            idle.push(Client::connect(cx.clone()));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(cx.pre_gate.active(), MAX_UNAUTH_CONNECTIONS);
        assert_eq!(cx.gate.active(), 0);
        // ...yeni bir bağlantı kabul edilmez, ama doğrulanmış havuz bundan etkilenmez.
        let mut extra = Client::connect(cx.clone());
        extra.send(&hello_line(TOKEN)).await;
        assert!(extra.recv().await.is_none());
        drop(idle);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut ok = Client::connect(cx.clone());
        ok.login().await;
        assert_eq!(cx.pre_gate.active(), 0);
        assert_eq!(cx.gate.active(), 1);
    }

    #[tokio::test]
    async fn newer_wire_version_is_refused() {
        let mut c = Client::connect(ctx(Arc::new(Echo)));
        c.send(&format!(r#"{{"token":"{TOKEN}","v":99}}"#)).await;
        assert!(c.recv().await.is_none());
        // Sürümsüz (eski) istemci kabul edilir.
        let mut c = Client::connect(ctx(Arc::new(Echo)));
        c.send(&format!(r#"{{"token":"{TOKEN}"}}"#)).await;
        assert_eq!(c.recv().await.unwrap()["ok"], true);
    }

    #[tokio::test]
    async fn repeated_garbage_closes_the_connection() {
        let mut c = Client::connect(ctx(Arc::new(Echo)));
        c.login().await;
        for _ in 0..MAX_BAD_LINES - 1 {
            c.send("not json").await;
            assert_eq!(c.recv().await.unwrap()["ok"], false);
        }
        c.send("not json").await;
        assert!(c.recv().await.is_none());
    }

    #[tokio::test]
    async fn global_rate_limit_spans_connections() {
        let mut cx = ConnCtx::new(Auth::new(TOKEN), Arc::new(Echo));
        cx.global = Mutex::new(RateLimiter::new(5, Duration::from_secs(1)));
        let cx = Arc::new(cx);
        let mut a = Client::connect(cx.clone());
        let mut b = Client::connect(cx.clone());
        a.login().await;
        b.login().await;
        let mut ok = 0;
        for i in 0..4 {
            for c in [&mut a, &mut b] {
                if c.call(i, "now_playing", serde_json::json!({})).await["ok"] == true {
                    ok += 1;
                }
            }
        }
        assert_eq!(ok, 5);
    }

    #[tokio::test]
    async fn rate_limited_replies_keep_the_request_id() {
        let mut cx = ConnCtx::new(Auth::new(TOKEN), Arc::new(Echo));
        cx.max_per_second = 1;
        let mut c = Client::connect(Arc::new(cx));
        c.login().await;
        assert_eq!(
            c.call(7, "now_playing", serde_json::json!({})).await["ok"],
            true
        );
        // Köprü isteği `{"id":N,...}` biçiminde (id önce) yazar.
        c.send(r#"{"id":8,"tool":"now_playing","args":{}}"#).await;
        let r = c.recv().await.unwrap();
        assert_eq!(
            (r["ok"].as_bool(), r["id"].as_u64()),
            (Some(false), Some(8))
        );
    }

    #[tokio::test]
    async fn async_line_reader_matches_the_sync_one() {
        let data = b"one\r\n".to_vec();
        let mut r = BufReader::new(&data[..]);
        assert_eq!(
            read_capped_line(&mut r, 10).await.unwrap(),
            Line::Text("one".into())
        );
        assert_eq!(read_capped_line(&mut r, 10).await.unwrap(), Line::Eof);
        let mut big = vec![b'x'; 100];
        big.push(b'\n');
        big.extend_from_slice(b"ok\n");
        let mut r = BufReader::new(&big[..]);
        assert_eq!(read_capped_line(&mut r, 50).await.unwrap(), Line::TooLong);
        assert_eq!(
            read_capped_line(&mut r, 50).await.unwrap(),
            Line::Text("ok".into())
        );
        let _ = AsyncReadExt::read(&mut r, &mut [0u8; 1]).await;
    }
}
