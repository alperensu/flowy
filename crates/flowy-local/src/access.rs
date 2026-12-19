//! Safe access to files below a registered root. Every open goes through [`open_under_root`]:
//! it validates the relative path, walks it one component at a time refusing links and special
//! files, opens without following reparse points and checks the opened handle again. Callers
//! (audio layer, LAN server) only ever get a [`File`] they cannot use to escape the root.

use std::fs::{self, File, Metadata, OpenOptions};
use std::path::{Component, Path, PathBuf};

use crate::error::LocalError;

/// Longest relative path accepted (characters).
pub const MAX_REL_CHARS: usize = 1024;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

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
pub fn rel_of(root: &Path, abs: &Path) -> Result<String, LocalError> {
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
pub fn canonical_root(path: &Path) -> Result<PathBuf, LocalError> {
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
    let canon = fs::canonicalize(path).map_err(|_| LocalError::BadRoot)?;
    let canon = strip_verbatim(canon);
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
fn strip_verbatim(path: PathBuf) -> PathBuf {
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

/// Opens `rel` below `root` for reading and returns the handle with its length. Refuses
/// traversal, links and junctions at every level, device paths, alternate streams and anything
/// that is not a regular file; the opened handle is checked again.
pub fn open_under_root(root: &Path, rel: &str) -> Result<(File, u64), LocalError> {
    let parts = validate_rel(rel)?;
    let root_meta = fs::symlink_metadata(root).map_err(|_| LocalError::BadRoot)?;
    if !root_meta.is_dir() || is_link_like(&root_meta) {
        return Err(LocalError::BadRoot);
    }
    let mut current = root.to_path_buf();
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
    // A component swapped for a link between the check and the open resolves elsewhere.
    let resolved = fs::canonicalize(&current)?;
    let canon_root = fs::canonicalize(root).map_err(|_| LocalError::BadRoot)?;
    if !resolved.starts_with(&canon_root) {
        return Err(LocalError::UnsafePath("kök dışına çözüldü"));
    }
    Ok((file, meta.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
