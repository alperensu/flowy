//! Ayarlardaki YouTube oturumu ve hesaptan yerel listeye aktarma.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use crossbeam_channel::Sender;
use flowy_core::track_key;
use flowy_plugin_api::{ErrorKind, PlaylistSummary, Track};
use flowy_store::Store;
use flowy_ytmusic::auth::validate_verification_url;
use flowy_ytmusic::{AccountCaps, FullPlaylist};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use tokio::sync::oneshot;

use crate::bridge::with_shell;
use crate::meta::Meta;
use crate::{
    AccountLibraryPhase, AccountLibraryRow, AccountLibraryState, AccountState, AppWindow,
    DialogState, ImportState, MenuState, PaletteState, StoreJob,
};

use super::controller::with_pages;
use super::{DISPLAY_MAX_CHARS, safe_text};

/// The library dialog opens only for a signed-in user, once, and never on top of another modal.
fn may_open_library(signed_in: bool, already_open: bool, other_modal: bool) -> bool {
    signed_in && !already_open && !other_modal
}

const READY_ERROR: &str = "YouTube Music henüz hazır değil. Biraz sonra tekrar dene.";
const LIBRARY_REQUIRED: &str = "Listelerini görmek için YouTube hesabına giriş yap.";
const LIBRARY_SESSION_ERROR: &str =
    "YouTube oturumu doğrulanamadı. Yeniden giriş yapıp tekrar dene.";
const LIKED_ID: &str = "LM";
const LIKED_TITLE: &str = "Beğendiğin şarkılar";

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
        load_library(&ui, &cancel);
    });
    let weak = ui.as_weak();
    let cancel = library_cancel.clone();
    library.on_reload(move || {
        if let Some(ui) = weak.upgrade() {
            load_library(&ui, &cancel);
        }
    });
    let weak = ui.as_weak();
    let cancel = library_cancel.clone();
    library.on_import_row(move |index| {
        if let Some(ui) = weak.upgrade() {
            import_row(&ui, index, &cancel, store.clone());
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
            dialog.set_rows(ModelRc::default());
            dialog.set_open(false);
        }
    });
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
pub(crate) fn launch_browser(url: &str) -> bool {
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
pub(crate) fn launch_browser(url: &str) -> bool {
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

fn load_library(ui: &AppWindow, cancel: &Cancel) {
    let dialog = ui.global::<AccountLibraryState>();
    if !dialog.get_open() || dialog.get_phase() != AccountLibraryPhase::Idle {
        return;
    }
    dialog.set_rows(ModelRc::default());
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
    meta.spawn(async move {
        let result = tokio::select! {
            biased;
            _ = stop => None,
            result = async {
                if cookie_library {
                    yt.library_playlists().await.map(|lists| (lists, None))
                } else {
                    yt.tv_account_library_playlists().await
                }
            } => Some(result),
        };
        let caps = yt.capabilities();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let dialog = ui.global::<AccountLibraryState>();
            set_caps(&ui, caps);
            let (rows, message, retry) = if dialog.get_phase() == AccountLibraryPhase::Cancelling {
                (vec![], "Kitaplık okuma iptal edildi.", true)
            } else {
                match result {
                    Some(Ok((lists, truncated))) => (
                        library_rows(lists, cookie_library),
                        truncated.unwrap_or(""),
                        false,
                    ),
                    Some(Err(e)) if e.kind == ErrorKind::Auth => {
                        (vec![], LIBRARY_SESSION_ERROR, false)
                    }
                    Some(Err(e)) if !cookie_library && e.kind == ErrorKind::NotFound => (
                        library_rows(vec![], false),
                        "YouTube TV kitaplığında aktarılabilecek çalma listesi bulunamadı.",
                        true,
                    ),
                    Some(Err(e)) => (
                        library_rows(vec![], cookie_library),
                        account_error(e.kind, "Çalma listeleri alınamadı."),
                        true,
                    ),
                    None => (vec![], "Kitaplık okuma iptal edildi.", true),
                }
            };
            dialog.set_rows(ModelRc::new(VecModel::from(rows)));
            dialog.set_retry(retry);
            dialog.set_message(message.into());
            dialog.set_phase(AccountLibraryPhase::Idle);
        });
    });
}

