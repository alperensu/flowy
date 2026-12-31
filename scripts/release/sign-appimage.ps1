<#
.SYNOPSIS
  Flowy AppImage dosyasını güncelleme anahtarıyla imzalar ve imzayı doğrular.
.DESCRIPTION
  <dosya>.sig dosyasını yazar. Dosya adı Flowy-<sürüm>-x86_64.AppImage olmalıdır.
  Parola sign-update.ps1 ile aynı yoldan (yerel Bitwarden) alınır ve yalnız
  flowy-sign alt sürecine verilir.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$AppImage,
    [string]$SecretKeyPath = (Join-Path $env:USERPROFILE ".flowy-release\flowy-update.key"),
    [string]$BitwardenUrl = 'http://127.0.0.1:8087'
)
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "_common.ps1")
$envPassword = Get-EnvPassword
$repo = Get-RepoRoot
$public = Join-Path $repo "crates\flowy-update\keys\flowy-update.pub"
$file = (Resolve-Path -LiteralPath $AppImage).Path
$name = Split-Path -Leaf $file
if ($name -cnotmatch '^Flowy-(\d+\.\d+\.\d+)-x86_64\.AppImage$') {
    throw "Beklenmeyen dosya adı: $name (Flowy-<sürüm>-x86_64.AppImage olmalı)."
}
$version = $Matches[1]
$appVersion = Get-AppVersion $repo
if ($appVersion -ne $version) {
    throw "Sürüm uyuşmuyor: dosya adı $version, flowy-app (Cargo) $appVersion."
}
if (Test-RevokedKey (Get-Content -LiteralPath $public -Raw)) {
    throw "Depodaki açık anahtar iptal edilmiş."
}
$exe = Build-FlowySign $repo
$password = if (Test-UnencryptedSecretKey $SecretKeyPath) { $null } elseif ($envPassword) { $envPassword } else { Get-BitwardenPassword $BitwardenUrl }
$code = Invoke-FlowySign $exe @('sign', '--secret-key', $SecretKeyPath, '--public-key', $public, $file) $password
$password = $null
if ($code -ne 0) { throw "İmzalama başarısız (flowy-sign çıkış kodu $code)." }
$code = Invoke-FlowySign $exe @('verify', '--public-key', $public, $file) $null
if ($code -ne 0) { throw "İmza doğrulanamadı." }
Write-Host ("SHA-256: " + (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash.ToLowerInvariant())
