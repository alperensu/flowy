//! Çökme/donma raporu sorusu ve "Çökme raporlarını gönder" ayarı. Gönderim ve karar
//! `crate::reports`ta, dosyalar `crate::diag`ta.

use crate::i18n::t;
use std::path::PathBuf;

use slint::ComponentHandle;

use super::{DialogCtx, PagesCtl, post_pages, toast};
use crate::reports::{self, CrashPref, Decision};
use crate::{DialogState, SettingsState};

impl PagesCtl {
    /// Tercihi uygular; `save` ise kaydeder (ayarlardan ya da "Her zaman gönder" kutusundan).
    pub fn set_crash_pref(&mut self, pref: CrashPref, save: bool) {
        self.crash_pref = pref;
        // "Asla": sıradaki gönderimler durur ve oturumda yeni küçük döküm yazılmaz.
        if pref == CrashPref::Never {
            reports::cancel_sends();
        }
        crate::diag::set_dumps_allowed(pref != CrashPref::Never);
        if let Some(ui) = self.ui() {
            ui.global::<SettingsState>().set_crash_reports(pref.index());
        }
        if save {
            self.persist(crate::keys::CRASH_REPORTS, pref.as_str().to_string());
        }
    }

    /// Açılışta bulunan gönderilmemiş raporlar.
    pub fn crash_reports_found(&mut self, paths: Vec<PathBuf>) {
        // Sunucu dakikada 3 rapor kabul eder: yalnız en yeni üçü sorulur/gönderilir.
        let (paths, older) = reports::newest(paths);
        reports::skip(&older);
        match reports::decide(self.crash_pref, paths.len()) {
            Decision::Nothing => {}
            Decision::Skip => reports::skip(&paths),
            Decision::Send => send(paths, false),
            Decision::Ask => {
                self.crash_pending = paths;
                if !self.modal_open() {
                    self.ask_crash_reports();
                }
            }
        }
    }

    pub(super) fn ask_crash_reports(&mut self) {
        let paths = std::mem::take(&mut self.crash_pending);
        if paths.is_empty() {
            return;
        }
        let title = reports::dialog_title(&paths);
        self.open_dialog(
            DialogCtx::CrashReport(paths),
            title,
            t("Rapor sürümü, Windows sürümünü, hata iletisini ve son günlük satırlarını içerir. Kullanıcı klasörün ve hesap bilgilerin gönderilmez."),
            false,
            "",
            t("Gönder"),
            false,
        );
        if let Some(ui) = self.ui() {
            let d = ui.global::<DialogState>();
            d.set_cancel_label(t("Gönderme").into());
            d.set_check_label(t("Her zaman gönder").into());
            d.set_link_label(t("Raporu göster").into());
        }
    }

    /// "Gönder": "Her zaman gönder" işaretliyse tercih kaydedilir.
    pub(super) fn crash_dialog_send(&mut self, paths: Vec<PathBuf>) {
        let always = self
            .ui()
            .is_some_and(|ui| ui.global::<DialogState>().get_checked());
        self.dialog_close();
        if always {
            self.set_crash_pref(CrashPref::Always, true);
        }
        send(paths, true);
    }

    /// "Raporu göster": en yeni raporu varsayılan metin düzenleyicide açar.
    pub(super) fn dialog_link(&mut self) {
        let Some(DialogCtx::CrashReport(paths)) = &self.dialog else {
            return;
        };
        if let Some(path) = paths.last()
            && !crate::window::open_text_file(path)
        {
            toast(t("Rapor açılamadı"));
        }
    }
}

fn send(paths: Vec<PathBuf>, announce: bool) {
    let started = reports::send(paths, move |sent, failed| {
        if !announce {
            return;
        }
        post_pages(move |_| {
            if failed == 0 && sent > 0 {
                toast(t("Rapor gönderildi, teşekkürler"));
            } else if failed > 0 {
                toast(t(
                    "Rapor gönderilemedi; bir dahaki açılışta yeniden sorulacak",
                ));
            }
        });
    });
    if !started && announce {
        toast(t("Rapor gönderilemedi"));
    }
}
