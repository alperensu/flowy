//! Safe access to files below a registered root. Every open goes through [`RootHandle`]: the
//! root is opened without following links and checked against the identity stored at
//! registration, each file is validated component by component, opened without following
//! reparse points, and the *opened handle's* final path must lie under the root's final path.
//! The same verified `File` is what parsers and players receive.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::error::LocalError;

/// Longest relative path accepted (characters).
pub const MAX_REL_CHARS: usize = 1024;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

/// Symlink, junction, mount point or any other reparse point.
pub fn is_link_like(meta: &Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn reserved_device_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or("").trim_end();
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ((upper.starts_with("COM") || upper.starts_with("LPT"))
        && upper.len() == 4
        && upper.as_bytes()[3].is_ascii_digit())
}

/// Splits a stored relative path (`/`-separated) into safe components.
pub fn validate_rel(rel: &str) -> Result<Vec<&str>, LocalError> {
    if rel.is_empty() || rel.chars().count() > MAX_REL_CHARS {
        return Err(LocalError::UnsafePath("boş ya da çok uzun yol"));
    }
    let mut parts = Vec::new();
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." {
            return Err(LocalError::UnsafePath("boş yol parçası"));
        }
        if seg == ".." {
            return Err(LocalError::UnsafePath("üst klasöre çıkış (..)"));
        }
        if seg.contains(':') {
            return Err(LocalError::UnsafePath(
                "sürücü ya da alternatif veri akışı (:)",
            ));
        }
        if seg.contains('\\') {
            return Err(LocalError::UnsafePath("ters eğik çizgi"));
        }
        if seg.chars().any(char::is_control) {
            return Err(LocalError::UnsafePath("denetim karakteri"));
        }
        if seg.ends_with('.') || seg.ends_with(' ') {
            return Err(LocalError::UnsafePath("nokta ya da boşlukla biten ad"));
        }
        if reserved_device_name(seg) {
            return Err(LocalError::UnsafePath("aygıt adı"));
        }
        parts.push(seg);
    }
    Ok(parts)
}

/// Relative path of `abs` below `root` in the stored `/`-separated form.
pub(crate) fn rel_of(root: &Path, abs: &Path) -> Result<String, LocalError> {
    let rest = abs
        .strip_prefix(root)
        .map_err(|_| LocalError::UnsafePath("kök dışında"))?;
    let mut parts = Vec::new();
    for c in rest.components() {
        match c {
            Component::Normal(s) => parts.push(
                s.to_str()
                    .ok_or(LocalError::UnsafePath("UTF-8 olmayan ad"))?
                    .to_string(),
            ),
            _ => return Err(LocalError::UnsafePath("beklenmeyen yol parçası")),
        }
    }
    let rel = parts.join("/");
    validate_rel(&rel)?;
    Ok(rel)
}

/// Validates a folder chosen by the user and returns its canonical form (UTF-8, no `\\?\`
/// prefix). Device paths, verbatim paths and alternate streams are refused as input.
pub(crate) fn canonical_root(path: &Path) -> Result<PathBuf, LocalError> {
    let raw = path
        .to_str()
        .ok_or(LocalError::UnsafePath("UTF-8 olmayan yol"))?;
    if raw.starts_with(r"\\.\")
        || raw.starts_with(r"\\?\")
        || raw.starts_with("//./")
        || raw.starts_with("//?/")
    {
        return Err(LocalError::UnsafePath("aygıt yolu"));
    }
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(LocalError::UnsafePath("üst klasöre çıkış (..)"));
    }
    // Only a drive letter may carry a colon.
    let after_drive = match raw.as_bytes() {
        [d, b':', ..] if d.is_ascii_alphabetic() => &raw[2..],
        _ => raw,
    };
    if after_drive.contains(':') {
        return Err(LocalError::UnsafePath("alternatif veri akışı (:)"));
    }
    let canon = strip_verbatim(fs::canonicalize(path).map_err(|_| LocalError::BadRoot)?);
    let meta = fs::symlink_metadata(&canon).map_err(|_| LocalError::BadRoot)?;
    if !meta.is_dir() || is_link_like(&meta) {
        return Err(LocalError::BadRoot);
    }
    canon
        .to_str()
        .ok_or(LocalError::UnsafePath("UTF-8 olmayan yol"))?;
    Ok(canon)
}

/// `\\?\C:\x` → `C:\x`, `\\?\UNC\srv\share` → `\\srv\share`.
pub(crate) fn strip_verbatim(path: PathBuf) -> PathBuf {
    let Some(s) = path.to_str() else { return path };
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    path
}

fn comparable(path: &Path) -> Vec<String> {
    strip_verbatim(path.to_path_buf())
        .components()
        .map(|c| {
            let s = c.as_os_str().to_string_lossy().into_owned();
            if cfg!(windows) { s.to_lowercase() } else { s }
        })
        .collect()
}

/// True when `path` is `root` or lies below it (component-wise; case-folded on Windows).
pub(crate) fn is_inside(root: &Path, path: &Path) -> bool {
    let (r, p) = (comparable(root), comparable(path));
    p.len() >= r.len() && p[..r.len()] == r[..]
}

#[cfg(windows)]
fn final_path_of(file: &File) -> io::Result<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let handle = file.as_raw_handle();
    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: `handle` is a live handle owned by `file`; `buf` is valid for `len` units.
        let n = unsafe {
            GetFinalPathNameByHandleW(handle as _, buf.as_mut_ptr(), buf.len() as u32, 0)
        };
        if n == 0 {
            return Err(io::Error::last_os_error());
        }
        if (n as usize) < buf.len() {
            buf.truncate(n as usize);
            return Ok(strip_verbatim(PathBuf::from(OsString::from_wide(&buf))));
        }
        buf.resize(n as usize + 1, 0);
    }
}

