use flowy_app::{AppWindow, SettingsState, bridge::post, i18n::t};
use slint::ComponentHandle;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

fn entry() -> Option<(PathBuf, String)> {
    if std::env::var_os("FLOWY_DATA_DIR").is_some() || option_env!("FLOWY_DENEME").is_some() {
        return None;
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
    let exe = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())?;
    if !config.is_absolute() || !exe.is_absolute() || !exe.is_file() {
        return None;
    }
    let path = exe.to_str()?;
    if path.chars().any(char::is_control) {
        return None;
    }
    // Desktop Entry: önce Exec argümanının, sonra anahtar değerinin kaçışları.
    let exec = path
        .replace('\\', "\\\\\\\\")
        .replace('"', "\\\\\"")
        .replace('$', "\\\\$")
        .replace('%', "%%");
    let exec = exec.replace(char::from(96), "\\\\\x60");
    let body = format!(
        "[Desktop Entry]\nType=Application\nName=Flowy\nExec=\"{exec}\"\nIcon=flowy\nTerminal=false\n"
    );
    Some((config.join("autostart/flowy.desktop"), body))
}

fn set(path: &Path, body: &str, enabled: bool) -> std::io::Result<()> {
    if !enabled {
        return match fs::remove_file(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        };
    }
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(body.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

pub fn bind(ui: &AppWindow) {
    let Some((path, body)) = entry() else { return };
    let settings = ui.global::<SettingsState>();
    settings.set_startup_supported(true);
    settings.set_startup(fs::read_to_string(&path).is_ok_and(|s| s == body));
    let weak = ui.as_weak();
    settings.on_set_startup(move |on| {
        if set(&path, &body, on).is_err() {
            post(|sh| sh.show_toast(t("Başlangıç ayarı değiştirilemedi")));
            return;
        }
        if let Some(ui) = weak.upgrade() {
            ui.global::<SettingsState>().set_startup(on);
        }
    });
}
