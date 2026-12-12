<#
.SYNOPSIS
  Bir Flowy kurulum dosyasını güncelleme anahtarıyla imzalar ve imzayı doğrular.
.DESCRIPTION
  <kurulum>.sig dosyasını yazar (minisign biçimi, güvenilir yorumda "file:<ad>").
  Ardından depodaki açık anahtarla doğrular ve SHA-256 özetini gösterir.
  Kurulum dosyası adı Flowy_<sürüm>_x64-setup.exe olmalıdır; GitHub sürümüne
  kurulum dosyası ile .sig dosyasını birlikte yükleyin. Etiket v<sürüm> olmalıdır.
  Şifreli anahtarın parolası yerel Bitwarden'dan (bw serve, 127.0.0.1:8087) alınır:
  "Beyin · Flowy · Güncelleme imza anahtarı" kaydının parola alanı. Oturumda
  FLOWY_UPDATE_KEY_PASSWORD varsa o kullanılır. Parola yalnız flowy-sign alt
  sürecine verilir (asla setx kullanmayın). Şifresiz anahtar parola istemez.
.EXAMPLE
  .\scripts\release\sign-update.ps1 -Installer .\dist\Flowy_0.2.0_x64-setup.exe
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Installer,
    [string]$SecretKeyPath = (Join-Path $env:USERPROFILE ".flowy-release\flowy-update.key"),
    [string]$PublicKeyPath,
    [string]$BitwardenUrl = 'http://127.0.0.1:8087'
)
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "_common.ps1")
$envPassword = Get-EnvPassword
$repo = Get-RepoRoot
if (-not $PublicKeyPath) {
    $PublicKeyPath = Join-Path $repo "crates\flowy-update\keys\flowy-update.pub"
}
$installerPath = (Resolve-Path -LiteralPath $Installer).Path
$name = Split-Path -Leaf $installerPath
if ($name -notmatch '^Flowy_\d+\.\d+\.\d+_x64-setup\.exe$') {
    throw "Beklenmeyen dosya adı: $name (Flowy_<sürüm>_x64-setup.exe olmalı; ön sürüm ve +build ekleri otomatik güncellemede yok sayılır)."
}
$nameVersion = $name -replace '^Flowy_(\d+\.\d+\.\d+)_x64-setup\.exe$', '$1'
# A mismatch would make installs report the old version and re-offer the
# update forever, so the asset-name version must equal what was built.
$appVersion = Get-AppVersion $repo
if ($appVersion -ne $nameVersion) {
    throw "Sürüm uyuşmuyor: dosya adı $nameVersion, flowy-app (Cargo) $appVersion. Önce workspace sürümünü güncelleyip yeniden paketleyin."
}
$stamped = Get-StampedVersion $installerPath
if ($stamped -and ($stamped -ne $nameVersion)) {
    throw "Sürüm uyuşmuyor: kurulum dosyasının sürüm bilgisi $stamped, dosya adı $nameVersion."
}
$appExe = Join-Path $repo 'target\release\flowy-app.exe'
if (Test-Path -LiteralPath $appExe) {
    $exeVersion = Get-StampedVersion $appExe
    if ($exeVersion -and ($exeVersion -ne $nameVersion)) {
        throw "Sürüm uyuşmuyor: target\release\flowy-app.exe $exeVersion, dosya adı $nameVersion (eski derleme mi paketlendi?)."
    }
}
$checked = @("Cargo flowy-app $appVersion")
if ($stamped) { $checked += "kurulum sürüm bilgisi $stamped" } else { $checked += 'kurulum sürüm bilgisi yok' }
if ($exeVersion) { $checked += "flowy-app.exe $exeVersion" }
Write-Host ("Sürüm denetimi: " + ($checked -join ', '))

if (-not (Test-Path -LiteralPath $SecretKeyPath)) {
    throw "Gizli anahtar bulunamadı: $SecretKeyPath (önce gen-update-key.ps1)."
}
$pubText = Get-Content -LiteralPath $PublicKeyPath -Raw
if ($pubText -match 'PLACEHOLDER') {
    throw "Depodaki açık anahtar hâlâ yer tutucu; önce gen-update-key.ps1 çalıştırın."
}
if (Test-RevokedKey $pubText) {
    throw "Depodaki açık anahtar iptal edilmiş (herkesçe bilinen test anahtarı). Gerçek anahtarı gen-update-key.ps1 ile üretin."
}

$exe = Build-FlowySign $repo
# An unencrypted key (gen-update-key.ps1 -Unencrypted) needs no password.
$password = if (Test-UnencryptedSecretKey $SecretKeyPath) { $null } elseif ($envPassword) { $envPassword } else { Get-BitwardenPassword $BitwardenUrl }
$code = Invoke-FlowySign $exe @('sign', '--secret-key', $SecretKeyPath, '--public-key', $PublicKeyPath, $installerPath) $password
$password = $null
if ($code -ne 0) { throw "İmzalama başarısız (flowy-sign çıkış kodu $code)." }
$code = Invoke-FlowySign $exe @('verify', '--public-key', $PublicKeyPath, $installerPath) $null
if ($code -ne 0) { throw "İmza doğrulanamadı." }

$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $installerPath).Hash.ToLowerInvariant()
Write-Host "SHA-256: $hash"
Write-Host "Yüklenecek dosyalar: $installerPath ve $installerPath.sig"
