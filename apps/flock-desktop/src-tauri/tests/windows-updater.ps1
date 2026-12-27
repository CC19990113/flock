# Run directly with either PowerShell, or from the desktop tests.
# Execute the embedded scripts unmodified. Fake process control, installation
# and signatures, but exercise real file locks, hashes, logging and native I/O.
param([string]$WorkerCase)

$ErrorActionPreference = 'Stop'
if (-not $env:FLOCK_TEST_ROOT) {
    # Standalone runs exercise the same concat! fragments that Rust embeds.
    $src = Join-Path $PSScriptRoot '..\src'
    $rust = [IO.File]::ReadAllText((Join-Path $src 'updater.rs'))
    $pattern = '(?s)fn windows_silent_update_ps_script\(\).*?concat!\(\s*r#"(.*?)"#,\s*include_str!\("verify-windows-update.ps1"\),\s*r#"(.*?)"#\s*\)'
    $parts = [regex]::Match($rust, $pattern)
    if (-not $parts.Success) { throw 'Cannot extract the Windows update worker' }
    $verify = [IO.File]::ReadAllText((Join-Path $src 'verify-windows-update.ps1'))
    $env:FLOCK_TEST_SCRIPT = $parts.Groups[1].Value + $verify + $parts.Groups[2].Value
    $env:FLOCK_TEST_STOP_DAEMON = [IO.File]::ReadAllText((Join-Path $src 'stop-windows-daemon.ps1'))
    $env:FLOCK_UPDATE_RESULT = $null
    $fixture = Join-Path ([IO.Path]::GetTempPath()) ('update-' + [guid]::NewGuid())
    $env:FLOCK_TEST_ROOT = [IO.Directory]::CreateDirectory($fixture).FullName
    try { & $PSCommandPath } finally {
        Remove-Item -LiteralPath $fixture -Recurse -Force
        $env:FLOCK_TEST_ROOT = $null
    }
    return
}
$root = (Get-Item -LiteralPath $env:FLOCK_TEST_ROOT).FullName
if ($WorkerCase) {
    $pending = [IO.File]::ReadAllText((Join-Path $root 'windows-update.pending'))
    if ($pending -cne [IO.Path]::GetFileName($env:FLOCK_UPDATE_RESULT)) { exit 93 }
}
$update = [scriptblock]::Create($env:FLOCK_TEST_SCRIPT)
if (-not $WorkerCase) { $stopDaemon = [scriptblock]::Create($env:FLOCK_TEST_STOP_DAEMON) }
$appDir = Join-Path $root 'Flock Test'
$resources = Join-Path $appDir 'resources'
New-Item -ItemType Directory -Path $resources -Force | Out-Null
$env:FLOCK_APP_EXE = Join-Path $appDir 'flock-desktop.exe'
$env:FLOCK_OLD_PID = '999'
$env:FLOCK_CLI_HINT = Join-Path $root 'unrelated\flock.exe'
$env:LOCALAPPDATA = $root
$cli = Join-Path $resources 'flock.exe'
Set-Content -LiteralPath $env:FLOCK_APP_EXE -Value 'desktop fixture'
$source = @'
using System;
public class TestCli {
    public static int Main(string[] args) {
        if (String.Join(" ", args) != "apply all") return 92;
        Console.WriteLine("applied");
        Console.Error.WriteLine("native warning");
        return Int32.Parse(Environment.GetEnvironmentVariable("FLOCK_TEST_CLI_EXIT"));
    }
}
'@
# Windows PowerShell produces a .NET Framework executable usable by both hosts.
if ($PSVersionTable.PSVersion.Major -eq 5) {
    Add-Type -OutputAssembly $cli -OutputType ConsoleApplication -TypeDefinition $source
} else {
    $env:FLOCK_TEST_SOURCE = $source
    $env:FLOCK_TEST_OUTPUT = $cli
    & "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command 'Add-Type -OutputAssembly $env:FLOCK_TEST_OUTPUT -OutputType ConsoleApplication -TypeDefinition $env:FLOCK_TEST_SOURCE -ErrorAction Stop'
    if ($LASTEXITCODE -ne 0) { throw 'Failed to compile CLI fixture with Windows PowerShell' }
}

