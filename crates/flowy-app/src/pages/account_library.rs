//! Ayarlardaki YouTube oturumu ve hesaptan yerel listeye aktarma.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use crossbeam_channel::Sender;
use flowy_plugin_api::{ErrorKind, PlaylistSummary};
use flowy_ytmusic::AccountCaps;
use flowy_ytmusic::auth::validate_verification_url;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use tokio::sync::oneshot;

use crate::bridge::with_shell;
use crate::meta::Meta;
use crate::{
    AccountLibraryPhase, AccountLibraryRow, AccountLibraryState, AccountState, AppWindow,
    DialogState, ImportState, MenuState, PaletteState, StoreJob,
};

use super::controller::with_pages;
use super::profile_sync::{self, Fetched, ListsFetch};
use super::{DISPLAY_MAX_CHARS, safe_text};

/// The library dialog opens only for a signed-in user, once, and never on top of another modal.
fn may_open_library(signed_in: bool, already_open: bool, other_modal: bool) -> bool {
    signed_in && !already_open && !other_modal
}

const READY_ERROR: &str = "YouTube Music henüz hazır değil. Biraz sonra tekrar dene.";
const LIBRARY_REQUIRED: &str = "Listelerini görmek için YouTube hesabına giriş yap.";
const LIBRARY_SESSION_ERROR: &str =
    "YouTube oturumu doğrulanamadı. Yeniden giriş yapıp tekrar dene.";
/// Beğenilen şarkılar YouTube'da `LM` (TV oturumunda `LL`) kimliğiyle gelir; Flowy'da ayrı
/// liste değil, yerel Beğenilenler'e eklenir.
const LIKED_IDS: [&str; 2] = ["LM", "LL"];
/// Okunan beğenilenler, aktarma düğmesine basılana kadar bellekte bekler.
type LikedCache = Arc<Mutex<Option<Fetched>>>;

#[derive(Default)]
struct Cancel(RefCell<Option<oneshot::Sender<()>>>);

