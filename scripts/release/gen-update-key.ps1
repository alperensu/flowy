<#
.SYNOPSIS
  Flowy güncelleme imza anahtar çiftini üretir (bir kez çalıştırılır).
.DESCRIPTION
  Gizli anahtar depo dışına yazılır (varsayılan: %USERPROFILE%\.flowy-release\flowy-update.key)
  ve parola ile şifrelenir. Açık anahtar crates/flowy-update/keys/flowy-update.pub dosyasına
  yazılır ve commit edilmelidir. Var olan gizli anahtarın üzerine asla yazmaz.
  Parola FLOWY_UPDATE_KEY_PASSWORD ortam değişkeninden okunur, yoksa sorulur.
#>
[CmdletBinding()]
param(
    [string]$SecretKeyPath = (Join-Path $env:USERPROFILE ".flowy-release\flowy-update.key"),
    [string]$PublicKeyPath
)
$ErrorActionPreference = "Stop"
$repo = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
if (-not $PublicKeyPath) {
    $PublicKeyPath = Join-Path $repo "crates\flowy-update\keys\flowy-update.pub"
}
if (Test-Path -LiteralPath $SecretKeyPath) {
    throw "Gizli anahtar zaten var: $SecretKeyPath. Mevcut anahtar korunuyor; yeni anahtar arkadaşların kurulumlarındaki güncellemeleri bozar."
}
if ((Test-Path -LiteralPath $PublicKeyPath) -and -not ((Get-Content -LiteralPath $PublicKeyPath -Raw) -match 'PLACEHOLDER')) {
    throw "Açık anahtar zaten gerçek bir anahtar: $PublicKeyPath. Değiştirmek kurulu tüm sürümlerin güncellemesini bozar; bilerek yapılacaksa önce dosyayı elle kaldırın."
}
$full = [System.IO.Path]::GetFullPath($SecretKeyPath)
if ($full.StartsWith($repo, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Gizli anahtar depo içine yazılamaz: $full"
}

Push-Location $repo
try {
    cargo run --quiet -p flowy-update --features signer --bin flowy-sign -- generate --secret-key "$full" --public-key "$PublicKeyPath"
    if ($LASTEXITCODE -ne 0) { throw "Anahtar üretilemedi (flowy-sign çıkış kodu $LASTEXITCODE)." }
} finally {
    Pop-Location
}

Write-Host ""
Write-Host "Tamam. Yapılacaklar:"
Write-Host "  1. Gizli anahtarı ve parolasını yedekleyin (ör. Bitwarden). Kaybolursa mevcut kurulumlar güncellenemez."
Write-Host "  2. Açık anahtarı commit edin: $PublicKeyPath"
Write-Host "  3. Gizli anahtarı ASLA depoya eklemeyin."
