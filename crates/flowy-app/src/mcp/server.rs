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
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use flowy_mcp::framing::Line;
use flowy_mcp::limits::{
    CALL_TIMEOUT_SECS, HELLO_MAX_BYTES, HELLO_TIMEOUT_SECS, IDLE_TIMEOUT_SECS, MAX_CONNECTIONS,
    MAX_MESSAGE_BYTES, MAX_REPLY_BYTES, MAX_REQUESTS_PER_SECOND,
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
        while let Some(front) = self.hits.front() {
            if now.saturating_duration_since(*front) >= self.window {
                self.hits.pop_front();
            } else {
                break;
            }
        }
        if self.hits.len() >= self.max {
            return false;
        }
        self.hits.push_back(now);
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
}

impl ConnCtx {
    pub fn new(auth: Auth, exec: Arc<dyn Executor>) -> ConnCtx {
        ConnCtx {
            auth,
            exec,
            timeouts: Timeouts::default(),
            max_per_second: MAX_REQUESTS_PER_SECOND,
        }
    }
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
    let (r, mut w) = tokio::io::split(stream);
    let mut r = BufReader::new(r);
    let _ = serve(&mut r, &mut w, &ctx).await;
    let _ = w.shutdown().await;
}

async fn serve<R, W>(r: &mut R, w: &mut W, ctx: &ConnCtx) -> io::Result<()>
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
    if !ctx.auth.check(hello.token.as_bytes()) {
        return Ok(());
    }
    send(w, ACK_LINE).await?;

    // 2. İstekler.
    let mut limiter = RateLimiter::new(ctx.max_per_second, Duration::from_secs(1));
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
        let Ok(req) = serde_json::from_str::<Request>(&line) else {
            send(w, &Response::failure(0, "malformed request").to_line()).await?;
            continue;
        };
        let resp = if !limiter.allow(Instant::now()) {
            Response::failure(
                req.id,
                format!(
                    "rate limit exceeded: at most {MAX_REQUESTS_PER_SECOND} requests per second; slow down"
                ),
            )
        } else {
            match parse_call(&req.tool, &req.args) {
                Err(e) => Response::failure(req.id, e),
                Ok(call) => match tokio::time::timeout(ctx.timeouts.call, ctx.exec.run(call)).await
                {
                    Err(_) => Response::failure(req.id, "Flowy did not answer in time"),
                    Ok(Err(e)) => Response::failure(req.id, e),
                    Ok(Ok(v)) => Response::success(req.id, v),
                },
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
    let gate = Gate::new(MAX_CONNECTIONS);
    let mut create = |first: bool| -> io::Result<_> {
        let mut options = ServerOptions::new();
        options
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .max_instances(MAX_CONNECTIONS + 4);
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
    loop {
        server.connect().await?;
        let connected = server;
        server = create(false)?;
        match gate.try_enter() {
            Some(permit) => {
                let ctx = ctx.clone();
                tokio::spawn(async move {
                    handle_connection(connected, ctx).await;
                    drop(permit);
                });
            }
            // Sınır dolu: bağlantı yanıtsız kapanır.
            None => drop(connected),
        }
    }
}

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