fn import_row(ui: &AppWindow, index: i32, cancel: &Cancel, store: Sender<StoreJob>) {
    let dialog = ui.global::<AccountLibraryState>();
    if !dialog.get_open() || dialog.get_phase() != AccountLibraryPhase::Idle {
        return;
    }
    let Ok(index) = usize::try_from(index) else {
        return;
    };
    let Some(row) = dialog.get_rows().row_data(index) else {
        return;
    };
    let Some(meta) = meta() else {
        dialog.set_message(READY_ERROR.into());
        return;
    };
    let cookie_library = meta.yt.capabilities().library;
    let item_label = if cookie_library { "şarkı" } else { "öğe" };
    dialog.set_message(
        if cookie_library {
            "Şarkılar alınıyor…"
        } else {
            "Liste içeriği alınıyor…"
        }
        .into(),
    );
    dialog.set_phase(AccountLibraryPhase::Fetching);
    let stop = cancel.start();
    let weak = ui.as_weak();
    let yt = meta.yt.clone();
    let id = row.id.to_string();
    let title = row.title.to_string();
    meta.spawn(async move {
        let progress_ui = weak.clone();
        let progress = move |n| {
            let _ = progress_ui.upgrade_in_event_loop(move |ui| {
                let dialog = ui.global::<AccountLibraryState>();
                if dialog.get_phase() == AccountLibraryPhase::Fetching {
                    dialog.set_message(format!("{n} {item_label} alındı…").into());
                }
            });
        };
        let result = tokio::select! {
            biased;
            _ = stop => None,
            result = yt.account_playlist_full(&id, flowy_import::YOUTUBE_MAX_ITEMS, progress) => Some(result),
        };
        let caps = yt.capabilities();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            set_caps(&ui, caps);
            let dialog = ui.global::<AccountLibraryState>();
            if dialog.get_phase() == AccountLibraryPhase::Cancelling {
                finish_import(&ui, "Aktarım iptal edildi.");
                return;
            }
            match result {
                Some(Ok(full)) => {
                    let title = if id == LIKED_ID && full.playlist.summary.id == "LL" {
                        "Beğenilen videolar".to_owned()
                    } else {
                        title
                    };
                    save_import(&ui, title, full, store, item_label);
                }
                Some(Err(e)) if e.kind == ErrorKind::Auth => {
                    dialog.set_rows(ModelRc::default());
                    dialog.set_retry(false);
                    finish_import(&ui, LIBRARY_SESSION_ERROR);
                }
                Some(Err(e)) if !cookie_library && e.kind == ErrorKind::NotFound => {
                    finish_import(&ui, "YouTube TV bu listede aktarılabilecek içerik döndürmedi.");
                }
                Some(Err(e)) => finish_import(&ui, account_error(e.kind, "Liste içeriği alınamadı.")),
                None => finish_import(&ui, "Aktarım iptal edildi."),
            }
        });
    });
}

fn save_import(
    ui: &AppWindow,
    title: String,
    full: FullPlaylist,
    store: Sender<StoreJob>,
    item_label: &'static str,
) {
    if full.playlist.tracks.is_empty() {
        finish_import(ui, "Listede aktarılabilecek şarkı bulunamadı.");
        return;
    }
    let dialog = ui.global::<AccountLibraryState>();
    dialog.set_message("Liste kaydediliyor…".into());
    dialog.set_phase(AccountLibraryPhase::Saving);
    let weak = ui.as_weak();
    let job = move |st: &Store| {
        let mut tracks = full.playlist.tracks;
        dedupe_tracks(&mut tracks);
        let n = tracks.len();
        let result = save_playlist(st, &title, &tracks);
        let _ = weak.upgrade_in_event_loop(move |ui| match result {
            Ok(name) => {
                with_pages(|p| p.reload_library_and_sidebar());
                with_shell(|sh| {
                    sh.show_toast(&format!("“{name}” listesi oluşturuldu ({n} {item_label})"))
                });
                finish_import(
                    &ui,
                    if full.complete {
                        ""
                    } else {
                        "Listenin alınabilen kısmı aktarıldı."
                    },
                );
            }
            Err(_) => finish_import(&ui, "Liste kaydedilemedi. Tekrar dene."),
        });
    };
    if store.send(Box::new(job)).is_err() {
        finish_import(ui, "Liste kaydedilemedi. Tekrar dene.");
    }
}

fn finish_import(ui: &AppWindow, message: &str) {
    let dialog = ui.global::<AccountLibraryState>();
    dialog.set_message(message.into());
    dialog.set_phase(AccountLibraryPhase::Idle);
}

