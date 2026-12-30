# Exercise the release layout without an Azure login, a compiler or NSIS.
$ErrorActionPreference = 'Stop'
$source = (Get-Item -LiteralPath "$PSScriptRoot/../..").FullName
$parent = [IO.Path]::GetTempPath()
$sandbox = Join-Path $parent ("flock-bundle-test-" + [IO.Path]::GetRandomFileName())
$previousTemp = $env:RUNNER_TEMP
$previousSubject = $env:WINDOWS_SIGNER_SUBJECT
$previousTool = $env:TAURI_WINDOWS_SIGNTOOL_PATH
New-Item -ItemType Directory -Path $sandbox | Out-Null
Push-Location -LiteralPath $sandbox
try {
    $env:RUNNER_TEMP = $sandbox
    $desktopDir = 'apps/flock-desktop'
    $tauriDir = "$desktopDir/src-tauri"
    $wake = 'adapters/antigravity-flock/sidecars/flock-wake'
    $resource = "$tauriDir/win-resources/$wake"
    New-Item -ItemType Directory -Path 'scripts', 'target/release', "$tauriDir/target/release",
        "$tauriDir/win-resources/adapters", $wake | Out-Null
    foreach ($script in 'bundle-windows.ps1', 'release_checksums.py') {
        Copy-Item -LiteralPath "$source/scripts/$script" -Destination scripts
    }
    foreach ($file in 'sidecar.json', 'flock-sidecar.mjs') {
        Copy-Item -LiteralPath "$source/$wake/$file" -Destination $wake
    }
    Set-Content -LiteralPath "$wake/flock-sidecar.test.mjs" -Value 'excluded'
    Set-Content -LiteralPath "$tauriDir/target/release/flock-desktop.exe" -Value 'desktop'
    foreach ($file in 'tauri.windows.bundle.conf.json', 'tauri.windows.conf.json') {
        Copy-Item -LiteralPath "$source/$tauriDir/$file" -Destination $tauriDir
    }
    $tauriRoot = (Resolve-Path -LiteralPath $tauriDir).Path
    $unsignedConfig = (Resolve-Path -LiteralPath "$tauriDir/tauri.windows.bundle.conf.json").Path
    Set-Content -LiteralPath target/release/flock.exe -Value 'cli'
    Set-Content -LiteralPath target/release/flock-iroh-gateway.exe -Value 'gateway'
    Set-Content -LiteralPath target/release/flock-worktree.exe -Value 'worktree'
    Set-Content -LiteralPath target/release/flock-memory.exe -Value 'memory'
    @'
param([string]$Path, [switch]$VerifyOnly)
if ($simulation -eq 'failed-sign') { throw 'Signer rejected the payload' }
if (-not $VerifyOnly) { Add-Content -LiteralPath $Path -Value 'signed' }
if ((Get-Content -LiteralPath $Path -Tail 1) -ne 'signed') { throw "Unverified fixture $Path" }
'@ | Set-Content -LiteralPath scripts/sign-windows.ps1

    $env:WINDOWS_SIGNER_SUBJECT = 'Local test publisher'
    $env:TAURI_WINDOWS_SIGNTOOL_PATH = (Resolve-Path -LiteralPath scripts/sign-windows.ps1).Path
    $expectUnsigned = $false
    $useNsisFixture = $false
    $simulation = 'success'
    $out = 'dist/windows-release'
    $passed = 0
    function Assert-BundleFailure([string]$Pattern) {
        try {
            & ./scripts/bundle-windows.ps1 -AllowUnsigned:$expectUnsigned
        } catch {
            if ($_.Exception.Message -notmatch $Pattern) { throw }
            if (Test-Path -LiteralPath "$out/SHA256SUMS-windows.txt") {
                throw 'Failed bundle left a release manifest'
            }
            if (Test-Path -LiteralPath $out) {
                Rename-Item -LiteralPath $out -NewName "failed-$script:passed"
            }
            $script:passed++
            return
        }
        throw "Expected bundle failure matching $Pattern"
    }

    function pnpm {
        foreach ($file in 'sidecar.json', 'flock-sidecar.mjs') {
            if ((Get-FileHash -LiteralPath "$wake/$file").Hash -ne (Get-FileHash -LiteralPath "$resource/$file").Hash) {
                throw "Wrong staged flock-wake file $file"
            }
        }
        if (Test-Path -LiteralPath "$resource/flock-sidecar.test.mjs") { throw 'Included sidecar tests' }
        $configPath = $args[($args.IndexOf('--config') + 1)]
        $dirIndex = $args.IndexOf('--dir')
        if ($dirIndex -lt 0) { throw 'Expected pnpm to be invoked with --dir' }
        Push-Location -LiteralPath $args[($dirIndex + 1)]
        try {
            if (-not (Test-Path -LiteralPath $configPath -PathType Leaf)) {
                throw "Tauri config is not accessible from pnpm --dir: $configPath"
            }
            $config = Get-Content -LiteralPath $configPath -Raw -ErrorAction Stop | ConvertFrom-Json -ErrorAction Stop
            if ($config.bundle.resources.'win-resources/adapters' -cne 'adapters') {
                throw 'Missing adapters resource mapping'
            }
            $windows = $config.bundle.windows
            if ($useNsisFixture -and (
                $windows.nsis.template -cne 'nsis/installer.nsi' -or
                $windows.nsis.installerHooks -cne 'nsis/hooks.nsh' -or
                $windows.allowDowngrades -isnot [bool] -or $windows.allowDowngrades)) {
                throw 'Windows bundle lost the NSIS template, hooks or downgrade policy'
            }
            if ($expectUnsigned) {
                if (-not [IO.Path]::IsPathRooted($configPath) -or $configPath -ne $unsignedConfig) {
                    throw "Unsigned bundle used unexpected Tauri config $configPath"
                }
                if ($null -ne $windows.signCommand -or $null -ne $windows.certificateThumbprint) {
                    throw 'Unsigned bundle must not inject signing settings'
                }
            } else {
                $command = $config.bundle.windows.signCommand
                if ($command.cmd -ne 'pwsh.exe' -or $command.args[-1] -ne '%1' -or
                    $command.args[-2] -ne '-Path' -or $command.args[-3] -ne $env:TAURI_WINDOWS_SIGNTOOL_PATH -or
                    $config.bundle.resources.'win-resources/flock.exe' -ne 'flock.exe') {
                    throw 'Tauri overlay is missing the signing command or the CLI resource'
                }
            }
            if ($args[-1] -ne $expectedBundles) { throw "Unexpected bundle selection $($args[-1])" }
            if ($simulation -eq 'failed-build') { $global:LASTEXITCODE = 2; return }
            foreach ($format in $expectedBundles.Split(',')) {
                $dir = "$tauriRoot/target/release/bundle/$format"
                New-Item -ItemType Directory -Path $dir -Force | Out-Null
                $suffix = if ($format -eq 'nsis') { 'x64-setup.exe' } else { 'x64_en-US.msi' }
                if ($simulation -eq 'no-installer') { continue }
                $installerPath = "$dir/Flock_${version}_$suffix"
                Set-Content -LiteralPath $installerPath -Value 'unsigned'
                if (-not $expectUnsigned) {
                    $callback = $command.args[-3]
                    & $callback -Path "$tauriRoot/target/release/flock-desktop.exe"
                    if ($simulation -ne 'unverified') { & $callback -Path $installerPath }
                }
            }
            $global:LASTEXITCODE = 0
        } finally {
            Pop-Location
        }
    }

    $version = '1.2.2-beta.1'
    $expectedBundles = 'nsis'
    @{version=$version} | ConvertTo-Json | Set-Content -LiteralPath "$tauriDir/tauri.conf.json"
    foreach ($setting in 'RUNNER_TEMP', 'WINDOWS_SIGNER_SUBJECT', 'TAURI_WINDOWS_SIGNTOOL_PATH') {
        $old = [Environment]::GetEnvironmentVariable($setting)
        [Environment]::SetEnvironmentVariable($setting, $null)
        Assert-BundleFailure $setting
        [Environment]::SetEnvironmentVariable($setting, $old)
    }
    $simulation = 'failed-sign'
    Assert-BundleFailure 'Signer rejected the payload'
    $simulation = 'unverified'
    Assert-BundleFailure 'Unverified fixture'
    $simulation = 'success'

    foreach ($expectUnsigned in $false, $true) {
        $mode = if ($expectUnsigned) { 'unsigned' } else { 'signed' }
        if ($expectUnsigned) {
            $env:RUNNER_TEMP = $null
            $env:WINDOWS_SIGNER_SUBJECT = $null
            $env:TAURI_WINDOWS_SIGNTOOL_PATH = $null
            Set-Content -LiteralPath scripts/sign-windows.ps1 -Value "throw 'Unexpected signing invocation'"
            $platform = "$tauriDir/tauri.windows.conf.json"
            Set-Content -LiteralPath $platform -Value '{"bundle":{"windows":{"signCommand":"unexpected"}}}'
            Assert-BundleFailure 'Signing configuration is not allowed'
            Copy-Item -LiteralPath "$source/$platform" -Destination $platform -Force
        }
        foreach ($version in @('1.2.3-beta.1', '1.2.3')) {
            # Keep the repository config for prereleases and exercise #241 on stable builds.
            $useNsisFixture = $version -eq '1.2.3'
            $expectedBundles = if ($useNsisFixture) { 'nsis,msi' } else { 'nsis' }
            if ($useNsisFixture) {
                $fixture = Get-Content -LiteralPath $unsignedConfig -Raw | ConvertFrom-Json -AsHashtable
                if (-not $fixture.bundle.windows) { $fixture.bundle.windows = @{} }
                $fixture.bundle.windows.nsis = @{ template = 'nsis/installer.nsi'; installerHooks = 'nsis/hooks.nsh' }
                $fixture.bundle.windows.allowDowngrades = $false
                $fixture | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $unsignedConfig
            } else {
                Copy-Item -LiteralPath "$source/$tauriDir/tauri.windows.bundle.conf.json" -Destination $unsignedConfig -Force
            }
            @{version=$version} | ConvertTo-Json | Set-Content -LiteralPath "$tauriDir/tauri.conf.json"
            Set-Content -LiteralPath target/release/flock.exe -Value 'cli'
            Set-Content -LiteralPath target/release/flock-iroh-gateway.exe -Value 'gateway'
            Set-Content -LiteralPath target/release/flock-worktree.exe -Value 'worktree'
            Set-Content -LiteralPath target/release/flock-memory.exe -Value 'memory'
            & ./scripts/bundle-windows.ps1 -AllowUnsigned:$expectUnsigned
            $sums = (Get-Item -LiteralPath "$out/SHA256SUMS-windows.txt").FullName
            $expected = @(
                "Flock_${version}_x64-setup.exe",
                'flock.exe',
                'flock-iroh-gateway-x86_64-pc-windows-msvc.exe',
                'flock-worktree-x86_64-pc-windows-msvc.exe',
                'flock-memory-x86_64-pc-windows-msvc.exe'
            )
            if ($version -eq '1.2.3') { $expected += "Flock_${version}_x64_en-US.msi" }
            $rows = foreach ($name in ($expected | Sort-Object)) {
                $hash = (Get-FileHash -LiteralPath "$out/$name" -Algorithm SHA256).Hash.ToLowerInvariant()
                "$hash  $name"
            }
            $actual = [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes($sums))
            if ($actual -cne (($rows -join "`n") + "`n")) { throw "Bad $mode checksum output for $version" }
            if ((Get-FileHash -LiteralPath "$out/flock.exe").Hash -ne
                (Get-FileHash -LiteralPath "$tauriDir/win-resources/flock.exe").Hash) {
                throw 'Bundled CLI differs from release CLI'
            }
            if ($expectUnsigned -and ((Get-Content -LiteralPath "$out/flock.exe") -ne 'cli' -or
                (Get-Content -LiteralPath "$out/flock-iroh-gateway-x86_64-pc-windows-msvc.exe") -ne 'gateway' -or
                (Get-Content -LiteralPath "$out/flock-worktree-x86_64-pc-windows-msvc.exe") -ne 'worktree' -or
                (Get-Content -LiteralPath "$out/flock-memory-x86_64-pc-windows-msvc.exe") -ne 'memory' -or
                (Get-Content -LiteralPath "$out/Flock_${version}_x64-setup.exe") -ne 'unsigned')) {
                throw 'Unexpected change to unsigned payloads'
            }
            Rename-Item -LiteralPath $out -NewName "$mode-$version"
            $passed++
        }
    }

    foreach ($file in 'target/release/flock.exe', 'target/release/flock-iroh-gateway.exe',
            'target/release/flock-worktree.exe', 'target/release/flock-memory.exe',
            "$tauriDir/target/release/flock-desktop.exe", "$wake/flock-sidecar.mjs") {
        $content = Get-Content -LiteralPath $file -Raw
        Clear-Content -LiteralPath $file
        $pattern = if ($file -like '*.mjs') { 'Failed to stage flock-wake' } else { 'empty release file' }
        Assert-BundleFailure $pattern
        Set-Content -LiteralPath $file -Value $content -NoNewline
    }
    $simulation = 'no-installer'
    Assert-BundleFailure 'stale installer'
    $version = '1.2.4-beta.1'
    $expectedBundles = 'nsis'
    @{version=$version} | ConvertTo-Json | Set-Content -LiteralPath "$tauriDir/tauri.conf.json"
    Assert-BundleFailure 'empty release file'
    $simulation = 'failed-build'
    Assert-BundleFailure 'Tauri bundling failed'
    $global:LASTEXITCODE = 0
    Write-Host "Windows bundle checks passed ($passed)"
} finally {
    Pop-Location
    $env:RUNNER_TEMP = $previousTemp
    $env:WINDOWS_SIGNER_SUBJECT = $previousSubject
    $env:TAURI_WINDOWS_SIGNTOOL_PATH = $previousTool
    $resolved = (Get-Item -LiteralPath $sandbox).FullName
    if ($resolved -eq $sandbox -and (Split-Path -Parent $resolved) -eq $parent.TrimEnd('\', '/')) {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
