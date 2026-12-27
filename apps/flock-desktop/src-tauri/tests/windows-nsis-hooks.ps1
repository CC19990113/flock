# Executed by the desktop tests in a fresh Windows PowerShell 5.1 process.
# Run real processes with the same image name under different directories and
# verify that the NSIS helper vacates locked install paths without touching the
# unrelated process. The outer shell also chooses the helper shell, so running
# this file with pwsh exercises PowerShell 7 and powershell.exe exercises 5.1.
$ErrorActionPreference = 'Stop'
$root = (Get-Item -LiteralPath $env:FLOCK_TEST_ROOT).FullName
$stopScript = (Get-Item -LiteralPath $env:FLOCK_STOP_SCRIPT).FullName
$installedDir = Join-Path $root 'Installed Flock'
$resourcesDir = Join-Path $installedDir 'resources'
$unrelatedDir = Join-Path $root 'Unrelated Flock'
New-Item -ItemType Directory -Path $installedDir, $resourcesDir, $unrelatedDir -Force | Out-Null
$target = Join-Path $installedDir 'flock.exe'
$desktopTarget = Join-Path $installedDir 'flock-desktop.exe'
$resourceTarget = Join-Path $resourcesDir 'flock.exe'
$unrelated = Join-Path $unrelatedDir 'flock.exe'
$powershell = (Get-Process -Id $PID).Path

$compiler = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$env:FLOCK_FIXTURE_TARGET = $target
$env:FLOCK_FIXTURE_SOURCE = @'
using System.Threading;
public class IdleFlock {
    public static int Main() {
        Thread.Sleep(30000);
        return 0;
    }
}
'@
& $compiler -NoProfile -NonInteractive -Command 'Add-Type -OutputAssembly $env:FLOCK_FIXTURE_TARGET -OutputType ConsoleApplication -TypeDefinition $env:FLOCK_FIXTURE_SOURCE'
if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $target -PathType Leaf)) {
    throw 'Failed to compile the idle Flock fixture'
}
Remove-Item Env:FLOCK_FIXTURE_TARGET, Env:FLOCK_FIXTURE_SOURCE
Copy-Item -LiteralPath $target -Destination $unrelated
Copy-Item -LiteralPath $target -Destination $desktopTarget

function Start-IdleFlock([string]$Path) {
    $process = Start-Process -FilePath $Path -PassThru
    for ($i = 0; $i -lt 80; $i++) {
        $process.Refresh()
        if (-not $process.HasExited) { return $process }
        Start-Sleep -Milliseconds 25
    }
    throw "Test process exited before it could be stopped: $Path"
}

function New-StaleBackups {
    Set-Content -LiteralPath (Join-Path $installedDir '.flock-old-stale-top.exe') -Value 'stale'
    Set-Content -LiteralPath (Join-Path $resourcesDir '.flock-old-stale-resource.exe') -Value 'stale'
}

function Assert-NoBackups {
    foreach ($directory in @($installedDir, $resourcesDir)) {
        $left = @(Get-ChildItem -LiteralPath $directory -Filter '.flock-old-*.exe' -File -Force -ErrorAction SilentlyContinue)
        if ($left.Count -ne 0) {
            throw "Leftover Flock backup in ${directory}: $($left[0].Name)"
        }
    }
}

function Invoke-StopHelper([string]$InstallDir, [string]$Mode) {
    $arguments = @(
        '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass',
        '-File', $stopScript, '-InstallDir', $InstallDir
    )
    if ($Mode) { $arguments += @('-Mode', $Mode) }
    & $powershell @arguments
    if ($LASTEXITCODE -ne 0) {
        throw "Stop helper ($Mode) failed with exit code $LASTEXITCODE"
    }
}

function Assert-Alive($Process, [string]$Label) {
    $Process.Refresh()
    if ($Process.HasExited) { throw "$Label was terminated" }
}

