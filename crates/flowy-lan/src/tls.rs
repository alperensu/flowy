//! Self-signed host identity, its fingerprint and the TLS configurations of both sides.
//!
//! The host generates one certificate per installation (ECDSA P-256) and keeps it, with its
//! private key, in the app data directory. The receiver does no CA validation: it accepts a
//! connection only when the SHA-256 of the presented certificate equals the fingerprint it
//! pinned at pairing. TLS 1.3 only.

use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, ring};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, ServerConfig, SignatureScheme};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

const CERT_FILE: &str = "lan-host-cert.der";
const KEY_FILE: &str = "lan-host-key.pk8";

#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}

/// SHA-256 of a DER certificate as base64url without padding (43 characters).
pub fn fingerprint_of(der: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(der))
}

/// Decodes a fingerprint produced by [`fingerprint_of`].
pub fn decode_fingerprint(fp: &str) -> Option<[u8; 32]> {
    let bytes = URL_SAFE_NO_PAD.decode(fp).ok()?;
    <[u8; 32]>::try_from(bytes.as_slice()).ok()
}

/// The host's certificate and private key.
#[derive(Clone)]
pub struct HostIdentity {
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    fingerprint: String,
}

impl HostIdentity {
    /// Loads the identity from `dir`, generating and saving it on first use. A damaged file
    /// is replaced (devices must pair again then: the fingerprint changes).
    pub fn load_or_create(dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir).context("LAN kimlik klasörü oluşturulamadı")?;
        let cert_path = dir.join(CERT_FILE);
        let key_path = dir.join(KEY_FILE);
        if let (Ok(cert), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path))
            && Self::usable(&cert, &key)
        {
            // The key must be private; if that cannot be made so, refuse to run.
            ensure_private(&key_path)?;
            let fingerprint = fingerprint_of(&cert);
            return Ok(Self {
                cert_der: cert,
                key_der: key,
                fingerprint,
            });
        }
        let id = Self::generate()?;
        write_private(&key_path, &id.key_der)?;
        write_private(&cert_path, &id.cert_der)?;
        Ok(id)
    }

    fn usable(cert: &[u8], key: &[u8]) -> bool {
        !cert.is_empty() && !key.is_empty() && Self::server_config_from(cert, key).is_ok()
    }

    pub fn generate() -> anyhow::Result<Self> {
        let key = rcgen::KeyPair::generate().context("anahtar üretilemedi")?;
        let mut params = rcgen::CertificateParams::new(vec!["flowy.local".to_string()])
            .context("sertifika parametreleri")?;
        params
            .subject_alt_names
            .push(rcgen::SanType::IpAddress(Ipv4Addr::LOCALHOST.into()));
        let mut dn = rcgen::DistinguishedName::new();
        dn.push(rcgen::DnType::CommonName, "Flowy LAN host");
        params.distinguished_name = dn;
        params.not_before = rcgen::date_time_ymd(2024, 1, 1);
        params.not_after = rcgen::date_time_ymd(2099, 1, 1);
        let cert = params.self_signed(&key).context("sertifika imzalanamadı")?;
        let cert_der = cert.der().to_vec();
        Ok(Self {
            fingerprint: fingerprint_of(&cert_der),
            cert_der,
            key_der: key.serialize_der(),
        })
    }

    /// SHA-256 of the certificate, base64url without padding.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn server_config(&self) -> anyhow::Result<Arc<ServerConfig>> {
        Self::server_config_from(&self.cert_der, &self.key_der)
    }

    fn server_config_from(cert: &[u8], key: &[u8]) -> anyhow::Result<Arc<ServerConfig>> {
        let mut cfg = ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .context("TLS sürümü")?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(cert.to_vec())],
                PrivatePkcs8KeyDer::from(key.to_vec()).into(),
            )
            .context("sertifika ve anahtar uyuşmuyor")?;
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(cfg))
    }
}

#[derive(Debug)]
struct PinnedVerifier {
    expected: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let got = Sha256::digest(end_entity.as_ref());
        if bool::from(got.as_slice().ct_eq(&self.expected)) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(FINGERPRINT_MISMATCH.into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Text of the TLS error raised when the pinned fingerprint does not match.
pub const FINGERPRINT_MISMATCH: &str = "flowy-lan: sertifika parmak izi eşleşmiyor";

/// Client TLS configuration that trusts exactly one certificate (by fingerprint).
pub fn pinned_client_config(fingerprint: &str) -> anyhow::Result<ClientConfig> {
    let expected = decode_fingerprint(fingerprint).context("parmak izi geçersiz")?;
    let provider = provider();
    let mut cfg = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("TLS sürümü")?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedVerifier { expected, provider }))
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(cfg)
}

