<#
.SYNOPSIS
  Bir Flowy kurulum dosyasını güncelleme anahtarıyla imzalar ve imzayı doğrular.
.DESCRIPTION
  <kurulum>.sig dosyasını yazar (minisign biçimi, güvenilir yorumda "file:<ad>").
  Ardından depodaki açık anahtarla doğrular ve SHA-256 özetini gösterir.
  Kurulum dosyası adı Flowy_<sürüm>_x64-setup.exe olmalıdır; GitHub sürümüne
  kurulum dosyası ile .sig dosyasını birlikte yükleyin. Etiket v<sürüm> olmalıdır.
  Parola FLOWY_UPDATE_KEY_PASSWORD ortam değişkeninden okunur, yoksa sorulur.
.EXAMPLE
  .\scripts\release\sign-update.ps1 -Installer .\dist\Flowy_0.2.0_x64-setup.exe
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Installer,
    [string]$SecretKeyPath = (Join-Path $env:USERPROFILE ".flowy-release\flowy-update.key"),
    [string]$PublicKeyPath
)
$ErrorActionPreference = "Stop"
$repo = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
if (-not $PublicKeyPath) {
    $PublicKeyPath = Join-Path $repo "crates\flowy-update\keys\flowy-update.pub"
}
$installerPath = (Resolve-Path -LiteralPath $Installer).Path
$name = Split-Path -Leaf $installerPath
if ($name -notmatch '^Flowy_\d+\.\d+\.\d+_x64-setup\.exe$') {
    throw "Beklenmeyen dosya adı: $name (Flowy_<sürüm>_x64-setup.exe olmalı; ön sürümler otomatik güncellemede yok sayılır)."
}
if (-not (Test-Path -LiteralPath $SecretKeyPath)) {
    throw "Gizli anahtar bulunamadı: $SecretKeyPath (önce gen-update-key.ps1)."
}
if ((Get-Content -LiteralPath $PublicKeyPath -Raw) -match 'PLACEHOLDER') {
    throw "Depodaki açık anahtar hâlâ yer tutucu; önce gen-update-key.ps1 çalıştırın."
}

Push-Location $repo
try {
    cargo run --quiet -p flowy-update --features signer --bin flowy-sign -- sign --secret-key "$SecretKeyPath" --public-key "$PublicKeyPath" "$installerPath"
    if ($LASTEXITCODE -ne 0) { throw "İmzalama başarısız (flowy-sign çıkış kodu $LASTEXITCODE)." }
    cargo run --quiet -p flowy-update --features signer --bin flowy-sign -- verify --public-key "$PublicKeyPath" "$installerPath"
    if ($LASTEXITCODE -ne 0) { throw "İmza doğrulanamadı." }
} finally {
    Pop-Location
}

$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $installerPath).Hash.ToLowerInvariant()
Write-Host "SHA-256: $hash"
Write-Host "Yüklenecek dosyalar: $installerPath ve $installerPath.sig"
