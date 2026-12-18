//! Çalışan Flowy'ye boru istemcisi. Her araç çağrısını iletir ve sonucu döndürür; kendisi
//! hiçbir iş yapmaz. Flowy kapalıysa ya da MCP kapalıysa açık bir iki dilli hata verir.

use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Write};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

use crate::config::{McpConfig, read_config};
use crate::framing::{Line, read_capped_line};
use crate::limits::{MAX_MESSAGE_BYTES, MAX_REPLY_BYTES};
use crate::protocol::{ToolBackend, ToolOutcome};
use crate::wire::{self, Request, Response};

/// Flowy'ye ulaşılamadığında araçların döndürdüğü hata.
pub const NOT_RUNNING: &str =
    "Flowy açık değil veya MCP kapalı / Flowy is not running or MCP is disabled";

/// `ERROR_PIPE_BUSY`: tüm boru örnekleri meşgul, kısa süre sonra yeniden denenir.
const ERROR_PIPE_BUSY: i32 = 231;

struct Conn {
    io: BufReader<File>,
}

pub struct PipeClient {
    data_dir: Option<PathBuf>,
    conn: Option<Conn>,
    next_id: u64,
}

fn open_pipe(cfg: &McpConfig) -> io::Result<File> {
    let path = cfg.pipe_path();
    let mut last = None;
    for _ in 0..5 {
        match OpenOptions::new().read(true).write(true).open(&path) {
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

impl PipeClient {
    pub fn new(data_dir: Option<PathBuf>) -> PipeClient {
        PipeClient {
            data_dir,
            conn: None,
            next_id: 1,
        }
    }

    fn connect(&self) -> io::Result<Conn> {
        let dir = self
            .data_dir
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "veri klasörü yok"))?;
        let cfg = read_config(dir)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "mcp.json yok"))?;
        let mut conn = Conn {
            io: BufReader::new(open_pipe(&cfg)?),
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

    fn exchange(conn: &mut Conn, id: u64, tool: &str, args: &Value) -> io::Result<Response> {
        let req = Request {
            id,
            tool: tool.to_string(),
            args: args.clone(),
        };
        let line = serde_json::to_string(&req).map_err(io::Error::other)?;
        if line.len() > MAX_MESSAGE_BYTES {
            return Err(io::Error::other("istek çok büyük"));
        }
        send_line(conn, &line)?;
        let resp: Response = serde_json::from_str(&read_line(conn)?).map_err(io::Error::other)?;
        if resp.id != id {
            return Err(io::Error::other("yanıt kimliği eşleşmedi"));
        }
        Ok(resp)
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
        // Eski bir bağlantı kopmuş olabilir: bir kez yeniden bağlanılır. Yeni kurulan bağlantıda
        // hata olursa tekrar denenmez (değiştiren çağrı iki kez çalışmasın).
        for fresh in [false, true] {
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
            match Self::exchange(conn, id, tool, &args) {
                Ok(resp) => return outcome(resp),
                Err(_) => {
                    self.conn = None;
                    if !reused || fresh {
                        break;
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
