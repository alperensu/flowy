//! Linux masaüstü servisleri. Portal çağrıları arayüz iş parçacığını bekletmez.
use std::collections::HashMap;
use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const DESKTOP: &str = "/org/freedesktop/portal/desktop";
static LIGHT: AtomicBool = AtomicBool::new(false);

pub fn xdg(variable: &str, fallback: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(fallback))
        })
}

pub fn data_dirs() -> Option<crate::DataDirs> {
    if let Some(path) = std::env::var_os("FLOWY_DATA_DIR").filter(|p| !p.is_empty()) {
        return Some(crate::data_dirs(
            Some(path.into()),
            PathBuf::new(),
            PathBuf::new(),
        ));
    }
    let data = xdg("XDG_DATA_HOME", ".local/share")?.join("flowy");
    let cache = xdg("XDG_CACHE_HOME", ".cache")?.join("flowy");
    Some(crate::DataDirs {
        db: data.join("flowy.db"),
        images: cache.join("images"),
        ytmusic: cache.join("ytmusic"),
        logs: data.join("logs"),
    })
}

// Üst dizinler XDG'ye ya da kullanıcıya ait olabilir. Yalnız Flowy'nin kendi
// dizinlerini daralt; işlem boyunca aynı dizine bağlı kalmak için açık tanıtıcı kullan.
fn private_dir(path: &Path, tighten: bool) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && !tighten => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    let meta = dir.metadata()?;
    // SAFETY: geteuid bağımsız değişken ve işaretçi almaz.
    if meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if meta.mode() & 0o777 != 0o700 {
        dir.set_permissions(Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub fn prepare_dirs(dirs: &crate::DataDirs) -> io::Result<()> {
    let data = dirs.db.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let cache = dirs.images.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let managed = data.ends_with("flowy") || data.ends_with("flowy-trial");
    private_dir(data, managed)?;
    if cache != data {
        private_dir(cache, true)?;
    }
    for path in [
        &dirs.logs,
        &dirs.images,
        &dirs.ytmusic,
        &cache.join("headphones"),
    ] {
        private_dir(path, true)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_flowy_directories_are_private() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path();
        let root = parent.join("flowy");
        fs::set_permissions(parent, Permissions::from_mode(0o755)).unwrap();
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, Permissions::from_mode(0o755)).unwrap();
        let dirs = crate::data_dirs(Some(root.clone()), PathBuf::new(), PathBuf::new());
        prepare_dirs(&dirs).unwrap();
        for dir in [
            &root,
            &dirs.logs,
            &dirs.images,
            &dirs.ytmusic,
            &root.join("headphones"),
        ] {
            assert_eq!(fs::metadata(dir).unwrap().mode() & 0o777, 0o700);
        }
        assert_eq!(fs::metadata(parent).unwrap().mode() & 0o777, 0o755);
        let link = root.join("link");
        std::os::unix::fs::symlink(parent, &link).unwrap();
        assert!(private_dir(&link, true).is_err());
        assert_eq!(fs::metadata(parent).unwrap().mode() & 0o777, 0o755);
    }
}

pub fn light_theme() -> bool {
    LIGHT.load(Ordering::Relaxed)
}

pub fn watch_settings() {
    let _ = std::thread::Builder::new()
        .name("flowy-portal-settings".into())
        .spawn(|| {
            let Ok(bus) = Connection::session() else {
                return;
            };
            let Ok(proxy) = Proxy::new(&bus, PORTAL, DESKTOP, "org.freedesktop.portal.Settings")
            else {
                return;
            };
            let Ok(mut signals) = proxy.receive_signal("SettingChanged") else {
                return;
            };
            let namespaces = [
                "org.freedesktop.appearance",
                "org.gnome.desktop.interface",
                "org.kde.kdeglobals.KDE",
            ];
            loop {
                let settings: zbus::Result<HashMap<String, HashMap<String, OwnedValue>>> =
                    proxy.call("ReadAll", &(namespaces,));
                if let Ok(settings) = settings {
                    let get = |ns: &str, key: &str| settings.get(ns)?.get(key);
                    let color =
                        get(namespaces[0], "color-scheme").and_then(|v| u32::try_from(v).ok());
                    LIGHT.store(color == Some(2), Ordering::Relaxed);
                    let reduced = get(namespaces[0], "reduced-motion")
                        .and_then(|v| bool::try_from(v).ok())
                        .or_else(|| {
                            get(namespaces[1], "enable-animations")
                                .and_then(|v| bool::try_from(v).ok())
                                .map(|on| !on)
                        })
                        .or_else(|| {
                            get(namespaces[2], "AnimationDurationFactor")
                                .and_then(|v| f64::try_from(v).ok())
                                .map(|v| v == 0.0)
                        });
                    crate::motion::set_system_animations(!reduced.unwrap_or(false));
                }
                if signals.next().is_none() {
                    break;
                }
            }
        });
}

pub fn choose(title: &str, folder: bool, save: Option<&str>) -> anyhow::Result<Option<PathBuf>> {
    let bus = Connection::session()?;
    let chooser = Proxy::new(&bus, PORTAL, DESKTOP, "org.freedesktop.portal.FileChooser")?;
    let sender = bus
        .unique_name()
        .ok_or_else(|| anyhow::anyhow!("D-Bus"))?
        .as_str()
        .trim_start_matches(':')
        .replace('.', "_");
    let token = format!("flowy{}", uuid::Uuid::new_v4().simple());
    let path = format!("{DESKTOP}/request/{sender}/{token}");
    let request = Proxy::new(
        &bus,
        PORTAL,
        path.as_str(),
        "org.freedesktop.portal.Request",
    )?;
    // Yanıt yöntem çağrısından önce gelebilir.
    let mut signals = request.receive_signal("Response")?;
    let mut options = HashMap::from([("handle_token", Value::from(token.as_str()))]);
    let method = if let Some(name) = save {
        options.insert("current_name", Value::from(name));
        "SaveFile"
    } else {
        options.insert("directory", Value::from(folder));
        "OpenFile"
    };
    let handle: OwnedObjectPath = chooser.call(method, &("", title, options))?;
    anyhow::ensure!(handle.as_str() == path, "Portal");
    let Some(response) = signals.next() else {
        return Ok(None);
    };
    let (code, mut values): (u32, HashMap<String, OwnedValue>) = response.body().deserialize()?;
    if code != 0 {
        return Ok(None);
    }
    let uris = Vec::<String>::try_from(
        values
            .remove("uris")
            .ok_or_else(|| anyhow::anyhow!("URI"))?,
    )?;
    let Some(uri) = uris.first() else {
        return Ok(None);
    };
    let url = url::Url::parse(uri)?;
    if url.scheme() != "file" || url.has_host() {
        return Ok(None);
    }
    Ok(url.to_file_path().ok().filter(|path| path.is_absolute()))
}

pub fn open(path: &Path) -> bool {
    let path = path.to_owned();
    std::thread::Builder::new()
        .name("flowy-open".into())
        .spawn(move || {
            if path.is_dir()
                && let Ok(uri) = url::Url::from_directory_path(&path)
                && let Ok(bus) = Connection::session()
                && let Ok(manager) = Proxy::new(
                    &bus,
                    "org.freedesktop.FileManager1",
                    "/org/freedesktop/FileManager1",
                    "org.freedesktop.FileManager1",
                )
                && manager
                    .call::<_, _, ()>("ShowFolders", &(vec![uri.as_str()], ""))
                    .is_ok()
            {
                return;
            }
            if !std::process::Command::new("xdg-open")
                .arg(&path)
                .status()
                .is_ok_and(|s| s.success())
            {
                crate::bridge::post(|sh| sh.show_toast(crate::i18n::t("Dosya okunamadı.")));
            }
        })
        .is_ok()
}

thread_local! {
    static CLIPBOARD: std::cell::RefCell<Option<arboard::Clipboard>> = const { std::cell::RefCell::new(None) };
}

fn clipboard(f: impl FnOnce(&mut arboard::Clipboard) -> Result<(), arboard::Error>) -> bool {
    CLIPBOARD.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = arboard::Clipboard::new().ok();
        }
        slot.as_mut().is_some_and(|clipboard| f(clipboard).is_ok())
    })
}

