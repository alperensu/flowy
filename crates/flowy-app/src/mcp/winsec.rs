//! Windows erişim denetimi: yalnız geçerli kullanıcıya açık güvenlik tanımlayıcısı (boru ve
//! `mcp.json` için). "Herkes" ya da ağ hesapları hiçbir zaman eklenmez.

use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Write};
use std::os::windows::io::FromRawHandle;
use std::path::Path;

use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(Some(0)).collect()
}

/// Geçerli kullanıcının SID'i, `S-1-5-21-…` metni olarak.
fn current_user_sid() -> io::Result<String> {
    // SAFETY: tüm işaretçiler yerel yığına/yığına işaret eder ve çağrılar sırasında geçerlidir;
    // dönen belirteç tutamacı ve LocalAlloc'lanan SID metni her yolda serbest bırakılır.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = (|| {
            let mut needed = 0u32;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
            if needed == 0 || needed > 4096 {
                return Err(io::Error::last_os_error());
            }
            // 8 bayta hizalı tampon (TOKEN_USER işaretçi içerir).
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
            let mut text: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut len = 0;
            while *text.add(len) != 0 {
                len += 1;
            }
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            Ok(sid)
        })();
        CloseHandle(token);
        result
    }
}

/// Sahibi açıkça geçerli kullanıcıdır: yönetici olarak çalışan süreçte Windows varsayılan sahibi
/// Administrators yapar ve istemcinin sahiplik denetimi anahtar dosyasını reddederdi.
/// Yalnız geçerli kullanıcıya tam erişim veren, kalıtımı kapalı (`P`) DACL; ayrıca orta bütünlük
/// etiketi (`ML ... ME`, yazma/okuma/çalıştırma yasak: daha düşük bütünlüklü süreçler erişemez).
pub(crate) fn user_only_sddl(sid: &str) -> String {
    format!("O:{sid}D:P(A;;GA;;;{sid})S:(ML;;NWNRNX;;;ME)")
}

/// Klasörün bulunduğu sürücü kalıcı erişim listelerini (ACL) destekliyor mu? (FAT'ta hayır:
/// orada anahtar dosyası korunamaz, bu yüzden açılmaz.)
/// `FILE_PERSISTENT_ACLS` (`GetVolumeInformationW` bayrağı).
const FILE_PERSISTENT_ACLS: u32 = 0x8;

pub fn volume_supports_acls(dir: &Path) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
    let name = wide(dir.as_os_str());
    let mut root = [0u16; 261];
    // SAFETY: tamponlar boyutlarıyla birlikte verilir; `name` NUL sonlu UTF-16.
    unsafe {
        if GetVolumePathNameW(name.as_ptr(), root.as_mut_ptr(), root.len() as u32) == 0 {
            return false;
        }
        let mut flags = 0u32;
        if GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut flags,
            std::ptr::null_mut(),
            0,
        ) == 0
        {
            return false;
        }
        flags & FILE_PERSISTENT_ACLS != 0
    }
}

pub struct UserOnlyAcl {
    descriptor: *mut c_void,
    attributes: SECURITY_ATTRIBUTES,
}

// SAFETY: tanımlayıcı değişmez bir bellek bloğudur; yalnız okunur ve Drop'ta bir kez serbest kalır.
unsafe impl Send for UserOnlyAcl {}

impl UserOnlyAcl {
    pub fn new() -> io::Result<UserOnlyAcl> {
        let sddl = wide(std::ffi::OsStr::new(&user_only_sddl(&current_user_sid()?)));
        let mut descriptor: *mut c_void = std::ptr::null_mut();
        // SAFETY: `sddl` NUL sonlu UTF-16; çıktı işaretçisi geçerli bir yerel değişkendir.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(UserOnlyAcl {
            descriptor,
            attributes: SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            },
        })
    }

    /// `SECURITY_ATTRIBUTES` işaretçisi (bu nesne yaşadığı sürece geçerli).
    pub fn attributes_ptr(&mut self) -> *mut c_void {
        (&mut self.attributes as *mut SECURITY_ATTRIBUTES).cast()
    }
}

impl Drop for UserOnlyAcl {
    fn drop(&mut self) {
        // SAFETY: `descriptor`, `ConvertStringSecurityDescriptor...` ile LocalAlloc'lanmıştır.
        unsafe {
            LocalFree(self.descriptor);
        }
    }
}

/// `path` dosyasını yalnız geçerli kullanıcıya açık olarak (oluşturulurken, sonradan değil)
/// yazar: önce aynı klasörde ACL'li geçici dosya, sonra yerine taşıma. Var olan dosyanın
/// erişim listesi miras alınmaz.
pub fn write_private_file(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut acl = UserOnlyAcl::new()?;
    let tmp = path.with_extension("json.tmp");
    let _ = std::fs::remove_file(&tmp);
    let name = wide(tmp.as_os_str());
    // SAFETY: `name` NUL sonlu UTF-16; öznitelikler `acl` yaşadığı sürece geçerli.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            0,
            acl.attributes_ptr().cast(),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: tutamaç yeni açıldı ve yalnız bu `File` sahibidir.
    let mut file = unsafe { File::from_raw_handle(handle) };
    let written = file.write_all(data).and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sddl_grants_only_the_given_user_and_blocks_inheritance() {
        let s = user_only_sddl("S-1-5-21-1-2-3-1001");
        assert_eq!(
            s,
            "O:S-1-5-21-1-2-3-1001D:P(A;;GA;;;S-1-5-21-1-2-3-1001)S:(ML;;NWNRNX;;;ME)"
        );
        for bad in ["WD", "BU", "AU", "NU", "IU", "BA", "SY", ";;;WD"] {
            assert!(!s.contains(&format!(";{bad})")), "{bad}");
        }
    }

    #[test]
    fn current_user_sid_looks_like_a_sid() {
        let sid = current_user_sid().unwrap();
        assert!(sid.starts_with("S-1-"), "{sid}");
    }

    #[test]
    fn temp_volume_supports_acls_and_nonsense_does_not() {
        let dir = tempfile::tempdir().unwrap();
        assert!(volume_supports_acls(dir.path()));
        assert!(!volume_supports_acls(Path::new("")));
    }

    #[test]
    fn private_file_is_written_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("mcp.json");
        write_private_file(&p, b"one").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"one");
        write_private_file(&p, b"two").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"two");
        assert!(!dir.path().join("mcp.json.tmp").exists());
    }
}