function Get-AuthenticodeSignature {
    param([string]$LiteralPath)
    $publisher = 'CN=Flock Test'
    $original = $LiteralPath -eq $env:FLOCK_APP_EXE -and -not $script:installed
    if ($original -and $case -eq 'unreadable-app') { throw 'Signature query failed' }
    if ($case -eq 'unsigned-to-unsigned' -or ($original -and $case -like 'unsigned-*') -or
        ($case -eq 'unsigned-tampered-cli' -and $LiteralPath -ne $cli) -or
        ($case -eq 'signed-to-unsigned' -and $LiteralPath -eq $env:FLOCK_INSTALLER) -or
        ($case -eq 'signed-to-unsigned-cli' -and $LiteralPath -eq $cli)) {
        return [pscustomobject]@{ Status = 'NotSigned' }
    }
    if (($case -eq 'invalid-app' -and $original) -or
        ($case -eq 'unsigned-tampered-installer' -and $LiteralPath -eq $env:FLOCK_INSTALLER) -or
        ($case -eq 'unsigned-tampered-cli' -and $LiteralPath -eq $cli) -or
        ($case -eq 'unsigned-tampered-app' -and $script:installed -and $LiteralPath -eq $env:FLOCK_APP_EXE)) {
        return [pscustomobject]@{ Status = 'HashMismatch' }
    }
    if (($case -eq 'foreign-installer' -and $LiteralPath -eq $env:FLOCK_INSTALLER) -or
        ($case -eq 'foreign-cli' -and $LiteralPath -eq $cli) -or
        ($case -eq 'foreign-app' -and $script:installed -and $LiteralPath -eq $env:FLOCK_APP_EXE)) {
        $publisher = 'CN=Other'
    }
    $signature = [pscustomobject]@{
        Status = 'Valid'
        SignatureType = 'Authenticode'
        SignerCertificate = [pscustomobject]@{ Subject = $publisher }
        TimeStamperCertificate = 'timestamp'
    }
    if ($LiteralPath -eq $env:FLOCK_INSTALLER) {
        switch ($case) {
            'other-case' { $signature.SignerCertificate.Subject = $publisher.ToLowerInvariant() }
            'no-timestamp' { $signature.TimeStamperCertificate = $null }
            'no-signer' { $signature.SignerCertificate = $null }
            'blank-subject' { $signature.SignerCertificate.Subject = '  ' }
            'catalog' { $signature.SignatureType = 'Catalog' }
        }
    }
    return $signature
}
function Start-Sleep { param($Milliseconds) }
function Get-Process {
    [CmdletBinding()]
    param([string[]]$Name, [int]$Id)
    if ($Id -eq 999) { return }
    if ($Id -eq 101) { return $script:target }
    if ($Name -contains 'flock') {
        $script:target
        [pscustomobject]@{ Id = 102; Path = $env:FLOCK_CLI_HINT; Handle = 2 }
        [pscustomobject]@{ Id = 103; Path = $null; Handle = 3 }
        [pscustomobject]@{ Id = 104; Path = (Join-Path $appDir 'other\flock.exe'); Handle = 4 }
        [pscustomobject]@{ Id = 105; Path = $cli; Handle = 0 }
        [pscustomobject]@{ Id = 106; Path = $cli; Handle = 6; HasExited = $true }
    } elseif ($case -eq 'already-running') {
        [pscustomobject]@{ Id = 107; Path = $env:FLOCK_APP_EXE }
    }
}
function Stop-Process {
    [CmdletBinding()]
    param($InputObject, [switch]$Force)
    if (-not [object]::ReferenceEquals($script:target, $InputObject) -or -not $Force) {
        throw 'Stopped a different process'
    }
    $script:stops++
    if ($case -eq 'exited') { $InputObject.HasExited = $true; throw 'Exited concurrently' }
    if ($case -eq 'denied') { throw 'Access denied' }
}
function Start-Process {
    [CmdletBinding()]
    param($FilePath, $ArgumentList, [switch]$Wait, [switch]$PassThru)
    if ($FilePath -eq $env:FLOCK_APP_EXE) { $script:launches++; return }
    if ($FilePath -ne $env:FLOCK_INSTALLER -or $ArgumentList -ne '/S' -or -not $Wait -or -not $PassThru) {
        throw 'Unexpected installer invocation'
    }
    $blocked = $false
    try {
        $writer = [IO.File]::OpenWrite($FilePath)
        $writer.Dispose()
    } catch [IO.IOException] { $blocked = $true }
    if (-not $blocked) { throw 'Verified installer was writable at launch' }
    $script:installed = $true
    if ($case -eq 'dual-failure') {
        # Both destinations were available when the helper started. Lock the
        # primary after its first append and close the fallback writer.
        $script:lock = [IO.File]::Open($log, 'Open', 'ReadWrite', 'Read')
        $writer = [IO.StreamWriter]::new([Console]::OpenStandardError())
        [Console]::SetError($writer)
        $writer.Dispose()
        try { [Console]::Error.WriteLine('probe'); exit 91 } catch {}
    }
    $status = if ($case -in @('install-failed', 'file-locked', 'dual-failure')) { 17 } else { 0 }
    [pscustomobject]@{ ExitCode = $status }
}

