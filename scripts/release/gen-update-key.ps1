<#
.SYNOPSIS
  Flowy güncelleme imza anahtar çiftini üretir (bir kez çalıştırılır).
.DESCRIPTION
  Gizli anahtar depo dışına yazılır (varsayılan: %USERPROFILE%\.flowy-release\flowy-update.key),
  parola ile şifrelenir ve klasörü yalnız geçerli kullanıcıya açılır (icacls).
  Açık anahtar crates/flowy-update/keys/flowy-update.pub dosyasına yazılır ve commit edilir.
  Var olan gizli anahtarın ya da gerçek bir açık anahtarın üzerine yazmaz.
  Parola varsayılan olarak gizli istemle sorulur; FLOWY_UPDATE_KEY_PASSWORD yalnız
  flowy-sign alt sürecine verilir (asla setx kullanmayın).
  -Unencrypted: parola olmadan üretir; gizli anahtarı yalnız klasör izni (ACL) korur.
  Etkileşimsiz oturumlarda kullanılır; ayrıntı ve riskler docs/release.md içinde.
  Anahtar döndürme: crates/flowy-update/src/keys.rs başındaki açıklamaya bakın.
#>
[CmdletBinding()]
param(
    [string]$SecretKeyPath = (Join-Path $env:USERPROFILE ".flowy-release\flowy-update.key"),
    [string]$PublicKeyPath,
    [switch]$Unencrypted
)
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "_common.ps1")
$envPassword = Get-EnvPassword
$repo = Get-RepoRoot
if (-not $PublicKeyPath) {
    $PublicKeyPath = Join-Path $repo "crates\flowy-update\keys\flowy-update.pub"
}
if (Test-Path -LiteralPath $SecretKeyPath) {
    throw "Gizli anahtar zaten var: $SecretKeyPath. Mevcut anahtar korunuyor; yeni anahtar arkadaşların kurulumlarındaki güncellemeleri bozar."
}
if ((Test-Path -LiteralPath $PublicKeyPath) -and -not ((Get-Content -LiteralPath $PublicKeyPath -Raw) -match 'PLACEHOLDER')) {
    throw "Açık anahtar zaten gerçek bir anahtar: $PublicKeyPath. Değiştirmek kurulu tüm sürümlerin güncellemesini bozar; döndürme için keys.rs açıklamasını izleyin."
}

$full = [System.IO.Path]::GetFullPath($SecretKeyPath)
$keyDir = Split-Path -Parent $full
# icacls replaces the folder ACL, so only touch a dedicated key folder: it must
# be named .flowy-release, must not be a drive root or the profile root, and
# may hold nothing but key files/backups if it already exists.
$dedicatedName = '.flowy-release'
if ((Split-Path -Leaf $keyDir) -ne $dedicatedName) {
    throw "Gizli anahtar ayrı bir '$dedicatedName' klasöründe olmalı (ör. %USERPROFILE%\$dedicatedName\flowy-update.key): $keyDir"
}
$profileRoot = [System.IO.Path]::GetFullPath($env:USERPROFILE).TrimEnd('\')
if ((-not (Split-Path -Parent $keyDir)) -or ($keyDir.TrimEnd('\') -ieq $profileRoot) -or ($keyDir -match '^[A-Za-z]:\\?$')) {
    throw "Anahtar klasörü sürücü kökü ya da kullanıcı profili kökü olamaz: $keyDir"
}
if (Test-Path -LiteralPath $keyDir) {
    $foreign = Get-ChildItem -LiteralPath $keyDir -Force | Where-Object { $_.PSIsContainer -or ($_.Name -notmatch '\.key(\.\d+\.bak)?$') }
    if ($foreign) { throw "Anahtar klasöründe anahtar dışı öğeler var; izinleri değiştirilmeyecek: $keyDir" }
}
$repoPrefix = $repo.TrimEnd('\') + '\'
if ($full.StartsWith($repoPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Gizli anahtar depo içine yazılamaz: $full"
}
New-Item -ItemType Directory -Force -Path $keyDir | Out-Null
# git resolves junctions/subst/8.3 names: refuse any git work tree.
if (Test-InsideGitWorkTree $keyDir) {
    throw "Gizli anahtar klasörü bir git deposunun içinde: $keyDir"
}
$me = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
& icacls $keyDir /inheritance:r /grant:r "${me}:(OI)(CI)F" | Out-Null
if ($LASTEXITCODE -ne 0) { throw "Anahtar klasörünün izinleri daraltılamadı: $keyDir" }

$exe = Build-FlowySign $repo
if ($Unencrypted) {
    if ($envPassword) { throw '-Unencrypted ile parola birlikte verilemez.' }
    $code = Invoke-FlowySign $exe @('generate', '--unencrypted', '--secret-key', $full, '--public-key', $PublicKeyPath) $null
} else {
    $password = if ($envPassword) { $envPassword } else { Read-KeyPassword -Confirm }
    $code = Invoke-FlowySign $exe @('generate', '--secret-key', $full, '--public-key', $PublicKeyPath) $password
}
if ($code -ne 0) { throw "Anahtar üretilemedi (flowy-sign çıkış kodu $code)." }

Write-Host ""
Write-Host "Tamam. Yapılacaklar:"
Write-Host "  1. Gizli anahtarı (ve varsa parolasını) yedekleyin (ör. Bitwarden). Kaybolursa mevcut kurulumlar güncellenemez."
Write-Host "  2. Açık anahtarı commit edin: $PublicKeyPath"
Write-Host "  3. Gizli anahtarı ASLA depoya eklemeyin."
