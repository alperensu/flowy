//! Windows kabuğu ile oynatma denetleyicisi arasındaki bağlantı.

mod game;
mod media_controls;
mod placement;
mod region;
mod shell;
mod single;
mod spotify;
mod startup;
mod taskbar;

use std::cell::RefCell;
use std::path::PathBuf;

use crossbeam_channel::Sender;
use flowy_app::{AppWindow, SettingsState, StoreJob, keys, warn, window::win32_hwnd};
use flowy_audio::PlaybackState;
use flowy_core::{AppCommand, ControllerHandle, CoreEvent, NowPlaying, track_key};
use flowy_store::Store;
use slint::ComponentHandle;

use media_controls::{Apartment, MediaControls};
use shell::Shell;
use taskbar::Taskbar;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Buttons {
    #[default]
    Disabled,
    Play,
    Pause,
}

impl Buttons {
    fn for_playback(has_track: bool, state: PlaybackState) -> Self {
        match (has_track, state) {
            (false, _) => Self::Disabled,
            (true, PlaybackState::Playing) => Self::Pause,
            (true, _) => Self::Play,
        }
    }
}

#[derive(Clone, Copy)]
enum Action {
    Play,
    Pause,
    Toggle,
    Previous,
    Next,
    Seek(u64),
}

#[derive(Default)]
struct Integration {
    media: Option<MediaControls>,
    media_enabled: bool,
    taskbar: Option<Taskbar>,
    shell: Option<Shell>,
    persist: Option<Sender<StoreJob>>,
    spotify_dismissed: bool,
    handle: Option<ControllerHandle>,
    now: Option<NowPlaying>,
    position: u64,
    duration: Option<u64>,
    images: PathBuf,
    /// Tepsi ipucunda " · Oyun modu" eki.
    game_suffix: bool,
    // WinRT/COM nesnelerinden sonra bırakılır.
    apartment: Option<Apartment>,
}

thread_local! {
    static INTEGRATION: RefCell<Option<Integration>> = const { RefCell::new(None) };
}

fn with_integration(f: impl FnOnce(&mut Integration)) {
    INTEGRATION.with_borrow_mut(|slot| {
        if let Some(integration) = slot {
            f(integration);
        }
    });
}

/// Ayarları okur (tepsiye küçült, genel kısayollar) ve entegrasyonu hazırlar.
pub(super) fn prepare(images: PathBuf, store: &Store, tx: &Sender<StoreJob>) {
    flowy_app::window::set_close_to_tray(store.get(keys::CLOSE_TO_TRAY).unwrap_or(false));
    flowy_app::window::set_global_hotkeys(store.get(keys::GLOBAL_HOTKEYS).unwrap_or(false));
    flowy_app::pages::share_file::set_export_enabled(
        store.get(keys::SHARE_FILE_EXPORT).unwrap_or(false),
    );
    shell::set_notice_shown(store.get(keys::TRAY_NOTICE_SHOWN).unwrap_or(false));
    flowy_app::window::set_hotkeys_listener(Box::new(|on| {
        with_integration(|integration| {
            if let Some(shell) = &mut integration.shell {
                shell.set_hotkeys(on);
            }
        });
    }));
    INTEGRATION.with_borrow_mut(|slot| {
        *slot = Some(Integration {
            images,
            media_enabled: store.get(keys::MEDIA_CONTROLS).unwrap_or(true),
            persist: Some(tx.clone()),
            spotify_dismissed: store.get(keys::SPOTIFY_IMPORT_DISMISSED).unwrap_or(false),
            ..Integration::default()
        });
    });
}

/// Tek örnek kilidi. `false` dönerse ilk örnek öne getirildi, bu süreç çıkmalı.
pub(super) fn single_instance(
    data_dir_override: bool,
    link: Option<&flowy_integrations::deep_link::DeepLink>,
) -> bool {
    !single::enforce(data_dir_override) || single::acquire(link)
}

pub(super) use shell::show_main_window;
pub(super) use single::{register_portable_protocol, sync_discord_launch};
/// `--yeniden-baslat <pid>` ile açılan süreç: eski sürecin bitmesini bekler, sonra tek örnek
/// kilidini yeniden deneyerek alır. Devir başarısızsa çağıran açılışı durdurur.
pub(super) fn handover_after_restart(
    old_pid: u32,
    data_dir_override: bool,
    link: Option<&flowy_integrations::deep_link::DeepLink>,
) -> bool {
    let r = flowy_app::restart::handover(
        |t| single::wait_for_process_exit(old_pid, t),
        || !single::enforce(data_dir_override) || single::try_acquire_quiet(),
        std::thread::sleep,
    );
    if r.locked {
        return true;
    }
    if !r.old_exited {
        warn("yeniden başlatma: eski süreç 10 sn içinde kapanmadı");
    } else {
        warn("yeniden başlatma: tek örnek kilidi alınamadı");
    }
    // Sessizce çıkma: var olan örneği öne getir (ona haber verir) ve çık; kilit bu arada
    // boşaldıysa normal açılışa devam et.
    single_instance(data_dir_override, link)
}

