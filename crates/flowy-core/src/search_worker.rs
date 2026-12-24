//! The thread personal search runs on. Reading and indexing a large library takes a moment; it
//! happens here, below normal priority and on its own database connection, so neither the
//! interface nor the shared store thread (likes, playlists, settings) waits for it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use crossbeam_channel::{Sender, unbounded};
use flowy_store::Store;

type Job = Box<dyn FnOnce(&Store) + Send>;

/// Runs `job` on the search thread of the store's database, after the jobs before it. A store
/// without a file (tests, the fallback of a failed open) has no thread: the job runs here.
pub fn on_search_thread(store: &Store, job: impl FnOnce(&Store) + Send + 'static) {
    static THREADS: OnceLock<Mutex<HashMap<PathBuf, Sender<Job>>>> = OnceLock::new();
    let Some(path) = store.database_path() else {
        job(store);
        return;
    };
    // One thread per file, however its path was written.
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let mut threads = THREADS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut job: Job = Box::new(job);
    if let Some(tx) = threads.get(&path) {
        match tx.send(job) {
            Ok(()) => return,
            // The thread is gone: a new one takes over.
            Err(e) => job = e.into_inner(),
        }
    }
    let (tx, rx) = unbounded::<Job>();
    let first = store.clone();
    let started = std::thread::Builder::new()
        .name("flowy-search".into())
        .spawn(move || {
            lower_priority();
            let store = first.reopen().unwrap_or(first);
            for job in rx {
                // A panic in one search must not end the thread.
                let run = std::panic::AssertUnwindSafe(|| job(&store));
                let _ = std::panic::catch_unwind(run);
            }
        });
    if started.is_err() {
        drop(threads);
        job(store);
        return;
    }
    let _ = tx.send(job);
    threads.insert(path, tx);
}

#[cfg(windows)]
fn lower_priority() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: the pseudo handle of the calling thread is always valid.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

#[cfg(unix)]
fn lower_priority() {
    // On Linux and Android "process 0" is the calling thread.
    // SAFETY: plain system call without pointers.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS as _, 0, 5);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_run_in_order_on_one_thread_and_survive_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("flowy.db")).unwrap();
        let (tx, rx) = unbounded();
        on_search_thread(&store, |_| panic!("beklenen"));
        for i in 0..3 {
            let tx = tx.clone();
            on_search_thread(&store.clone(), move |st| {
                let name = std::thread::current().name().map(str::to_string);
                tx.send((i, name, st.search_library(0).len())).unwrap();
            });
        }
        for i in 0..3 {
            let got = rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
            assert_eq!(got, (i, Some("flowy-search".to_string()), 0));
        }
        // Without a file: at once, on the caller's thread.
        let here = std::thread::current().id();
        on_search_thread(&Store::open_in_memory().unwrap(), move |_| {
            assert_eq!(std::thread::current().id(), here);
        });
    }
}
