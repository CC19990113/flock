$ErrorActionPreference = "Stop"

$Repo = "CC19990113/flock"
$InstallDir = if ($env:FLOCK_INSTALL_DIR) { $env:FLOCK_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Flock\bin" }
$Version = $env:FLOCK_VERSION

if (-not $Version -or $Version -eq 'latest') {
    $req = [System.Net.HttpWebRequest]::Create("https://github.com/$Repo/releases/latest")
    $req.Method = "HEAD"
    $req.AllowAutoRedirect = $false
    $req.UserAgent = "Flock-Installer"
    try {
        $resp = $req.GetResponse()
        $loc = $resp.Headers["Location"]
        $resp.Close()
    } catch [System.Net.WebException] {
        $resp = $_.Exception.Response
        if ($null -eq $resp) { throw }
        try { $loc = $resp.Headers["Location"] } finally { $resp.Close() }
    }
    if ($loc -match "/releases/tag/([^/?#]+)") {
        $Version = $Matches[1]
    } else {
        throw "Failed to resolve latest Flock release version from GitHub."
    }
}

$Version = $Version -replace '^[vV]', ''
if ($Version -cnotmatch '\A[0-9][0-9A-Za-z.+-]*\z') { throw "Invalid Flock release version." }

$Archive = "flock-v$Version-x86_64-pc-windows-msvc.zip"
$BaseUrl = if ($env:FLOCK_DOWNLOAD_BASE_URL) { $env:FLOCK_DOWNLOAD_BASE_URL.TrimEnd('/') } else { "https://github.com/$Repo/releases/download/v$Version" }

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("flock-install-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null

try {
    $ArchivePath = Join-Path $TmpDir $Archive
    $SumsPath = Join-Path $TmpDir "SHA256SUMS.txt"

    Write-Host "Downloading Flock CLI v$Version ($Archive)..."
    Invoke-WebRequest -Uri "$BaseUrl/$Archive" -OutFile $ArchivePath -UseBasicParsing
    try {
        Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS.txt" -OutFile $SumsPath -UseBasicParsing
    } catch {
        Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS-cli.txt" -OutFile $SumsPath -UseBasicParsing
    }

    $Expected = $null
    foreach ($line in [IO.File]::ReadLines($SumsPath)) {
        if ($line -cnotmatch '\A([0-9a-fA-F]{64}) [ *]([^\x00-\x1f\x7f]+)\z') {
            throw "Malformed SHA256 manifest."
        }
        if ([string]::Equals($Matches[2], $Archive, [StringComparison]::Ordinal)) {
            if ($Expected) { throw "Duplicate SHA256 entry for $Archive." }
            $Expected = $Matches[1].ToLowerInvariant()
        }
    }
    if (-not $Expected) { throw "SHA256 entry for $Archive not found in checksum file." }
    $Actual = (Get-FileHash -LiteralPath $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($Actual -ne $Expected) {
        throw "SHA256 mismatch for $Archive (expected $Expected, got $Actual)."
    }

    Expand-Archive -LiteralPath $ArchivePath -DestinationPath $TmpDir -Force
    $Binary = Get-Item -LiteralPath (Join-Path $TmpDir "flock.exe") -Force
    if ($Binary.PSIsContainer -or $Binary.Length -eq 0 -or
        ($Binary.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected a nonempty regular flock.exe."
    }
    $InstallDir = (New-Item -ItemType Directory -Force -Path $InstallDir).FullName
    $DestExe = Join-Path $InstallDir "flock.exe"
    # Stage on the same volume. A running executable can often be renamed even
    # when Windows prevents overwriting it. Never stop a running daemon here.
    $Stage = Join-Path $InstallDir (".flock-" + [guid]::NewGuid().ToString("N"))
    $Backup = "$Stage.old"
    try {
        [IO.File]::Copy($Binary.FullName, $Stage)
        if ([IO.File]::Exists($DestExe)) {
            try { [IO.File]::Move($DestExe, $Backup) } catch {
                throw "Cannot replace $DestExe. Close running Flock processes and check permissions."
            }
        }
        try {
            [IO.File]::Move($Stage, $DestExe)
        } catch {
            if ([IO.File]::Exists($Backup)) {
                try { [IO.File]::Move($Backup, $DestExe) } catch {
                    throw "Cannot restore the previous executable. It is saved at $Backup."
                }
            }
            throw
        }
        if ([IO.File]::Exists($Backup)) {
            try { [IO.File]::Delete($Backup) } catch {
                Write-Warning "Previous executable is still in use. Remove $Backup after Flock exits."
            }
        }
    } finally {
        Remove-Item -LiteralPath $Stage -Force -ErrorAction SilentlyContinue
    }

    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $Entries = if ($UserPath) { $UserPath.Split(';', [System.StringSplitOptions]::RemoveEmptyEntries) } else { @() }
    if ($Entries -notcontains $InstallDir) {
        $NewPath = (@($Entries) + $InstallDir) -join ';'
        [Environment]::SetEnvironmentVariable("Path", $NewPath, "User")
        Write-Host "Added $InstallDir to your User Path (restart terminal to take effect)."
    }

    Write-Host "Installed Flock CLI v$Version to $DestExe"
    Write-Host ""
    Write-Host "Next steps:"
    Write-Host "  flock init       # Detect installed AI CLIs, wire Flock, start daemon"
    Write-Host "  flock web        # Open the local Web Console in your browser"
} finally {
    Remove-Item -LiteralPath $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
}
