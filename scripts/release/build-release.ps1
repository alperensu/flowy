<#
.SYNOPSIS
  Flowy sürüm dosyalarını tek komutla üretir: derleme, kurulum, taşınabilir zip, imza.
.DESCRIPTION
  1. cargo build --locked --release -p flowy-app -p flowy-mcp
  2. target\flowy-dist\stage altına Flowy.exe + flowy-mcp.exe + Visual C++ çalışma zamanı DLL'leri
  3. cargo-packager (NSIS, kullanıcı başına, UAC yok) -> Flowy_<sürüm>_x64-setup.exe
  4. Flowy_<sürüm>_x64-portable.zip (exe + DLL'ler + boş flowy-portable işaret dosyası)
  5. sign-update.ps1 ile kurulum dosyasını imzalar (.sig) ve doğrular
  6. SHA-256 özetlerini yazar (SHA256SUMS.txt) ve gösterir
  Çıktı: dist\<sürüm>\ (git dışı). Ayrıntı: docs/release.md.
.PARAMETER CrtDir
  Microsoft.VC14x.CRT (x64) klasörü. Verilmezse Visual Studio kurulumlarında aranır.
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\release\build-release.ps1
#>
[CmdletBinding()]
param(
    [string]$CrtDir
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '_common.ps1')
$repo = Get-RepoRoot

function Invoke-Native([string]$What, [scriptblock]$Block) {
    # Native stderr must not become a terminating error; check the exit code.
    $ErrorActionPreference = 'Continue'
    & $Block
    if ($LASTEXITCODE -ne 0) { throw "$What başarısız (çıkış kodu $LASTEXITCODE)." }
}

function New-PortableZip([string]$SourceDir, [string]$ZipPath) {
    # Explicit entry names with '/': ZipFile.CreateFromDirectory on .NET
    # Framework (PS 5.1) writes '\' separators, which other unzippers misread.
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $root = Split-Path -Leaf $SourceDir
    $stream = [System.IO.File]::Open($ZipPath, [System.IO.FileMode]::CreateNew)
    try {
        $archive = New-Object System.IO.Compression.ZipArchive($stream, [System.IO.Compression.ZipArchiveMode]::Create)
        try {
            Get-ChildItem -LiteralPath $SourceDir -File | Sort-Object Name | ForEach-Object {
                $entry = "$root/$($_.Name)"
                [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $_.FullName, $entry, [System.IO.Compression.CompressionLevel]::Optimal)
            }
        } finally { $archive.Dispose() }
    } finally { $stream.Dispose() }
    $bad = @(Get-ZipEntryNames $ZipPath | Where-Object { $_ -match '\\' })
    if ($bad.Count -gt 0) { throw "Zip girdilerinde ters eğik çizgi var: $($bad -join ', ')" }
}

function Get-ZipEntryNames([string]$ZipPath) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $z = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
    try { return @($z.Entries | ForEach-Object { $_.FullName }) } finally { $z.Dispose() }
}

function Find-CrtDir {
    $roots = @("${env:ProgramFiles}\Microsoft Visual Studio", "${env:ProgramFiles(x86)}\Microsoft Visual Studio")
    $found = foreach ($root in $roots) {
        if (Test-Path -LiteralPath $root) {
            Get-ChildItem -Path (Join-Path $root '*\*\VC\Redist\MSVC\*\x64\Microsoft.VC14*.CRT') -Directory -ErrorAction SilentlyContinue
        }
    }
    $best = $found | Sort-Object { [version](Split-Path -Leaf (Split-Path -Parent (Split-Path -Parent $_.FullName))) } -Descending | Select-Object -First 1
    if (-not $best) { throw 'Visual C++ çalışma zamanı klasörü (Microsoft.VC14x.CRT, x64) bulunamadı; -CrtDir ile verin.' }
    return $best.FullName
}

$version = Get-AppVersion $repo
Push-Location $repo
try {
    $head = (& git rev-parse --short HEAD).Trim()
    $dirty = @(& git status --porcelain --untracked-files=no)
} finally { Pop-Location }
Write-Host "Flowy $version, commit $head"
if ($dirty.Count -gt 0) {
    Write-Warning "Çalışma ağacında commit edilmemiş $($dirty.Count) değişiklik var; bu derleme HEAD ile birebir aynı değil."
}

# 1. Derleme
Push-Location $repo
try {
    Invoke-Native 'cargo build' { cargo build --locked --release -p flowy-app -p flowy-mcp }
} finally { Pop-Location }
$appExe = Join-Path $repo 'target\release\flowy-app.exe'
$stamped = Get-StampedVersion $appExe
if ($stamped -ne $version) { throw "flowy-app.exe sürüm bilgisi '$stamped', Cargo sürümü $version." }