function Dispose-TestProcess($Process) {
    if ($null -eq $Process) { return }
    $Process.Refresh()
    if (-not $Process.HasExited) {
        Stop-Process -InputObject $Process -Force -ErrorAction SilentlyContinue
    }
    $Process.Dispose()
}

$targetProcess = $null
$desktopProcess = $null
$resourceProcess = $null
$unrelatedProcess = $null
try {
    $unrelatedProcess = Start-IdleFlock $unrelated

    # PreInstall must atomically vacate flock.exe and still-locked desktop,
    # clean stale top-level/resources backups, and stop only matching paths.
    New-StaleBackups
    $targetProcess = Start-IdleFlock $target
    $desktopProcess = Start-IdleFlock $desktopTarget
    Invoke-StopHelper (Join-Path $installedDir 'nested\..') 'PreInstall'
    if (-not $targetProcess.WaitForExit(5000)) { throw 'Installed flock.exe was not stopped' }
    if (-not $desktopProcess.WaitForExit(5000)) { throw 'Locked flock-desktop.exe was not stopped' }
    Assert-Alive $unrelatedProcess 'Unrelated flock.exe'
    if (Test-Path -LiteralPath $target) { throw 'Installed flock.exe path was not vacated' }
    if (Test-Path -LiteralPath $desktopTarget) { throw 'Installed flock-desktop.exe path was not vacated' }
    Assert-NoBackups

    # NSIS must be able to create the replacement immediately after the hook.
    Set-Content -LiteralPath $target -Value 'replacement' -ErrorAction Stop
    if ((Get-Content -LiteralPath $target -Raw).Trim() -ne 'replacement') {
        throw 'Vacated flock.exe path was not immediately writable'
    }
    Dispose-TestProcess $targetProcess
    $targetProcess = $null
    Dispose-TestProcess $desktopProcess
    $desktopProcess = $null

    # PostInstall cleans both backup locations and leaves unrelated processes
    # and newly installed files alone.
    New-StaleBackups
    Invoke-StopHelper $installedDir 'PostInstall'
    Assert-Alive $unrelatedProcess 'Unrelated flock.exe after PostInstall'
    Assert-NoBackups
    if ((Get-Content -LiteralPath $target -Raw).Trim() -ne 'replacement') {
        throw 'PostInstall modified the installed flock.exe'
    }

    # PreUninstall applies the same relocation strategy to both bundled CLIs.
    Copy-Item -LiteralPath $unrelated -Destination $target -Force
    Copy-Item -LiteralPath $unrelated -Destination $resourceTarget -Force
    $targetProcess = Start-IdleFlock $target
    $resourceProcess = Start-IdleFlock $resourceTarget
    Invoke-StopHelper $installedDir 'PreUninstall'
    if (-not $targetProcess.WaitForExit(5000)) { throw 'PreUninstall did not stop installed flock.exe' }
    if (-not $resourceProcess.WaitForExit(5000)) { throw 'PreUninstall did not stop resources flock.exe' }
    Assert-Alive $unrelatedProcess 'Unrelated flock.exe after PreUninstall'
    if ((Test-Path -LiteralPath $target) -or (Test-Path -LiteralPath $resourceTarget)) {
        throw 'PreUninstall did not vacate both Flock CLI paths'
    }
    Assert-NoBackups
    Dispose-TestProcess $targetProcess
    $targetProcess = $null
    Dispose-TestProcess $resourceProcess
    $resourceProcess = $null

    # Default Mode remains PreInstall and is also a no-op for a missing install.
    Invoke-StopHelper (Join-Path $root 'missing') ''
    Assert-Alive $unrelatedProcess 'Unrelated flock.exe for missing install'
} finally {
    Dispose-TestProcess $targetProcess
    Dispose-TestProcess $desktopProcess
    Dispose-TestProcess $resourceProcess
    Dispose-TestProcess $unrelatedProcess
}

Write-Host 'NSIS CLI stop hook checks passed'
