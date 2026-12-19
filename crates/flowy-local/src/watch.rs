//! Optional folder watcher (cargo feature `watch`): turns bursts of file events under a root
//! into one debounced callback, which the app answers with a rescan of that root.

use std::path::Path;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use notify::{EventKind, RecursiveMode, Watcher};

/// Quiet time after the last event before the callback fires.
pub const DEBOUNCE: Duration = Duration::from_secs(2);

/// Keeps a root watched while alive; dropping it stops the watcher thread.
pub struct RootWatcher {
    watcher: Option<notify::RecommendedWatcher>,
    thread: Option<JoinHandle<()>>,
}

/// Watches `root` recursively and calls `on_change` once per debounced burst of changes. The
/// callback runs on the watcher's own thread; keep it short (queue a scan).
pub fn watch_root(
    root: &Path,
    debounce: Duration,
    on_change: impl Fn() + Send + 'static,
) -> anyhow::Result<RootWatcher> {
    let (tx, rx) = mpsc::channel::<()>();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        match res {
            Ok(event) => {
                if !matches!(event.kind, EventKind::Access(_)) {
                    let _ = tx.send(());
                }
            }
            // An error (such as an overflow) means events were lost: rescan.
            Err(_) => {
                let _ = tx.send(());
            }
        }
    })?;
    watcher.watch(root, RecursiveMode::Recursive)?;
    let thread = std::thread::spawn(move || {
        // `recv` ends when the watcher (and its sender) is dropped.
        while rx.recv().is_ok() {
            loop {
                match rx.recv_timeout(debounce) {
                    Ok(()) => continue,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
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
