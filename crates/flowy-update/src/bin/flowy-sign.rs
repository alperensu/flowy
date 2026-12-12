//! Release tool: generate the update key pair and sign installers.
//!
//! Build it once, without any password in the environment, then run the exe
//! directly (the release scripts do exactly this):
//! `cargo build --locked --release -p flowy-update --features signer --bin flowy-sign`
//!
//! Commands:
//!   generate --secret-key <path> --public-key <path> [--force] [--unencrypted]
//!   sign     --secret-key <path> --public-key <path> <installer>
//!   verify   --public-key <path> <installer>
//!   rekey    --secret-key <path> [--public-key <path>]
//!
//! The secret key is password-protected (scrypt) unless `--unencrypted` is
//! given; an unencrypted key relies only on the ACL of its folder (see
//! docs/release.md). The password is prompted interactively, or taken from
//! `FLOWY_UPDATE_KEY_PASSWORD` when the release scripts set it for this child
//! process only. Never persist that variable (no `setx`). `sign` detects an
//! unencrypted key and then never asks for a password. `--force` never deletes a key: existing files are
//! renamed to `<name>.<unix-time>.bak` first.
//!
//! `rekey` encrypts an existing *unencrypted* secret key in place with the
//! password in `FLOWY_UPDATE_KEY_NEW_PASSWORD` (at least 20 characters). The
//! key pair is unchanged: the result is loaded back with that password and a
//! sign + verify roundtrip against the public key must pass. The original is
//! moved to `<name>.old`, the encrypted key is put in place and reloaded from
//! disk; only then is `.old` overwritten with zeros and deleted (best effort
//! on SSD/journaled file systems). Any failure restores the original; no
//! `.bak` is kept. See `rekey_inner` for the exact order.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use flowy_update::is_revoked_public_key;
use minisign::{KeyAlgorithm, KeyPair, PublicKeyBox, SecretKey, SecretKeyBox};

const PASSWORD_ENV: &str = "FLOWY_UPDATE_KEY_PASSWORD";
const NEW_PASSWORD_ENV: &str = "FLOWY_UPDATE_KEY_NEW_PASSWORD";
const MIN_NEW_PASSWORD_CHARS: usize = 20;
const SECRET_KEY_COMMENT: &str = "Flowy update secret key";
/// Layout of `SecretKey::to_bytes`: 2 sig alg, 2 kdf alg, 2 chk alg,
/// 32 salt, 8 opslimit, 8 memlimit, then keynum (8) + sk (64) + chk (32).
const SK_HEADER_LEN: usize = 54;
const SK_ENCODED_LEN: usize = SK_HEADER_LEN + 8 + 64 + 32;

type Res<T> = Result<T, String>;

#[derive(Default)]
struct Args {
    secret_key: Option<PathBuf>,
    public_key: Option<PathBuf>,
    force: bool,
    unencrypted: bool,
    positional: Vec<String>,
}

fn parse(mut it: impl Iterator<Item = String>) -> Res<Args> {
    let mut a = Args::default();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--secret-key" => {
                a.secret_key = Some(it.next().ok_or("--secret-key değer ister")?.into())
            }
            "--public-key" => {
                a.public_key = Some(it.next().ok_or("--public-key değer ister")?.into())
            }
            "--force" => a.force = true,
            "--unencrypted" => a.unencrypted = true,
            s if s.starts_with("--") => return Err(format!("bilinmeyen seçenek: {s}")),
            _ => a.positional.push(arg),
        }
    }
    Ok(a)
}

fn password() -> Option<String> {
    std::env::var(PASSWORD_ENV).ok().filter(|p| !p.is_empty())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn is_placeholder(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|t| t.contains("PLACEHOLDER"))
}

/// Moves an existing file aside (`<name>.<unix-time>.bak`) instead of deleting it.
fn backup(path: &Path) -> Res<()> {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}.bak", now()));
    let bak = PathBuf::from(name);
    fs::rename(path, &bak).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("Eski dosya yedeklendi: {}", bak.display());
    Ok(())
}

