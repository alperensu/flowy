//! Where the receiver keeps the raw device token of each paired host.
//!
//! The desktop app implements [`TokenStore`] with its OS credential store when it can; this
//! crate ships [`FileTokenStore`] (a private file in the app data directory, one file per host)
//! and [`MemoryTokenStore`] (tests). A token is never written to the database or a log.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::tls::write_private;

pub trait TokenStore: Send + Sync {
    fn get(&self, host_id: &str) -> anyhow::Result<Option<String>>;
    fn set(&self, host_id: &str, token: &str) -> anyhow::Result<()>;
    fn delete(&self, host_id: &str) -> anyhow::Result<()>;
}

#[derive(Default)]
pub struct MemoryTokenStore(Mutex<HashMap<String, String>>);

impl TokenStore for MemoryTokenStore {
    fn get(&self, host_id: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(host_id)
            .cloned())
    }

    fn set(&self, host_id: &str, token: &str) -> anyhow::Result<()> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(host_id.to_string(), token.to_string());
        Ok(())
    }

    fn delete(&self, host_id: &str) -> anyhow::Result<()> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(host_id);
        Ok(())
    }
}

/// One private file per host under `dir` (named by the host's UUID, which is validated: no
/// path can be built from a hostile id).
pub struct FileTokenStore {
    dir: PathBuf,
    /// Serializes get/set/delete: a `get` that tightens permissions can never undo a `delete`.
    io: std::sync::Mutex<()>,
}

impl FileTokenStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            io: std::sync::Mutex::new(()),
        }
    }

    fn path(&self, host_id: &str) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(flowy_store::is_uuid_like(host_id), "geçersiz cihaz kimliği");
        Ok(self.dir.join(format!("lan-token-{host_id}.txt")))
    }
}

impl TokenStore for FileTokenStore {
    fn get(&self, host_id: &str) -> anyhow::Result<Option<String>> {
        let path = self.path(host_id)?;
        let _io = self.io.lock().unwrap_or_else(|e| e.into_inner());
        if path.exists() {
            crate::tls::ensure_private(&path)?;
        }
        match std::fs::read_to_string(path) {
            Ok(s) => Ok(Some(s.trim().to_string()).filter(|s| !s.is_empty())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn set(&self, host_id: &str, token: &str) -> anyhow::Result<()> {
        let path = self.path(host_id)?;
        let _io = self.io.lock().unwrap_or_else(|e| e.into_inner());
        std::fs::create_dir_all(&self.dir)?;
        write_private(&path, token.as_bytes())
    }

    fn delete(&self, host_id: &str) -> anyhow::Result<()> {
        let _io = self.io.lock().unwrap_or_else(|e| e.into_inner());
        match std::fs::remove_file(self.path(host_id)?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "11111111-1111-4111-8111-111111111111";

    #[test]
    fn file_store_round_trips_and_rejects_path_ids() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileTokenStore::new(dir.path());
        assert_eq!(s.get(HOST).unwrap(), None);
        s.set(HOST, "tok").unwrap();
        assert_eq!(s.get(HOST).unwrap().as_deref(), Some("tok"));
        s.delete(HOST).unwrap();
        assert_eq!(s.get(HOST).unwrap(), None);
        assert!(s.set("../evil", "x").is_err());
        assert!(s.get("..\\evil").is_err());
    }

    #[test]
    fn a_delete_is_never_undone_by_a_concurrent_get() {
        let dir = tempfile::tempdir().unwrap();
        let s = std::sync::Arc::new(FileTokenStore::new(dir.path()));
        for _ in 0..30 {
            s.set(HOST, "tok").unwrap();
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let getters: Vec<_> = (0..4)
                .map(|_| {
                    let (s, stop) = (s.clone(), stop.clone());
                    std::thread::spawn(move || {
                        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                            let _ = s.get(HOST);
                        }
                    })
                })
                .collect();
            std::thread::sleep(std::time::Duration::from_millis(5));
            s.delete(HOST).unwrap();
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            for g in getters {
                g.join().unwrap();
            }
            assert_eq!(s.get(HOST).unwrap(), None);
            assert!(!dir.path().join(format!("lan-token-{HOST}.txt")).exists());
        }
    }
}
