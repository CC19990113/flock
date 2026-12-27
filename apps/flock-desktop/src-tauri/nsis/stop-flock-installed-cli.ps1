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
$resources = Join-Path $root 'resources'
$directories = @($root)
if ([IO.Directory]::Exists($resources)) {
    # Do not follow a junction into another installation.
    if ([IO.File]::GetAttributes($resources) -band [IO.FileAttributes]::ReparsePoint) {
        throw 'Unexpected reparse point at Flock resources directory'
    }
    $directories += $resources
}
foreach ($directory in $directories) {
    Get-ChildItem -LiteralPath $directory -Filter '.flock-old-*.exe' -File -Force |
        ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue }
}
if ($Mode -eq 'PostInstall') { exit 0 }

$targets = @($directories | ForEach-Object { Join-Path $_ 'flock.exe' })
if ($Mode -eq 'PreInstall') { $targets += Join-Path $root 'flock-desktop.exe' }

# Move first, so a daemon restart cannot reopen the old image by its normal name.
# If one rename is refused, restore the other names before failing the hook.
$moved = @{}
try {
    foreach ($target in $targets) {
        if (-not [IO.File]::Exists($target)) { continue }
        $backup = Join-Path ([IO.Path]::GetDirectoryName($target)) ('.flock-old-' + [guid]::NewGuid() + '.exe')
        [IO.File]::Move($target, $backup)
        $moved[$target] = $backup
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

# Windows can report either name after a rename. The name filter only narrows
# enumeration. Pin the handle and match the entire image path before stopping.
$paths = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
$names = foreach ($path in @($moved.Keys) + @($moved.Values)) {
    [void]$paths.Add([IO.Path]::GetFullPath($path))
    [IO.Path]::GetFileNameWithoutExtension($path)
}
foreach ($process in Get-Process -Name ($names | Select-Object -Unique) -ErrorAction SilentlyContinue) {
    try {
        if (-not $process.Handle -or $process.HasExited) { continue }
        $path = $process.Path
        if (-not $path -or -not $paths.Contains([IO.Path]::GetFullPath($path))) { continue }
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
    try { Remove-Item -LiteralPath $backup -Force -ErrorAction Stop } catch {
        if ([IO.File]::Exists($backup)) { Register-FlockRebootDelete $backup }
    }
}
exit 0