$precheckFailures = @('wrong-hash', 'foreign-installer', 'other-case', 'signed-to-unsigned', 'unreadable-app',
        'unsigned-tampered-installer', 'invalid-app', 'no-timestamp', 'no-signer', 'blank-subject', 'catalog')
$installedFailures = @('foreign-cli', 'foreign-app', 'unsigned-tampered-cli',
        'unsigned-tampered-app', 'signed-to-unsigned-cli')
$applyCases = @('success', 'exited', 'already-running', 'apply-failed', 'dir-blocked',
        'unsigned-to-unsigned', 'unsigned-to-signed')
$cases = $precheckFailures + $installedFailures + $applyCases + @('denied', 'install-failed', 'file-locked')
if ($WorkerCase) { $cases = @($WorkerCase) }
foreach ($case in $cases) {
    $script:stops = 0
    $script:launches = 0
    $script:installed = $false
    $script:target = [pscustomobject]@{
        Id = 101; Handle = 1; HasExited = $false
        Path = (Join-Path $appDir 'sub\..\resources\flock.exe').ToUpperInvariant()
    }
    $env:FLOCK_TEST_CLI_EXIT = if ($case -eq 'apply-failed') { '13' } else { '0' }
    $env:FLOCK_LOG_DIR = Join-Path $root "logs-$case"
    $env:FLOCK_STAGE_DIR = Join-Path $root "stage-$case"
    New-Item -ItemType Directory -Path $env:FLOCK_STAGE_DIR | Out-Null
    $env:FLOCK_INSTALLER = Join-Path $env:FLOCK_STAGE_DIR 'setup.exe'
    Set-Content -LiteralPath $env:FLOCK_INSTALLER -Value 'installer fixture'
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $bytes = $sha.ComputeHash([IO.File]::ReadAllBytes($env:FLOCK_INSTALLER))
        $env:FLOCK_INSTALLER_SHA256 = -join ($bytes | ForEach-Object { $_.ToString('x2') })
    } finally { $sha.Dispose() }
    if ($case -eq 'wrong-hash') { Add-Content -LiteralPath $env:FLOCK_INSTALLER -Value 'changed' }

    $log = Join-Path $env:FLOCK_LOG_DIR 'update-sync.log'
    $lock = $null
    if ($case -eq 'dir-blocked') {
        Set-Content -LiteralPath $env:FLOCK_LOG_DIR -Value 'not a directory'
    } elseif ($case -eq 'file-locked') {
        New-Item -ItemType Directory -Path $env:FLOCK_LOG_DIR | Out-Null
        $lock = [IO.File]::Open($log, 'CreateNew', 'ReadWrite', 'Read')
    }
    if ($WorkerCase) {
        # The real supervisor must observe the worker process exit, even
        # when the update itself produced a complete success record.
        if ($case -eq 'dual-failure') {
            try { & $update } catch { exit 1 }
        } else {
            & $update
        }
        if ($case -eq 'late-failure') { exit 23 }
        exit 0
    }
    $report = Join-Path $root "report-$case"
    $env:FLOCK_UPDATE_RESULT = $report
    $failure = $null
    try { & $update } catch { $failure = $_.Exception.Message } finally {
        if ($lock) { $lock.Dispose() }
    }
    $phase = (Get-Content -LiteralPath $report -Raw | ConvertFrom-Json).phase
    $precheckFailed = $case -in $precheckFailures
    if (($precheckFailed -and $case -ne 'wrong-hash' -and $phase -ne 'publisher') -or
        ($case -in $installedFailures -and $phase -ne 'installed_publisher') -or
        ($case -in @('invalid-app', 'unreadable-app') -and $failure -notlike 'Invalid Authenticode state for installed app*')) {
        throw "$case failed at unexpected phase $phase with error $failure"
    }
    $apply = $case -in $applyCases
    $expectError = -not $apply -or $case -in @('apply-failed', 'dir-blocked')
    if ([bool]$failure -ne $expectError -or $script:stops -ne [int](-not $precheckFailed) -or
        $script:installed -ne (-not $precheckFailed -and $case -ne 'denied') -or
        $script:launches -ne [int]($apply -and $case -ne 'already-running')) {
        throw "$case failed: stops=$script:stops installed=$script:installed launches=$script:launches error=$failure"
    }
    if (Test-Path -LiteralPath $env:FLOCK_STAGE_DIR) { throw "$case left its staging directory" }
    if ($case -eq 'dir-blocked') {
        if ($failure -notlike 'Cannot write update-sync.log*') { throw "Silent log failure: $failure" }
        continue
    }
    if ($case -eq 'file-locked') {
        if ($failure -ne 'Flock installer failed with exit code 17' -or (Get-Item -LiteralPath $log).Length) {
            throw "Lost original failure or wrote through lock: $failure"
        }
        continue
    }
    $log = Get-Content -LiteralPath $log -Raw
    if (($log -match 'ERROR:') -ne $expectError -or ($log -match 'native warning') -ne $apply) {
        throw "$case unexpected log: $log"
    }
    if ($case -eq 'apply-failed' -and $log -notmatch 'WARNING:.*exit code 13') {
        throw "Missing CLI failure in log: $log"
    }
}

