$ErrorActionPreference = "Stop"

$Repo = "CC19990113/flock"
$InstallDir = if ($env:FLOCK_INSTALL_DIR) { $env:FLOCK_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Flock\bin" }
$Version = if ($env:FLOCK_VERSION) { $env:FLOCK_VERSION.TrimStart('v', 'V') } else { "" }

if (-not $Version) {
    $req = [System.Net.HttpWebRequest]::Create("https://github.com/$Repo/releases/latest")
    $req.Method = "HEAD"
    $req.AllowAutoRedirect = $false
    $req.UserAgent = "Flock-Installer"
    try {
        $resp = $req.GetResponse()
        $loc = $resp.Headers["Location"]
        $resp.Close()
    } catch [System.Net.WebException] {
        $loc = $_.Exception.Response.Headers["Location"]
        $_.Exception.Response.Close()
    }
    if ($loc -match "/releases/tag/v?([^/?#]+)") {
        $Version = $Matches[1]
    } else {
        throw "Failed to resolve latest Flock release version from GitHub."
    }
}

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
    foreach ($line in Get-Content $SumsPath) {
        if ($line -match "^([0-9a-fA-F]{64})\s+\*?(.+)$") {
            $name = Split-Path $Matches[2].Trim() -Leaf
            if ($name -eq $Archive) {
                $Expected = $Matches[1].ToLowerInvariant()
                break
            }
        }
    }
    if (-not $Expected) {
        throw "SHA256 entry for $Archive not found in checksum file."
    }
    $Actual = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($Actual -ne $Expected) {
        throw "SHA256 mismatch for $Archive (expected $Expected, got $Actual)."
    }

    Expand-Archive -Path $ArchivePath -DestinationPath $TmpDir -Force
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    $DestExe = Join-Path $InstallDir "flock.exe"
    Move-Item -Path (Join-Path $TmpDir "flock.exe") -Destination $DestExe -Force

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
