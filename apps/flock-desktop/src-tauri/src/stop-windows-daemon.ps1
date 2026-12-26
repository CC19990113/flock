$ErrorActionPreference = 'Stop'
$daemon = Get-Process -Id ([int]$env:FLOCK_DAEMON_PID) -ErrorAction SilentlyContinue
if ($daemon) {
    # Pin the process before inspecting its image. Never look it up again by PID.
    if (-not $daemon.Handle -or $daemon.HasExited) { return }
    $expected = [IO.Path]::GetFullPath($env:FLOCK_DAEMON_BIN)
    if (-not $daemon.Path -or
        -not [string]::Equals($daemon.Path, $expected, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Daemon PID does not match the configured Flock executable'
    }
    try {
        Stop-Process -InputObject $daemon -Force -ErrorAction Stop
    } catch {
        if (-not $daemon.HasExited) { throw }
    }
}