fn write_new(path: &Path, bytes: &[u8]) -> Res<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut f| f.write_all(bytes))
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn generate(a: &Args) -> Res<()> {
    let sk_path = a.secret_key.as_ref().ok_or("--secret-key gerekli")?;
    let pk_path = a.public_key.as_ref().ok_or("--public-key gerekli")?;
    let pk_replaceable = !pk_path.exists() || is_placeholder(pk_path);
    if !a.force && sk_path.exists() {
        return Err(format!(
            "{} zaten var; mevcut anahtar korunuyor",
            sk_path.display()
        ));
    }
    if !a.force && !pk_replaceable {
        return Err(format!(
            "{} gerçek bir açık anahtar içeriyor; korunuyor",
            pk_path.display()
        ));
    }
    let kp = if a.unencrypted {
        KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519)
    } else {
        KeyPair::generate_encrypted_keypair(KeyAlgorithm::Ed25519, password())
    }
    .map_err(|e| e.to_string())?;
    let sk_bytes = kp
        .sk
        .to_box(Some(SECRET_KEY_COMMENT))
        .map_err(|e| e.to_string())?
        .to_bytes();
    let pk_bytes = kp.pk.to_box().map_err(|e| e.to_string())?.to_bytes();
    if sk_path.exists() {
        backup(sk_path)?;
    }
    if pk_path.exists() {
        if pk_replaceable {
            fs::remove_file(pk_path).map_err(|e| format!("{}: {e}", pk_path.display()))?;
        } else {
            backup(pk_path)?;
        }
    }
    write_new(sk_path, &sk_bytes)?;
    write_new(pk_path, &pk_bytes)?;
    println!("Gizli anahtar: {}", sk_path.display());
    println!("Açık anahtar:  {}", pk_path.display());
    Ok(())
}

fn load_public(path: &Path) -> Res<String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if text.contains("PLACEHOLDER") {
        return Err("açık anahtar hâlâ yer tutucu".into());
    }
    if is_revoked_public_key(&text) {
        return Err("açık anahtar iptal edilmiş anahtarlar listesinde".into());
    }
    Ok(text)
}

fn sign(a: &Args) -> Res<()> {
    let sk_path = a.secret_key.as_ref().ok_or("--secret-key gerekli")?;
    let pk_path = a.public_key.as_ref().ok_or("--public-key gerekli")?;
    let [installer] = a.positional.as_slice() else {
        return Err("imzalanacak kurulum dosyası verilmeli".into());
    };
    let installer = Path::new(installer);
    let file_name = installer
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("geçersiz dosya adı")?;
    let pk = PublicKeyBox::from_string(&load_public(pk_path)?)
        .and_then(|b| b.into_public_key())
        .map_err(|e| format!("açık anahtar okunamadı: {e}"))?;
    let text = fs::read_to_string(sk_path).map_err(|e| format!("{}: {e}", sk_path.display()))?;
    let sk_box = || SecretKeyBox::from_string(&text).map_err(|e| e.to_string());
    // An unencrypted key loads without a prompt; an encrypted one is refused
    // here ("might be encrypted") and then decrypted with the password.
    let sk = match SecretKey::from_unencrypted_box(sk_box()?) {
        Ok(sk) => sk,
        Err(_) => SecretKey::from_box(sk_box()?, password()).map_err(|e| e.to_string())?,
    };
    // `file:<name>` is checked by the updater (binds the signature to the version).
    let trusted = format!("timestamp:{}\tfile:{file_name}", now());
    let data = File::open(installer).map_err(|e| format!("{}: {e}", installer.display()))?;
    // Passing the public key makes minisign check that it matches the secret key.
    let sig =
        minisign::sign(Some(&pk), &sk, data, Some(&trusted), None).map_err(|e| e.to_string())?;
    let sig_path = PathBuf::from(format!("{}.sig", installer.display()));
    if sig_path.exists() {
        fs::remove_file(&sig_path).map_err(|e| format!("{}: {e}", sig_path.display()))?;
    }
    write_new(&sig_path, sig.to_string().as_bytes())?;
    println!("İmza yazıldı: {}", sig_path.display());
    Ok(())
}

fn verify(a: &Args) -> Res<()> {
    let pk_path = a.public_key.as_ref().ok_or("--public-key gerekli")?;
    let [installer] = a.positional.as_slice() else {
        return Err("doğrulanacak kurulum dosyası verilmeli".into());
    };
    let pk = minisign_verify::PublicKey::decode(load_public(pk_path)?.trim())
        .map_err(|e| format!("açık anahtar okunamadı: {e}"))?;
    let sig = minisign_verify::Signature::from_file(format!("{installer}.sig"))
        .map_err(|e| format!("imza okunamadı: {e}"))?;
    let data = fs::read(installer).map_err(|e| format!("{installer}: {e}"))?;
    pk.verify(&data, &sig, false)
        .map_err(|e| format!("imza geçersiz: {e}"))?;
    let name = Path::new(installer)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let wanted = format!("file:{name}");
    if !sig
        .trusted_comment()
        .split_whitespace()
        .any(|t| t == wanted)
    {
        return Err("imza bu dosya adına ait değil".into());
    }
    println!("İmza geçerli: {installer}");
    Ok(())
}