impl Cancel {
    fn start(&self) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        self.0.replace(Some(tx));
        rx
    }

    fn request(&self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

pub(super) fn set_caps(ui: &AppWindow, caps: AccountCaps) {
    ui.global::<AccountState>()
        .set_signed_in(caps.authenticated_playback || caps.library);
}

fn meta() -> Option<Meta> {
    let mut meta = None;
    with_pages(|p| meta = p.meta());
    meta
}

pub(super) fn install(ui: &AppWindow, store: Sender<StoreJob>) {
    let login_cancel = Rc::new(Cancel::default());
    let library_cancel = Rc::new(Cancel::default());
    let liked_cache = LikedCache::default();
    let account = ui.global::<AccountState>();
    let library = ui.global::<AccountLibraryState>();

    let weak = ui.as_weak();
    let cancel = login_cancel.clone();
    account.on_sign_in(move || {
        if let Some(ui) = weak.upgrade() {
            sign_in(&ui, &cancel);
        }
    });
    let weak = ui.as_weak();
    account.on_cancel_login(move || {
        let Some(ui) = weak.upgrade() else { return };
        let state = ui.global::<AccountState>();
        if state.get_signing_in() && !state.get_cancelling() {
            state.set_cancelling(true);
            state.set_code("".into());
            state.set_verification_url("".into());
            login_cancel.request();
        }
    });
    let weak = ui.as_weak();
    account.on_open_verification(move || {
        if let Some(ui) = weak.upgrade() {
            open_verification(&ui);
        }
    });
    let weak = ui.as_weak();
    let logout_store = store.clone();
    account.on_sign_out(move || {
        if let Some(ui) = weak.upgrade() {
            sign_out(&ui, logout_store.clone());
        }
    });
    let weak = ui.as_weak();
    let cancel = library_cancel.clone();
    let cache = liked_cache.clone();
    account.on_show_library(move || {
        let Some(ui) = weak.upgrade() else { return };
        let dialog = ui.global::<AccountLibraryState>();
        // Başka bir modal açıkken (palet, menü, iletişim, liste aktarma) üstüne açılmaz.
        let other_modal = ui.global::<PaletteState>().get_open()
            || ui.global::<DialogState>().get_open()
            || ui.global::<MenuState>().get_open()
            || ui.global::<ImportState>().get_open();
        if !may_open_library(
            ui.global::<AccountState>().get_signed_in(),
            dialog.get_open(),
            other_modal,
        ) {
            return;
        }
        dialog.set_open(true);
        load_library(&ui, &cancel, &cache);
    });
    let weak = ui.as_weak();
    let cancel = library_cancel.clone();
    let cache = liked_cache.clone();
    library.on_reload(move || {
        if let Some(ui) = weak.upgrade() {
            load_library(&ui, &cancel, &cache);
        }
    });
    let weak = ui.as_weak();
    library.on_toggle_row(move |index| {
        if let Some(ui) = weak.upgrade() {
            toggle_row(&ui, index);
        }
    });
    let weak = ui.as_weak();
    library.on_toggle_liked(move || {
        if let Some(ui) = weak.upgrade() {
            let dialog = ui.global::<AccountLibraryState>();
            if dialog.get_phase() == AccountLibraryPhase::Idle && dialog.get_liked_count() >= 0 {
                dialog.set_liked_checked(!dialog.get_liked_checked());
            }
        }
    });
    let weak = ui.as_weak();
    let cancel = library_cancel.clone();
    library.on_start_import(move || {
        if let Some(ui) = weak.upgrade() {
            start_import(&ui, &cancel, &liked_cache, store.clone());
        }
    });
    let weak = ui.as_weak();
    library.on_cancel(move || {
        let Some(ui) = weak.upgrade() else { return };
        let dialog = ui.global::<AccountLibraryState>();
        if matches!(
            dialog.get_phase(),
            AccountLibraryPhase::Loading | AccountLibraryPhase::Fetching
        ) {
            dialog.set_phase(AccountLibraryPhase::Cancelling);
            library_cancel.request();
        }
    });
    let weak = ui.as_weak();
    library.on_close(move || {
        let Some(ui) = weak.upgrade() else { return };
        let dialog = ui.global::<AccountLibraryState>();
        if dialog.get_phase() == AccountLibraryPhase::Idle {
            clear_dialog(&dialog);
            dialog.set_open(false);
        }
    });
}

fn clear_dialog(dialog: &AccountLibraryState) {
    dialog.set_rows(ModelRc::default());
    dialog.set_liked_count(-1);
    dialog.set_liked_checked(false);
    dialog.set_selected_lists(0);
}

fn sign_in(ui: &AppWindow, cancel: &Cancel) {
    let state = ui.global::<AccountState>();
    if state.get_signing_in() || state.get_signing_out() || state.get_signed_in() {
        return;
    }
    let Some(meta) = meta() else {
        state.set_message(READY_ERROR.into());
        return;
    };
    state.set_message("".into());
    state.set_code_copied(false);
    state.set_signing_in(true);
    let mut stop = cancel.start();
    let weak = ui.as_weak();
    let yt = meta.yt.clone();
    meta.spawn(async move {
        let started = tokio::select! {
            biased;
            _ = &mut stop => None,
            result = yt.begin_login() => Some(result),
        };
        let error = match started {
            None => None,
            Some(Err(e)) => Some(account_error(e.kind, "Giriş kodu alınamadı.")),
            Some(Ok(code)) => {
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    let state = ui.global::<AccountState>();
                    if !state.get_cancelling() {
                        state.set_code_copied(false);
                        state.set_code(safe_text(&code.user_code, 32).into());
                        state.set_verification_url(code.verification_url.into());
                    }
                });
                yt.finish_login_cancellable(async {
                    let _ = stop.await;
                })
                .await
                .err()
                .map(|e| match e.kind {
                    ErrorKind::Auth | ErrorKind::Timeout => {
                        "Kod onaylanamadı veya süresi doldu. Tekrar dene."
                    }
                    kind => account_error(kind, "Giriş tamamlanamadı."),
                })
            }
        };
        let caps = yt.capabilities();
        let failed = error;
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let state = ui.global::<AccountState>();
            let cancelled = state.get_cancelling();
            state.set_code("".into());
            state.set_code_copied(false);
            state.set_verification_url("".into());
            set_caps(&ui, caps);
            state.set_message(if cancelled { "" } else { failed.unwrap_or("") }.into());
            state.set_signing_in(false);
            state.set_cancelling(false);
            // Giriş az önce başarıyla bittiyse aktarma penceresini kendiliğinden aç.
            if !cancelled && failed.is_none() && state.get_signed_in() {
                state.invoke_show_library();
            }
        });
    });
}

