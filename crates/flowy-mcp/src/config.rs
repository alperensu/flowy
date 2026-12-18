//! `mcp.json`: Flowy'nin yazdığı, köprünün okuduğu anahtar ve boru adı. Dosya yalnız geçerli
//! kullanıcıya açıktır (Flowy oluştururken erişimi kısıtlar). Anahtar hiçbir yere yazdırılmaz.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const CONFIG_FILE: &str = "mcp.json";
const PIPE_PREFIX: &str = "flowy-mcp-";
pub const TOKEN_BYTES: usize = 32;
pub const SUFFIX_BYTES: usize = 8;

/// `mcp.json`'un klasörü: `FLOWY_DATA_DIR` verilmişse o, yoksa `%LOCALAPPDATA%\Flowy`. Yerel
/// klasör seçilir: anahtar dolaşan profille başka bilgisayarlara eşitlenmesin.
pub fn data_dir(override_dir: Option<PathBuf>, appdata: Option<PathBuf>) -> Option<PathBuf> {
    match override_dir.filter(|d| !d.as_os_str().is_empty()) {
        Some(d) => Some(d),
        None => appdata
            .filter(|d| !d.as_os_str().is_empty())
            .map(|d| d.join("Flowy")),
    }
}

/// Ortam değişkenlerinden veri klasörü.
pub fn data_dir_from_env() -> Option<PathBuf> {
    data_dir(
        std::env::var_os("FLOWY_DATA_DIR").map(PathBuf::from),
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
    )
}

pub fn config_path(dir: &Path) -> PathBuf {
    dir.join(CONFIG_FILE)
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConfig {
    token: String,
    pipe: String,
}

// Anahtar `Debug` çıktısına sızmasın.
impl fmt::Debug for McpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpConfig")
            .field("token", &"<gizli>")
            .field("pipe", &self.pipe)
            .finish()
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl McpConfig {
    /// Rastgele baytlardan (Flowy üretir) yeni yapılandırma.
    pub fn from_random(token: [u8; TOKEN_BYTES], suffix: [u8; SUFFIX_BYTES]) -> McpConfig {
        McpConfig {
            token: hex(&token),
            pipe: format!("{PIPE_PREFIX}{}", hex(&suffix)),
        }
    }

    /// Dosya içeriğini doğrulayarak okur (biçimi bozuk anahtar ya da boru adı reddedilir).
    pub fn parse(text: &str) -> Option<McpConfig> {
        let c: McpConfig = serde_json::from_str(text).ok()?;
        let suffix = c.pipe.strip_prefix(PIPE_PREFIX)?;
        (is_hex(&c.token, TOKEN_BYTES * 2) && is_hex(suffix, SUFFIX_BYTES * 2)).then_some(c)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn pipe_name(&self) -> &str {
        &self.pipe
    }

    /// `\\.\pipe\flowy-mcp-<sonek>`
    pub fn pipe_path(&self) -> String {
        format!(r"\\.\pipe\{}", self.pipe)
    }
}

/// `mcp.json`'u okur; yok ya da bozuksa `None`.
pub fn read_config(dir: &Path) -> Option<McpConfig> {
    // Beklenmedik büyüklükte dosya okunmaz.
    let path = config_path(dir);
    if std::fs::metadata(&path).ok()?.len() > 4096 {
        return None;
    }
    McpConfig::parse(&std::fs::read_to_string(path).ok()?)
}

/// Köprünün Claude Desktop/Cursor yapılandırma parçacığı. Anahtar içermez; yol `serde_json`
/// ile kaçışlanır (ters eğik çizgiler).
pub fn config_snippet(exe: &Path, dir: &Path) -> String {
    // Köprü, anahtar dosyasını ortamdan değil mutlak yoldan bulur (çalışma klasörüne güvenmez).
    let v = serde_json::json!({
        "mcpServers": { "flowy": {
            "command": exe.to_string_lossy(),
            "env": { "FLOWY_DATA_DIR": dir.to_string_lossy() },
        } }
    });
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_prefers_the_override_then_appdata() {
        assert_eq!(
            data_dir(Some("D:/x".into()), Some("C:/a".into())),
            Some(PathBuf::from("D:/x"))
        );
        assert_eq!(
            data_dir(None, Some("C:/a".into())),
            Some(PathBuf::from("C:/a").join("Flowy"))
        );
        assert_eq!(
            data_dir(Some("".into()), Some("C:/a".into())),
            Some(PathBuf::from("C:/a").join("Flowy"))
        );
        assert_eq!(data_dir(None, None), None);
    }

    #[test]
    fn config_round_trips_and_formats_are_validated() {
        let c = McpConfig::from_random([0xab; 32], [0x01; 8]);
        assert_eq!(c.token().len(), 64);
        assert_eq!(c.pipe_name(), "flowy-mcp-0101010101010101");
        assert_eq!(c.pipe_path(), r"\\.\pipe\flowy-mcp-0101010101010101");
        assert_eq!(McpConfig::parse(&c.to_json()), Some(c));
        assert!(McpConfig::parse("{}").is_none());
        assert!(
            McpConfig::parse(r#"{"token":"zz","pipe":"flowy-mcp-0101010101010101"}"#).is_none()
        );
        let tok = "ab".repeat(32);
        assert!(McpConfig::parse(&format!(r#"{{"token":"{tok}","pipe":"evil"}}"#)).is_none());
        assert!(
            McpConfig::parse(&format!(r#"{{"token":"{tok}","pipe":"flowy-mcp-../x"}}"#)).is_none()
        );
    }

    #[test]
    fn debug_never_prints_the_token() {
        let c = McpConfig::from_random([0xcd; 32], [0x02; 8]);
        assert!(!format!("{c:?}").contains(c.token()));
    }

    #[test]
    fn missing_or_oversized_file_reads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_config(dir.path()).is_none());
        std::fs::write(config_path(dir.path()), "x".repeat(10_000)).unwrap();
        assert!(read_config(dir.path()).is_none());
        let c = McpConfig::from_random([1; 32], [2; 8]);
        std::fs::write(config_path(dir.path()), c.to_json()).unwrap();
        assert_eq!(read_config(dir.path()), Some(c));
    }

    #[test]
    fn snippet_escapes_the_path_and_has_no_token() {
        let s = config_snippet(
            Path::new(r"C:\Program Files\Flowy\flowy-mcp.exe"),
            Path::new(r"C:\Users\a\AppData\Local\Flowy"),
        );
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(
            v["mcpServers"]["flowy"]["command"],
            r"C:\Program Files\Flowy\flowy-mcp.exe"
        );
        assert_eq!(
            v["mcpServers"]["flowy"]["env"]["FLOWY_DATA_DIR"],
            r"C:\Users\a\AppData\Local\Flowy"
        );
        assert!(!s.contains("token"));
    }
}