/// Overwrites `v` with zeros (best effort; the optimizer may not elide it
/// because the buffer is observed through `black_box`).
fn wipe(v: &mut [u8]) {
    v.fill(0);
    std::hint::black_box(&*v);
}

fn default_public_key() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("keys/flowy-update.pub")
}

fn rekey(a: &Args) -> Res<()> {
    let sk_path = a.secret_key.as_ref().ok_or("--secret-key gerekli")?;
    let pk_path = a.public_key.clone().unwrap_or_else(default_public_key);
    let password = std::env::var(NEW_PASSWORD_ENV).unwrap_or_default();
    rekey_with(sk_path, &pk_path, &password)?;
    println!("Gizli anahtar parolayla şifrelendi: {}", sk_path.display());
    Ok(())
}

/// Test-only fault injection for [`rekey_inner`].
#[derive(Default, Clone, Copy)]
struct RekeyFaults {
    /// Step 2 fails as if the temp file could not be moved into place.
    persist: bool,
    /// Step 3 fails as if the installed file could not be reloaded.
    reload: bool,
}

/// Encrypts the unencrypted key at `sk_path` with `password`; see the module
/// docs.
fn rekey_with(sk_path: &Path, pk_path: &Path, password: &str) -> Res<()> {
    rekey_inner(sk_path, pk_path, password, RekeyFaults::default())
}

/// `<sk_path>.old`: the original while the encrypted key is put in place.
fn old_path(sk_path: &Path) -> PathBuf {
    let mut name = sk_path.as_os_str().to_owned();
    name.push(".old");
    PathBuf::from(name)
}

/// Loads `path` with `password`, signs a probe and verifies it with the
/// public key in `pk_path`. `sign(Some(&pk), ..)` also checks the key ids.
fn check_encrypted(path: &Path, pk_path: &Path, password: &str) -> Res<()> {
    let pk = PublicKeyBox::from_string(&load_public(pk_path)?)
        .and_then(|b| b.into_public_key())
        .map_err(|e| format!("açık anahtar okunamadı: {e}"))?;
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let sk = SecretKeyBox::from_string(&text)
        .and_then(|b| SecretKey::from_box(b, Some(password.to_owned())))
        .map_err(|e| format!("şifreli anahtar geri yüklenemedi: {e}"))?;
    let probe = b"flowy rekey roundtrip";
    let sig = minisign::sign(Some(&pk), &sk, &probe[..], Some("rekey"), None)
        .map_err(|e| format!("deneme imzası atılamadı: {e}"))?;
    let vpk = minisign_verify::PublicKey::decode(load_public(pk_path)?.trim())
        .map_err(|e| format!("açık anahtar okunamadı: {e}"))?;
    let vsig = minisign_verify::Signature::decode(&sig.to_string())
        .map_err(|e| format!("deneme imzası okunamadı: {e}"))?;
    vpk.verify(probe, &vsig, false)
        .map_err(|e| format!("deneme imzası doğrulanamadı: {e}"))
}

/// Overwrites `path` with zeros, then deletes it.
fn zero_and_remove(path: &Path) -> std::io::Result<()> {
    let len = fs::metadata(path)?.len() as usize;
    let mut f = OpenOptions::new().write(true).open(path)?;
    f.write_all(&vec![0u8; len])?;
    f.sync_all()?;
    drop(f);
    fs::remove_file(path)
}

/// Puts `.old` back at `sk_path` after a failed step; describes the outcome.
fn restore_old(old: &Path, sk_path: &Path) -> String {
    match fs::rename(old, sk_path) {
        Ok(()) => "eski şifresiz anahtar geri yerine kondu".into(),
        Err(e) => format!(
            "eski anahtar geri konamadı ({e}); ŞİFRESİZ anahtar şu dosyada: {}; elle {} adına taşıyın",
            old.display(),
            sk_path.display()
        ),
    }
}

