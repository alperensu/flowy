//! Çalışan Flowy'ye boru istemcisi. Her araç çağrısını iletir ve sonucu döndürür; kendisi
//! hiçbir iş yapmaz. Flowy kapalıysa ya da MCP kapalıysa açık bir iki dilli hata verir.

use std::io::{self, BufReader, Write};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

use crate::config::{McpConfig, read_config};
use crate::framing::{Line, read_capped_line};
use crate::limits::{CLIENT_READ_TIMEOUT_SECS, MAX_MESSAGE_BYTES, MAX_REPLY_BYTES};
use crate::protocol::{ToolBackend, ToolOutcome};
use crate::winpipe::{self, TimedPipe};
use crate::wire::{self, Request, Response};

/// Flowy'ye ulaşılamadığında araçların döndürdüğü hata.
pub const NOT_RUNNING: &str =
    "Flowy açık değil veya MCP kapalı / Flowy is not running or MCP is disabled";

/// İstek gönderildi ama yanıt gelmedi: eylem uygulanmış olabilir, körü körüne tekrarlanmaz.
pub const LOST_REPLY: &str = "The connection to Flowy ended before its reply arrived. The action may or may not have been applied; check the current state before repeating it.";

/// `ERROR_PIPE_BUSY`: tüm boru örnekleri meşgul, kısa süre sonra yeniden denenir.
const ERROR_PIPE_BUSY: i32 = 231;

/// Sunucu sürecinin dosya adı olabilecek değerler (kurulu ve geliştirme adı).
pub const DEFAULT_SERVER_IMAGES: &[&str] = &["flowy.exe", "flowy-app.exe"];

struct Conn {
    io: BufReader<TimedPipe>,
}

pub struct PipeClient {
    data_dir: Option<PathBuf>,
    conn: Option<Conn>,
    next_id: u64,
    server_images: Option<Vec<String>>,
    read_timeout: Duration,
}

fn open_pipe(cfg: &McpConfig) -> io::Result<std::fs::File> {
    let path = cfg.pipe_path();
    let mut last = None;
    for _ in 0..5 {
        match winpipe::open_identify_only(&path) {
            Ok(f) => return Ok(f),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                last = Some(e);
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("boru meşgul")))
}

fn send_line(conn: &mut Conn, line: &str) -> io::Result<()> {
    let file = conn.io.get_mut();
    file.write_all(line.as_bytes())?;
    file.write_all(b"\n")?;
    file.flush()
}

fn read_line(conn: &mut Conn) -> io::Result<String> {
    match read_capped_line(&mut conn.io, MAX_REPLY_BYTES)? {
        Line::Text(t) => Ok(t),
        Line::Eof => Err(io::ErrorKind::UnexpectedEof.into()),
        Line::TooLong => Err(io::Error::other("yanıt çok büyük")),
    }
}

/// Bir isteğin sonu: yanıt, bağlanılamadı/gönderilemedi (hiç iletilmedi) ya da gönderildikten
/// sonra koptu.
enum Exchange {
    Done(Response),
    NotSent,
    Lost,
}

impl PipeClient {
    pub fn new(data_dir: Option<PathBuf>) -> PipeClient {
        PipeClient {
            data_dir,
            conn: None,
            next_id: 1,
            server_images: Some(
                DEFAULT_SERVER_IMAGES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            ),
            read_timeout: Duration::from_secs(CLIENT_READ_TIMEOUT_SECS),
        }
    }

    /// Sunucu sürecinin kabul edilen dosya adları (`None`: yalnız aynı kullanıcı denetlenir).
    pub fn with_server_images(mut self, images: Option<Vec<String>>) -> PipeClient {
        self.server_images = images;
        self
    }

    pub fn with_read_timeout(mut self, t: Duration) -> PipeClient {
        self.read_timeout = t;
        self
    }

    fn connect(&self) -> io::Result<Conn> {
        let dir = self
            .data_dir
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "veri klasörü yok"))?;
        if !winpipe::file_owned_by_current_user(&crate::config::config_path(dir)) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "mcp.json bu kullanıcıya ait değil",
            ));
        }
        let cfg = read_config(dir)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "mcp.json yok"))?;
        let file = open_pipe(&cfg)?;
        // Anahtar, boruyu açan sürecin gerçekten Flowy olduğu doğrulanmadan gönderilmez.
        winpipe::verify_server(&file, self.server_images.as_deref())?;
        let mut conn = Conn {
            io: BufReader::new(TimedPipe::new(file, self.read_timeout)),
        };
        send_line(&mut conn, &wire::hello_line(cfg.token()))?;
        // Yanlış anahtar: Flowy yanıtsız kapatır (EOF).
        if !wire::is_ack(&read_line(&mut conn)?) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "reddedildi",
            ));
        }
        Ok(conn)
    }

    fn exchange(conn: &mut Conn, id: u64, line: &str) -> Exchange {
        if send_line(conn, line).is_err() {
            return Exchange::NotSent;
        }
        let Ok(text) = read_line(conn) else {
            return Exchange::Lost;
        };
        match serde_json::from_str::<Response>(&text) {
            Ok(resp) if resp.id == id => Exchange::Done(resp),
            _ => Exchange::Lost,
        }
    }
}

