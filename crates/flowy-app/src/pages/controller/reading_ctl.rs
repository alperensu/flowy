//! Sözlerin okunuşu (Japonca, Korece, Çince → Latin harfleri). Yalnız bu yazılar varsa ve
//! açıksa çalışır; hesap ayrı iş parçacığında yapılır, sonuç çalan şarkı için bellekte tutulur.
//! Ağ isteği yoktur.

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

#[derive(Default)]
pub(super) struct ReadingState {
    /// Sözler her değiştiğinde artar; eski işin sonucu atılır.
    r#gen: u64,
    /// Gösterilen satırlar; okunuşu verilebilecek yazı yoksa boş.
    lines: Vec<SharedString>,
    work: Work,
}

impl PagesCtl {
    /// Panelde gösterilen satırlar değişti. Latin harfli sözlerde yalnız yazı denetimi yapılır.
    pub(super) fn reading_lines_changed(&mut self, lines: &[SharedString]) {
        self.reading.r#gen += 1;
        self.reading.work = Work::None;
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
            match &self.reading.work {
                Work::Ready(model) => return n.set_readings(model.clone()),
                Work::Running => {}
                Work::None => self.start_readings(),
            }
        }
        if n.get_readings().row_count() > 0 {
            n.set_readings(ModelRc::default());
        }
    }

    fn start_readings(&mut self) {
        let r#gen = self.reading.r#gen;
        let lines: Vec<String> = self.reading.lines.iter().map(|l| l.to_string()).collect();
        let started = std::thread::Builder::new()
            .name("flowy-readings".into())
            .spawn(move || {
                let out = flowy_readings::read(&lines);
                post_pages(move |p| p.readings_ready(r#gen, out));
            });
        match started {
            Ok(_) => self.reading.work = Work::Running,
            Err(e) => warn(format!("okunuş hesabı başlatılamadı: {e}")),
        }
    }

    fn readings_ready(&mut self, r#gen: u64, out: Vec<String>) {
        if r#gen != self.reading.r#gen {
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
        let first = p.reading.r#gen;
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
