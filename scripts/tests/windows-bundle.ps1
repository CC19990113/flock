# Exercise the release layout without an Azure login, a compiler or NSIS.
$ErrorActionPreference = 'Stop'
$source = (Get-Item -LiteralPath "$PSScriptRoot/../..").FullName
$parent = [IO.Path]::GetTempPath()
$sandbox = Join-Path $parent ("flock-bundle-test-" + [guid]::NewGuid().ToString('N'))
$previousTemp = $env:RUNNER_TEMP
New-Item -ItemType Directory -Path $sandbox | Out-Null
Push-Location -LiteralPath $sandbox
try {
    $env:RUNNER_TEMP = $sandbox
    $desktopDir = 'apps/flock-desktop'
    $tauriDir = "$desktopDir/src-tauri"
    New-Item -ItemType Directory -Path 'scripts', 'target/release', "$tauriDir/win-resources" | Out-Null
    Copy-Item -LiteralPath "$source/scripts/bundle-windows.ps1" -Destination scripts
    Copy-Item -LiteralPath "$source/$tauriDir/tauri.windows.bundle.conf.json" -Destination $tauriDir
    Copy-Item -LiteralPath "$source/$tauriDir/nsis" -Destination "$tauriDir/nsis" -Recurse
    $tauriRoot = (Resolve-Path -LiteralPath $tauriDir).Path
    $unsignedConfig = (Resolve-Path -LiteralPath "$tauriDir/tauri.windows.bundle.conf.json").Path
    Set-Content -LiteralPath target/release/flock.exe -Value 'cli'
    Set-Content -LiteralPath target/release/flock-iroh-gateway.exe -Value 'gateway'
    @'
param([string]$Path, [switch]$VerifyOnly)
if (-not $VerifyOnly) { Add-Content -LiteralPath $Path -Value 'signed' }
if ((Get-Content -LiteralPath $Path -Tail 1) -ne 'signed') { throw "Unverified fixture $Path" }
'@ | Set-Content -LiteralPath scripts/sign-windows.ps1

    $expectUnsigned = $false
    function pnpm {
        $configPath = $args[($args.IndexOf('--config') + 1)]
        $dirIndex = $args.IndexOf('--dir')
        if ($dirIndex -lt 0) { throw 'Expected pnpm to be invoked with --dir' }
        Push-Location -LiteralPath $args[($dirIndex + 1)]
        try {
            if (-not (Test-Path -LiteralPath $configPath -PathType Leaf)) {
                throw "Tauri config is not accessible from pnpm --dir: $configPath"
            }
            $config = Get-Content -LiteralPath $configPath -Raw -ErrorAction Stop | ConvertFrom-Json -ErrorAction Stop
            $nsis = $config.bundle.windows.nsis
            if ($null -eq $nsis -or $nsis.template -ne 'nsis/installer.nsi' -or
                $nsis.installerHooks -ne 'nsis/installer-hooks.nsh') {
                throw 'Windows bundle config is missing the Flock NSIS template or hooks'
            }
            $template = Get-Content -LiteralPath (Join-Path $tauriRoot $nsis.template) -Raw
            if ($template -match '(?m)^\s*Page\s+custom\s+PageReinstall\b' -or
                $template -notmatch '!ifmacrodef NSIS_HOOK_PREINSTALL' -or
                $template -notmatch '!insertmacro NSIS_HOOK_PREUNINSTALL' -or
                $template -notmatch '!insertmacro NSIS_HOOK_POSTINSTALL') {
                throw 'Custom NSIS template must overwrite in place and retain install hooks'
            }
            foreach ($sectionName in @('Install', 'Uninstall')) {
                $section = [regex]::Match($template,
                    "(?ms)^Section $sectionName\r?\n(?<body>.*?)^SectionEnd")
                $check = if ($section.Success) {
                    $section.Groups['body'].Value.IndexOf(
                        '!insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"')
                } else { -1 }
                $hook = if ($section.Success) {
                    $section.Groups['body'].Value.IndexOf("!insertmacro NSIS_HOOK_PRE$($sectionName.ToUpperInvariant())")
                } else { -1 }
                if ($check -lt 0 -or $hook -lt 0 -or $check -ge $hook) {
                    throw "NSIS $sectionName section must check the desktop process before its hook"
                }
            }
            $hooks = Get-Content -LiteralPath (Join-Path $tauriRoot $nsis.installerHooks) -Raw
            if ($hooks -notmatch 'NSIS_HOOK_PREINSTALL' -or
                $hooks -notmatch 'NSIS_HOOK_PREUNINSTALL' -or
                $hooks -notmatch 'NSIS_HOOK_POSTINSTALL' -or
                $hooks -notmatch 'flock-stop-installed-cli\.ps1' -or
                $hooks -notmatch '-Mode "\$\{Mode\}"' -or
                $hooks -notmatch 'FlockStopInstalledCli PreInstall' -or
                $hooks -notmatch 'FlockStopInstalledCli PreUninstall' -or
                $hooks -notmatch 'FlockStopInstalledCli PostInstall') {
                throw 'NSIS hooks must stop the installed CLI before overwrite and uninstall'
            }
            if ($expectUnsigned) {
                if (-not [IO.Path]::IsPathRooted($configPath) -or $configPath -ne $unsignedConfig) {
                    throw "Unsigned bundle used unexpected Tauri config $configPath"
                }
                if ($null -ne $config.bundle.windows.signCommand) {
                    throw 'Unsigned bundle must not inject a signing command'
                }
            } else {
                $command = $config.bundle.windows.signCommand
                if ($command.cmd -ne 'pwsh.exe' -or $command.args[-1] -ne '%1' -or
                    $config.bundle.resources.'win-resources/flock.exe' -ne 'flock.exe') {
                    throw 'Tauri overlay is missing the signing command or the CLI resource'
                }
            }
            if ($args[-1] -ne $expectedBundles) { throw "Unexpected bundle selection $($args[-1])" }
            foreach ($format in $expectedBundles.Split(',')) {
                $dir = "$tauriRoot/target/release/bundle/$format"
                New-Item -ItemType Directory -Path $dir -Force | Out-Null
                $suffix = if ($format -eq 'nsis') { 'x64-setup.exe' } else { 'x64_en-US.msi' }
                $state = if ($expectUnsigned) { 'unsigned' } else { 'signed' }
                Set-Content -LiteralPath "$dir/Flock_${version}_$suffix" -Value $state
            }
            $global:LASTEXITCODE = 0
        } finally {
            Pop-Location
        }
    }

    foreach ($version in @('1.2.3-beta.1', '1.2.3')) {
        $expectedBundles = if ($version -eq '1.2.3') { 'nsis,msi' } else { 'nsis' }
        @{version=$version} | ConvertTo-Json | Set-Content -LiteralPath "$tauriDir/tauri.conf.json"
        & ./scripts/bundle-windows.ps1
        $out = 'dist/windows-release'
        $sums = (Get-Item -LiteralPath "$out/SHA256SUMS-windows.txt").FullName
        $expected = @("Flock_${version}_x64-setup.exe", 'flock.exe', 'flock-iroh-gateway-x86_64-pc-windows-msvc.exe')
        if ($version -eq '1.2.3') { $expected += "Flock_${version}_x64_en-US.msi" }
        $rows = foreach ($name in ($expected | Sort-Object)) {
            $hash = (Get-FileHash -LiteralPath "$out/$name" -Algorithm SHA256).Hash.ToLowerInvariant()
            "$hash  $name"
        }
        $actual = [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes($sums))
        if ($actual -cne (($rows -join "`n") + "`n")) { throw "Bad checksum output for $version" }
        # Keep the old NSIS file around to prove the next build selects the exact version.
        Rename-Item -LiteralPath $out -NewName "verified-$version"
    }

    $env:RUNNER_TEMP = $null
    Set-Content -LiteralPath target/release/flock.exe -Value 'cli'
    Set-Content -LiteralPath target/release/flock-iroh-gateway.exe -Value 'gateway'
    @'
throw 'Unsigned bundling must not invoke sign-windows.ps1'
'@ | Set-Content -LiteralPath scripts/sign-windows.ps1
    $expectUnsigned = $true
    $version = '1.2.4-beta.1'
    $expectedBundles = 'nsis'
    @{version=$version} | ConvertTo-Json | Set-Content -LiteralPath "$tauriDir/tauri.conf.json"
    & ./scripts/bundle-windows.ps1 -AllowUnsigned
    $out = 'dist/windows-release'
    if ((Get-Content -LiteralPath "$out/flock.exe") -ne 'cli' -or
        (Get-Content -LiteralPath "$out/flock-iroh-gateway-x86_64-pc-windows-msvc.exe") -ne 'gateway' -or
        (Get-Content -LiteralPath "$tauriDir/win-resources/flock.exe") -ne 'cli' -or
        (Get-Content -LiteralPath "$out/Flock_${version}_x64-setup.exe") -ne 'unsigned') {
        throw 'Unsigned bundle unexpectedly ran the signing fixture'
    }
    $sums = (Get-Item -LiteralPath "$out/SHA256SUMS-windows.txt").FullName
    $expected = @("Flock_${version}_x64-setup.exe", 'flock.exe', 'flock-iroh-gateway-x86_64-pc-windows-msvc.exe')
    $rows = foreach ($name in ($expected | Sort-Object)) {
        $hash = (Get-FileHash -LiteralPath "$out/$name" -Algorithm SHA256).Hash.ToLowerInvariant()
        "$hash  $name"
    }
    $actual = [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes($sums))
    if ($actual -cne (($rows -join "`n") + "`n")) { throw "Bad unsigned checksum output for $version" }

    Write-Host 'Windows signed and unsigned bundle checks passed'
} finally {
    Pop-Location
    $env:RUNNER_TEMP = $previousTemp
    $resolved = (Get-Item -LiteralPath $sandbox).FullName
    if ($resolved -eq $sandbox -and (Split-Path -Parent $resolved) -eq $parent.TrimEnd('\', '/')) {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
