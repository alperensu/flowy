//! Store jobs on a dedicated thread, run in order. A panicking job does not kill the
//! worker: its caller gets [`JobError::Panicked`] and the next job runs normally.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;

use crate::Store;

type Job = Box<dyn FnOnce(&Store) + Send>;

/// Why a job produced no result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobError {
    /// The job panicked; the worker kept running.
    Panicked,
    /// The worker thread is gone (could not start or was shut down).
    Stopped,
}

impl std::fmt::Display for JobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            JobError::Panicked => "depo işi beklenmedik biçimde durdu",
            JobError::Stopped => "depo işçisi çalışmıyor",
        })
    }
}

impl std::error::Error for JobError {}

/// Handle to the store worker thread; cheap to clone. The thread ends when every handle
/// is dropped.
#[derive(Clone)]
pub struct StoreWorker {
    tx: mpsc::Sender<Job>,
}

/// Pending result of a job sent with [`StoreWorker::run`].
pub struct JobResult<T> {
    rx: mpsc::Receiver<Result<T, JobError>>,
}

impl<T> JobResult<T> {
    /// Blocks until the job finished.
    pub fn wait(self) -> Result<T, JobError> {
        self.rx.recv().unwrap_or(Err(JobError::Stopped))
    }

    /// The result if the job already finished.
    pub fn try_get(&self) -> Option<Result<T, JobError>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(JobError::Stopped)),
        }
    }
}

impl StoreWorker {
    /// Starts the worker thread (`flowy-store`).
    pub fn spawn(store: Store) -> std::io::Result<StoreWorker> {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("flowy-store".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    // Fire-and-forget jobs have no caller to tell; a panic must still not
                    // end the loop.
                    let _ = catch_unwind(AssertUnwindSafe(|| job(&store)));
                }
            })?;
        Ok(StoreWorker { tx })
    }

    /// Queues `f`; the returned handle yields its value, or [`JobError::Panicked`] if it
    /// panicked.
    pub fn run<T, F>(&self, f: F) -> JobResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Store) -> T + Send + 'static,
    {
        let (tx, rx) = mpsc::sync_channel(1);
        let job: Job = Box::new(move |st: &Store| {
            let r = catch_unwind(AssertUnwindSafe(|| f(st))).map_err(|_| JobError::Panicked);
            let _ = tx.send(r);
        });
        // A failed send drops the job (and its sender): `wait` then reports `Stopped`.
        let _ = self.tx.send(job);
        JobResult { rx }
    }

    /// Queues `f` without waiting; returns false if the worker is gone. A panic in `f`
    /// is contained.
    pub fn submit(&self, f: impl FnOnce(&Store) + Send + 'static) -> bool {
        self.tx.send(Box::new(f)).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panicking_job_reports_error_and_worker_keeps_running() {
        let store = Store::open_in_memory().unwrap();
        let w = StoreWorker::spawn(store).unwrap();
        assert_eq!(w.run(|st| st.set("k", &1u32).is_ok()).wait(), Ok(true));
        // Panics while holding the connection lock (poisons it).
        let r = w
            .run(|st| {
                let _conn = st.conn();
                panic!("depo işi paniği");
            })
            .wait();
        assert_eq!(r, Err::<(), _>(JobError::Panicked));
        // A fire-and-forget panic is contained too.
        assert!(w.submit(|_| panic!("ateşle ve unut")));
        // The worker and the (poisoned) connection still work.
        assert_eq!(w.run(|st| st.set("k", &2u32).is_ok()).wait(), Ok(true));
        assert_eq!(w.run(|st| st.get::<u32>("k")).wait(), Ok(Some(2)));
    }

    #[test]
    fn try_get_and_stopped() {
        let w = StoreWorker::spawn(Store::open_in_memory().unwrap()).unwrap();
        let r = w.run(|_| 5u8);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(v) = r.try_get() {
                assert_eq!(v, Ok(5));
                break;
            }
            assert!(std::time::Instant::now() < end);
            std::thread::yield_now();
        }
        // A job whose result sender is dropped unanswered reports Stopped.
        let (tx, rx) = mpsc::sync_channel::<Result<u8, JobError>>(1);
        drop(tx);
        assert_eq!(JobResult { rx }.wait(), Err(JobError::Stopped));
    }
}
