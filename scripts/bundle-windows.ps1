param([switch]$AllowUnsigned)

# Run from the repository root after tauri build --no-bundle.
$ErrorActionPreference = 'Stop'
$desktop = 'apps/flock-desktop'
$tauri = "$desktop/src-tauri"
$release = "$tauri/target/release"
$out = 'dist/windows-release'
$sign = Join-Path $PSScriptRoot 'sign-windows.ps1'
$base = Get-Content -LiteralPath "$tauri/tauri.conf.json" -Raw | ConvertFrom-Json
$version = $base.version
$bundles = if ($version.Split('+')[0] -match '-') { 'nsis' } else { 'nsis,msi' }
$bundleConfig = (Resolve-Path -LiteralPath "$tauri/tauri.windows.bundle.conf.json").Path
$config = Get-Content -LiteralPath $bundleConfig -Raw | ConvertFrom-Json -AsHashtable
if ($config.bundle.resources.'win-resources/flock.exe' -cne 'flock.exe' -or
    $config.bundle.resources.'win-resources/adapters' -cne 'adapters') {
    throw 'Missing Windows CLI or adapters resource mapping'
}

function Assert-ReleaseFile([string]$Path) {
    $item = Get-Item -LiteralPath $Path -ErrorAction SilentlyContinue
    if (-not $item -or $item.PSIsContainer -or $item.Length -eq 0 -or
        ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Missing, linked or empty release file: $Path"
    }
}

if ($AllowUnsigned) {
    Write-Warning 'Explicit unsigned Windows build. Skipping Authenticode signing and verification.'
    $platform = Get-Content -LiteralPath "$tauri/tauri.windows.conf.json" -Raw | ConvertFrom-Json
    foreach ($layer in @($base, $platform, $config)) {
        if ($layer.bundle.windows.signCommand -or $layer.bundle.windows.certificateThumbprint) {
            throw 'Signing configuration is not allowed in an unsigned Windows build'
        }
    }
} else {
    foreach ($setting in 'RUNNER_TEMP', 'WINDOWS_SIGNER_SUBJECT', 'TAURI_WINDOWS_SIGNTOOL_PATH') {
        if ([string]::IsNullOrWhiteSpace([Environment]::GetEnvironmentVariable($setting))) {
            throw "$setting must be set for Windows signing"
        }
    }
    Assert-ReleaseFile $sign
    Assert-ReleaseFile $env:TAURI_WINDOWS_SIGNTOOL_PATH
}

if (Test-Path -LiteralPath $out) { throw "Expected a fresh output directory: $out" }
$cli = 'target/release/flock.exe'
$gateway = 'target/release/flock-iroh-gateway.exe'
$worktree = 'target/release/flock-worktree.exe'
$memory = 'target/release/flock-memory.exe'
Assert-ReleaseFile $cli
Assert-ReleaseFile $gateway
Assert-ReleaseFile $worktree
Assert-ReleaseFile $memory
Assert-ReleaseFile "$release/flock-desktop.exe"

# Tauri maps this adapters tree into the installation directory.
& python -B "$PSScriptRoot/release_checksums.py" --stage-wake "$tauri/win-resources/adapters"
if ($LASTEXITCODE -ne 0) { throw "Failed to stage flock-wake ($LASTEXITCODE)" }
New-Item -ItemType Directory -Path $out | Out-Null
if (-not $AllowUnsigned) {
    & $sign -Path $cli
    & $sign -Path $gateway
    & $sign -Path $worktree
    & $sign -Path $memory
}
$embeddedCli = "$tauri/win-resources/flock.exe"
Copy-Item -LiteralPath $cli -Destination $embeddedCli -Force
Assert-ReleaseFile $embeddedCli
if (-not $AllowUnsigned) {
    & $sign -VerifyOnly -Path $embeddedCli
}
Copy-Item -LiteralPath $cli -Destination "$out/flock.exe"
Copy-Item -LiteralPath $gateway -Destination "$out/flock-iroh-gateway-x86_64-pc-windows-msvc.exe"
Copy-Item -LiteralPath $worktree -Destination "$out/flock-worktree-x86_64-pc-windows-msvc.exe"
Copy-Item -LiteralPath $memory -Destination "$out/flock-memory-x86_64-pc-windows-msvc.exe"
$archive = "$out/flock-v${version}-x86_64-pc-windows-msvc.zip"
Compress-Archive -LiteralPath "$out/flock.exe" -DestinationPath $archive -Force
Assert-ReleaseFile $archive

if (-not $AllowUnsigned) {
    # Tauri patches and signs the main EXE separately for each installer format.
    # The on-disk original may be restored after bundling. Verify in the callback.
    if (-not $config.bundle.windows) { $config.bundle.windows = @{} }
    $config.bundle.windows.signCommand = @{
        cmd = 'pwsh.exe'
        args = @('-NoProfile', '-NonInteractive', '-File', $sign, '-Path', '%1')
    }
    $bundleConfig = Join-Path $env:RUNNER_TEMP 'tauri.windows.signing.json'
    $config | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $bundleConfig -Encoding utf8
}
# A previous build of the same version may have used the other signing mode.
$formats = @{ nsis = "Flock_${version}_x64-setup.exe"; msi = "Flock_${version}_x64_en-US.msi" }
$installers = foreach ($format in $bundles.Split(',')) {
    "$release/bundle/$format/$($formats[$format])"
}
$previous = @{}
foreach ($installer in $installers) {
    if (Test-Path -LiteralPath $installer) {
        $previous[$installer] = (Get-Item -LiteralPath $installer).LastWriteTimeUtc
    }
}
& pnpm --dir $desktop exec tauri bundle --config $bundleConfig --bundles $bundles
if ($LASTEXITCODE -ne 0) { throw "Tauri bundling failed ($LASTEXITCODE)" }

foreach ($installer in $installers) {
    Assert-ReleaseFile $installer
    if ($previous[$installer] -eq (Get-Item -LiteralPath $installer).LastWriteTimeUtc) {
        throw "Tauri left a stale installer: $installer"
    }
    Copy-Item -LiteralPath $installer -Destination $out
}
$files = Get-ChildItem -LiteralPath $out -File |
    Where-Object { $_.Extension -ne '.zip' } |
    Sort-Object Name
if (-not $AllowUnsigned) {
    foreach ($file in $files) {
        & $sign -VerifyOnly -Path $file.FullName
    }
}
$checksums = foreach ($file in $files) {
    $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $($file.Name)"
}
# Keep the merged release manifest readable by Unix checksum tools.
Set-Content -LiteralPath "$out/SHA256SUMS-windows.txt" -Encoding utf8NoBOM -NoNewline `
    -Value (($checksums -join "`n") + "`n")
