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

/// Writes `bytes` to `path` through a temporary file, readable only by the current user where
/// the platform lets us say so (mode 0600; on Windows the file inherits the profile ACL and an
/// `icacls` call removes inheritance, best effort).
pub fn write_private(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let mut tmp: PathBuf = path.to_path_buf();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    tmp.set_file_name(format!("{}.tmp", name.as_deref().unwrap_or("secret")));
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp).context("gizli dosya yazılamadı")?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    restrict_to_current_user(&tmp);
    std::fs::rename(&tmp, path).context("gizli dosya yerine konamadı")?;
    Ok(())
}

#[cfg(windows)]
fn restrict_to_current_user(path: &Path) {
    use std::os::windows::process::CommandExt;
    let Ok(user) = std::env::var("USERNAME") else {
        return;
    };
    if user.is_empty() || user.contains(['"', ':', '\\', '/']) {
        return;
    }
    // Best effort: a failure leaves the (already per-user) profile ACL in place.
    let _ = std::process::Command::new("icacls")
        .arg(path)
        .args(["/inheritance:r", "/grant:r"])
        .arg(format!("{user}:F"))
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(not(windows))]
fn restrict_to_current_user(_path: &Path) {}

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
