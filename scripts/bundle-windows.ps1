param([switch]$AllowUnsigned)

# Run from the repository root after tauri build --no-bundle.
$ErrorActionPreference = 'Stop'
$desktop = 'apps/flock-desktop'
$tauri = "$desktop/src-tauri"
$release = "$tauri/target/release"
$out = 'dist/windows-release'
$sign = Join-Path $PSScriptRoot 'sign-windows.ps1'
$version = (Get-Content "$tauri/tauri.conf.json" -Raw | ConvertFrom-Json).version
$bundles = if ($version.Split('+')[0] -match '-') { 'nsis' } else { 'nsis,msi' }

if (-not $AllowUnsigned -and [string]::IsNullOrWhiteSpace($env:RUNNER_TEMP)) {
    throw 'RUNNER_TEMP must be set to stage the Tauri signing overlay config'
}
if (Test-Path -LiteralPath $out) { throw "Expected a fresh output directory: $out" }
New-Item -ItemType Directory -Path $out | Out-Null
$cli = 'target/release/flock.exe'
$gateway = 'target/release/flock-iroh-gateway.exe'
if (-not $AllowUnsigned) {
    & $sign -Path $cli
    & $sign -Path $gateway
}
Copy-Item -LiteralPath $cli -Destination "$tauri/win-resources/flock.exe" -Force
if (-not $AllowUnsigned) {
    & $sign -VerifyOnly -Path "$tauri/win-resources/flock.exe"
}
Copy-Item -LiteralPath $cli -Destination "$out/flock.exe"
Copy-Item -LiteralPath $gateway -Destination "$out/flock-iroh-gateway-x86_64-pc-windows-msvc.exe"
Compress-Archive -LiteralPath "$out/flock.exe" -DestinationPath "$out/flock-v${version}-x86_64-pc-windows-msvc.zip" -Force

if (-not $AllowUnsigned) {
    # Tauri patches and signs the main EXE separately for each installer format.
    # The on-disk original may be restored after bundling. Verify in the callback.
    $config = Get-Content "$tauri/tauri.windows.bundle.conf.json" -Raw | ConvertFrom-Json -AsHashtable
    if ($null -eq $config.bundle.windows -or -not ($config.bundle.windows -is [hashtable])) {
        $config.bundle.windows = @{}
    }
    $config.bundle.windows.signCommand = @{
        cmd = 'pwsh.exe'
        args = @('-NoProfile', '-NonInteractive', '-File', $sign, '-Path', '%1')
    }
    $overlay = Join-Path $env:RUNNER_TEMP 'tauri.windows.signing.json'
    $config | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $overlay -Encoding utf8
    & pnpm --dir $desktop exec tauri bundle --config $overlay --bundles $bundles
} else {
    $bundleConfig = (Resolve-Path -LiteralPath (Join-Path $tauri 'tauri.windows.bundle.conf.json')).Path
    & pnpm --dir $desktop exec tauri bundle --config $bundleConfig --bundles $bundles
}
if ($LASTEXITCODE -ne 0) { throw "Tauri bundling failed ($LASTEXITCODE)" }

$formats = @{ nsis = "Flock_${version}_x64-setup.exe"; msi = "Flock_${version}_x64_en-US.msi" }
foreach ($format in $bundles.Split(',')) {
    $installer = Get-Item -LiteralPath "$release/bundle/$format/$($formats[$format])" -ErrorAction Stop
    Copy-Item -LiteralPath $installer.FullName -Destination $out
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