# 2. Hazırlık klasörü
$work = Join-Path $repo 'target\flowy-dist'
$stage = Join-Path $work 'stage'
if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item -LiteralPath $appExe -Destination (Join-Path $stage 'Flowy.exe')
# Yapay zekâ ajanları (MCP) köprüsü Flowy.exe'nin yanında gönderilir (kurulum ve taşınabilir zip).
$mcpExe = Join-Path $repo 'target\release\flowy-mcp.exe'
if (-not (Test-Path -LiteralPath $mcpExe)) { throw "flowy-mcp.exe oluşmadı: $mcpExe" }
Copy-Item -LiteralPath $mcpExe -Destination (Join-Path $stage 'flowy-mcp.exe')
$noticeFiles = @('THIRD_PARTY_NOTICES.md', 'LICENSE')
foreach ($name in $noticeFiles) {
    $src = Join-Path $repo $name
    if (-not (Test-Path -LiteralPath $src -PathType Leaf)) { throw "Missing distribution file: $src" }
    Copy-Item -LiteralPath $src -Destination $stage
}
if (-not $CrtDir) { $CrtDir = Find-CrtDir }
$crtFiles = @('msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll')
foreach ($dll in $crtFiles) {
    $src = Join-Path $CrtDir $dll
    if (-not (Test-Path -LiteralPath $src)) { throw "Çalışma zamanı dosyası eksik: $src" }
    Copy-Item -LiteralPath $src -Destination $stage
}
Write-Host "Visual C++ çalışma zamanı: $CrtDir"

$dist = Join-Path $repo "dist\$version"
if (Test-Path -LiteralPath $dist) { Remove-Item -LiteralPath $dist -Recurse -Force }
New-Item -ItemType Directory -Force -Path $dist | Out-Null

# 3. Kurulum dosyası (cargo-packager, NSIS)
if (-not (Get-Command cargo-packager -ErrorAction SilentlyContinue)) {
    throw 'cargo-packager yok: cargo install cargo-packager --locked'
}
$icon = Join-Path $repo 'assets\brand\icon\flowy.ico'
# `name` must be set: otherwise cargo-packager 0.11 tries to chdir into the
# config file itself to guess it and fails (os error 267).
$config = [ordered]@{
    name         = 'flowy'
    productName  = 'Flowy'
    version      = $version
    identifier   = 'com.alperensu.flowy'
    publisher    = 'Flowy'
    description  = 'Flowy müzik çalar'
    outDir       = $work
    binariesDir  = $stage
    binaries     = @(@{ path = 'Flowy'; main = $true }, @{ path = 'flowy-mcp' })
    icons        = @($icon)
    resources    = @(($crtFiles + $noticeFiles) | ForEach-Object { @{ src = (Join-Path $stage $_); target = $_ } })
    formats      = @('nsis')
    deepLinkProtocols = @(@{ schemes = @('flowy') })
    nsis         = [ordered]@{
        installMode   = 'currentUser'
        languages     = @('Turkish', 'English')
        installerIcon = $icon
        compression   = 'lzma'
        # Kaldırınca "Windows ile başlat" Run girdisi (yalnız Flowy'nin kendi yolunu gösteriyorsa,
        # yükseltmede değil) silinir; cargo-packager 0.11'de kanca alanı yok, özel şablon var.
        template      = (Join-Path $PSScriptRoot 'installer.nsi')
    }
}
$configPath = Join-Path $work 'packager.json'
# UTF-8 without BOM: cargo-packager parses it as JSON.
[System.IO.File]::WriteAllText($configPath, ($config | ConvertTo-Json -Depth 6), (New-Object System.Text.UTF8Encoding($false)))
Push-Location $repo
try {
    Invoke-Native 'cargo packager' { cargo packager --config $configPath --formats nsis }
} finally { Pop-Location }
$setupName = "Flowy_${version}_x64-setup.exe"
$built = Join-Path $work $setupName
if (-not (Test-Path -LiteralPath $built)) { throw "Beklenen kurulum dosyası oluşmadı: $built" }
$setup = Join-Path $dist $setupName
Copy-Item -LiteralPath $built -Destination $setup

# 4. Taşınabilir zip
$zipName = "Flowy_${version}_x64-portable.zip"
$portRoot = Join-Path $work 'portable'
$portDir = Join-Path $portRoot 'Flowy'
New-Item -ItemType Directory -Force -Path $portDir | Out-Null
Get-ChildItem -LiteralPath $stage -File | Copy-Item -Destination $portDir
New-Item -ItemType File -Path (Join-Path $portDir 'flowy-portable') | Out-Null
$zip = Join-Path $dist $zipName
New-PortableZip -SourceDir $portDir -ZipPath $zip

# 5. İmza
& (Join-Path $PSScriptRoot 'sign-update.ps1') -Installer $setup
if (-not (Test-Path -LiteralPath "$setup.sig")) { throw 'İmza dosyası oluşmadı.' }

# 6. Özetler
$lines = foreach ($f in @($setup, "$setup.sig", $zip)) {
    $h = (Get-FileHash -Algorithm SHA256 -LiteralPath $f).Hash.ToLowerInvariant()
    "$h  $(Split-Path -Leaf $f)"
}
[System.IO.File]::WriteAllLines((Join-Path $dist 'SHA256SUMS.txt'), [string[]]$lines, (New-Object System.Text.UTF8Encoding($false)))
Write-Host ''
Write-Host "Hazır: $dist"
Get-ChildItem -LiteralPath $dist -File | ForEach-Object { Write-Host ("  {0,-40} {1,12:N0} bayt" -f $_.Name, $_.Length) }
Write-Host ''
Write-Host 'SHA-256:'
$lines | ForEach-Object { Write-Host "  $_" }
Write-Host ''
Write-Host "GitHub sürümü: etiket v$version; yüklenecekler: $setupName, $setupName.sig, $zipName"
