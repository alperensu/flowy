//! Köprü ile Flowy arasındaki boru ileti biçimi (satır başına bir JSON).
//!
//! 1. Köprü ilk iletide anahtarı yollar: `{"token":"…"}`. Flowy doğrularsa `{"ok":true}` döner;
//!    yanlışsa yanıtsız bağlantıyı kapatır.
//! 2. Sonra her istek `{"id":N,"tool":"…","args":{…}}`, yanıt `{"id":N,"ok":true,"result":…}`
//!    ya da `{"id":N,"ok":false,"error":"…"}`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Deserialize)]
pub struct Hello {
    pub token: String,
    /// İleti sürümü; eski istemcilerde yoktur (1 sayılır).
    #[serde(default = "default_version")]
    pub v: u32,
}

fn default_version() -> u32 {
    1
}

pub fn hello_line(token: &str) -> String {
    serde_json::json!({ "token": token, "v": crate::limits::WIRE_VERSION }).to_string()
}

pub const ACK_LINE: &str = r#"{"ok":true}"#;

pub fn is_ack(line: &str) -> bool {
    serde_json::from_str::<Value>(line)
        .ok()
        .and_then(|v| v.get("ok").and_then(Value::as_bool))
        == Some(true)
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Request {
    pub id: u64,
    pub tool: String,
    #[serde(default)]
    pub args: Value,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Response {
    pub id: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    pub fn success(id: u64, result: Value) -> Response {
        Response {
            id,
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn failure(id: u64, error: impl Into<String>) -> Response {
        Response {
            id,
            ok: false,
            result: None,
            error: Some(error.into()),
        }
    }

    pub fn to_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| r#"{"id":0,"ok":false}"#.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_and_ack_round_trip() {
        let h: Hello = serde_json::from_str(&hello_line("abc")).unwrap();
        assert_eq!(h.token, "abc");
        assert!(is_ack(ACK_LINE));
        assert!(!is_ack(r#"{"ok":false}"#));
        assert!(!is_ack("nonsense"));
    }

    #[test]
    fn response_lines_carry_exactly_one_of_result_or_error() {
        let ok = Response::success(7, serde_json::json!({"a":1})).to_line();
        assert!(ok.contains(r#""result""#) && !ok.contains("error"));
        let bad = Response::failure(8, "x").to_line();
        assert!(bad.contains(r#""error":"x""#) && !bad.contains("result"));
    }
}
