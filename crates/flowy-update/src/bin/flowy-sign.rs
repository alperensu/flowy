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
//!
//! The secret key is password-protected (scrypt) unless `--unencrypted` is
//! given; an unencrypted key relies only on the ACL of its folder (see
//! docs/release.md). The password is prompted interactively, or taken from
//! `FLOWY_UPDATE_KEY_PASSWORD` when the release scripts set it for this child
//! process only. Never persist that variable (no `setx`). `sign` detects an
//! unencrypted key and then never asks for a password. `--force` never deletes a key: existing files are
//! renamed to `<name>.<unix-time>.bak` first.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use flowy_update::is_revoked_public_key;
use minisign::{KeyAlgorithm, KeyPair, PublicKeyBox, SecretKey, SecretKeyBox};

const PASSWORD_ENV: &str = "FLOWY_UPDATE_KEY_PASSWORD";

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
        .to_box(Some("Flowy update secret key"))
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

fn main() -> ExitCode {
    let mut it = std::env::args().skip(1);
    let cmd = it.next().unwrap_or_default();
    let result = parse(it).and_then(|a| match cmd.as_str() {
        "generate" => generate(&a),
        "sign" => sign(&a),
        "verify" => verify(&a),
        _ => Err("kullanım: flowy-sign generate|sign|verify ... (ayrıntı: kaynak başlığı)".into()),
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hata: {e}");
            ExitCode::FAILURE
        }
    }
}
