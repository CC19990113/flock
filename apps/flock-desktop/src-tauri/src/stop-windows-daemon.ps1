param([switch]$CheckOnly)
$ErrorActionPreference = 'Stop'

function Get-ListenerOwner {
    $owners = @(Get-NetTCPConnection -State Listen -LocalPort ([uint16]$env:FLOCK_DAEMON_PORT) -ErrorAction Stop |
        Where-Object { $_.LocalAddress -eq $env:FLOCK_DAEMON_IP })
    if ($owners.Count -ne 1 -or $owners[0].OwningProcess -le 0) {
        throw 'Daemon listener does not match'
    }
    return $owners[0].OwningProcess
}

# Only the read-only check may resolve a legacy response without a PID.
$expectedId = [int]$env:FLOCK_DAEMON_PID
if ($CheckOnly -and -not $env:FLOCK_DAEMON_PID) { $expectedId = Get-ListenerOwner }
if ($expectedId -le 0) { throw 'Invalid daemon PID' }
$daemon = Get-Process -Id $expectedId -ErrorAction SilentlyContinue
if ($daemon) {
    # Pin the process before inspecting its image. Never look it up again by PID.
    if (-not $daemon.Handle -or $daemon.HasExited) { return }
    function Get-LocalImagePath([string]$Path) {
        if ($Path.StartsWith('\\?\', [StringComparison]::Ordinal)) { $Path = $Path.Substring(4) }
        if ($Path -notmatch '^[A-Za-z]:[\\/]') { throw 'Invalid local image path' }
        return [IO.Path]::GetFullPath($Path)
    }
    $expected = Get-LocalImagePath $env:FLOCK_DAEMON_BIN
    if (-not $daemon.Path -or
        -not [string]::Equals((Get-LocalImagePath $daemon.Path), $expected, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Daemon PID does not match the configured Flock executable'
    }
    # The same executable also runs short-lived CLI commands. Only the
    # pinned process listening on the configured loopback endpoint qualifies.
    if ((Get-ListenerOwner) -ne $daemon.Id -or $daemon.HasExited) { throw 'Daemon listener does not match' }
    if ($CheckOnly) {
        Write-Output $daemon.Id
        return
    }
    try {
        Stop-Process -InputObject $daemon -Force -ErrorAction Stop
    } catch {
        if (-not $daemon.HasExited) { throw }
    }
}
