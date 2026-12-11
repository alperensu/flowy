# Shared helpers for the release scripts (dot-sourced, not run directly).
# Security notes:
#  - flowy-sign is built first, with no password in the environment, so no
#    dependency build script can read it; the built exe is then run directly.
#  - The key password lives only in a SecureString and in the environment of
#    the single flowy-sign child process. Never store it with setx.

$script:PasswordEnv = 'FLOWY_UPDATE_KEY_PASSWORD'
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

function Invoke-FlowySign([string]$Exe, [string[]]$ArgList, [SecureString]$Password) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Exe
    $psi.UseShellExecute = $false
    $psi.Arguments = ($ArgList | ForEach-Object { '"' + $_ + '"' }) -join ' '
    $psi.EnvironmentVariables.Remove($script:PasswordEnv)
    try {
        if ($Password) {
            # Only this child process gets the password.
            $psi.EnvironmentVariables[$script:PasswordEnv] = ConvertTo-PlainText $Password
        }
        $proc = [System.Diagnostics.Process]::Start($psi)
        $proc.WaitForExit()
        return $proc.ExitCode
    } finally {
        $psi.EnvironmentVariables.Remove($script:PasswordEnv)
    }
}

function Test-RevokedKey([string]$Text) {
    foreach ($k in $script:RevokedKeys) { if ($Text.Contains($k)) { return $true } }
    return $false
}

function Test-InsideGitWorkTree([string]$Dir) {
    # Native stderr must not become a terminating error under 'Stop'.
    $ErrorActionPreference = 'Continue'
    $null = & git -C $Dir rev-parse --is-inside-work-tree 2>$null
    return ($LASTEXITCODE -eq 0)
}
