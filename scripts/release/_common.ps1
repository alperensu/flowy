# Shared helpers for the release scripts (dot-sourced, not run directly).
# Security notes:
#  - flowy-sign is built first, with no password in the environment, so no
#    dependency build script can read it; the built exe is then run directly.
#  - The key password lives only in a SecureString and in the environment of
#    the single flowy-sign child process. Never store it with setx.

$script:PasswordEnv = 'FLOWY_UPDATE_KEY_PASSWORD'
$script:NewPasswordEnv = 'FLOWY_UPDATE_KEY_NEW_PASSWORD'
# Bitwarden item holding the key password (login password field).
$script:BitwardenItem = 'Beyin · Flowy · Güncelleme imza anahtarı'
$script:DefaultBitwardenUrl = 'http://127.0.0.1:8087'
$script:BitwardenDown = 'Bitwarden kapalı ya da kilitli: kilidi aç, `bw serve --hostname 127.0.0.1` çalıştır.'
# Keep in sync with REVOKED_PUBLIC_KEYS in crates/flowy-update/src/keys.rs.
$script:RevokedKeys = @('RWR3Jh8sdcTTwusoEDRJiJs+8Q5Jv+SAlC6F9cXK/CMsZ3L0hKrLuF4z')

function Get-RepoRoot {
    (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
}

function Get-EnvPassword {
    # Takes a password the caller may have put in this session, then removes it
    # so the cargo build cannot see it.
    $value = [Environment]::GetEnvironmentVariable($script:PasswordEnv, 'Process')
    if ([string]::IsNullOrEmpty($value)) { return $null }
    Remove-Item "Env:$($script:PasswordEnv)" -ErrorAction SilentlyContinue
    Write-Warning "$($script:PasswordEnv) oturumdan alındı ve silindi. Bu değişkeni asla setx ile kalıcı yapmayın."
    $secure = ConvertTo-SecureString $value -AsPlainText -Force
    $value = $null
    return $secure
}

function Build-FlowySign([string]$Repo) {
    Remove-Item "Env:$($script:PasswordEnv)" -ErrorAction SilentlyContinue
    $ErrorActionPreference = 'Continue'
    Push-Location $Repo
    try {
        cargo build --locked --quiet --release -p flowy-update --features signer --bin flowy-sign
        if ($LASTEXITCODE -ne 0) { throw "flowy-sign derlenemedi (cargo çıkış kodu $LASTEXITCODE)." }
    } finally {
        Pop-Location
    }
    $exe = Join-Path $Repo 'target\release\flowy-sign.exe'
    if (-not (Test-Path -LiteralPath $exe)) { throw "flowy-sign.exe bulunamadı: $exe" }
    return $exe
}

function ConvertTo-PlainText([SecureString]$Secure) {
    $bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($Secure)
    try { return [Runtime.InteropServices.Marshal]::PtrToStringBSTR($bstr) }
    finally { [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr) }
}

function Read-KeyPassword([switch]$Confirm) {
    $first = Read-Host 'Güncelleme anahtarı parolası' -AsSecureString
    if ($first.Length -eq 0) { throw 'Parola boş olamaz.' }
    if ($Confirm) {
        $second = Read-Host 'Parola (yeniden)' -AsSecureString
        if ((ConvertTo-PlainText $first) -cne (ConvertTo-PlainText $second)) { throw 'Parolalar eşleşmiyor.' }
    }
    return $first
}

function Invoke-FlowySign([string]$Exe, [string[]]$ArgList, [SecureString]$Password, [string]$EnvName = $script:PasswordEnv) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Exe
    $psi.UseShellExecute = $false
    $psi.Arguments = ($ArgList | ForEach-Object { '"' + $_ + '"' }) -join ' '
    $psi.EnvironmentVariables.Remove($script:PasswordEnv)
    $psi.EnvironmentVariables.Remove($script:NewPasswordEnv)
    try {
        if ($Password) {
            # Only this child process gets the password.
            $psi.EnvironmentVariables[$EnvName] = ConvertTo-PlainText $Password
        }
        $proc = [System.Diagnostics.Process]::Start($psi)
        $proc.WaitForExit()
        return $proc.ExitCode
    } finally {
        $psi.EnvironmentVariables.Remove($EnvName)
    }
}

function Invoke-BitwardenGet([string]$Base, [string]$PathAndQuery) {
    # WebClient with explicit UTF-8 (PS 5.1 Invoke-RestMethod may misdecode
    # the item name) and no proxy: bw serve is local only.
    $wc = New-Object System.Net.WebClient
    $wc.Proxy = $null
    $wc.Encoding = [System.Text.Encoding]::UTF8
    try { return ($wc.DownloadString($Base.TrimEnd('/') + $PathAndQuery) | ConvertFrom-Json) }
    finally { $wc.Dispose() }
}