/// Order (no step loses the key):
/// 1. write + check the encrypted key in a temp file next to `sk_path`;
/// 2. rename the original to `<name>.old`;
/// 3. move the temp file to `sk_path` (on failure the temp file is kept and
///    `.old` is restored);
/// 4. reload `sk_path` from disk with the password + sign/verify (on failure
///    the new file is moved to `<name>.rekey-failed` and `.old` restored);
/// 5. only then zero and delete `.old`.
fn rekey_inner(sk_path: &Path, pk_path: &Path, password: &str, faults: RekeyFaults) -> Res<()> {
    if password.trim().is_empty() || password.chars().count() < MIN_NEW_PASSWORD_CHARS {
        return Err(format!(
            "{NEW_PASSWORD_ENV} en az {MIN_NEW_PASSWORD_CHARS} karakter olmalı"
        ));
    }
    load_public(pk_path)?;
    let old = old_path(sk_path);
    if fs::symlink_metadata(&old).is_ok() {
        return Err(format!(
            "{} zaten var (önceki yarım kalmış rekey?); elle inceleyin, içinde şifresiz anahtar olabilir",
            old.display()
        ));
    }
    let text = fs::read_to_string(sk_path).map_err(|e| format!("{}: {e}", sk_path.display()))?;
    let plain = SecretKeyBox::from_string(&text)
        .and_then(SecretKey::from_unencrypted_box)
        .map_err(|_| {
            "gizli anahtar şifresiz değil ya da okunamadı; rekey yalnız şifresiz anahtarı şifreler"
                .to_string()
        })?;
    let mut plain_bytes = plain.to_bytes();
    if plain_bytes.len() != SK_ENCODED_LEN
        || plain_bytes[SK_ENCODED_LEN - 32..].iter().all(|b| *b == 0)
    {
        wipe(&mut plain_bytes);
        return Err("gizli anahtar beklenmeyen biçimde (sağlama toplamı yok)".into());
    }
    let encrypted = encrypt_with(&mut plain_bytes, password);
    wipe(&mut plain_bytes);
    let sk_box = encrypted?
        .to_box(Some(SECRET_KEY_COMMENT))
        .map_err(|e| e.to_string())?;

    // 1. Encrypted key in a temp file in the same dir (same ACL), checked.
    let dir = sk_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = tempfile::Builder::new()
        .prefix(".rekey-")
        .suffix(".tmp")
        .tempfile_in(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    tmp.write_all(&sk_box.to_bytes())
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|e| format!("geçici dosya yazılamadı: {e}"))?;
    check_encrypted(tmp.path(), pk_path, password)?;

    // 2. Original aside. Until here nothing changed (the temp is dropped).
    fs::rename(sk_path, &old).map_err(|e| format!("eski anahtar taşınamadı: {e}"))?;

    // 3. Encrypted key into place; never delete the temp on failure.
    let persisted = if faults.persist {
        Err((
            tmp.keep().map(|(_, p)| p).ok(),
            "deneme hatası (persist)".to_string(),
        ))
    } else {
        tmp.persist(sk_path).map(drop).map_err(|e| {
            let msg = e.error.to_string();
            (e.file.keep().map(|(_, p)| p).ok(), msg)
        })
    };
    if let Err((kept, msg)) = persisted {
        let kept = kept.map_or("(geçici dosya tutulamadı)".into(), |p| {
            p.display().to_string()
        });
        return Err(format!(
            "şifreli anahtar yerine konamadı: {msg}; şifreli kopya: {kept}; {}",
            restore_old(&old, sk_path)
        ));
    }

    // 4. Reload what is now on disk at the real path.
    let check_pw = if faults.reload {
        "deneme-hatası-yanlış-parola-xx"
    } else {
        password
    };
    if let Err(e) = check_encrypted(sk_path, pk_path, check_pw) {
        let mut failed = sk_path.as_os_str().to_owned();
        failed.push(".rekey-failed");
        let failed = PathBuf::from(failed);
        let moved = match fs::rename(sk_path, &failed) {
            Ok(()) => format!("şifreli dosya {} adına taşındı", failed.display()),
            Err(m) => {
                return Err(format!(
                    "yeni anahtar doğrulanamadı: {e}; şifreli dosya kenara alınamadı ({m}); ŞİFRESİZ anahtar şu dosyada: {}",
                    old.display()
                ));
            }
        };
        return Err(format!(
            "yeni anahtar doğrulanamadı: {e}; {moved}; {}",
            restore_old(&old, sk_path)
        ));
    }

    // 5. Only now remove the unencrypted original.
    zero_and_remove(&old).map_err(|e| {
        format!(
            "şifreli anahtar yerinde ve doğrulandı, ama ŞİFRESİZ eski dosya silinemedi ({e}): {}; elle silin",
            old.display()
        )
    })
}