#[cfg(not(windows))]
fn final_path_of(file: &File) -> io::Result<PathBuf> {
    // /proc/self/fd resolves the opened inode's current path where it exists.
    use std::os::fd::AsRawFd;
    fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

#[cfg(windows)]
fn identity_of(file: &File) -> io::Result<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    // SAFETY: zeroed is a valid initial value for this plain-data struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: live handle, valid out pointer.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(format!(
        "{:08x}:{:08x}{:08x}",
        info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
    ))
}

#[cfg(unix)]
fn identity_of(file: &File) -> io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok(format!("{:x}:{:x}", m.dev(), m.ino()))
}

fn open_dir_no_follow(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options.open(path)
}

/// Stable identity (volume + file id) of a folder, taken from an opened handle.
pub(crate) fn dir_identity(path: &Path) -> Result<String, LocalError> {
    let dir = open_dir_no_follow(path).map_err(|_| LocalError::BadRoot)?;
    let meta = dir.metadata()?;
    if !meta.is_dir() || is_link_like(&meta) {
        return Err(LocalError::BadRoot);
    }
    Ok(identity_of(&dir)?)
}

/// The file system's id of an opened file (volume + file id), when it is usable. An all-zero
/// file id (file systems without stable ids) counts as none.
pub(crate) fn file_key_of(file: &File) -> Option<String> {
    let key = identity_of(file).ok()?;
    let id = key.split(':').nth(1)?;
    (!id.is_empty() && id.bytes().any(|b| b != b'0')).then_some(key)
}

/// A verified file: the handle plus facts read from that same handle.
#[derive(Debug)]
pub(crate) struct VerifiedFile {
    pub file: File,
    pub len: u64,
    pub mtime_ms: i64,
    /// Same file at another path (rename) has the same key; hard links share it too.
    pub file_key: Option<String>,
}

/// A registered root checked just now: not a link, still the folder registered.
#[derive(Debug, Clone)]
pub(crate) struct RootHandle {
    path: PathBuf,
    final_path: PathBuf,
    /// SAF kökü (`content://…`): erişim enjekte edilen sağlayıcıdan geçer.
    saf: bool,
}

impl RootHandle {
    /// Opens the root without following links. When `expected_identity` is known the folder
    /// must still be the same one (a root replaced by a junction or another folder is refused).
    pub fn open(path: &Path, expected_identity: Option<&str>) -> Result<Self, LocalError> {
        if let Some(uri) = path.to_str().filter(|p| crate::saf::is_saf(p)) {
            let provider = crate::saf::provider().ok_or(LocalError::BadRoot)?;
            provider.root_status(uri).map_err(|_| LocalError::BadRoot)?;
            return Ok(Self {
                path: path.to_path_buf(),
                final_path: path.to_path_buf(),
                saf: true,
            });
        }
        let dir = open_dir_no_follow(path).map_err(|_| LocalError::BadRoot)?;
        let meta = dir.metadata()?;
        if !meta.is_dir() || is_link_like(&meta) {
            return Err(LocalError::BadRoot);
        }
        if let Some(expected) = expected_identity
            && identity_of(&dir)? != expected
        {
            return Err(LocalError::UnsafePath("kitaplık klasörü değişmiş"));
        }
        let final_path = final_path_of(&dir).map_err(|_| LocalError::BadRoot)?;
        Ok(Self {
            path: path.to_path_buf(),
            final_path,
            saf: false,
        })
    }

    pub fn is_saf(&self) -> bool {
        self.saf
    }