$case = 'daemon'
$script:stops = 0
$env:FLOCK_DAEMON_PID = '101'
$env:FLOCK_DAEMON_BIN = $cli
$script:target.Path = $env:FLOCK_CLI_HINT
$rejected = $false
try { & $stopDaemon } catch { $rejected = $_.Exception.Message -match 'does not match' }
if (-not $rejected -or $script:stops -ne 0) { throw 'Unrelated health PID accepted' }
$script:target.Path = '\\?\' + $cli.ToUpperInvariant()
$env:FLOCK_DAEMON_IP = '127.0.0.1'
$env:FLOCK_DAEMON_PORT = '47200'
function Get-NetTCPConnection {
    [CmdletBinding()]
    param($State, $LocalPort)
    if ($State -ne 'Listen' -or $LocalPort -ne 47200) { throw 'Unexpected listener query' }
    [pscustomobject]@{ OwningProcess = $script:owner; LocalAddress = $script:address }
}
foreach ($row in @(@(102, '127.0.0.1'), @(101, '127.0.0.2'))) {
    $script:owner, $script:address = $row
    $rejected = $false
    try { & $stopDaemon } catch { $rejected = $_.Exception.Message -match 'listener does not match' }
    if (-not $rejected -or $script:stops -ne 0) { throw 'Unrelated listener accepted' }
}
$script:owner = 101
$script:address = '127.0.0.1'
# Verification-only mode must never stop a process, even on legacy health data.
$readOnly = [scriptblock]::Create("& {`n$env:FLOCK_TEST_STOP_DAEMON`n} -CheckOnly")
if ((& $readOnly) -ne 101 -or $script:stops -ne 0) { throw 'Identity check changed the daemon' }
$env:FLOCK_DAEMON_PID = $null
if ((& $readOnly) -ne 101 -or $script:stops -ne 0) { throw 'Legacy identity check failed' }
$rejected = $false
try { & $stopDaemon } catch { $rejected = $_.Exception.Message -match 'Invalid daemon PID' }
if (-not $rejected -or $script:stops -ne 0) { throw 'Missing PID authorized a stop' }
$env:FLOCK_DAEMON_PID = '101'
& $stopDaemon
if ($script:stops -ne 1) { throw 'Matching daemon was not stopped' }
Write-Host "Windows update and daemon checks passed ($($cases.Count) update cases, 7 daemon cases)"