/// Özel başlık çubuğunun kapat düğmesi: pencereye WM_CLOSE gönderir, böylece tepsiye küçültme
/// politikası sistem kapatmasıyla aynı yoldan uygulanır. Gönderilemezse `false` döner.
pub(super) fn request_close(window: &slint::Window) -> bool {
    let Some(hwnd) = win32_hwnd(window) else {
        return false;
    };
    shell::post_close(hwnd)
}

/// Gösterimden önce kayıtlı pencere konumunu/boyutunu uygular.
pub(super) fn restore_window(window: &slint::Window, store: &Store) {
    placement::restore(window, store);
}

/// Çıkışta pencere konumunu/boyutunu kaydeder.
pub(super) fn save_window(store: &Store) {
    placement::save(store);
}

fn persist_bool(tx: &Sender<StoreJob>, key: &'static str, value: bool) {
    let _ = tx.send(Box::new(move |st: &Store| {
        if let Err(e) = st.set(key, &value) {
            warn(format!("ayar kaydedilemedi ({key}): {e:#}"));
        }
    }));
}

pub(super) fn bind_settings(ui: &AppWindow, isolated_data: bool) {
    let settings = ui.global::<SettingsState>();
    let installed = !isolated_data
        && flowy_update::InstallKind::detect() == flowy_update::InstallKind::Installed;
    settings.set_startup_supported(installed);
    if installed {
        settings.set_startup(startup::enabled());
        let weak = ui.as_weak();
        settings.on_set_startup(move |enabled| {
            if let Err(err) = startup::set(enabled) {
                warn(format!("Windows başlangıç ayarı değiştirilemedi: {err}"));
                flowy_app::bridge::post(|sh| {
                    sh.show_toast("Windows başlangıç ayarı değiştirilemedi")
                });
            }
            if let Some(ui) = weak.upgrade() {
                ui.global::<SettingsState>().set_startup(startup::enabled());
            }
        });
    }
    with_integration(|integration| settings.set_media_controls(integration.media_enabled));
    let weak = ui.as_weak();
    settings.on_set_media_controls(move |on| {
        with_integration(|integration| {
            if integration.media.is_none() {
                return;
            }
            integration.media_enabled = on;
            integration.publish_now();
            if let Some(tx) = &integration.persist {
                persist_bool(tx, keys::MEDIA_CONTROLS, on);
            }
            if let Some(ui) = weak.upgrade() {
                ui.global::<SettingsState>().set_media_controls(on);
            }
        });
    });
}

pub(super) fn attach(ui: &AppWindow) {
    let Some(hwnd) = win32_hwnd(ui.window()) else {
        warn("Windows medya denetimleri için pencere bulunamadı");
        return;
    };
    with_integration(|integration| {
        let mut shell = Shell::new(hwnd);
        if shell.is_subclassed() {
            spotify::install(ui, hwnd.0, integration.spotify_dismissed);
        }
        shell.set_hotkeys(flowy_app::window::global_hotkeys());
        integration.shell = Some(shell);
        match Apartment::enter() {
            Ok(apartment) => integration.apartment = Some(apartment),
            Err(e) => {
                warn(format!("Windows medya altyapısı başlatılamadı: {e}"));
                return;
            }
        }
        match MediaControls::new(hwnd) {
            Ok(media) => {
                integration.media = Some(media);
                ui.global::<SettingsState>()
                    .set_media_controls_supported(true);
            }
            Err(e) => warn(format!("Windows medya denetimleri başlatılamadı: {e}")),
        }
        match Taskbar::new(hwnd) {
            Ok(taskbar) => integration.taskbar = Some(taskbar),
            Err(e) => warn(format!("görev çubuğu denetimleri başlatılamadı: {e}")),
        }
        integration.publish_now();
        integration.refresh_taskbar();
    });
    game::start();
}

/// Oyun modu tepsi ipucu ekini açar/kapatır.
fn set_tray_game_suffix(on: bool) {
    with_integration(|integration| {
        integration.game_suffix = on;
        integration.publish_tooltip();
    });
}

pub(super) fn shutdown() {
    spotify::uninstall();
    game::stop();
    let integration = INTEGRATION.with_borrow_mut(Option::take);
    drop(integration);
}

pub(super) fn set_handle(handle: ControllerHandle) {
    with_integration(|integration| integration.handle = Some(handle));
}

pub(super) fn apply(event: &CoreEvent) {
    with_integration(|integration| match event {
        CoreEvent::NowPlaying(now) => integration.on_now(now),
        CoreEvent::Position { ms, duration_ms } => {
            integration.position = *ms;
            if duration_ms.is_some() {
                integration.duration = *duration_ms;
            }
            integration.publish_timeline(false);
        }
        _ => {}
    });
}

fn post_action(action: Action) {
    let _ = slint::invoke_from_event_loop(move || {
        with_integration(|integration| integration.command(action));
    });
}

fn post_taskbar_refresh(recreate: bool) {
    let _ = slint::invoke_from_event_loop(move || {
        with_integration(|integration| {
            if recreate {
                integration.recreate_taskbar();
            }
            integration.refresh_taskbar();
        });
    });
}