/// Encrypts plaintext `SecretKey::to_bytes` with `password` using minisign's
/// own KDF parameters. minisign exposes no API to encrypt an existing key, so
/// a throwaway key is generated and encrypted with the same password; its
/// header (kdf alg, random salt, limits) is reused and the scrypt keystream
/// is recovered as `encrypted ^ decrypted` of that throwaway key.
fn encrypt_with(plain: &mut [u8], password: &str) -> Res<SecretKey> {
    let throwaway =
        KeyPair::generate_encrypted_keypair(KeyAlgorithm::Ed25519, Some(password.to_owned()))
            .map_err(|e| e.to_string())?;
    let mut enc = throwaway.sk.to_bytes();
    let mut dec = SecretKey::from_box(
        throwaway.sk.to_box(None).map_err(|e| e.to_string())?,
        Some(password.to_owned()),
    )
    .map_err(|e| e.to_string())?
    .to_bytes();
    let ok = enc.len() == SK_ENCODED_LEN
        && dec.len() == SK_ENCODED_LEN
        && enc[..2] == plain[..2]
        && enc[4..6] == plain[4..6];
    let result = if ok {
        let mut out = enc[..SK_HEADER_LEN].to_vec();
        for i in SK_HEADER_LEN..SK_ENCODED_LEN {
            out.push(plain[i] ^ enc[i] ^ dec[i]);
        }
        let sk = SecretKey::from_bytes(&out).map_err(|e| e.to_string());
        wipe(&mut out);
        sk
    } else {
        Err("beklenmeyen minisign anahtar biçimi".into())
    };
    wipe(&mut enc);
    wipe(&mut dec);
    result
}

