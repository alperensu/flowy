//! Kurulu Flowy için kullanıcıya özel Windows başlangıç girişi.

use std::os::windows::ffi::OsStrExt;

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::w;

const RUN: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: windows::core::PCWSTR = w!("Flowy");

fn command() -> std::io::Result<Vec<u16>> {
    let path = std::env::current_exe()?;
    Ok(std::iter::once(b'"' as u16)
        .chain(path.as_os_str().encode_wide())
        .chain([b'"' as u16, 0])
        .collect())
}

/// Kayıtlı başlangıç komutu (yoksa `None`), sondaki NUL olmadan.
fn stored() -> Option<Vec<u16>> {
    let mut current = vec![0u16; 16_384];
    let mut bytes = (current.len() * 2) as u32;
    // SAFETY: Windows receives a writable buffer of exactly the supplied byte length.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN,
            NAME,
            RRF_RT_REG_SZ,
            None,
            Some(current.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    }
    .ok()
    .ok()?;
    let len = current
        .iter()
        .position(|c| *c == 0)
        .unwrap_or(current.len());
    (len > 0).then(|| current[..len].to_vec())
}

/// Başlangıç girdisi var mı. Girdi başka bir yolu gösteriyorsa (kurulum klasörü değişti)
/// bu kopyanın komutuyla sessizce yenilenir; böylece "açık" görünen anahtar ölü bir yola
/// işaret etmez.
pub(super) fn enabled() -> bool {
    let Some(value) = stored() else {
        return false;
    };
    if let Ok(mut now) = command() {
        now.pop();
        if now != value {
            let _ = set(true);
        }
    }
    true
}

pub(super) fn set(on: bool) -> anyhow::Result<()> {
    if on {
        let command = command()?;
        // SAFETY: the quoted, NUL-terminated UTF-16 argument lives throughout the call.
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN,
                NAME,
                REG_SZ.0,
                Some(command.as_ptr().cast()),
                (command.len() * 2) as u32,
            )
        }
        .ok()?;
    } else {
        // SAFETY: the key and value names are static UTF-16 strings.
        let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME) };
        if status != ERROR_FILE_NOT_FOUND {
            status.ok()?;
        }
    }
    Ok(())
}