fn outcome(resp: Response) -> ToolOutcome {
    if resp.ok {
        let text = match resp.result {
            Some(Value::String(s)) => s,
            Some(v) => v.to_string(),
            None => "ok".to_string(),
        };
        ToolOutcome::ok(text)
    } else {
        ToolOutcome::error(resp.error.unwrap_or_else(|| "error".into()))
    }
}

impl ToolBackend for PipeClient {
    fn call(&mut self, tool: &str, args: Value) -> ToolOutcome {
        let id = self.next_id;
        self.next_id += 1;
        let req = Request {
            id,
            tool: tool.to_string(),
            args,
        };
        let Ok(line) = serde_json::to_string(&req) else {
            return ToolOutcome::error("the request could not be encoded");
        };
        // Bağlantıya dokunmadan önce: aşırı büyük istek Flowy'nin kapalı olmasıyla karışmaz.
        if line.len() > MAX_MESSAGE_BYTES {
            return ToolOutcome::error("The request is too large (limit 256 KiB).");
        }
        let read_only = crate::tools::find(tool).is_some_and(|t| t.read_only);
        // Eski bir bağlantı kopmuş olabilir: istek hiç iletilmediyse bir kez yeniden bağlanılır.
        for attempt in 0..2 {
            let reused = self.conn.is_some();
            if self.conn.is_none() {
                match self.connect() {
                    Ok(c) => self.conn = Some(c),
                    Err(_) => return ToolOutcome::error(NOT_RUNNING),
                }
            }
            let Some(conn) = self.conn.as_mut() else {
                break;
            };
            match Self::exchange(conn, id, &line) {
                Exchange::Done(resp) => return outcome(resp),
                Exchange::NotSent => {
                    self.conn = None;
                    if !reused || attempt == 1 {
                        return ToolOutcome::error(NOT_RUNNING);
                    }
                }
                Exchange::Lost => {
                    self.conn = None;
                    // Yalnız okuma araçları güvenle tekrarlanır (eski bağlantı boşta kapanmış olabilir).
                    if !(reused && read_only) || attempt == 1 {
                        return ToolOutcome::error(LOST_REPLY);
                    }
                }
            }
        }
        ToolOutcome::error(NOT_RUNNING)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_config_gives_the_bilingual_not_running_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = PipeClient::new(Some(dir.path().to_path_buf()));
        let out = c.call("now_playing", serde_json::json!({}));
        assert!(out.is_error);
        assert!(out.text.contains("Flowy açık değil veya MCP kapalı"));
        assert!(out.text.contains("Flowy is not running or MCP is disabled"));
    }

    #[test]
    fn no_data_dir_is_also_not_running() {
        let mut c = PipeClient::new(None);
        assert!(c.call("play", serde_json::json!({})).is_error);
    }

    #[test]
    fn stale_pipe_in_config_is_not_running() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = McpConfig::from_random([3; 32], [4; 8]);
        std::fs::write(crate::config::config_path(dir.path()), cfg.to_json()).unwrap();
        let mut c = PipeClient::new(Some(dir.path().to_path_buf()));
        assert_eq!(c.call("play", serde_json::json!({})).text, NOT_RUNNING);
    }

    #[test]
    fn oversize_request_is_reported_without_touching_the_connection() {
        let mut c = PipeClient::new(None);
        let out = c.call(
            "search",
            serde_json::json!({"query": "a".repeat(MAX_MESSAGE_BYTES)}),
        );
        assert!(out.is_error);
        assert!(out.text.contains("too large"), "{}", out.text);
        assert!(!out.text.contains("not running"));
    }

    #[test]
    fn outcomes_map_results_and_errors() {
        assert_eq!(
            outcome(Response::success(1, serde_json::json!("hi"))),
            ToolOutcome::ok("hi")
        );
        assert_eq!(
            outcome(Response::success(1, serde_json::json!({"a":1}))),
            ToolOutcome::ok("{\"a\":1}")
        );
        assert_eq!(
            outcome(Response::failure(1, "no")),
            ToolOutcome::error("no")
        );
    }
}
