//! MCP (JSON-RPC 2.0, satır ayraçlı) sunucu çekirdeği. Elle yazılmıştır; dış MCP SDK'sı yok.
//! Girdi/çıktı bağımsızdır: `handle_line` bir satır alır, yanıt satırını (varsa) döndürür.

use serde_json::{Value, json};

use crate::tools;

pub const PROTOCOL_VERSION: &str = "2025-06-18";

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;

/// Bir aracın sonucu: `text` ajana giden içerik, `is_error` MCP `isError` bayrağı.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutcome {
    pub text: String,
    pub is_error: bool,
}

impl ToolOutcome {
    pub fn ok(text: impl Into<String>) -> ToolOutcome {
        ToolOutcome {
            text: text.into(),
            is_error: false,
        }
    }

    pub fn error(text: impl Into<String>) -> ToolOutcome {
        ToolOutcome {
            text: text.into(),
            is_error: true,
        }
    }
}

pub trait ToolBackend {
    fn call(&mut self, tool: &str, args: Value) -> ToolOutcome;
}

pub struct Server<B> {
    backend: B,
}

pub fn error_line(id: Value, code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

fn result_line(id: Value, result: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

impl<B: ToolBackend> Server<B> {
    pub fn new(backend: B) -> Server<B> {
        Server { backend }
    }

    /// Bir satırı işler. Bildirimlere (kimliksiz iletiler) yanıt verilmez (`None`).
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => return Some(error_line(Value::Null, PARSE_ERROR, "parse error")),
        };
        let Some(obj) = msg.as_object() else {
            // Toplu istek (dizi) bu sürümde yoktur; diğer türler geçersizdir.
            return Some(error_line(Value::Null, INVALID_REQUEST, "invalid request"));
        };
        let id = obj.get("id").cloned();
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            // Yanıt iletileri (sunucu istek yollamaz) ya da yöntemsiz nesne.
            return Some(error_line(
                id.unwrap_or(Value::Null),
                INVALID_REQUEST,
                "invalid request",
            ));
        };
        let Some(id) = id else {
            return None; // bildirim: notifications/initialized, notifications/cancelled...
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        Some(match method {
            "initialize" => result_line(id, self.initialize(&params)),
            "ping" => result_line(id, json!({})),
            "tools/list" => result_line(id, json!({ "tools": tools::tools_list_json() })),
            "tools/call" => return Some(self.tools_call(id, &params)),
            _ => error_line(id, METHOD_NOT_FOUND, "method not found"),
        })
    }

    fn initialize(&self, _params: &Value) -> Value {
        // Yalnız bu sürüm desteklenir; istemci başkasını istese de sunucunun sürümü bildirilir.
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": {
                "name": "flowy-mcp",
                "title": "Flowy",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "instructions": "Controls a running Flowy music player on this computer: search, playback, playlists, liked songs and a few safe settings. Flowy must be open with MCP enabled (Settings > Connections). Playlists cannot be deleted and account data is not accessible.",
        })
    }

    fn tools_call(&mut self, id: Value, params: &Value) -> String {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return error_line(id, INVALID_PARAMS, "missing tool name");
        };
        if tools::find(name).is_none() {
            return error_line(id, INVALID_PARAMS, &format!("unknown tool: {name}"));
        }
        let args = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(v @ Value::Object(_)) => v.clone(),
            Some(_) => return error_line(id, INVALID_PARAMS, "arguments must be an object"),
        };
        let out = self.backend.call(name, args);
        result_line(
            id,
            json!({
                "content": [{ "type": "text", "text": out.text }],
                "isError": out.is_error,
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(Vec<(String, Value)>);

    impl ToolBackend for Fake {
        fn call(&mut self, tool: &str, args: Value) -> ToolOutcome {
            self.0.push((tool.to_string(), args));
            if tool == "play" {
                ToolOutcome::error("not running")
            } else {
                ToolOutcome::ok("{\"ok\":true}")
            }
        }
    }

    fn run(server: &mut Server<Fake>, line: &str) -> Value {
        serde_json::from_str(&server.handle_line(line).expect("yanıt bekleniyordu")).unwrap()
    }

    #[test]
    fn initialize_reports_version_capabilities_and_server_info() {
        let mut s = Server::new(Fake(vec![]));
        let r = run(
            &mut s,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
        );
        assert_eq!(r["jsonrpc"], "2.0");
        assert_eq!(r["id"], 1);
        assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
        assert!(r["result"]["capabilities"]["tools"].is_object());
        assert_eq!(r["result"]["serverInfo"]["name"], "flowy-mcp");
    }

    #[test]
    fn notifications_get_no_reply_and_ping_works() {
        let mut s = Server::new(Fake(vec![]));
        assert!(
            s.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_none()
        );
        assert!(
            s.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/whatever","params":{}}"#)
                .is_none()
        );
        let r = run(&mut s, r#"{"jsonrpc":"2.0","id":"a","method":"ping"}"#);
        assert_eq!(r["id"], "a");
        assert_eq!(r["result"], json!({}));
    }

    #[test]
    fn tools_list_has_the_catalog_shape() {
        let mut s = Server::new(Fake(vec![]));
        let r = run(&mut s, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
        let tools = r["result"]["tools"].as_array().unwrap();
        assert!(tools.len() >= 24);
        let t = tools.iter().find(|t| t["name"] == "like").unwrap();
        assert!(t["description"].is_string());
        assert!(t["inputSchema"]["properties"]["video_id"].is_object());
        assert_eq!(t["annotations"]["destructiveHint"], false);
        let t = tools.iter().find(|t| t["name"] == "now_playing").unwrap();
        assert_eq!(t["annotations"]["readOnlyHint"], true);
    }

    #[test]
    fn missing_method_is_invalid_request_even_without_id() {
        let mut s = Server::new(Fake(vec![]));
        for line in [
            r#"{"jsonrpc":"2.0"}"#,
            r#"{"jsonrpc":"2.0","method":5}"#,
            r#"{"jsonrpc":"2.0","id":4}"#,
        ] {
            let r = run(&mut s, line);
            assert_eq!(r["error"]["code"], -32600, "{line}");
        }
    }

    #[test]
    fn unknown_method_is_32601() {
        let mut s = Server::new(Fake(vec![]));
        let r = run(
            &mut s,
            r#"{"jsonrpc":"2.0","id":3,"method":"resources/list"}"#,
        );
        assert_eq!(r["error"]["code"], -32601);
        assert_eq!(r["id"], 3);
    }

    #[test]
    fn malformed_json_and_non_objects_are_errors() {
        let mut s = Server::new(Fake(vec![]));
        let r = run(&mut s, "{not json");
        assert_eq!(r["error"]["code"], -32700);
        assert_eq!(r["id"], Value::Null);
        let r = run(&mut s, "[1,2]");
        assert_eq!(r["error"]["code"], -32600);
        let r = run(&mut s, "42");
        assert_eq!(r["error"]["code"], -32600);
        let r = run(&mut s, r#"{"jsonrpc":"2.0","id":9}"#);
        assert_eq!(r["error"]["code"], -32600);
    }

    #[test]
    fn tools_call_forwards_and_wraps_results() {
        let mut s = Server::new(Fake(vec![]));
        let r = run(
            &mut s,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"pause","arguments":{"a":1}}}"#,
        );
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(r["result"]["content"][0]["type"], "text");
        assert_eq!(s.backend.0, vec![("pause".to_string(), json!({"a":1}))]);
        // Araç hatası JSON-RPC hatası değil, isError sonucudur.
        let r = run(
            &mut s,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"play"}}"#,
        );
        assert_eq!(r["result"]["isError"], true);
        assert_eq!(r["result"]["content"][0]["text"], "not running");
    }

    #[test]
    fn tools_call_rejects_unknown_tools_and_bad_params() {
        let mut s = Server::new(Fake(vec![]));
        let r = run(
            &mut s,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"delete_playlist","arguments":{"id":1}}}"#,
        );
        assert_eq!(r["error"]["code"], -32602);
        let r = run(
            &mut s,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{}}"#,
        );
        assert_eq!(r["error"]["code"], -32602);
        let r = run(
            &mut s,
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"play","arguments":[1]}}"#,
        );
        assert_eq!(r["error"]["code"], -32602);
        assert!(s.backend.0.is_empty());
    }
}