fn open_verification(ui: &AppWindow) {
    let state = ui.global::<AccountState>();
    if !state.get_signing_in() || state.get_cancelling() {
        return;
    }
    let Ok(url) = validate_verification_url(&state.get_verification_url()) else {
        state.set_message("Doğrulama bağlantısı açılamadı.".into());
        return;
    };
    let Some(meta) = meta() else {
        state.set_message(READY_ERROR.into());
        return;
    };
    state.set_message("".into());
    let weak = ui.as_weak();
    meta.spawn(async move {
        if !tokio::task::spawn_blocking(move || launch_browser(&url))
            .await
            .unwrap_or(false)
        {
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let state = ui.global::<AccountState>();
                if !state.get_verification_url().is_empty() {
                    state.set_message("Varsayılan tarayıcı açılamadı.".into());
                }
            });
        }
    });
}

#[cfg(windows)]
fn launch_browser(url: &str) -> bool {
    use std::ptr::null;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let operation: Vec<_> = "open".encode_utf16().chain([0]).collect();
    let url: Vec<_> = url.encode_utf16().chain([0]).collect();
    // Diziler çağrı boyunca geçerli UTF-16 C dizeleridir; diğer argümanlar isteğe bağlı.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            url.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        ) as isize
            > 32
    }
}

#[cfg(not(windows))]
fn launch_browser(url: &str) -> bool {
    use std::process::{Command, Stdio};

    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(opener)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn sign_out(ui: &AppWindow, store: Sender<StoreJob>) {
    let state = ui.global::<AccountState>();
    if !state.get_signed_in()
        || state.get_signing_out()
        || ui.global::<AccountLibraryState>().get_open()
    {
        return;
    }
    let Some(meta) = meta() else {
        state.set_message(READY_ERROR.into());
        return;
    };
    state.set_signing_out(true);
    state.set_message("".into());
    let weak = ui.as_weak();
    let yt = meta.yt.clone();
    meta.spawn(async move {
        let signed_out = yt.logout().await.is_ok();
        let caps = yt.capabilities();
        let (done, wait) = oneshot::channel();
        let _ = store.send(Box::new(move |st| {
            let _ = done.send(st.cache_clear().is_ok());
        }));
        let cache_cleared = wait.await.unwrap_or(false);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            set_caps(&ui, caps);
            let state = ui.global::<AccountState>();
            state.set_signing_out(false);
            let message = if !signed_out {
                "Güvenli depodaki oturum silinemedi."
            } else if !cache_cleared {
                "Oturum kapandı. Önbellek temizlenemedi."
            } else {
                ""
            };
            state.set_message(message.into());
        });
    });
}