fn save_playlist(st: &Store, title: &str, tracks: &[Track]) -> anyhow::Result<String> {
    let existing = st.playlists()?.into_iter().map(|p| p.name).collect();
    let name = unique_name(title, &existing);
    let id = st.create_playlist(&name, None)?;
    if let Err(e) = st.add_to_playlist(id, tracks) {
        st.delete_playlist(id)?;
        return Err(e);
    }
    Ok(name)
}

fn account_error(kind: ErrorKind, fallback: &'static str) -> &'static str {
    match kind {
        ErrorKind::Network | ErrorKind::Timeout => "Bağlantı kurulamadı. Tekrar dene.",
        ErrorKind::RateLimited => "Çok fazla istek gönderildi. Biraz sonra tekrar dene.",
        _ => fallback,
    }
}

fn library_rows(lists: Vec<PlaylistSummary>, cookie_library: bool) -> Vec<AccountLibraryRow> {
    let mut seen = HashSet::from([LIKED_ID.to_string()]);
    if !cookie_library {
        seen.insert("LL".to_string());
    }
    let item_label = if cookie_library { "şarkı" } else { "öğe" };
    let liked = AccountLibraryRow {
        id: LIKED_ID.into(),
        title: if cookie_library {
            LIKED_TITLE
        } else {
            "Beğenilenler"
        }
        .into(),
        detail: "".into(),
    };
    std::iter::once(liked)
        .chain(lists.into_iter().filter_map(|p| {
            if p.id.is_empty() || !seen.insert(p.id.clone()) {
                return None;
            }
            Some(AccountLibraryRow {
                id: p.id.into(),
                title: playlist_name(&p.title).into(),
                detail: p
                    .track_count
                    .map(|n| format!("{n} {item_label}"))
                    .unwrap_or_default()
                    .into(),
            })
        }))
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

fn unique_name(title: &str, existing: &HashSet<String>) -> String {
    let base = playlist_name(title);
    let mut name = base.clone();
    let mut number = 2;
    while existing.contains(&name) {
        let suffix = format!(" ({number})");
        let prefix: String = base
            .chars()
            .take(DISPLAY_MAX_CHARS - suffix.len())
            .collect();
        name = format!("{}{suffix}", prefix.trim_end());
        number += 1;
    }
    name
}

fn dedupe_tracks(tracks: &mut Vec<Track>) {
    let mut seen = HashSet::new();
    tracks.retain(|t| seen.insert(track_key(t)));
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
    fn names_strip_bidi_and_keep_suffix_inside_character_limit() {
        let title = format!(" \u{202e}{} ", "ş".repeat(301));
        let base = playlist_name(&title);
        assert_eq!(base, "ş".repeat(300));
        let second = unique_name(&title, &HashSet::from([base.clone()]));
        assert_eq!(second, format!("{} (2)", "ş".repeat(296)));
        let third = unique_name(&title, &HashSet::from([base, second]));
        assert_eq!(third, format!("{} (3)", "ş".repeat(296)));
        assert_eq!(playlist_name(" \u{2069} "), "YouTube Music listesi");
    }

    #[test]
    fn library_mapping_keeps_one_liked_row_and_known_counts() {
        let list = |id: &str, track_count| PlaylistSummary {
            provider: "ytmusic".into(),
            id: id.into(),
            title: " \u{202e}Konser ".into(),
            owner: None,
            thumbnails: vec![],
            track_count,
        };
        let rows = library_rows(
            vec![
                list("LM", None),
                list("PL1", Some(0)),
                list("PL1", Some(7)),
                list("PL2", None),
            ],
            true,
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].title, LIKED_TITLE);
        assert_eq!(rows[1].title, "Konser");
        assert_eq!(rows[1].detail, "0 şarkı");
        assert!(rows[2].detail.is_empty());
        let tv_rows = library_rows(vec![list("LL", Some(12)), list("PL1", Some(3))], false);
        assert_eq!(tv_rows.len(), 2);
        assert_eq!(tv_rows[0].title, "Beğenilenler");
        assert_eq!(tv_rows[1].detail, "3 öğe");
    }

    #[test]
    fn tracks_are_unique_by_provider_and_id_in_source_order() {
        let track = |provider: &str, id: &str, title: &str| Track {
            provider: provider.into(),
            id: id.into(),
            title: title.into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        };
        let first = track("ytmusic", "a", "İlk");
        let other = track("other", "a", "Başka");
        let last = track("ytmusic", "b", "Son");
        let mut tracks = vec![
            first.clone(),
            other.clone(),
            track("ytmusic", "a", "Tekrar"),
            last.clone(),
        ];
        dedupe_tracks(&mut tracks);
        assert_eq!(tracks, [first, other, last]);
    }
}
