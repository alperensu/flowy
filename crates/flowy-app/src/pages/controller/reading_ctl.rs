//! Sözlerin okunuşu (Japonca, Korece, Çince → Latin harfleri). Yalnız bu yazılar varsa ve
//! açıksa çalışır; hesap ayrı iş parçacığında yapılır, sonuç çalan şarkı için bellekte tutulur.
//! Ağ isteği yoktur.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use crossbeam_channel::{Receiver, Sender, bounded};
use slint::{ComponentHandle, Model, ModelRc, SharedString};

use super::{PagesCtl, post_pages, vec_model, with_pages};
use crate::{AppWindow, NowState, SettingsState, keys, warn};

#[derive(Default)]
enum Work {
    /// Henüz istenmedi.
    #[default]
    None,
    Running,
    Ready(ModelRc<SharedString>),
}

struct Request {
    generation: u64,
    lines: Vec<String>,
}

/// Panel başına tek işçi. Bekleyen isteği, işçi meşgulken de geri çekebiliriz.
struct Worker {
    tx: Sender<Request>,
    // Alıcıyı yalnız işçi yaşatır; işçi çıkınca kanal da kapanır.
    pending: Weak<Receiver<Request>>,
}

impl Worker {
    fn spawn(mut run: impl FnMut(Request) + Send + 'static) -> std::io::Result<Self> {
        let (tx, rx) = bounded(1);
        let rx = Arc::new(rx);
        let pending = Arc::downgrade(&rx);
        std::thread::Builder::new()
            .name("flowy-readings".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    for request in rx.iter() {
                        run(request);
                    }
                }));
                drop(rx);
                if result.is_err() {
                    warn("okunuş işçisi beklenmedik biçimde durdu");
                    post_pages(|p| p.reading.clear_dead_worker());
                }
            })?;
        Ok(Self { tx, pending })
    }
}

#[derive(Default)]
pub(super) struct ReadingState {
    /// Sözler her değiştiğinde artar; işçi ve arayüz eski işi aynı sayaçla tanır.
    generation: Arc<AtomicU64>,
    worker: Option<Worker>,
    /// Gösterilen satırlar; okunuşu verilebilecek yazı yoksa boş.
    lines: Vec<SharedString>,
    work: Work,
}

impl ReadingState {
    fn clear_dead_worker(&mut self) {
        if self
            .worker
            .as_ref()
            .is_some_and(|w| w.pending.upgrade().is_none())
        {
            self.worker = None;
            self.invalidate();
        }
    }

    fn invalidate(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        if let Some(pending) = self.worker.as_ref().and_then(|w| w.pending.upgrade()) {
            let _ = pending.try_recv();
        }
        self.work = Work::None;
    }
}

impl Drop for ReadingState {
    fn drop(&mut self) {
        self.invalidate();
    }
}

impl PagesCtl {
    /// Panelde gösterilen satırlar değişti. Latin harfli sözlerde yalnız yazı denetimi yapılır.
    pub(super) fn reading_lines_changed(&mut self, lines: &[SharedString]) {
        self.reading.invalidate();
        self.reading.lines = if lines.iter().any(|l| flowy_readings::has_reading(l)) {
            lines.to_vec()
        } else {
            Vec::new()
        };
        self.sync_readings();
    }

    /// Düğme görünürlüğünü ve satırları günceller; gerekiyorsa hesabı başlatır.
    pub(super) fn sync_readings(&mut self) {
        let Some(ui) = self.ui() else { return };
        let n = ui.global::<NowState>();
        let available = !self.reading.lines.is_empty();
        n.set_reading_available(available);
        if available && n.get_reading_on() {
            self.reading.clear_dead_worker();
            match &self.reading.work {
                Work::Ready(model) => return n.set_readings(model.clone()),
                Work::Running => {}
                Work::None => self.start_readings(),
            }
        } else if matches!(self.reading.work, Work::Running) {
            self.reading.invalidate();
        }
        if n.get_readings().row_count() > 0 {
            n.set_readings(ModelRc::default());
        }
    }

    fn start_readings(&mut self) {
        let state = &mut self.reading;
        if state.worker.is_none() {
            let generation = Arc::clone(&state.generation);
            match Worker::spawn(move |request| {
                let id = request.generation;
                let cancelled = || generation.load(Ordering::Relaxed) != id;
                if let Some(out) = flowy_readings::read_cancellable(&request.lines, cancelled) {
                    let owner = Arc::clone(&generation);
                    post_pages(move |p| {
                        if Arc::ptr_eq(&p.reading.generation, &owner) {
                            p.readings_ready(id, out);
                        }
                    });
                }
            }) {
                Ok(worker) => state.worker = Some(worker),
                Err(e) => {
                    warn(format!("okunuş hesabı başlatılamadı: {e}"));
                    return;
                }
            }
        }
        let request = Request {
            generation: state.generation.load(Ordering::Relaxed),
            lines: state.lines.iter().map(|l| l.to_string()).collect(),
        };
        if let Some(worker) = &state.worker
            && worker.tx.try_send(request).is_ok()
        {
            state.work = Work::Running;
        }
    }

    fn readings_ready(&mut self, generation: u64, out: Vec<String>) {
        if generation != self.reading.generation.load(Ordering::Relaxed) {
            return;
        }
        self.reading.work = Work::Ready(vec_model(out.into_iter().map(Into::into).collect()));
        self.sync_readings();
    }

    fn set_reading_on(&mut self, on: bool) {
        if let Some(ui) = self.ui() {
            ui.global::<NowState>().set_reading_on(on);
        }
        self.persist(keys::LYRIC_READING, on);
        self.sync_readings();
    }
}