fn load_library(ui: &AppWindow, cancel: &Cancel, cache: &LikedCache) {
    let dialog = ui.global::<AccountLibraryState>();
    if !dialog.get_open() || dialog.get_phase() != AccountLibraryPhase::Idle {
        return;
    }
    clear_dialog(&dialog);
    *cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
    dialog.set_retry(false);
    let Some(meta) = meta() else {
        dialog.set_message(READY_ERROR.into());
        dialog.set_retry(true);
        return;
    };
    let caps = meta.yt.capabilities();
    if !caps.library && !caps.authenticated_playback {
        dialog.set_message(LIBRARY_REQUIRED.into());
        return;
    }
    let cookie_library = caps.library;
    dialog.set_message("Kitaplık okunuyor…".into());
    dialog.set_phase(AccountLibraryPhase::Loading);
    let stop = cancel.start();
    let weak = ui.as_weak();
    let yt = meta.yt.clone();
    let cache = cache.clone();
    meta.spawn(async move {
        let progress_ui = weak.clone();
        let work = async {
            let (lists, note) =
                match profile_sync::with_backoff(profile_sync::RATE_BACKOFF, || async {
                    if cookie_library {
                        yt.library_playlists().await.map(|lists| (lists, None))
                    } else {
                        yt.tv_account_library_playlists().await
                    }
                })
                .await
                {
                    Ok(found) => found,
                    Err(e) if !cookie_library && e.kind == ErrorKind::NotFound => (
                        vec![],
                        Some("YouTube TV kitaplığında aktarılabilecek çalma listesi bulunamadı."),
                    ),
                    Err(e) => return Err(e),
                };
            let _ = progress_ui.upgrade_in_event_loop(|ui| {
                let dialog = ui.global::<AccountLibraryState>();
                if dialog.get_phase() == AccountLibraryPhase::Loading {
                    dialog.set_message("Beğenilenler okunuyor…".into());
                }
            });
            let count_ui = progress_ui.clone();
            let liked = profile_sync::fetch_liked(&*yt, profile_sync::RATE_BACKOFF, move |n| {
                let _ = count_ui.upgrade_in_event_loop(move |ui| {
                    let dialog = ui.global::<AccountLibraryState>();
                    if dialog.get_phase() == AccountLibraryPhase::Loading {
                        dialog.set_message(format!("Beğenilenler okunuyor… {n} şarkı").into());
                    }
                });
            })
            .await;
            match liked {
                Ok(liked) => Ok((lists, note, Some(liked))),
                Err(e) if e.kind == ErrorKind::Auth => Err(e),
                Err(_) => Ok((lists, note, None)),
            }
        };
        let result = tokio::select! {
            biased;
            _ = stop => None,
            result = work => Some(result),
        };
        let caps = yt.capabilities();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let dialog = ui.global::<AccountLibraryState>();
            set_caps(&ui, caps);
            let (rows, message, retry) = if dialog.get_phase() == AccountLibraryPhase::Cancelling {
                (vec![], "Kitaplık okuma iptal edildi.", true)
            } else {
                match result {
                    Some(Ok((lists, note, liked))) => {
                        let rows = library_rows(lists);
                        let liked_count = liked.as_ref().map(|l| l.tracks.len());
                        let message = if liked.is_none() {
                            "Beğenilenler okunamadı. Çalma listelerini yine aktarabilirsin."
                        } else if rows.is_empty() && liked_count == Some(0) {
                            "Hesabında aktarılabilecek bir şey bulunamadı."
                        } else {
                            note.unwrap_or("")
                        };
                        if let Some(liked) = liked {
                            dialog.set_liked_count(
                                i32::try_from(liked.tracks.len()).unwrap_or(i32::MAX),
                            );
                            dialog.set_liked_checked(!liked.tracks.is_empty());
                            *cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(liked);
                        }
                        (rows, message, liked_count.is_none())
                    }
                    Some(Err(e)) if e.kind == ErrorKind::Auth => {
                        (vec![], LIBRARY_SESSION_ERROR, false)
                    }
                    Some(Err(e)) => (
                        vec![],
                        account_error(e.kind, "Çalma listeleri alınamadı."),
                        true,
                    ),
                    None => (vec![], "Kitaplık okuma iptal edildi.", true),
                }
            };
            dialog.set_rows(ModelRc::new(VecModel::from(rows)));
            refresh_selected(&dialog);
            dialog.set_retry(retry);
            dialog.set_message(message.into());
            dialog.set_phase(AccountLibraryPhase::Idle);
        });
    });
}

fn refresh_selected(dialog: &AccountLibraryState) {
    let rows = dialog.get_rows();
    let n = (0..rows.row_count())
        .filter(|&i| rows.row_data(i).is_some_and(|r| r.checked))
        .count();
    dialog.set_selected_lists(i32::try_from(n).unwrap_or(i32::MAX));
}

