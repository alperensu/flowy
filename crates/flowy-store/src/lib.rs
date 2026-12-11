//! Yerel veri deposu (SQLite) ve görsel önbelleği.

mod cache;
mod history;
mod images;
mod library;
mod schema;
mod settings;

pub use images::ImageCache;
pub use library::{Folder, LibrarySort, LocalPlaylist, PinKind};

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Context;
use rusqlite::Connection;

/// Saat kaynağı (unix saniye); testlerde enjekte edilir.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
    clock: Clock,
}

fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    })
}

impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Store> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).context("veri klasörü oluşturulamadı")?;
        }
        let conn = Connection::open(path).context("veritabanı açılamadı")?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> anyhow::Result<Store> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> anyhow::Result<Store> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        schema::migrate(&mut conn)?;
        Ok(Store {
            conn: Arc::new(Mutex::new(conn)),
            clock: system_clock(),
        })
    }

    /// Saati değiştirir (TTL ve zaman damgaları için).
    pub fn with_clock(mut self, clock: Clock) -> Store {
        self.clock = clock;
        self
    }

    pub(crate) fn now(&self) -> i64 {
        (self.clock)()
    }

    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        // Zehirlenmiş kilit: bağlantı yine de kullanılabilir.
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }
}