pub(super) fn wire(ui: &AppWindow) {
    ui.global::<NowState>()
        .on_set_reading(|on| with_pages(|p| p.set_reading_on(on)));
    ui.global::<SettingsState>()
        .on_set_lyric_reading(|on| with_pages(|p| p.set_reading_on(on)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn shown(ui: &AppWindow) -> Vec<String> {
        ui.global::<NowState>()
            .get_readings()
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn rapid_changes_keep_one_worker_and_only_the_latest_result() {
        use std::time::Duration;

        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        let (tx, _jobs) = crossbeam_channel::unbounded::<crate::StoreJob>();
        let mut p = PagesCtl::new(ui.as_weak(), tx, PathBuf::new(), 0);
        let (started, requests) = crossbeam_channel::unbounded();
        let (resume, paused) = bounded(1);
        let (done, results) = crossbeam_channel::unbounded();
        let generation = Arc::clone(&p.reading.generation);
        p.reading.worker = Some(
            Worker::spawn(move |request| {
                let id = request.generation;
                started.send((std::thread::current().id(), id)).unwrap();
                if paused.recv().is_err() {
                    return;
                }
                let out = flowy_readings::read_cancellable(&request.lines, || {
                    generation.load(Ordering::Relaxed) != id
                });
                done.send(out).unwrap();
            })
            .unwrap(),
        );

        let timeout = Duration::from_secs(5);
        p.set_reading_on(true);
        p.reading_lines_changed(&["가".into()]);
        let (worker, first) = requests.recv_timeout(timeout).unwrap();
        for _ in 0..100 {
            p.reading_lines_changed(&["나".into()]);
        }
        p.reading_lines_changed(&["다".into()]);
        assert!(requests.is_empty());
        let pending = &p.reading.worker.as_ref().unwrap().pending;
        assert_eq!(pending.upgrade().unwrap().len(), 1);
        resume.send(()).unwrap();
        assert!(results.recv_timeout(timeout).unwrap().is_none());
        let (last_worker, last) = requests.recv_timeout(timeout).unwrap();
        assert_eq!(worker, last_worker);
        assert_eq!(last, p.reading.generation.load(Ordering::Relaxed));
        resume.send(()).unwrap();
        p.readings_ready(last, results.recv_timeout(timeout).unwrap().unwrap());
        p.readings_ready(first, vec!["ga".into()]);
        assert_eq!(shown(&ui), ["da"]);
        assert!(requests.is_empty());
    }

    #[test]
    fn dead_worker_cannot_accept_work_and_next_request_restarts_it() {
        use std::time::{Duration, Instant};

        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        let (tx, _jobs) = crossbeam_channel::unbounded::<crate::StoreJob>();
        let mut p = PagesCtl::new(ui.as_weak(), tx, PathBuf::new(), 0);
        p.reading.worker = Some(Worker::spawn(|_| panic!("işçi hatası")).unwrap());
        p.set_reading_on(true);
        p.reading_lines_changed(&["가".into()]);
        let worker = p.reading.worker.as_ref().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !matches!(
            worker.tx.try_send(Request {
                generation: 0,
                lines: vec![]
            }),
            Err(crossbeam_channel::TrySendError::Disconnected(_))
        ) {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        let first = p.reading.generation.load(Ordering::Relaxed);
        p.sync_readings();
        assert!(matches!(p.reading.work, Work::Running));
        assert!(
            p.reading
                .worker
                .as_ref()
                .unwrap()
                .pending
                .upgrade()
                .is_some()
        );
        p.readings_ready(first, vec!["eski".into()]);
        assert!(shown(&ui).is_empty());
        p.reading.clear_dead_worker();
        assert!(matches!(p.reading.work, Work::Running));
    }

    #[test]
    fn readings_follow_the_song_the_switch_and_ignore_stale_work() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        let (tx, jobs) = crossbeam_channel::unbounded::<crate::StoreJob>();
        let mut p = PagesCtl::new(ui.as_weak(), tx, PathBuf::new(), 0);
        let n = ui.global::<NowState>();
        // Varsayılan kapalı; Latin harfli sözde düğme de çıkmaz.
        assert!(!n.get_reading_on());
        p.reading_lines_changed(&["Güneş doğar".into()]);
        assert!(!n.get_reading_available());
        p.reading_lines_changed(&["사랑해".into(), "la la".into()]);
        assert!(n.get_reading_available());
        // Kapalıyken hesap başlamaz.
        assert!(matches!(p.reading.work, Work::None));

        p.set_reading_on(true);
        let store = flowy_store::Store::open_in_memory().unwrap();
        for job in jobs.try_iter() {
            job(&store);
        }
        assert_eq!(store.get::<bool>(keys::LYRIC_READING), Some(true));
        assert!(matches!(p.reading.work, Work::Running));
        let first = p.reading.generation.load(Ordering::Relaxed);
        p.readings_ready(first, vec!["saranghae".into(), String::new()]);
        assert_eq!(shown(&ui), ["saranghae", ""]);
        // Kapatıp açmak yeniden hesaplamaz.
        p.set_reading_on(false);
        assert!(shown(&ui).is_empty());
        p.set_reading_on(true);
        assert_eq!(shown(&ui), ["saranghae", ""]);

        // Şarkı değişti: eski satırlar kalkar, geç gelen eski sonuç yok sayılır.
        p.reading_lines_changed(&["你好".into()]);
        assert!(shown(&ui).is_empty());
        p.readings_ready(first, vec!["saranghae".into()]);
        assert!(shown(&ui).is_empty());
        p.reading_lines_changed(&[]);
        assert!(!n.get_reading_available());
    }
}
