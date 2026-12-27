param(
    [Parameter(Mandatory = $true)]
    [string]$InstallDir
)

$ErrorActionPreference = 'Stop'

try {
    $target = [IO.Path]::GetFullPath((Join-Path $InstallDir 'flock.exe'))
    if (-not (Test-Path -LiteralPath $target -PathType Leaf)) {
        exit 0
    }

    $comparison = [StringComparison]::OrdinalIgnoreCase
    $deadline = [DateTime]::UtcNow.AddSeconds(5)
    do {
        $matched = $false
        foreach ($process in @(Get-Process -Name 'flock' -ErrorAction SilentlyContinue)) {
            $processPath = $null
            try {
                # Pin the process object and never terminate by image name alone.
                if ($process.HasExited -or -not $process.Handle) { continue }
                $processPath = $process.Path
            } catch {
                # If Windows cannot disclose the path, leave a possible unrelated
                # same-name process alone.
                continue
            }
            if ([string]::IsNullOrWhiteSpace($processPath)) { continue }

            $normalized = [IO.Path]::GetFullPath($processPath)
            if (-not [string]::Equals($normalized, $target, $comparison)) { continue }
            $matched = $true
            try {
                Stop-Process -InputObject $process -Force -ErrorAction Stop
                if (-not $process.WaitForExit(5000)) {
                    throw "Timed out waiting for process $($process.Id) to exit"
                }
            } catch {
                if (-not $process.HasExited) {
                    [Console]::Error.WriteLine("Failed to stop $target (PID $($process.Id)): $($_.Exception.Message)")
                    exit 1
                }
            }
        }
        if (-not $matched) { break }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)

    foreach ($process in @(Get-Process -Name 'flock' -ErrorAction SilentlyContinue)) {
        try {
            if ($process.HasExited) { continue }
            $normalized = [IO.Path]::GetFullPath($process.Path)
            if ([string]::Equals($normalized, $target, $comparison)) {
                [Console]::Error.WriteLine("Flock CLI is still running at $target (PID $($process.Id))")
                exit 1
            }
        } catch {
            continue
        }
    }
    exit 0
} catch {
    [Console]::Error.WriteLine("Failed to stop Flock CLI at $InstallDir\flock.exe: $($_.Exception.Message)")
    exit 1
}
