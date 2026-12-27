param(
    [Parameter(Mandatory = $true)]
    [string]$InstallDir,

    [ValidateSet('PreInstall', 'PreUninstall', 'PostInstall')]
    [string]$Mode = 'PreInstall'
)

$ErrorActionPreference = 'Stop'
try { [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false) } catch {}

$script:PathComparison = [StringComparison]::OrdinalIgnoreCase

function Get-FlockFullPath([string]$Path) {
    if ([string]::IsNullOrWhiteSpace($Path)) { return $null }
    return [IO.Path]::GetFullPath($Path)
}

function Register-FlockDeleteOnReboot([string]$Path) {
    if ([string]::IsNullOrWhiteSpace($Path)) { return }
    try {
        if (-not ('FlockPendingFileDelete' -as [type])) {
            Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class FlockPendingFileDelete {
    [DllImport("kernel32.dll", EntryPoint = "MoveFileExW", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool MoveFileExW(string lpExistingFileName, string lpNewFileName, uint dwFlags);
}
'@
        }
        # Best effort only: MOVEFILE_DELAY_UNTIL_REBOOT commonly fails without
        # elevation. The renamed backup remains harmless until the next boot.
        [void][FlockPendingFileDelete]::MoveFileExW($Path, $null, [uint32]4)
    } catch {
        # Cleanup is intentionally best effort for both Windows PowerShell 5.1
        # and PowerShell 7 when Add-Type or the native call is unavailable.
    }
}

function Remove-FlockBackup([string]$Path) {
    if ([string]::IsNullOrWhiteSpace($Path)) { return }
    try {
        if (Test-Path -LiteralPath $Path -PathType Leaf) {
            Remove-Item -LiteralPath $Path -Force -ErrorAction Stop
        }
    } catch {}
    try {
        if (Test-Path -LiteralPath $Path -PathType Leaf) {
            Register-FlockDeleteOnReboot $Path
        }
    } catch {}
}

function Remove-StaleFlockBackups([string]$Root) {
    foreach ($directory in @($Root, (Join-Path $Root 'resources'))) {
        try {
            if (-not (Test-Path -LiteralPath $directory -PathType Container)) { continue }
            $backups = @(Get-ChildItem -LiteralPath $directory -Filter '.flock-old-*.exe' `
                -File -Force -ErrorAction SilentlyContinue)
        } catch {
            continue
        }
        foreach ($backup in $backups) {
            Remove-FlockBackup $backup.FullName
        }
    }
}

function Stop-FlockMatchingProcesses([string[]]$Paths) {
    $targets = @(
        foreach ($candidate in $Paths) {
            try { Get-FlockFullPath $candidate } catch { $null }
        }
    ) | Where-Object { $_ }
    if (@($targets).Count -eq 0) { return $true }

    $deadline = [DateTime]::UtcNow.AddSeconds(5)
    do {
        $matched = $false
        # Enumerate all processes because a running image can be renamed; its
        # Get-Process name may no longer be flock/flock-desktop. Only full,
        # normalized executable paths decide whether a process is ours.
        foreach ($process in @(Get-Process -ErrorAction SilentlyContinue)) {
            $processPath = $null
            try {
                # Pin the process object and never terminate by image name.
                if ($process.HasExited -or -not $process.Handle) { continue }
                $processPath = $process.Path
            } catch {
                # If Windows cannot disclose the path, leave a possible
                # unrelated same-name process alone.
                continue
            }
            if ([string]::IsNullOrWhiteSpace($processPath)) { continue }

            try { $normalized = [IO.Path]::GetFullPath($processPath) } catch { continue }
            $isMatch = $false
            foreach ($target in $targets) {
                if ([string]::Equals($normalized, $target, $script:PathComparison)) {
                    $isMatch = $true
                    break
                }
            }
            if (-not $isMatch) { continue }

            $matched = $true
            try {
                Stop-Process -InputObject $process -Force -ErrorAction Stop
                if (-not $process.WaitForExit(5000)) {
                    throw "Timed out waiting for process $($process.Id) to exit"
                }
            } catch {
                $hasExited = $false
                try { $hasExited = $process.HasExited } catch {}
                if (-not $hasExited) {
                    [Console]::Error.WriteLine("Failed to stop matching process PID $($process.Id): $($_.Exception.Message)")
                    return $false
                }
            }
        }
        if (-not $matched) { return $true }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)

    foreach ($process in @(Get-Process -ErrorAction SilentlyContinue)) {
        try {
            if ($process.HasExited -or -not $process.Handle) { continue }
            $normalized = [IO.Path]::GetFullPath($process.Path)
            foreach ($target in $targets) {
                if ([string]::Equals($normalized, $target, $script:PathComparison)) {
                    [Console]::Error.WriteLine("Flock process is still running at $target (PID $($process.Id))")
                    return $false
                }
            }
        } catch {
            continue
        }
    }
    return $true
}

function Move-FlockTargetAside([string]$Target, [int]$Attempts = 3) {
    $lastError = $null
    $directory = Split-Path -Parent $Target
    for ($attempt = 0; $attempt -lt $Attempts; $attempt++) {
        if (-not (Test-Path -LiteralPath $Target -PathType Leaf)) {
            return [pscustomobject]@{ Moved = $false; BackupPath = $null; Error = $null }
        }
        $backup = Join-Path $directory ('.flock-old-' + [guid]::NewGuid().ToString('N') + '.exe')
        try {
            # Same-directory rename is the atomic step that vacates the install
            # path before any process is terminated or restarted.
            [IO.File]::Move($Target, $backup)
            return [pscustomobject]@{ Moved = $true; BackupPath = $backup; Error = $null }
        } catch {
            $lastError = $_.Exception.Message
            if (-not (Test-Path -LiteralPath $Target -PathType Leaf)) {
                return [pscustomobject]@{ Moved = $false; BackupPath = $null; Error = $null }
            }
            if (Test-Path -LiteralPath $backup -PathType Leaf) { continue }
            if ($attempt + 1 -lt $Attempts) { Start-Sleep -Milliseconds 50 }
        }
    }
    return [pscustomobject]@{ Moved = $false; BackupPath = $null; Error = $lastError }
}

function Invoke-FlockTarget([string]$Target) {
    $target = Get-FlockFullPath $Target
    if (-not (Test-Path -LiteralPath $target -PathType Leaf)) { return $true }

    $move = Move-FlockTargetAside $target 3
    if (-not $move.Moved) {
        if (-not $move.Error) { return $true }
        # Some sharing modes reject rename while still allowing the original
        # process to be stopped. Fall back to the exact path, then retry move.
        [void](Stop-FlockMatchingProcesses @($target))
        if (-not (Test-Path -LiteralPath $target -PathType Leaf)) { return $true }
        $move = Move-FlockTargetAside $target 5
    }
    if (-not $move.Moved) {
        if ($move.Error -and (Test-Path -LiteralPath $target -PathType Leaf)) {
            [Console]::Error.WriteLine("Failed to move Flock executable at $target`: $($move.Error)")
            return $false
        }
        return $true
    }

    # Match both names: Windows may report either the original image path or
    # the renamed backup for a process that was running during [IO.File]::Move.
    $stopped = Stop-FlockMatchingProcesses @($target, $move.BackupPath)
    if (-not $stopped) {
        # The original path is already vacant. Keep the renamed backup and let
        # best-effort cleanup/reboot deletion handle it so NSIS can proceed.
    }
    Remove-FlockBackup $move.BackupPath
    return $true
}

try {
    $normalizedInstallDir = Get-FlockFullPath $InstallDir
    if (-not $normalizedInstallDir) { throw 'InstallDir is empty' }

    # Always sweep leftovers from earlier updates, including the resources
    # subdirectory used by the bundled CLI.
    Remove-StaleFlockBackups $normalizedInstallDir
    if ($Mode -eq 'PostInstall') { exit 0 }

    $targets = @(
        (Join-Path $normalizedInstallDir 'flock.exe'),
        (Join-Path $normalizedInstallDir 'resources\flock.exe')
    )
    if ($Mode -eq 'PreInstall') {
        $targets += Join-Path $normalizedInstallDir 'flock-desktop.exe'
    }

    foreach ($target in $targets) {
        if (-not (Invoke-FlockTarget $target)) { exit 1 }
    }
    exit 0
} catch {
    [Console]::Error.WriteLine("Failed to prepare Flock files at $($InstallDir): $($_.Exception.Message)")
    exit 1
}