fn toggle_row(ui: &AppWindow, index: i32) {
    let dialog = ui.global::<AccountLibraryState>();
    if dialog.get_phase() != AccountLibraryPhase::Idle {
        return;
    }
    let Ok(index) = usize::try_from(index) else {
        return;
    };
    let rows = dialog.get_rows();
    if let Some(mut row) = rows.row_data(index) {
        row.checked = !row.checked;
        rows.set_row_data(index, row);
        refresh_selected(&dialog);
    }
}

/// "Aktar": seçili çalma listelerini okur, beğenilenlerle birlikte yerel kitaplığa katar.
fn start_import(ui: &AppWindow, cancel: &Cancel, cache: &LikedCache, store: Sender<StoreJob>) {
    let dialog = ui.global::<AccountLibraryState>();
    if !dialog.get_open() || dialog.get_phase() != AccountLibraryPhase::Idle {
        return;
    }
    let liked = if dialog.get_liked_checked() && dialog.get_liked_count() >= 0 {
        cache.lock().unwrap_or_else(|e| e.into_inner()).clone()
    } else {
        None
    };
    let rows = dialog.get_rows();
    let selected: Vec<(String, String)> = (0..rows.row_count())
        .filter_map(|i| rows.row_data(i))
        .filter(|r| r.checked)
        .map(|r| (r.id.to_string(), r.title.to_string()))
        .collect();
    if liked.is_none() && selected.is_empty() {
        dialog.set_message("Aktarılacak bir şey seçilmedi.".into());
        return;
    }
    let Some(meta) = meta() else {
        dialog.set_message(READY_ERROR.into());
        return;
    };
    dialog.set_message(
        if selected.is_empty() {
            "Beğenilenler kaydediliyor…"
        } else {
            "Çalma listeleri alınıyor…"
        }
        .into(),
    );
    dialog.set_phase(AccountLibraryPhase::Fetching);
    let stop = cancel.start();
    let weak = ui.as_weak();
    let yt = meta.yt.clone();
    let want_lists = !selected.is_empty();
    let want_liked = liked.is_some();
    meta.spawn(async move {
        let step_ui = weak.clone();
        let step = move |index: usize, total: usize, n: usize| {
            let _ = step_ui.upgrade_in_event_loop(move |ui| {
                let dialog = ui.global::<AccountLibraryState>();
                if dialog.get_phase() == AccountLibraryPhase::Fetching {
                    let text = if n == 0 {
                        format!("Liste {}/{total} alınıyor…", index + 1)
                    } else {
                        format!("Liste {}/{total}: {n} şarkı alındı…", index + 1)
                    };
                    dialog.set_message(text.into());
                }
            });
        };
        let fetched = tokio::select! {
            biased;
            _ = stop => None,
            result = profile_sync::fetch_lists(
                &*yt,
                &selected,
                profile_sync::LIST_PACE,
                profile_sync::RATE_BACKOFF,
                step,
            ) => Some(result),
        };
        let caps = yt.capabilities();
        let outcome = match fetched {
            Some(Ok(lists)) => {
                let _ = weak.upgrade_in_event_loop(|ui| {
                    let dialog = ui.global::<AccountLibraryState>();
                    dialog.set_message("Kaydediliyor…".into());
                    dialog.set_phase(AccountLibraryPhase::Saving);
                });
                Some(save_profile(&store, liked, lists).await)
            }
            Some(Err(e)) => Some(Err(Some(e.kind))),
            None => None,
        };
        let _ = weak.upgrade_in_event_loop(move |ui| {
            set_caps(&ui, caps);
            let dialog = ui.global::<AccountLibraryState>();
            match outcome {
                Some(Ok(summary)) => {
                    with_pages(|p| p.reload_library_and_sidebar());
                    let message = summary.message(want_liked, want_lists);
                    with_shell(|sh| sh.show_toast(&message));
                    finish_import(&ui, &message);
                }
                Some(Err(Some(ErrorKind::Auth))) => {
                    clear_dialog(&dialog);
                    dialog.set_retry(false);
                    finish_import(&ui, LIBRARY_SESSION_ERROR);
                }
                Some(Err(Some(kind))) => {
                    finish_import(&ui, account_error(kind, "Çalma listeleri alınamadı."));
                }
                Some(Err(None)) => finish_import(&ui, "Aktarım kaydedilemedi. Tekrar dene."),
                None => finish_import(&ui, "Aktarım iptal edildi."),
            }
        });
    });
}