/// Writes `bytes` to `path` through a new, uniquely named temporary file that is private from
/// the moment it exists (unix: mode 0600; Windows: a protected DACL granting only the current
/// user, set at creation), then renames it into place. Fails when privacy cannot be set up.
pub fn write_private(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let mut tmp: PathBuf = path.to_path_buf();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    tmp.set_file_name(format!(
        "{}.{}.tmp",
        name.as_deref().unwrap_or("secret"),
        uuid::Uuid::new_v4().simple()
    ));
    let written = (|| -> anyhow::Result<()> {
        let mut f = create_private_new(&tmp).context("gizli dosya oluşturulamadı")?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        anyhow::Error::new(e).context("gizli dosya yerine konamadı")
    })
}

/// Makes sure an existing secret file is private, or fails: on unix it tightens the mode to
/// 0600; on Windows it rewrites the file under an owner-only DACL.
pub fn ensure_private(path: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(path)?;
        if meta.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .context("gizli dosyanın izinleri sıkılaştırılamadı")?;
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        restrict_to_owner(path).context("gizli dosyanın izinleri sıkılaştırılamadı")
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(unix)]
fn create_private_new(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
fn create_private_new(path: &Path) -> std::io::Result<std::fs::File> {
    use std::io::Error;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL};

    // SAFETY: plain Win32 calls with buffers owned here; every handle and allocation is
    // released before returning.
    unsafe {
        let buf = token_user()?;
        let sddl = owner_sddl(&buf)?;
        let mut sd = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(Error::last_os_error());
        }
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let h = CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            0,
            &attrs,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        );
        let err = Error::last_os_error();
        LocalFree(sd);
        if h == INVALID_HANDLE_VALUE {
            return Err(err);
        }
        Ok(std::fs::File::from_raw_handle(h))
    }
}

/// `D:P(A;;FA;;;<SID>)` for the current user, from the token buffer (`TOKEN_USER`).
#[cfg(windows)]
unsafe fn owner_sddl(buf: &[u8]) -> std::io::Result<Vec<u16>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::TOKEN_USER;
    // SAFETY: `buf` came from GetTokenInformation(TokenUser); the SID string is freed here.
    unsafe {
        let user = &*(buf.as_ptr().cast::<TOKEN_USER>());
        let mut sid_w: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut sid_w) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut n = 0;
        while *sid_w.add(n) != 0 {
            n += 1;
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(sid_w, n));
        LocalFree(sid_w.cast());
        Ok(format!("D:P(A;;FA;;;{sid})")
            .encode_utf16()
            .chain(Some(0))
            .collect())
    }
}

/// The current user's `TOKEN_USER` bytes.
#[cfg(windows)]
unsafe fn token_user() -> std::io::Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // SAFETY: plain Win32 calls; the token handle is closed before returning.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut len = 0u32;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
        let mut buf = vec![0u8; len.max(1) as usize];
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len);
        let err = std::io::Error::last_os_error();
        CloseHandle(token);
        if ok == 0 {
            return Err(err);
        }
        Ok(buf)
    }
}

/// Replaces the DACL of an existing file with an owner-only protected one, through a handle
/// opened with WRITE_DAC (no rewrite, no rename: nothing else can race a delete into it).
#[cfg(windows)]
fn restrict_to_owner(path: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
        SetSecurityInfo,
    };
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION,
    };
    const READ_CONTROL: u32 = 0x0002_0000;
    const WRITE_DAC: u32 = 0x0004_0000;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .access_mode(READ_CONTROL | WRITE_DAC)
        .open(path)?;
    // SAFETY: the descriptor is created and freed here; the DACL pointer points into it and
    // is used only before the free.
    unsafe {
        let buf = token_user()?;
        let sddl = owner_sddl(&buf)?;
        let mut sd = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let (mut present, mut defaulted) = (0i32, 0i32);
        let mut dacl = std::ptr::null_mut();
        let mut res = if GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) == 0
            || present == 0
        {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        };
        if res.is_ok() {
            let code = SetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            );
            if code != 0 {
                res = Err(std::io::Error::from_raw_os_error(code as i32));
            }
        }
        LocalFree(sd);
        res
    }
}

#[cfg(not(any(unix, windows)))]
fn create_private_new(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_created_once_and_reloaded() {
        let dir = tempfile::tempdir().unwrap();
        let a = HostIdentity::load_or_create(dir.path()).unwrap();
        let b = HostIdentity::load_or_create(dir.path()).unwrap();
        assert_eq!(a.fingerprint(), b.fingerprint());
        assert_eq!(a.fingerprint().len(), 43);
        assert!(decode_fingerprint(a.fingerprint()).is_some());
        a.server_config().unwrap();
    }

    #[test]
    fn a_damaged_identity_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let a = HostIdentity::load_or_create(dir.path()).unwrap();
        std::fs::write(dir.path().join(KEY_FILE), b"garbage").unwrap();
        let b = HostIdentity::load_or_create(dir.path()).unwrap();
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn bad_fingerprints_do_not_make_a_client() {
        assert!(pinned_client_config("short").is_err());
        assert!(pinned_client_config(&"A".repeat(43)).is_ok());
    }
}