fn main() -> ExitCode {
    let mut it = std::env::args().skip(1);
    let cmd = it.next().unwrap_or_default();
    let result = parse(it).and_then(|a| match cmd.as_str() {
        "generate" => generate(&a),
        "sign" => sign(&a),
        "verify" => verify(&a),
        "rekey" => rekey(&a),
        _ => Err(
            "kullanım: flowy-sign generate|sign|verify|rekey ... (ayrıntı: kaynak başlığı)".into(),
        ),
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hata: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PW: &str = "test-only-password-123456";

    fn setup(dir: &Path, encrypted: bool) -> (PathBuf, PathBuf) {
        let kp = if encrypted {
            KeyPair::generate_encrypted_keypair(KeyAlgorithm::Ed25519, Some(PW.into()))
        } else {
            KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519)
        }
        .unwrap();
        let sk = dir.join("k.key");
        let pk = dir.join("k.pub");
        fs::write(
            &sk,
            kp.sk.to_box(Some(SECRET_KEY_COMMENT)).unwrap().to_bytes(),
        )
        .unwrap();
        fs::write(&pk, kp.pk.to_box().unwrap().to_bytes()).unwrap();
        (sk, pk)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn rekey_encrypts_and_keeps_key_pair() {
        let dir = tempfile::tempdir().unwrap();
        let (sk, pk) = setup(dir.path(), false);
        let pub_before = fs::read(&pk).unwrap();
        let plain = SecretKey::from_unencrypted_box(
            SecretKeyBox::from_string(&fs::read_to_string(&sk).unwrap()).unwrap(),
        )
        .unwrap();

        rekey_with(&sk, &pk, PW).unwrap();

        assert_eq!(fs::read(&pk).unwrap(), pub_before, "public key changed");
        assert_eq!(
            names(dir.path()),
            ["k.key", "k.pub"],
            "temp/backup left behind"
        );
        let text = fs::read_to_string(&sk).unwrap();
        assert!(
            SecretKey::from_unencrypted_box(SecretKeyBox::from_string(&text).unwrap()).is_err()
        );
        assert!(
            SecretKey::from_box(
                SecretKeyBox::from_string(&text).unwrap(),
                Some("wrong-password-xxxxxxxx".into())
            )
            .is_err()
        );
        let dec = SecretKey::from_box(SecretKeyBox::from_string(&text).unwrap(), Some(PW.into()))
            .unwrap();
        assert_eq!(dec.keynum(), plain.keynum());

        // The normal sign command (env password) works with the new key and
        // the signature verifies against the unchanged public key.
        let pkey = PublicKeyBox::from_string(&fs::read_to_string(&pk).unwrap())
            .unwrap()
            .into_public_key()
            .unwrap();
        let sig = minisign::sign(Some(&pkey), &dec, &b"data"[..], None, None).unwrap();
        let vpk =
            minisign_verify::PublicKey::decode(fs::read_to_string(&pk).unwrap().trim()).unwrap();
        vpk.verify(
            b"data",
            &minisign_verify::Signature::decode(&sig.to_string()).unwrap(),
            false,
        )
        .unwrap();
    }

    #[test]
    fn rekey_refuses_short_password_and_leaves_key() {
        let dir = tempfile::tempdir().unwrap();
        let (sk, pk) = setup(dir.path(), false);
        let before = fs::read(&sk).unwrap();
        for pw in ["", "                         ", "short-password"] {
            assert!(rekey_with(&sk, &pk, pw).is_err());
        }
        assert_eq!(fs::read(&sk).unwrap(), before);
        assert_eq!(names(dir.path()), ["k.key", "k.pub"]);
    }

    #[test]
    fn rekey_refuses_encrypted_key() {
        let dir = tempfile::tempdir().unwrap();
        let (sk, pk) = setup(dir.path(), true);
        let before = fs::read(&sk).unwrap();
        assert!(rekey_with(&sk, &pk, PW).is_err());
        assert_eq!(fs::read(&sk).unwrap(), before);
        assert_eq!(names(dir.path()), ["k.key", "k.pub"]);
    }

    fn unencrypted_loads(path: &Path) -> bool {
        SecretKeyBox::from_string(&fs::read_to_string(path).unwrap())
            .and_then(SecretKey::from_unencrypted_box)
            .is_ok()
    }

    #[test]
    fn rekey_persist_failure_restores_original_and_keeps_encrypted_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (sk, pk) = setup(dir.path(), false);
        let before = fs::read(&sk).unwrap();
        let faults = RekeyFaults {
            persist: true,
            ..Default::default()
        };
        let err = rekey_inner(&sk, &pk, PW, faults).unwrap_err();
        assert!(err.contains("geri yerine kondu"), "{err}");
        assert_eq!(fs::read(&sk).unwrap(), before);
        assert!(unencrypted_loads(&sk));
        let left = names(dir.path());
        assert!(!left.iter().any(|n| n.ends_with(".old")), "{left:?}");
        let kept: Vec<_> = left.iter().filter(|n| n.starts_with(".rekey-")).collect();
        assert_eq!(kept.len(), 1, "{left:?}");
        let text = fs::read_to_string(dir.path().join(kept[0])).unwrap();
        SecretKey::from_box(SecretKeyBox::from_string(&text).unwrap(), Some(PW.into())).unwrap();
    }

    #[test]
    fn rekey_reload_failure_restores_original() {
        let dir = tempfile::tempdir().unwrap();
        let (sk, pk) = setup(dir.path(), false);
        let before = fs::read(&sk).unwrap();
        let faults = RekeyFaults {
            reload: true,
            ..Default::default()
        };
        let err = rekey_inner(&sk, &pk, PW, faults).unwrap_err();
        assert!(err.contains("geri yerine kondu"), "{err}");
        assert_eq!(fs::read(&sk).unwrap(), before);
        assert!(unencrypted_loads(&sk));
        assert_eq!(names(dir.path()), ["k.key", "k.key.rekey-failed", "k.pub"]);
    }

    #[test]
    fn rekey_refuses_leftover_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let (sk, pk) = setup(dir.path(), false);
        fs::write(dir.path().join("k.key.old"), b"x").unwrap();
        let before = fs::read(&sk).unwrap();
        assert!(rekey_with(&sk, &pk, PW).is_err());
        assert_eq!(fs::read(&sk).unwrap(), before);
        assert_eq!(fs::read(dir.path().join("k.key.old")).unwrap(), b"x");
    }

    #[test]
    fn rekey_refuses_mismatched_public_key() {
        let dir = tempfile::tempdir().unwrap();
        let (sk, _) = setup(dir.path(), false);
        let other = tempfile::tempdir().unwrap();
        let (_, other_pk) = setup(other.path(), false);
        let before = fs::read(&sk).unwrap();
        assert!(rekey_with(&sk, &other_pk, PW).is_err());
        assert_eq!(fs::read(&sk).unwrap(), before);
        assert_eq!(names(dir.path()), ["k.key", "k.pub"]);
    }
}
