//! Flowy MCP köprüsü.
//!
//! `flowy-mcp.exe`, yapay zekâ ajanlarının (Claude Desktop, Claude Code, Cursor...) konuştuğu
//! stdio MCP sunucusudur. Veritabanına ya da ağa hiç dokunmaz: her araç çağrısını çalışan
//! Flowy'ye yerel bir Windows adlandırılmış borusu üzerinden iletir. Güven sınırı Flowy
//! tarafındadır (anahtar, sınırlar, izin listesi); bu kütüphane yalnız ortak parçaları taşır:
//! araç kataloğu, argüman doğrulaması, ayar izin listesi, tel biçimi ve sınırlar.

// İstemci Windows adlandırılmış borusuna bağlıdır; Android derlemesinde yok.
#[cfg(windows)]
pub mod client;
pub mod config;
pub mod framing;
pub mod limits;
pub mod protocol;
pub mod settings;
pub mod tools;
#[cfg(windows)]
pub mod winpipe;
pub mod wire;
