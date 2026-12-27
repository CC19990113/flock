# Run in a fresh PowerShell 5.1 or 7 process. Only launch copies of our fixture.
$ErrorActionPreference = 'Stop'
$hook = Join-Path $PSScriptRoot '..\nsis\stop-flock-installed-cli.ps1'
$root = Join-Path ([IO.Path]::GetTempPath()) ('nsis-' + [guid]::NewGuid())
$label = -join [char[]](0x6D4B, 0x8BD5, 0x20, 0x76EE, 0x5F55)
$app = Join-Path $root "Flock $label"
$resources = Join-Path $app 'resources'
$cli = Join-Path $app 'flock.exe'
$nested = Join-Path $resources 'flock.exe'
$desktop = Join-Path $app 'flock-desktop.exe'
$outside = Join-Path $root "Flock $label Other\flock.exe"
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
    if ($null -eq $Child) { throw 'Fixture never started' }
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
        public static bool ReturnFalse;
        public static bool DeleteOnReboot(string path) {
            Requested = path;
            if (ReturnFalse) return false;
            throw new System.UnauthorizedAccessException();
        }
    }
}
'@
    $other = Start-Fixture $outside
    $stale = foreach ($dir in $app, $resources) {
        Join-Path $dir ('.flock-old-' + [guid]::NewGuid() + '.exe')
    }
    $keep = Join-Path $app 'other.exe'
    foreach ($path in $stale + $targets + $keep) { [IO.File]::WriteAllText($path, 'old') }
    Invoke-Hook
    foreach ($path in $stale + $targets) {
        if (Test-Path -LiteralPath $path) { throw "Default mode left $path" }
    }
    if (-not [IO.File]::Exists($keep)) { throw 'Unrelated file removed' }
    Assert-Running $other

    # Multiple earlier installations can leave independent locks in both directories.
    $locked = @()
    $unlocked = @()
    foreach ($directory in $app, $resources) {
        foreach ($round in 1..2) {
            $locked += Join-Path $directory ('.flock-old-' + [guid]::NewGuid() + '.exe')
            $unlocked += Join-Path $directory ('.flock-old-' + [guid]::NewGuid() + '.exe')
        }
    }
    $locks = @()
    try {
        foreach ($path in $locked + $unlocked) { [IO.File]::WriteAllText($path, 'stale') }
        foreach ($path in $locked) { $locks += [IO.File]::Open($path, 'Open', 'Read', 'None') }
        $running = foreach ($path in $targets) { Start-Fixture $path }
        Invoke-Hook PreInstall (Join-Path $app 'resources\..')
        foreach ($path in $locked) {
            if (-not [IO.File]::Exists($path)) { throw "Lost locked backup $path" }
        }
        foreach ($path in $unlocked) {
            if ([IO.File]::Exists($path)) { throw "Missed unlocked backup $path" }
        }
        if ([Flock.InstallerFiles]::Requested) { throw 'Tried to schedule a pre-existing backup' }
    } finally {
        foreach ($handle in $locks) { $handle.Dispose() }
    }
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
        foreach ($path in $locked) {
            if ([IO.File]::Exists($path)) { throw "PostInstall missed newly unlocked backup $path" }
        }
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

    # The native API normally signals failure with FALSE, without throwing.
    [Flock.InstallerFiles]::ReturnFalse = $true
    $busy = Start-Fixture $nested
    & {
        function Stop-Process {
            [CmdletBinding()]
            param($InputObject, [switch]$Force)
            throw 'Stop denied for test'
        }
        Invoke-Hook PreUninstall
    }
    $backup = [Flock.InstallerFiles]::Requested
    if ([IO.Path]::GetDirectoryName($backup) -ne $resources -or -not [IO.File]::Exists($backup)) {
        throw "No same-directory backup after MoveFileExW returned zero: $backup"
    }
    Assert-Freed $nested
    Assert-Running $busy
    Stop-Process -InputObject $busy -Force
    if (-not $busy.WaitForExit(3000)) { throw 'Busy nested fixture did not exit' }
    Invoke-Hook PreUninstall
    if ([IO.File]::Exists($backup)) { throw 'PreUninstall missed unlocked nested backup' }
    Assert-Running $running[2]

    $race = @{}
    # Release a real sharing violation on the first retry, without a timing race.
    Assert-Freed $cli
    $lock = [IO.File]::Open($cli, 'Open', 'Read', 'None')
    try {
        & {
            function Start-Sleep {
                param($Milliseconds)
                $lock.Dispose()
                $race.retried = $true
            }
            Invoke-Hook PreUninstall
        }
        if (-not $race.retried) { throw 'Did not retry a sharing violation' }
    } finally { $lock.Dispose() }
    Assert-Freed $cli

    # Interpose just before File.Move. The conflicting file must never be overwritten.
    & {
        function Join-Path($Path, $ChildPath) {
            $joined = Microsoft.PowerShell.Management\Join-Path $Path $ChildPath
            if ($ChildPath -like '.flock-old-*.exe' -and -not $race.collision) {
                $race.collision = $joined
                [IO.File]::WriteAllText($joined, 'claimed')
            }
            return $joined
        }
        Invoke-Hook PreUninstall
    }
    if ([IO.File]::ReadAllText($race.collision) -cne 'claimed') { throw 'Overwrote a conflicting backup' }
    Assert-Freed $cli

    # A concurrent cleanup removes the source between enumeration and rename.
    & {
        function Join-Path($Path, $ChildPath) {
            $joined = Microsoft.PowerShell.Management\Join-Path $Path $ChildPath
            if ($ChildPath -like '.flock-old-*.exe') { [IO.File]::Delete($cli) }
            return $joined
        }
        Invoke-Hook PreUninstall
    }
    if ([IO.File]::Exists($race.collision)) { throw 'Later cleanup missed stale collision' }
    Assert-Freed $cli

    # After rename a concurrent cleanup can win, and a new CLI can take the
    # original path. It is not the process that held the moved executable.
    [Flock.InstallerFiles]::Requested = $null
    & {
        function Get-Process {
            [CmdletBinding()]
            param([string[]]$Name)
            $files = [IO.Directory]::GetFiles($app, '.flock-old-*.exe')
            if ($files.Count -ne 1) { throw "Unexpected backups before enumeration: $files" }
            [IO.File]::Delete($files[0])
            $race.replacement = Start-Fixture $cli
            Microsoft.PowerShell.Management\Get-Process -Name $Name -ErrorAction SilentlyContinue
        }
        Invoke-Hook PreUninstall
    }
    Assert-Running $race.replacement
    if ([Flock.InstallerFiles]::Requested) { throw 'Scheduled a vanished backup for deletion' }
    Invoke-Hook PostInstall
    Assert-Running $race.replacement
    Assert-Running $running[2]
    Assert-Running $other

    # Refuse to roll back over a new process that claimed the original path.
    $rollback = Join-Path $root 'rollback'
    $second = Join-Path $rollback 'resources\flock.exe'
    $first = Join-Path $rollback 'flock.exe'
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($second))
    [IO.File]::WriteAllText($first, 'old cli')
    $lock = [IO.File]::Open($second, 'CreateNew', 'Write', 'None')
    try {
        $failed = $false
        try {
            & {
                function Start-Sleep {
                    param($Milliseconds)
                    if (-not $race.newOwner) { $race.newOwner = Start-Fixture $first }
                }
                Invoke-Hook PreInstall $rollback
            }
        } catch [IO.IOException] { $failed = $true }
        $orphans = [IO.Directory]::GetFiles($rollback, '.flock-old-*.exe')
        if (-not $failed -or $orphans.Count -ne 1 -or [IO.File]::ReadAllText($orphans[0]) -cne 'old cli') {
            throw 'Rollback did not preserve the displaced file'
        }
        Assert-Running $race.newOwner
        if (-not [IO.File]::Exists($first)) { throw 'Rollback removed replacement' }
    } finally { $lock.Dispose() }
    Invoke-Hook PostInstall $rollback
    Assert-Running $race.newOwner
    if ([IO.File]::Exists($orphans[0])) { throw 'PostInstall missed rollback backup' }

    # A glob alone also matches user-chosen names and extended extensions.
    $safe = Join-Path $root 'cleanup'
    $sub = Join-Path $safe 'subdir'
    [void][IO.Directory]::CreateDirectory($sub)
    $owned = '.flock-old-' + [guid]::NewGuid() + '.exe'
    $decoys = @(
        (Join-Path $safe '.flock-old-user.exe'),
        (Join-Path $safe '.flock-old-.exe'),
        (Join-Path $safe ($owned + '.bak')),
        (Join-Path $safe ($owned + 'x')),
        (Join-Path $sub $owned)
    )
    foreach ($path in $decoys) { [IO.File]::WriteAllText($path, 'keep') }
    [void][IO.Directory]::CreateDirectory((Join-Path $safe $owned))
    foreach ($mode in 'PreInstall', 'PreUninstall', 'PostInstall') {
        Invoke-Hook $mode $safe
        foreach ($path in $decoys) {
            if ([IO.File]::ReadAllText($path) -cne 'keep') { throw "$mode changed user file $path" }
        }
        if (-not [IO.Directory]::Exists((Join-Path $safe $owned))) { throw 'Deleted a directory' }
    }

    # Real NTFS junctions do not require the file symlink privilege.
    foreach ($redirect in (Join-Path $root 'redirect'), (Join-Path $safe 'resources')) {
        [void](New-Item -ItemType Junction -Path $redirect -Target $sub)
        try {
            $install = if ($redirect -eq (Join-Path $safe 'resources')) { $safe } else { $redirect }
            $blocked = $false
            try { Invoke-Hook PreInstall (Join-Path $install '.') } catch {
                $blocked = $_.Exception.Message -match 'reparse point'
            }
            if (-not $blocked -or [IO.File]::ReadAllText((Join-Path $sub $owned)) -cne 'keep') {
                throw "Followed junction $redirect"
            }
        } finally { [IO.Directory]::Delete($redirect) }
    }

    $redirect = Join-Path $safe 'flock.exe'
    [void](New-Item -ItemType Junction -Path $redirect -Target $sub)
    try {
        $blocked = $false
        try { Invoke-Hook PreInstall $safe } catch {
            $blocked = $_.Exception.Message -match 'reparse point'
        }
        if (-not $blocked -or -not [IO.Directory]::Exists($redirect)) { throw 'Accepted a redirected CLI path' }
    } finally { [IO.Directory]::Delete($redirect) }

    # Inject the file-link attribute on non-elevated runners as well.
    $link = Join-Path $safe ('.flock-old-' + [guid]::NewGuid() + '.exe')
    [IO.File]::WriteAllText($link, 'link fixture')
    & {
        function Get-ChildItem {
            [CmdletBinding()]
            param($LiteralPath, $Filter, [switch]$File, [switch]$Force)
            [pscustomobject]@{
                Name = [IO.Path]::GetFileName($link)
                FullName = $link
                Attributes = [IO.FileAttributes]::ReparsePoint
            }
        }
        Invoke-Hook PostInstall $safe
    }
    if (-not [IO.File]::Exists($link)) { throw 'Removed a reparse point' }
    [IO.File]::Delete($link)

    # A failure to enumerate processes after vacating the path is non-fatal.
    $busyPath = Join-Path $safe 'flock.exe'
    $held = Start-Fixture $busyPath
    [Flock.InstallerFiles]::Requested = $null
    & {
        function Get-Process {
            [CmdletBinding()]
            param([string[]]$Name)
            throw 'Enumeration unavailable'
        }
        $WarningPreference = 'Stop'
        Invoke-Hook PreInstall $safe
    }
    Assert-Running $held
    Assert-Freed $busyPath
    $backup = [Flock.InstallerFiles]::Requested
    if (-not $backup -or [IO.Path]::GetDirectoryName($backup) -ne $safe -or -not [IO.File]::Exists($backup)) {
        throw 'PreInstall did not tolerate failed reboot registration'
    }
    Stop-Process -InputObject $held -Force
    if (-not $held.WaitForExit(3000)) { throw 'Held fixture did not exit' }
    Invoke-Hook PostInstall $safe
    if ([IO.File]::Exists($backup)) { throw 'Left stale executable after unlocking' }
    Assert-Running $other
    Write-Host 'NSIS hook checks passed (20 cases including occupied rollback, decoys, junctions, file link and process enumeration failure)'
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
