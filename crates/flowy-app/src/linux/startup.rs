use flowy_app::{AppWindow, SettingsState, bridge::post, i18n::t};
use slint::ComponentHandle;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const PREFIX: &str = "[Desktop Entry]\nType=Application\nName=Flowy\nExec=\"";
const SUFFIX: &str = "\"\nIcon=flowy\nTerminal=false\n";

fn entry() -> Option<(PathBuf, PathBuf, bool)> {
    if std::env::var_os("FLOWY_DATA_DIR").is_some() || option_env!("FLOWY_DENEME").is_some() {
        return None;
    }
    let config = flowy_app::linux_desktop::xdg("XDG_CONFIG_HOME", ".config")?;
    let image = std::env::var_os("APPIMAGE");
    let exe = image
        .as_ref()
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())?;
    if !config.is_absolute() || !exe.is_absolute() || !exe.is_file() {
        return None;
    }
    body(&exe)?;
    Some((config.join("autostart/flowy.desktop"), exe, image.is_some()))
}

fn body(exe: &Path) -> Option<String> {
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
    Some(format!("{PREFIX}{exec}{SUFFIX}"))
}

fn managed(path: &Path) -> io::Result<Option<PathBuf>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let foreign = || io::Error::from(io::ErrorKind::AlreadyExists);
    if !meta.is_file() || meta.len() > 32768 {
        return Err(foreign());
    }
    let text = fs::read_to_string(path)?;
    let exec = text
        .strip_prefix(PREFIX)
        .and_then(|s| s.strip_suffix(SUFFIX))
        .ok_or_else(foreign)?;
    // Önceki sürümlerin kayıtları da aynı şablonu kullanır. Düzenlenmiş dosyalara dokunma.
    let target = PathBuf::from(
        exec.replace("%%", "%")
            .replace("\\\\`", "`")
            .replace("\\\\$", "$")
            .replace("\\\\\"", "\"")
            .replace("\\\\\\\\", "\\"),
    );
    if !target.is_absolute() || body(&target).as_deref() != Some(text.as_str()) {
        return Err(foreign());
    }
    Ok(Some(target))
}

fn write_entry(path: &Path, exe: &Path, previous: Option<&Path>) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(body(exe).ok_or(io::ErrorKind::InvalidInput)?.as_bytes())?;
    if let Some(old) = previous {
        if managed(path)?.as_deref() != Some(old) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(())
}

fn enabled(path: &Path, exe: &Path, image: bool) -> bool {
    let Ok(Some(old)) = managed(path) else {
        return false;
    };
    if image
        && old != exe
        && matches!(old.try_exists(), Ok(false))
        && write_entry(path, exe, Some(&old)).is_err()
    {
        post(|sh| sh.show_toast(t("Başlangıç ayarı değiştirilemedi")));
    }
    true
}

fn set(path: &Path, exe: &Path, enabled: bool) -> io::Result<()> {
    match (managed(path)?, enabled) {
        (Some(_), false) => fs::remove_file(path),
        (None, true) => write_entry(path, exe, None),
        _ => Ok(()),
    }
}

pub fn bind(ui: &AppWindow) {
    let Some((path, exe, image)) = entry() else {
        return;
    };
    let settings = ui.global::<SettingsState>();
    settings.set_startup_supported(true);
    settings.set_startup(enabled(&path, &exe, image));
    let weak = ui.as_weak();
    settings.on_set_startup(move |on| {
        if set(&path, &exe, on).is_err() {
            post(|sh| sh.show_toast(t("Başlangıç ayarı değiştirilemedi")));
            return;
        }
        if let Some(ui) = weak.upgrade() {
            ui.global::<SettingsState>().set_startup(on);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moved_image_repairs_only_a_missing_target_and_can_be_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.desktop");
        let old = dir.path().join("eski %\\\"$`.AppImage");
        let exe = dir.path().join("yeni.AppImage");
        fs::write(&old, b"").unwrap();
        fs::write(&exe, b"").unwrap();
        set(&path, &old, true).unwrap();
        assert!(enabled(&path, &exe, true));
        assert_eq!(managed(&path).unwrap().unwrap(), old);
        fs::remove_file(&old).unwrap();
        assert!(enabled(&path, &exe, false));
        assert_eq!(managed(&path).unwrap().unwrap(), old);
        assert!(enabled(&path, &exe, true));
        assert_eq!(managed(&path).unwrap().unwrap(), exe);
        set(&path, &old, false).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn foreign_entries_are_never_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.desktop");
        let exe = dir.path().join("flowy");
        let other = format!("{}Hidden=true\n", body(&exe).unwrap());
        fs::write(&path, &other).unwrap();
        assert!(!enabled(&path, &exe, true));
        assert!(set(&path, &exe, true).is_err());
        assert!(set(&path, &exe, false).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), other);
    }
}
