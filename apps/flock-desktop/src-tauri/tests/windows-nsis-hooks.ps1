# Executed by the desktop tests in a fresh Windows PowerShell 5.1 process.
# Compile two real processes with the same image name and verify that the NSIS
# hook stops only the executable under InstallDir.
$ErrorActionPreference = 'Stop'
$root = (Get-Item -LiteralPath $env:FLOCK_TEST_ROOT).FullName
$stopScript = (Get-Item -LiteralPath $env:FLOCK_STOP_SCRIPT).FullName
$installedDir = Join-Path $root 'Installed Flock'
$unrelatedDir = Join-Path $root 'Unrelated Flock'
New-Item -ItemType Directory -Path $installedDir, $unrelatedDir -Force | Out-Null
$target = Join-Path $installedDir 'flock.exe'
$unrelated = Join-Path $unrelatedDir 'flock.exe'

Add-Type -OutputAssembly $target -OutputType ConsoleApplication -TypeDefinition @'
using System.Threading;
public class IdleFlock {
    public static int Main() {
        Thread.Sleep(30000);
        return 0;
    }
}
'@
Copy-Item -LiteralPath $target -Destination $unrelated

function Start-IdleFlock([string]$Path) {
    $process = Start-Process -FilePath $Path -PassThru
    for ($i = 0; $i -lt 80; $i++) {
        $process.Refresh()
        if (-not $process.HasExited) { return $process }
        Start-Sleep -Milliseconds 25
    }
    throw "Test process exited before it could be stopped: $Path"
}

$targetProcess = $null
$unrelatedProcess = $null
try {
    $unrelatedProcess = Start-IdleFlock $unrelated
    $targetProcess = Start-IdleFlock $target
    $powershell = Join-Path $env:SystemRoot 'System32/WindowsPowerShell/v1.0/powershell.exe'
    & $powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $stopScript `
        -InstallDir (Join-Path $installedDir 'nested\..')
    if ($LASTEXITCODE -ne 0) { throw "Stop helper failed with exit code $LASTEXITCODE" }
    if (-not $targetProcess.WaitForExit(5000)) { throw 'Installed flock.exe was not stopped' }
    $unrelatedProcess.Refresh()
    if ($unrelatedProcess.HasExited) { throw 'Unrelated flock.exe was terminated' }

    & $powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $stopScript `
        -InstallDir (Join-Path $root 'missing')
    if ($LASTEXITCODE -ne 0) { throw "Missing-install helper failed with exit code $LASTEXITCODE" }
    $unrelatedProcess.Refresh()
    if ($unrelatedProcess.HasExited) { throw 'Unrelated flock.exe was terminated for a missing install' }
} finally {
    foreach ($process in @($targetProcess, $unrelatedProcess)) {
        if ($null -ne $process) {
            $process.Refresh()
            if (-not $process.HasExited) {
                Stop-Process -InputObject $process -Force -ErrorAction SilentlyContinue
            }
            $process.Dispose()
        }
    }
}

Write-Host 'NSIS CLI stop hook checks passed'
