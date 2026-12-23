//! Optional folder watcher (cargo feature `watch`): turns bursts of file events under a root
//! into one debounced callback, which the app answers with a rescan of that root.
//!
//! Events whose paths all lie inside an ignored folder (the app's database and cover cache)
//! are dropped, so a scan's own writes cannot trigger the next scan. The channel holds one
//! pending signal (extra events coalesce), and a burst that never goes quiet still fires once
//! per [`MAX_WAIT`].

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use notify::{EventKind, RecursiveMode, Watcher};

use crate::access::is_inside;

/// Quiet time after the last event before the callback fires.
pub const DEBOUNCE: Duration = Duration::from_secs(2);
/// A non-stop stream of events fires the callback at least this often.
pub const MAX_WAIT: Duration = Duration::from_secs(30);

/// Keeps a root watched while alive; dropping it stops the watcher thread.
pub struct RootWatcher {
    watcher: Option<notify::RecommendedWatcher>,
    thread: Option<JoinHandle<()>>,
}

/// Watches `root` recursively and calls `on_change` once per debounced burst of changes. Paths
/// inside any of `ignore` (database folder, cover cache) never trigger it. The callback runs on
/// the watcher's own thread, so a long scan inside it simply coalesces later events into one
/// further call.
pub fn watch_root(
    root: &Path,
    debounce: Duration,
    ignore: &[PathBuf],
    on_change: impl Fn() + Send + 'static,
) -> anyhow::Result<RootWatcher> {
    let (tx, rx) = mpsc::sync_channel::<()>(1);
    let ignore: Vec<PathBuf> = ignore
        .iter()
        // Olaylar izlenen kökün yazıldığı biçimle gelir (ör. 8.3 kısa ad `RUNNER~1`): hem verilen
        // hem çözülmüş yol karşılaştırılır.
        .flat_map(|p| std::iter::once(p.clone()).chain(std::fs::canonicalize(p)))
        .collect();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let relevant = match res {
            Ok(event) => {
                !matches!(event.kind, EventKind::Access(_))
                    && (event.paths.is_empty()
                        || event
                            .paths
                            .iter()
                            .any(|p| !ignore.iter().any(|i| is_inside(i, p))))
            }
            // An error (such as an overflow) means events were lost: rescan.
            Err(_) => true,
        };
        if relevant {
            let _ = tx.try_send(());
        }
    })?;
    watcher.watch(root, RecursiveMode::Recursive)?;
    let thread = std::thread::spawn(move || {
        // `recv` ends when the watcher (and its sender) is dropped.
        while rx.recv().is_ok() {
            let first = Instant::now();
            loop {
                let left = MAX_WAIT.saturating_sub(first.elapsed()).min(debounce);
                match rx.recv_timeout(left) {
                    Ok(()) if first.elapsed() < MAX_WAIT => continue,
                    Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {
                        on_change();
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        }
    });
    Ok(RootWatcher {
        watcher: Some(watcher),
        thread: Some(thread),
    })
}

impl Drop for RootWatcher {
    fn drop(&mut self) {
        self.watcher.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