function Get-BitwardenPassword([string]$Base = $script:DefaultBitwardenUrl, [string]$ItemName = $script:BitwardenItem) {
    # Reads the login password of the exactly named item from the local
    # `bw serve` and returns it as a SecureString. Never prints it.
    $uri = [Uri]$Base
    if (-not $uri.IsLoopback) { throw "Bitwarden adresi yerel olmalı: $Base" }
    try { $status = Invoke-BitwardenGet $Base '/status' } catch { throw $script:BitwardenDown }
    if (-not $status.success -or $status.data.template.status -ne 'unlocked') { throw $script:BitwardenDown }
    try {
        $list = Invoke-BitwardenGet $Base ('/list/object/items?search=' + [Uri]::EscapeDataString($ItemName))
    } catch { throw $script:BitwardenDown }
    if (-not $list.success) { throw $script:BitwardenDown }
    $items = @($list.data.data | Where-Object { $_.name -ceq $ItemName })
    if ($items.Count -ne 1) {
        throw "Bitwarden'da '$ItemName' adlı tam olarak bir kayıt bulunmalı (bulunan: $($items.Count))."
    }
    $plain = $items[0].login.password
    $list = $null; $items = $null
    if ([string]::IsNullOrEmpty($plain)) { throw "Bitwarden kaydı '$ItemName' içinde parola alanı boş." }
    $secure = ConvertTo-SecureString $plain -AsPlainText -Force
    $plain = $null
    return $secure
}

function ConvertFrom-KeyLine([string]$Line) {
    # Minisign public key: 2 bytes algorithm, 8 bytes key id, 32 bytes key.
    try { $bytes = [Convert]::FromBase64String($Line.Trim()) } catch { return $null }
    if ($bytes.Length -ne 42) { return $null }
    return ,$bytes
}

function Get-PublicKeyBytes([string]$Text) {
    $lines = @($Text -split "\r?\n" | Where-Object { $_.Trim() -ne '' })
    if ($lines.Count -ge 2) { return ConvertFrom-KeyLine $lines[1] }
    if ($lines.Count -eq 1) { return ConvertFrom-KeyLine $lines[0] }
    return $null
}

function Test-SameBytes([byte[]]$A, [byte[]]$B, [int]$From, [int]$To) {
    for ($i = $From; $i -lt $To; $i++) { if ($A[$i] -ne $B[$i]) { return $false } }
    return $true
}

function Test-RevokedKey([string]$Text) {
    # Compares the decoded key id and key bytes, never the text.
    $key = Get-PublicKeyBytes $Text
    if ($null -eq $key) { throw 'Açık anahtar çözümlenemedi.' }
    foreach ($line in $script:RevokedKeys) {
        $rev = ConvertFrom-KeyLine $line
        if ((Test-SameBytes $key $rev 2 10) -or (Test-SameBytes $key $rev 10 42)) { return $true }
    }
    return $false
}

function Test-InsideGitWorkTree([string]$Dir) {
    # Native stderr must not become a terminating error under 'Stop'.
    $ErrorActionPreference = 'Continue'
    $null = & git -C $Dir rev-parse --is-inside-work-tree 2>$null
    return ($LASTEXITCODE -eq 0)
}

function Get-AppVersion([string]$Repo) {
    # Version cargo will stamp into flowy-app (CARGO_PKG_VERSION).
    $ErrorActionPreference = 'Continue'
    Push-Location $Repo
    try {
        $json = cargo metadata --locked --no-deps --format-version 1 2>$null
        if ($LASTEXITCODE -ne 0) { throw "cargo metadata başarısız (çıkış kodu $LASTEXITCODE)." }
    } finally {
        Pop-Location
    }
    $pkg = ($json | ConvertFrom-Json).packages | Where-Object { $_.name -eq 'flowy-app' } | Select-Object -First 1
    if (-not $pkg) { throw 'flowy-app paketi bulunamadı.' }
    return $pkg.version
}

function Test-UnencryptedSecretKey([string]$Path) {
    # Minisign secret key box, second line: 2 bytes signature algorithm, then
    # 2 bytes KDF algorithm ([0,0] = not encrypted). Only these header bytes
    # are inspected; nothing from the key is printed.
    $lines = @(Get-Content -LiteralPath $Path | Where-Object { $_.Trim() -ne '' })
    if ($lines.Count -lt 2) { throw "Gizli anahtar dosyası okunamadı: $Path" }
    try { $bytes = [Convert]::FromBase64String($lines[1].Trim()) } catch { throw "Gizli anahtar dosyası çözümlenemedi: $Path" }
    $result = ($bytes.Length -gt 4) -and ($bytes[2] -eq 0) -and ($bytes[3] -eq 0)
    [Array]::Clear($bytes, 0, $bytes.Length)
    $lines = $null
    return $result
}

function Get-StampedVersion([string]$Path) {
    # X.Y.Z from the PE version resource, or $null if the file has none.
    $info = (Get-Item -LiteralPath $Path).VersionInfo
    foreach ($v in @($info.ProductVersion, $info.FileVersion)) {
        if ($v -and ($v -match '^\s*v?(\d+)\.(\d+)\.(\d+)')) { return "$($Matches[1]).$($Matches[2]).$($Matches[3])" }
    }
    return $null
}
