param(
    [Parameter(Mandatory)][string]$InstallDir,
    [ValidateSet('PreInstall', 'PreUninstall', 'PostInstall')]
    [string]$Mode = 'PreInstall'
)

try { [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false) } catch {}
$ErrorActionPreference = 'Stop'

function Register-FlockRebootDelete([string]$Path) {
    # Registration can require elevation. An orphan is safe to retry next run.
    try {
        if (-not ('Flock.InstallerFiles' -as [type])) {
            Add-Type -TypeDefinition @'
using System.Runtime.InteropServices;
namespace Flock {
    public static class InstallerFiles {
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
        private static extern bool MoveFileExW(string source, string destination, uint flags);
        public static bool DeleteOnReboot(string path) {
            // Pass a native null pointer, including on x64.
            return MoveFileExW(path, null, 4);
        }
    }
}
'@
        }
        if (-not [Flock.InstallerFiles]::DeleteOnReboot($Path)) {
            Write-Warning "Could not register reboot deletion for $Path"
        }
    } catch {
        Write-Warning "Could not register reboot deletion for $Path"
    }
}

$root = [IO.Path]::GetFullPath($InstallDir)
if (-not [IO.Directory]::Exists($root)) { exit 0 }
if ([IO.File]::GetAttributes($root) -band [IO.FileAttributes]::ReparsePoint) {
    throw 'Unexpected reparse point at Flock installation directory'
}
$resources = Join-Path $root 'resources'
$directories = @($root)
if ([IO.Directory]::Exists($resources)) {
    # Do not follow a junction into another installation.
    if ([IO.File]::GetAttributes($resources) -band [IO.FileAttributes]::ReparsePoint) {
        throw 'Unexpected reparse point at Flock resources directory'
    }
    $directories += $resources
}
# The filesystem glob is only a prefilter. Only delete the exact GUID format
# we create below, and never a directory or a file reparse point.
$backupPattern = '^\.flock-old-[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\.exe\z'
$unsafeAttributes = [IO.FileAttributes]::Directory -bor [IO.FileAttributes]::ReparsePoint
foreach ($directory in $directories) {
    foreach ($entry in Get-ChildItem -LiteralPath $directory -Filter '.flock-old-*.exe' -File -Force) {
        if ($entry.Name -cnotmatch $backupPattern -or ($entry.Attributes -band $unsafeAttributes)) { continue }
        Remove-Item -LiteralPath $entry.FullName -Force -ErrorAction SilentlyContinue
    }
}
if ($Mode -eq 'PostInstall') { exit 0 }

$targets = @($directories | ForEach-Object { Join-Path $_ 'flock.exe' })
if ($Mode -eq 'PreInstall') { $targets += Join-Path $root 'flock-desktop.exe' }

# Move first, so a daemon restart cannot reopen the old image by its normal name.
# If one rename is refused, restore the other names before failing the hook.
$moved = @{}
try {
    foreach ($target in $targets) {
        try { $attributes = [IO.File]::GetAttributes($target) } catch [IO.FileNotFoundException] { continue }
        if ($attributes -band $unsafeAttributes) { throw "Unexpected directory or reparse point: $target" }
        # Keep rename atomic and never replace a competing backup. A scanner
        # can briefly deny sharing, or another cleanup may free the name first.
        for ($attempt = 1; ; $attempt++) {
            $backup = Join-Path ([IO.Path]::GetDirectoryName($target)) ('.flock-old-' + [guid]::NewGuid() + '.exe')
            try {
                [IO.File]::Move($target, $backup)
                $moved[$target] = $backup
                break
            } catch [IO.FileNotFoundException] {
                break
            } catch [IO.IOException] {
                if ($attempt -ge 5) { throw }
                Start-Sleep -Milliseconds 100
            }
        }
    }
} catch {
    foreach ($target in $moved.Keys) {
        try { [IO.File]::Move($moved[$target], $target) } catch {
            Write-Warning "Could not restore $target from $($moved[$target])"
        }
    }
    throw
}
if (-not $moved.Count) { exit 0 }
$WarningPreference = 'Continue'

# Windows can report either name after a rename. The name filter only narrows
# enumeration. Pin the handle and match the entire image path before stopping.
$paths = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
$names = foreach ($path in @($moved.Keys) + @($moved.Values)) {
    [void]$paths.Add([IO.Path]::GetFullPath($path))
    [IO.Path]::GetFileNameWithoutExtension($path)
}
# The normal names are already free. An enumeration failure should still
# allow cleanup and best-effort reboot registration for the displaced images.
$processes = try {
    Get-Process -Name ($names | Select-Object -Unique) -ErrorAction SilentlyContinue
} catch {
    Write-Warning 'Could not enumerate processes after moving Flock executables'
}
foreach ($process in $processes) {
    try {
        if (-not $process.Handle -or $process.HasExited) { continue }
        $path = $process.Path
        if (-not $path) { continue }
        $fullPath = [IO.Path]::GetFullPath($path)
        if (-not $paths.Contains($fullPath)) { continue }
        # A new installation can already own the original name. A path match
        # alone can no longer identify the old process once it is reused.
        if ($moved.ContainsKey($fullPath) -and [IO.File]::Exists($fullPath)) { continue }
        Stop-Process -InputObject $process -Force -ErrorAction Stop
        [void]$process.WaitForExit(2000)
    } catch {
        # Inaccessible and concurrently exited processes need no further action.
        # A busy image can remain under its unique backup name.
    } finally {
        $process.Dispose()
    }
}

foreach ($backup in $moved.Values) {
    try {
        if ([IO.File]::GetAttributes($backup) -band $unsafeAttributes) { continue }
        Remove-Item -LiteralPath $backup -Force -ErrorAction Stop
    } catch {
        # A concurrent cleanup may already have removed or replaced the name.
        try { $attributes = [IO.File]::GetAttributes($backup) } catch { continue }
        if (-not ($attributes -band $unsafeAttributes)) { Register-FlockRebootDelete $backup }
    }
}
exit 0
