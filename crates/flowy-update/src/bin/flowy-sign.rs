//! Release tool: generate the update key pair and sign installers.
//!
//! Build with `cargo run -p flowy-update --features signer --bin flowy-sign -- <command>`.
//!
//! Commands:
//!   generate --secret-key <path> --public-key <path> [--force] [--no-password]
//!   sign     --secret-key <path> [--public-key <path>] [--no-password] <installer>
//!   verify   --public-key <path> <installer>
//!
//! The secret key is password-protected (scrypt) unless `--no-password` is
//! given, which exists only for test fixtures. The password is read from the
//! `FLOWY_UPDATE_KEY_PASSWORD` environment variable if set, otherwise prompted.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use minisign::{KeyAlgorithm, KeyPair, PublicKeyBox, SecretKey, SecretKeyBox};

const PASSWORD_ENV: &str = "FLOWY_UPDATE_KEY_PASSWORD";

type Res<T> = Result<T, String>;

#[derive(Default)]
struct Args {
    secret_key: Option<PathBuf>,
    public_key: Option<PathBuf>,
    force: bool,
    no_password: bool,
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
            "--no-password" => a.no_password = true,
            s if s.starts_with("--") => return Err(format!("bilinmeyen seçenek: {s}")),
            _ => a.positional.push(arg),
        }
    }
    Ok(a)
}

fn password() -> Option<String> {
    std::env::var(PASSWORD_ENV).ok().filter(|p| !p.is_empty())
}

fn create_file(path: &Path, force: bool) -> Res<File> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let mut o = OpenOptions::new();
    o.write(true);
    if force {
        o.create(true).truncate(true);
    } else {
        o.create_new(true);
    }
    o.open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            format!(
                "{} zaten var; üzerine yazılmadı (--force ile zorlanabilir)",
                path.display()
            )
        } else {
            format!("{}: {e}", path.display())
        }
    })
}

fn generate(a: &Args) -> Res<()> {
    let sk_path = a.secret_key.as_ref().ok_or("--secret-key gerekli")?;
    let pk_path = a.public_key.as_ref().ok_or("--public-key gerekli")?;
    if !a.force && sk_path.exists() {
        return Err(format!(
            "{} zaten var; mevcut anahtar korunuyor",
            sk_path.display()
        ));
    }
    let kp = if a.no_password {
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
    create_file(sk_path, a.force)?
        .write_all(&sk_bytes)
        .map_err(|e| e.to_string())?;
    create_file(pk_path, true)?
        .write_all(&pk_bytes)
        .map_err(|e| e.to_string())?;
    println!("Gizli anahtar: {}", sk_path.display());
    println!("Açık anahtar:  {}", pk_path.display());
    Ok(())
}

fn load_secret(path: &Path, no_password: bool) -> Res<SecretKey> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let sk_box = SecretKeyBox::from_string(&text).map_err(|e| e.to_string())?;
    if no_password {
        SecretKey::from_unencrypted_box(sk_box)
    } else {
        SecretKey::from_box(sk_box, password())
    }
    .map_err(|e| e.to_string())
}

fn sign(a: &Args) -> Res<()> {
    let sk_path = a.secret_key.as_ref().ok_or("--secret-key gerekli")?;
    let [installer] = a.positional.as_slice() else {
        return Err("imzalanacak kurulum dosyası verilmeli".into());
    };
    let installer = Path::new(installer);
    let file_name = installer
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("geçersiz dosya adı")?;
    let sk = load_secret(sk_path, a.no_password)?;
    let pk = match &a.public_key {
        Some(p) => Some(
            PublicKeyBox::from_string(&fs::read_to_string(p).map_err(|e| e.to_string())?)
                .and_then(|b| b.into_public_key())
                .map_err(|e| format!("açık anahtar okunamadı: {e}"))?,
        ),
        None => None,
    };
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // `file:<name>` is checked by the updater (binds the signature to the version).
    let trusted = format!("timestamp:{ts}\tfile:{file_name}");
    let data = File::open(installer).map_err(|e| format!("{}: {e}", installer.display()))?;
    let sig =
        minisign::sign(pk.as_ref(), &sk, data, Some(&trusted), None).map_err(|e| e.to_string())?;
    let sig_path = PathBuf::from(format!("{}.sig", installer.display()));
    create_file(&sig_path, true)?
        .write_all(sig.to_string().as_bytes())
        .map_err(|e| e.to_string())?;
    println!("İmza yazıldı: {}", sig_path.display());
    Ok(())
}

fn verify(a: &Args) -> Res<()> {
    let pk_path = a.public_key.as_ref().ok_or("--public-key gerekli")?;
    let [installer] = a.positional.as_slice() else {
        return Err("doğrulanacak kurulum dosyası verilmeli".into());
    };
    let pk = minisign_verify::PublicKey::from_file(pk_path)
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
