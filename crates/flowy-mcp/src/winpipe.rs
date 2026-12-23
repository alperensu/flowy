//! Windows boru istemcisi yardımcıları: kimlik taklidi izni olmadan açma (SQOS), sunucu
//! sürecini doğrulama ve zaman aşımlı okuma.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, OPEN_EXISTING, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeServerProcessId, PeekNamedPipe};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};

/// DLL aramasını yalnız System32'ye kısıtlar (çalışma klasöründen DLL yüklemeyi engeller).
pub fn restrict_dll_search() {
    // SAFETY: yalnız süreç genelinde bir bayrak ayarlar; hata yok sayılır (eski sistemler).
    unsafe {
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// Boruyu açar; sunucunun bizim kimliğimizi taklit etmesine izin verilmez (yalnız tanımlama).
pub fn open_identify_only(path: &str) -> io::Result<File> {
    let name = wide(OsStr::new(path));
    // SAFETY: `name` NUL sonlu UTF-16; dönen tutamaç yalnız bu `File` sahibidir.
    let h = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(h) })
}

/// Bir sürecin sahibi (SID baytları).
fn token_user_sid(token: HANDLE) -> io::Result<Vec<u8>> {
    // SAFETY: tampon `needed` bayttır ve 8'e hizalıdır; SID tampon içinde kalır.
    unsafe {
        let mut needed = 0u32;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        if needed == 0 || needed > 4096 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
        if GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        // Karşılaştırma için SID'i kopyala (uzunluğu ilk bayttan: revizyon, alt otorite sayısı).
        let sid = user.User.Sid as *const u8;
        let len = 8 + 4 * usize::from(*sid.add(1));
        Ok(std::slice::from_raw_parts(sid, len).to_vec())
    }
}

fn same_sid(a: &[u8], b: &[u8]) -> bool {
    // SAFETY: iki dilim de geçerli SID baytlarıdır.
    unsafe { EqualSid(a.as_ptr() as *mut _, b.as_ptr() as *mut _) != 0 }
}

fn process_sid(process: HANDLE) -> io::Result<Vec<u8>> {
    // SAFETY: belirteç tutamacı her yolda kapatılır.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let r = token_user_sid(token);
        CloseHandle(token);
        r
    }
}

/// Borunun sunucu süreci bizimle aynı kullanıcıya mı ait ve (verildiyse) beklenen programın
/// dosya adlarından birini mi taşıyor? Anahtar gönderilmeden önce çağrılır.
pub fn verify_server(pipe: &File, expected_image: Option<&[String]>) -> io::Result<()> {
    let denied = |m: &str| io::Error::new(io::ErrorKind::PermissionDenied, m.to_string());
    // SAFETY: tutamaçlar yerel ve her yolda kapatılır; tampon boyutu ile birlikte verilir.
    unsafe {
        let mut pid = 0u32;
        if GetNamedPipeServerProcessId(pipe.as_raw_handle() as HANDLE, &mut pid) == 0 {
            return Err(io::Error::last_os_error());
        }
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc.is_null() {
            return Err(denied("sunucu süreci açılamadı"));
        }
        let result = (|| {
            let theirs = process_sid(proc).map_err(|_| denied("sunucu sahibi okunamadı"))?;
            let ours = process_sid(GetCurrentProcess())?;
            if !same_sid(&theirs, &ours) {
                return Err(denied("sunucu başka bir kullanıcıya ait"));
            }
            if let Some(wanted) = expected_image {
                let mut buf = [0u16; 1024];
                let mut len = buf.len() as u32;
                if QueryFullProcessImageNameW(proc, 0, buf.as_mut_ptr(), &mut len) == 0 {
                    return Err(denied("sunucu programı okunamadı"));
                }
                let full = String::from_utf16_lossy(&buf[..len as usize]);
                let file = Path::new(&full)
                    .file_name()
                    .map(|f| f.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                if !wanted.iter().any(|w| w.to_lowercase() == file) {
                    return Err(denied("sunucu beklenen program değil"));
                }
            }
            Ok(())
        })();
        CloseHandle(proc);
        result
    }
}

/// `path` dosyasının sahibi bu kullanıcı mı? Başkasının yerleştirdiği anahtar dosyasına
/// güvenilmez.
pub fn file_owned_by_current_user(path: &Path) -> bool {
    let name = wide(path.as_os_str());
    // SAFETY: çıktı işaretçileri yerel; dönen tanımlayıcı `LocalFree` ile bırakılır.
    unsafe {
        let mut owner: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut sd: *mut std::ffi::c_void = std::ptr::null_mut();
        let rc = GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut sd,
        );
        if rc != 0 || owner.is_null() {
            return false;
        }
        let same = process_sid(GetCurrentProcess())
            .map(|ours| EqualSid(ours.as_ptr() as *mut _, owner) != 0)
            .unwrap_or(false);
        LocalFree(sd);
        same
    }
}

/// Okumada zaman aşımı olan boru: veri gelmeyen her okuma `timeout` sonra `TimedOut` verir.
pub struct TimedPipe {
    file: File,
    timeout: Duration,
}

impl TimedPipe {
    pub fn new(file: File, timeout: Duration) -> TimedPipe {
        TimedPipe { file, timeout }
    }

    pub fn get_ref(&self) -> &File {
        &self.file
    }
}

impl Read for TimedPipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let start = Instant::now();
        let mut spins = 0u32;
        loop {
            let mut avail = 0u32;
            // SAFETY: yalnız uzunluk sorgulanır; tamponlar boş bırakılır.
            let ok = unsafe {
                PeekNamedPipe(
                    self.file.as_raw_handle() as HANDLE,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut avail,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                // Karşı uç kapandı (kırık boru): dosya sonu.
                return Ok(0);
            }
            if avail > 0 {
                return self.file.read(buf);
            }
            if start.elapsed() >= self.timeout {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Flowy yanıt vermedi",
                ));
            }
            spins += 1;
            std::thread::sleep(Duration::from_millis(if spins < 100 { 1 } else { 10 }));
        }
    }
}

impl Write for TimedPipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_file_is_owned_by_the_current_user() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.json");
        std::fs::write(&p, b"{}").unwrap();
        // Yönetici olarak çalışan süreçte (CI) yeni dosyanın sahibi Administrators olur; uygulama
        // sahibi açıkça yazar (`winsec`), test de öyle yapar.
        let user = std::env::var("USERNAME").unwrap();
        let ok = std::process::Command::new("icacls")
            .arg(&p)
            .args(["/setowner", &user])
            .output()
            .unwrap();
        assert!(ok.status.success(), "{ok:?}");
        assert!(file_owned_by_current_user(&p));
        assert!(!file_owned_by_current_user(&dir.path().join("yok.json")));
    }
}
