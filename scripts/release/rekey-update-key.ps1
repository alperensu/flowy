<#
.SYNOPSIS
  Şifresiz güncelleme gizli anahtarını Bitwarden'daki parolayla şifreler (bir kez).
.DESCRIPTION
  Parola yerel Bitwarden'dan (bw serve, 127.0.0.1:8087) alınır:
  "Beyin · Flowy · Güncelleme imza anahtarı" kaydının parola alanı (en az 20 karakter).
  Parola yalnız flowy-sign alt sürecine FLOWY_UPDATE_KEY_NEW_PASSWORD olarak verilir.
  flowy-sign rekey anahtar çiftini değiştirmez. Sıra: şifreli kopya yazılıp denenir,
  eski dosya <ad>.old olur, şifreli dosya yerine konur ve diskten yeniden denenir;
  ancak sonra .old sıfırlanıp silinir. Bir adım başarısız olursa eski anahtar geri
  konur. Ayrıntı: docs/release.md.
#>
[CmdletBinding()]
param(
    [string]$SecretKeyPath = (Join-Path $env:USERPROFILE ".flowy-release\flowy-update.key"),
    [string]$PublicKeyPath,
    [string]$BitwardenUrl = 'http://127.0.0.1:8087'
)
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "_common.ps1")
$repo = Get-RepoRoot
if (-not $PublicKeyPath) {
    $PublicKeyPath = Join-Path $repo "crates\flowy-update\keys\flowy-update.pub"
}
if (-not (Test-Path -LiteralPath $SecretKeyPath)) { throw "Gizli anahtar bulunamadı: $SecretKeyPath" }
if (-not (Test-UnencryptedSecretKey $SecretKeyPath)) { throw "Gizli anahtar zaten şifreli: $SecretKeyPath" }

$exe = Build-FlowySign $repo
$password = Get-BitwardenPassword $BitwardenUrl
$code = Invoke-FlowySign $exe @('rekey', '--secret-key', $SecretKeyPath, '--public-key', $PublicKeyPath) $password $script:NewPasswordEnv
$password = $null
if ($code -ne 0) { throw "Anahtar şifrelenemedi (flowy-sign çıkış kodu $code). Anahtarın durumu ve dosya yolları yukarıdaki iletide." }
if (Test-UnencryptedSecretKey $SecretKeyPath) { throw "Anahtar hâlâ şifresiz görünüyor: $SecretKeyPath" }
Write-Host ""
Write-Host "Tamam. Şimdi şifreli anahtar dosyasını da aynı Bitwarden kaydına ek olarak yükleyin (docs/release.md)."