fn wayland(mime: &str, data: &[u8]) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return false;
    }
    let Ok(mut child) = Command::new("wl-copy")
        .args(["--type", mime])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let written = child
        .stdin
        .take()
        .is_some_and(|mut input| input.write_all(data).is_ok());
    child.wait().is_ok_and(|s| s.success()) && written
}

pub fn copy_text(text: &str) -> bool {
    wayland("text/plain;charset=utf-8", text.as_bytes()) || clipboard(|c| c.set_text(text))
}

pub fn copy_dib(bytes: &[u8]) -> bool {
    let Some(header) = bytes.get(..40) else {
        return false;
    };
    let width = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
    let height = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
    let Some(row) = width.checked_mul(4).filter(|&n| n > 0) else {
        return false;
    };
    if row.checked_mul(height) != Some(bytes.len() - 40) || height == 0 {
        return false;
    }
    let mut pixels = Vec::with_capacity(bytes.len() - 40);
    for line in bytes[40..].chunks_exact(row).rev() {
        for px in line.chunks_exact(4) {
            pixels.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        use image::ImageEncoder;
        let mut png = Vec::new();
        if image::codecs::png::PngEncoder::new(&mut png)
            .write_image(
                &pixels,
                width as u32,
                height as u32,
                image::ExtendedColorType::Rgba8,
            )
            .is_ok()
            && wayland("image/png", &png)
        {
            return true;
        }
    }
    clipboard(|c| {
        c.set_image(arboard::ImageData {
            width,
            height,
            bytes: pixels.into(),
        })
    })
}