    /// SAF belgesi: göreli yol doğrulanır, dosya sağlayıcıdan ayrı bir tanıtıcıyla açılır.
    fn open_saf_file(&self, rel: &str) -> Result<VerifiedFile, LocalError> {
        use crate::saf::DocError;
        // Adres, sağlayıcının kalıcı belge kimliğidir (görünen ad değil).
        if rel.chars().count() > crate::saf::MAX_SAF_REL_CHARS {
            return Err(LocalError::UnsafePath("çok uzun yol"));
        }
        let doc_id =
            crate::saf::id_of_rel(rel).ok_or(LocalError::UnsafePath("geçersiz belge adresi"))?;
        let uri = self.path.to_string_lossy();
        let provider = crate::saf::provider().ok_or(LocalError::BadRoot)?;
        let file = provider.open(&uri, &doc_id).map_err(|e| match e {
            DocError::NotFound => LocalError::Io(io::Error::from(io::ErrorKind::NotFound)),
            DocError::PermissionLost => LocalError::BadRoot,
            DocError::Other(m) => LocalError::Io(io::Error::other(m)),
        })?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(LocalError::UnsafePath("normal dosya değil"));
        }
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        Ok(VerifiedFile {
            len: meta.len(),
            mtime_ms,
            // Belge sağlayıcı aynı belgeyi her açışta farklı (geçici) dosyaya çevirebilir: açık
            // dosyanın dosya sistemi kimliği kalıcı parça kimliği değildir. SAF'ta kimlik yoktur;
            // taşıma/yeniden adlandırma boyut, süre ve etiket imzasıyla eşlenir.
            file_key: None,
            file,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Opens `rel` below the root for reading. Refuses traversal, links and junctions at every
    /// level, device paths, alternate streams and anything that is not a regular file; the
    /// opened handle is checked again, including where it really lives.
    pub fn open_file(&self, rel: &str) -> Result<VerifiedFile, LocalError> {
        if self.saf {
            return self.open_saf_file(rel);
        }
        let parts = validate_rel(rel)?;
        let mut current = self.path.clone();
        for (i, part) in parts.iter().enumerate() {
            current.push(part);
            let meta = fs::symlink_metadata(&current)?;
            if is_link_like(&meta) {
                return Err(LocalError::UnsafePath("bağlantı ya da kavşak (junction)"));
            }
            let last = i + 1 == parts.len();
            if last && !meta.is_file() {
                return Err(LocalError::UnsafePath("normal dosya değil"));
            }
            if !last && !meta.is_dir() {
                return Err(LocalError::UnsafePath("klasör değil"));
            }
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file = options.open(&current)?;
        // The handle itself, not the path, decides what we hand out.
        let meta = file.metadata()?;
        if !meta.is_file() || is_link_like(&meta) {
            return Err(LocalError::UnsafePath("normal dosya değil"));
        }
        let real = final_path_of(&file)?;
        if !is_inside(&self.final_path, &real) {
            return Err(LocalError::UnsafePath("kök dışına çözüldü"));
        }
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        Ok(VerifiedFile {
            len: meta.len(),
            mtime_ms,
            file_key: file_key_of(&file),
            file,
        })
    }
}

/// Opens `rel` below `root` (no identity check). Crate-internal; the app goes through
/// `LocalLibrary::open_track`.
#[cfg(test)]
pub(crate) fn open_under_root(root: &Path, rel: &str) -> Result<(File, u64), LocalError> {
    let v = RootHandle::open(root, None)?.open_file(rel)?;
    Ok((v.file, v.len))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_unsafe<T: std::fmt::Debug>(r: Result<T, LocalError>) -> bool {
        matches!(r, Err(LocalError::UnsafePath(_)))
    }

    #[test]
    fn rel_validation_rejects_the_dangerous_forms() {
        for bad in [
            "",
            "..",
            "a/../b.mp3",
            "../b.mp3",
            "/abs.mp3",
            "a//b.mp3",
            "./a.mp3",
            "C:/x.mp3",
            "a.mp3:stream",
            "a\\b.mp3",
            "CON.mp3",
            "dir/nul",
            "COM1.wav",
            "ad.",
            "ad ",
            "a\u{0}b.mp3",
        ] {
            assert!(validate_rel(bad).is_err(), "{bad:?}");
        }
        assert_eq!(validate_rel("Albüm/01 Şarkı.mp3").unwrap().len(), 2);
    }

    #[test]
    fn root_input_refuses_device_and_stream_paths() {
        for bad in [r"\\.\C:\", r"\\?\C:\Windows", r"C:\Müzik:ads", r"C:\a\..\b"] {
            assert!(canonical_root(Path::new(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn open_rejects_traversal_streams_devices_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("kök");
        fs::create_dir_all(root.join("klasor.mp3")).unwrap();
        fs::write(root.join("a.wav"), b"x").unwrap();
        fs::write(dir.path().join("disarda.wav"), b"x").unwrap();
        assert!(open_under_root(&root, "a.wav").is_ok());
        for bad in [
            "../disarda.wav",
            "alt/../a.wav",
            "a.wav:gizli",
            "a.wav::$DATA",
            "C:/Windows/win.ini",
            "/a.wav",
            "CON",
            "nul.wav",
            "a.wav.",
            "klasor.mp3",
        ] {
            assert!(is_unsafe(open_under_root(&root, bad)), "{bad}");
        }
    }

    #[test]
    fn root_identity_must_match() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let id_a = dir_identity(&a).unwrap();
        assert!(RootHandle::open(&a, Some(&id_a)).is_ok());
        assert!(RootHandle::open(&b, Some(&id_a)).is_err());
        // Same path, other folder (deleted and recreated).
        fs::remove_dir(&a).unwrap();
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(dir.path().join("hold")).unwrap();
        let _ = RootHandle::open(&a, Some(&id_a)); // may or may not reuse the id; no panic
    }
}
