# Run in a fresh PowerShell 5.1 or 7 process. Only launch copies of our fixture.
$ErrorActionPreference = 'Stop'
$hook = Join-Path $PSScriptRoot '..\nsis\stop-flock-installed-cli.ps1'
$root = Join-Path ([IO.Path]::GetTempPath()) ('nsis-' + [guid]::NewGuid())
$app = Join-Path $root 'Flock Test'
$resources = Join-Path $app 'resources'
$cli = Join-Path $app 'flock.exe'
$nested = Join-Path $resources 'flock.exe'
$desktop = Join-Path $app 'flock-desktop.exe'
$outside = Join-Path $root 'Flock Test Other\flock.exe'
$targets = @($cli, $nested, $desktop)
$fixture = Join-Path $root 'fixture.exe'
$children = [Collections.Generic.List[Diagnostics.Process]]::new()

function Start-Fixture([string]$Path) {
    [IO.File]::Copy($fixture, $Path, $true)
    $child = Start-Process -FilePath $Path -PassThru -WindowStyle Hidden
    $children.Add($child)
    if ($child.WaitForExit(150)) { throw "Fixture exited early at $Path" }
    # Confirm the running Windows image actually prevents in-place replacement.
    try {
        $writer = [IO.File]::OpenWrite($Path)
        $writer.Dispose()
        throw "Fixture was writable at $Path"
    } catch [IO.IOException] {} catch [UnauthorizedAccessException] {}
    return $child
}

function Assert-Freed([string]$Path) {
    # CreateNew fails even if an existing executable is now writable.
    $file = [IO.File]::Open($Path, 'CreateNew', 'Write', 'None')
    try { $file.WriteByte(42) } finally { $file.Dispose() }
}

function Assert-Running([Diagnostics.Process]$Child) {
    if ($Child.HasExited) { throw "Unexpected termination of fixture $($Child.Id)" }
}

function Invoke-Hook([string]$Mode, [string]$Directory = $app) {
    if ($Mode) { & $hook -InstallDir $Directory -Mode $Mode }
    else { & $hook -InstallDir $Directory }
    if ($LASTEXITCODE -ne 0) { throw "Hook $Mode returned $LASTEXITCODE" }
}

try {
    [void][IO.Directory]::CreateDirectory($root)
    Invoke-Hook PreInstall
    if (Test-Path -LiteralPath $app) { throw 'Missing installation was created' }

    [void][IO.Directory]::CreateDirectory($resources)
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($outside))
    $env:FLOCK_TEST_OUTPUT = $fixture
    $env:FLOCK_TEST_SOURCE = @'
public class BusyImage {
    public static void Main() { System.Threading.Thread.Sleep(90000); }
}
'@
    & "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command 'Add-Type -OutputAssembly $env:FLOCK_TEST_OUTPUT -OutputType ConsoleApplication -TypeDefinition $env:FLOCK_TEST_SOURCE -ErrorAction Stop'
    if ($LASTEXITCODE -ne 0) { throw 'Failed to compile the busy image fixture' }

    # Never modify the machine's reboot queue, even on an elevated test runner.
    Add-Type -TypeDefinition @'
namespace Flock {
    public static class InstallerFiles {
        public static string Requested;
        public static bool DeleteOnReboot(string path) {
            Requested = path;
            throw new System.UnauthorizedAccessException();
        }
    }
}
'@
    $other = Start-Fixture $outside
    $stale = @((Join-Path $app '.flock-old-a.exe'), (Join-Path $resources '.flock-old-b.exe'))
    $keep = Join-Path $app 'other.exe'
    foreach ($path in $stale + $targets + $keep) { [IO.File]::WriteAllText($path, 'old') }
    Invoke-Hook
    foreach ($path in $stale + $targets) {
        if (Test-Path -LiteralPath $path) { throw "Default mode left $path" }
    }
    if (-not [IO.File]::Exists($keep)) { throw 'Unrelated file removed' }
    Assert-Running $other

    $running = foreach ($path in $targets) { Start-Fixture $path }
    Invoke-Hook PreInstall (Join-Path $app 'resources\..')
    foreach ($path in $targets) { Assert-Freed $path }
    foreach ($child in $running) {
        if (-not $child.WaitForExit(3000)) { throw 'PreInstall did not stop a matching image' }
    }
    Assert-Running $other

    $running = foreach ($path in $targets) { Start-Fixture $path }
    foreach ($path in $stale) { [IO.File]::WriteAllText($path, 'old') }
    $lock = [IO.File]::Open($stale[0], 'Open', 'Read', 'None')
    try {
        Invoke-Hook PostInstall
        if (-not [IO.File]::Exists($stale[0]) -or [IO.File]::Exists($stale[1])) {
            throw 'PostInstall did not distinguish locked and unlocked leftovers'
        }
        foreach ($path in $targets) {
            if (-not [IO.File]::Exists($path)) { throw "PostInstall moved $path" }
        }
        foreach ($child in $running) { Assert-Running $child }
    } finally { $lock.Dispose() }

    Invoke-Hook PreUninstall
    if ([IO.File]::Exists($stale[0])) { throw 'PreUninstall missed the unlocked leftover' }
    foreach ($path in @($cli, $nested)) { Assert-Freed $path }
    foreach ($child in $running[0..1]) {
        if (-not $child.WaitForExit(3000)) { throw 'PreUninstall did not stop a matching CLI' }
    }
    if (-not [IO.File]::Exists($desktop)) { throw 'PreUninstall moved the desktop' }
    Assert-Running $running[2]
    Assert-Running $other

    # Deny the second move. The first target must be restored before aborting.
    $lock = [IO.File]::Open($nested, 'Open', 'Read', 'None')
    try {
        $failed = $false
        try { Invoke-Hook PreInstall } catch { $failed = $true }
        if (-not $failed -or [IO.File]::ReadAllBytes($cli)[0] -ne 42) { throw 'Rename rollback failed' }
        Assert-Running $running[2]
    } finally { $lock.Dispose() }

    # Keep an image mapped after the move, including through failed registration.
    $busy = Start-Fixture $cli
    & {
        function Stop-Process {
            [CmdletBinding()]
            param($InputObject, [switch]$Force)
            throw 'Stop denied for test'
        }
        Invoke-Hook PreUninstall
    }
    Assert-Running $busy
    Assert-Freed $cli
    $backup = [Flock.InstallerFiles]::Requested
    if (-not $backup -or [IO.Path]::GetDirectoryName($backup) -ne $app -or
        [IO.Path]::GetFileName($backup) -notmatch '^\.flock-old-[a-f0-9-]{36}\.exe$' -or
        -not [IO.File]::Exists($backup)) { throw "Unexpected reboot deletion request: $backup" }
    Stop-Process -InputObject $busy -Force
    if (-not $busy.WaitForExit(3000)) { throw 'Busy fixture did not exit' }
    Invoke-Hook PostInstall
    if ([IO.File]::Exists($backup)) { throw 'PostInstall missed previously locked backup' }
    Assert-Running $other
    Write-Host 'NSIS hook checks passed (7 cases: missing, default, PreInstall, PostInstall, PreUninstall, rollback, busy backup)'
} finally {
    foreach ($child in $children) {
        if (-not $child.HasExited) {
            Stop-Process -InputObject $child -Force -ErrorAction SilentlyContinue
            [void]$child.WaitForExit(3000)
        }
        $child.Dispose()
    }
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