fn post_taskbar_reassert() {
    let _ = slint::invoke_from_event_loop(|| {
        with_integration(|integration| {
            let buttons = integration.buttons();
            if let Some(taskbar) = &mut integration.taskbar {
                taskbar.reassert(buttons);
            }
        });
    });
}

impl Integration {
    fn buttons(&self) -> Buttons {
        self.now.as_ref().map_or(Buttons::Disabled, |now| {
            Buttons::for_playback(now.track.is_some(), now.state)
        })
    }

    fn tray_state(&self) -> (bool, bool) {
        let playing = self.buttons() == Buttons::Pause;
        (playing, self.buttons() != Buttons::Disabled)
    }

    fn readd_tray(&mut self) {
        if let Some(shell) = &mut self.shell {
            shell.readd_tray();
        }
    }

    fn publish_tooltip(&mut self) {
        let tip = match self.now.as_ref().and_then(|n| n.track.as_ref()) {
            Some(t) => {
                let artists: Vec<&str> = t.artists.iter().map(|a| a.name.as_str()).collect();
                flowy_app::window::tray_tooltip(&artists, &t.title)
            }
            None => "Flowy".to_string(),
        };
        let tip = if self.game_suffix {
            flowy_app::window::tray_tooltip_with_suffix(&tip, flowy_app::game::TRAY_SUFFIX)
        } else {
            tip
        };
        if let Some(shell) = &mut self.shell {
            shell.set_tooltip(&tip);
        }
    }

    fn command(&self, action: Action) {
        let Some(handle) = &self.handle else { return };
        let buttons = self.buttons();
        if buttons == Buttons::Disabled {
            return;
        }
        let command = match action {
            Action::Play if buttons == Buttons::Play => AppCommand::TogglePlay,
            Action::Pause if buttons == Buttons::Pause => AppCommand::TogglePlay,
            Action::Play | Action::Pause => return,
            Action::Toggle => AppCommand::TogglePlay,
            Action::Previous => AppCommand::Prev,
            Action::Next => AppCommand::Next,
            Action::Seek(ms) => {
                let Some(duration) = self.duration else {
                    return;
                };
                AppCommand::Seek(ms.min(duration))
            }
        };
        if flowy_app::listen_together::guest_blocks(&command) {
            return;
        }
        handle.send(command);
    }

    fn on_now(&mut self, now: &NowPlaying) {
        let before = self.now.as_ref();
        let old_track = before.and_then(|n| n.track.as_ref());
        let track_changed = old_track.map(track_key) != now.track.as_ref().map(track_key);
        let metadata_changed = old_track != now.track.as_ref();
        let status_changed = before.is_none_or(|n| n.state != now.state);
        if track_changed {
            self.position = 0;
            self.duration = now.track.as_ref().and_then(|t| t.duration_ms);
        }
        if metadata_changed || status_changed {
            let before_buttons = self.buttons();
            self.now = Some(now.clone());
            self.publish_now();
            self.publish_tooltip();
            if before_buttons != self.buttons() || track_changed {
                if track_changed && let Some(taskbar) = &mut self.taskbar {
                    taskbar.mark_stale();
                }
                self.refresh_taskbar();
            }
        }
    }

    fn publish_now(&mut self) {
        if let Some(media) = &mut self.media {
            let now = if self.media_enabled {
                self.now.as_ref()
            } else {
                None
            };
            media.publish(now, &self.images);
        }
        self.publish_timeline(true);
    }

    fn publish_timeline(&mut self, force: bool) {
        if !self.media_enabled {
            return;
        }
        let Some(media) = &mut self.media else { return };
        let Some(now) = &self.now else { return };
        media.timeline(
            self.position,
            self.duration,
            now.state == PlaybackState::Playing,
            force,
        );
    }

    fn recreate_taskbar(&mut self) {
        if let Some(taskbar) = &mut self.taskbar
            && let Err(e) = taskbar.recreate()
        {
            warn(format!("görev çubuğu nesnesi yeniden oluşturulamadı: {e}"));
        }
    }

    fn refresh_taskbar(&mut self) {
        let buttons = self.buttons();
        if let Some(taskbar) = &mut self.taskbar {
            taskbar.refresh(buttons);
        }
    }
}

/// Windows bölge ayarındaki ülkenin kodu ("TR"); okunamazsa `None`.
pub(super) fn user_country() -> Option<String> {
    region::user_country()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taskbar_buttons_follow_current_track_and_state() {
        assert_eq!(
            Buttons::for_playback(false, PlaybackState::Stopped),
            Buttons::Disabled
        );
        assert_eq!(
            Buttons::for_playback(true, PlaybackState::Stopped),
            Buttons::Play
        );
        assert_eq!(
            Buttons::for_playback(true, PlaybackState::Paused),
            Buttons::Play
        );
        assert_eq!(
            Buttons::for_playback(true, PlaybackState::Playing),
            Buttons::Pause
        );
    }
}