fn finish_import(ui: &AppWindow, message: &str) {
    let dialog = ui.global::<AccountLibraryState>();
    dialog.set_message(message.into());
    dialog.set_phase(AccountLibraryPhase::Idle);
}

async fn save_profile(
    store: &Sender<StoreJob>,
    liked: Option<Fetched>,
    lists: ListsFetch,
) -> Result<profile_sync::Summary, Option<ErrorKind>> {
    let (done, wait) = oneshot::channel();
    store
        .send(Box::new(move |st| {
            let _ = done.send(profile_sync::apply(st, liked.as_ref(), &lists).ok());
        }))
        .map_err(|_| None)?;
    wait.await.ok().flatten().ok_or(None)
}

fn account_error(kind: ErrorKind, fallback: &'static str) -> &'static str {
    match kind {
        ErrorKind::Network | ErrorKind::Timeout => "Bağlantı kurulamadı. Tekrar dene.",
        ErrorKind::RateLimited => "Çok fazla istek gönderildi. Biraz sonra tekrar dene.",
        _ => fallback,
    }
}

fn library_rows(lists: Vec<PlaylistSummary>) -> Vec<AccountLibraryRow> {
    // Beğenilenler ayrı satırdır; listeler arasında ikinci kez görünmez.
    let mut seen: HashSet<String> = LIKED_IDS.iter().map(|id| (*id).to_owned()).collect();
    lists
        .into_iter()
        .filter_map(|p| {
            if p.id.is_empty() || !seen.insert(p.id.clone()) {
                return None;
            }
            Some(AccountLibraryRow {
                id: p.id.into(),
                title: playlist_name(&p.title).into(),
                detail: p
                    .track_count
                    .map(|n| format!("{n} şarkı"))
                    .unwrap_or_default()
                    .into(),
                checked: true,
            })
        })
        .collect()
}

fn playlist_name(title: &str) -> String {
    let cleaned = safe_text(title, usize::MAX);
    let title = cleaned.trim();
    if title.is_empty() {
        "YouTube Music listesi".into()
    } else {
        title.chars().take(DISPLAY_MAX_CHARS).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_dialog_never_opens_over_another_modal() {
        assert!(may_open_library(true, false, false));
        assert!(!may_open_library(false, false, false));
        assert!(!may_open_library(true, true, false));
        assert!(!may_open_library(true, false, true));
    }

    #[test]
    fn names_strip_bidi_and_cap_length() {
        let title = format!(" \u{202e}{} ", "ş".repeat(301));
        assert_eq!(playlist_name(&title), "ş".repeat(300));
        assert_eq!(playlist_name(" \u{2069} "), "YouTube Music listesi");
    }

    #[test]
    fn library_rows_leave_liked_out_and_start_selected() {
        let list = |id: &str, track_count| PlaylistSummary {
            provider: "ytmusic".into(),
            id: id.into(),
            title: " \u{202e}Konser ".into(),
            owner: None,
            thumbnails: vec![],
            track_count,
        };
        let rows = library_rows(vec![
            list("LM", None),
            list("LL", Some(4)),
            list("PL1", Some(0)),
            list("PL1", Some(7)),
            list("PL2", None),
        ]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "PL1");
        assert_eq!(rows[0].title, "Konser");
        assert_eq!(rows[0].detail, "0 şarkı");
        assert!(rows[0].checked && rows[1].checked);
        assert!(rows[1].detail.is_empty());
    }
}
