//! `flowy-mcp.exe`: stdio MCP sunucusu. stdout yalnız protokol satırlarını taşır.

#[cfg(windows)]
mod kopru {
    use std::io::{self, BufRead, Write};

    use flowy_mcp::client::PipeClient;
    use flowy_mcp::config::data_dir_from_env;
    use flowy_mcp::framing::{Line, read_capped_line};
    use flowy_mcp::limits::MAX_MESSAGE_BYTES;
    use flowy_mcp::protocol::{INVALID_REQUEST, Server, error_line};

    fn run<R: BufRead, W: Write>(mut input: R, mut out: W) -> io::Result<()> {
        let mut server = Server::new(PipeClient::new(data_dir_from_env()));
        loop {
            let reply = match read_capped_line(&mut input, MAX_MESSAGE_BYTES)? {
                Line::Eof => return Ok(()),
                Line::TooLong => Some(error_line(
                    serde_json::Value::Null,
                    INVALID_REQUEST,
                    "message too large",
                )),
                Line::Text(t) if t.trim().is_empty() => None,
                Line::Text(t) => server.handle_line(&t),
            };
            if let Some(line) = reply {
                writeln!(out, "{line}")?;
                out.flush()?;
            }
        }
    }

    pub fn main() {
            flowy_mcp::winpipe::restrict_dll_search();
        let stdin = io::stdin();
        let stdout = io::stdout();
        if let Err(e) = run(stdin.lock(), stdout.lock()) {
            // Tüketici kapandıysa (kırık boru) sessizce çık.
            if e.kind() != io::ErrorKind::BrokenPipe {
                eprintln!("flowy-mcp: {e}");
                std::process::exit(1);
            }
        }
    }
}

#[cfg(windows)]
fn main() {
    kopru::main();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("flowy-mcp: yalnız Windows'ta desteklenir");
    std::process::exit(1);
}
