//! Kurulu Flowy için kullanıcıya özel Windows başlangıç girişi.

use std::os::windows::ffi::OsStrExt;

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::w;

const RUN: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
/// Deneme derlemesi kurulu Flowy'nin başlangıç girdisini okumaz, yazmaz, silmez.
const TRIAL: bool = option_env!("FLOWY_DENEME").is_some();
const NAME: windows::core::PCWSTR = if TRIAL {
    w!("Flowy Deneme")
} else {
    w!("Flowy")
};
const EXE: &str = if TRIAL {
    "flowy-deneme.exe"
} else {
    "flowy.exe"
};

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
    if !is_flowy_command(&value) {
        return false;
    }
    if let Ok(mut now) = command() {
        now.pop();
        if should_repair(&value, &now) {
            let _ = set(true);
        }
    }
    true
}

/// Kayıtlı komut yalnız Flowy'nin kendi yürütülebilir adını gösterip başka bir klasöre
/// işaret ediyorsa yenilenir. Başka bir programı (ya da başka bir adı) gösteren "Flowy" girdisi
/// sessizce ele geçirilmez.
fn should_repair(stored: &[u16], now: &[u16]) -> bool {
    stored != now && is_flowy_command(stored) && is_flowy_command(now)
}

fn is_flowy_command(command: &[u16]) -> bool {
    let text = String::from_utf16_lossy(command);
    let command = text.trim_start();
    let executable = if let Some(quoted) = command.strip_prefix('"') {
        quoted.split_once('"').map_or("", |(path, _)| path)
    } else {
        command.split_whitespace().next().unwrap_or("")
    };
    let basename = executable.rsplit(['\\', '/']).next().unwrap_or("");
    basename.eq_ignore_ascii_case(EXE)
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
        if !stored().is_some_and(|value| is_flowy_command(&value)) {
            return Ok(());
        }
        // SAFETY: the key and value names are static UTF-16 strings.
        let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME) };
        if status != ERROR_FILE_NOT_FOUND {
            status.ok()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{is_flowy_command, should_repair};

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn only_a_flowy_entry_pointing_elsewhere_is_repaired() {
        let now = w(r#""C:\Yeni\Flowy.exe""#);
        assert!(should_repair(&w(r#""C:\Eski\Flowy.exe""#), &now));
        assert!(should_repair(&w(r#""c:\eski\FLOWY.EXE""#), &now));
        assert!(!should_repair(&now, &now));
        assert!(!should_repair(&w(r#""C:\Baska\Program.exe" /x"#), &now));
        assert!(!should_repair(&w(""), &now));
    }

    #[test]
    fn identifies_only_the_first_executable_token() {
        assert!(!is_flowy_command(&w(
            r#""C:\Other\tool.exe" "C:\x\Flowy.exe""#
        )));
        assert!(is_flowy_command(&w(
            r#""C:\Users\a\AppData\Local\Flowy\Flowy.exe""#
        )));
        assert!(is_flowy_command(&w(
            r"C:\Users\a\AppData\Local\Flowy\Flowy.exe --startup"
        )));
        assert!(!is_flowy_command(&w("")));
    }
}
