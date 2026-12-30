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
# Keep this file ASCII: Windows PowerShell also runs it from disk without a BOM.
$testLabel = -join [char[]](0x6D4B, 0x8BD5)
$packageLabel = -join [char[]](0x5B89, 0x88C5)
$appDir = Join-Path $root "Flock $testLabel Test"
$resources = Join-Path $appDir 'resources'
New-Item -ItemType Directory -Path $resources -Force | Out-Null
$env:FLOCK_APP_EXE = Join-Path $appDir 'flock-desktop.exe'
$env:FLOCK_OLD_PID = '999'
$env:FLOCK_CLI_HINT = Join-Path $root 'unrelated\flock.exe'
$env:LOCALAPPDATA = $root
$cli = Join-Path $resources 'flock.exe'
$rootCli = Join-Path $appDir 'flock.exe'
Set-Content -LiteralPath $env:FLOCK_APP_EXE -Value 'desktop fixture'
$source = @'
using System;
public class TestCli {
    public static int Main(string[] args) {
        if (String.Join(" ", args) != "apply all") return 92;
        Console.OutputEncoding = new System.Text.UTF8Encoding(false);
        string extra = Environment.GetEnvironmentVariable("FLOCK_TEST_ADD_CLI");
        if (!String.IsNullOrEmpty(extra)) System.IO.File.WriteAllText(extra, "new file");
        Console.WriteLine("applied");
        Console.Error.WriteLine("native warning: \u6d4b\u8bd5");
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

function Assert-InstalledLocks {
    foreach ($path in $env:FLOCK_APP_EXE, $rootCli, $cli) {
        try {
            $writer = [IO.File]::OpenWrite($path)
            $writer.Dispose()
            throw "Installed file writable during verification or launch: $path"
        } catch [IO.IOException] {}
    }
}

function Get-AuthenticodeSignature {
    param([string]$LiteralPath)
    $role = if ($LiteralPath -eq $env:FLOCK_INSTALLER) { 'Installer' }
        elseif ($LiteralPath -eq $env:FLOCK_APP_EXE) {
            if ($script:installed) { 'Desktop' } else { 'Original' }
        } elseif ($LiteralPath -eq $cli) { 'Cli' }
        elseif ($LiteralPath -eq $rootCli) { 'RootCli' }
        else { throw "Unexpected signature path $LiteralPath" }
    $script:checked += $role
    if ($case -eq 'dual-locked' -and $role -eq 'Desktop') { Assert-InstalledLocks }
    if ($case -eq 'added-before-apply' -and $role -eq 'Cli') { [IO.File]::Copy($cli, $rootCli) }
    $state = $signatures[$case][$role]
    $signature = [pscustomobject]@{
        Status = 'Valid'
        SignatureType = 'Authenticode'
        SignerCertificate = [pscustomobject]@{ Subject = 'CN=Flock Test' }
        TimeStamperCertificate = 'timestamp'
    }
    switch ($state) {
        'Valid' {}
        'Other' { $signature.SignerCertificate.Subject = 'CN=Other' }
        'Case' { $signature.SignerCertificate.Subject = 'CN=flock Test' }
        'SoftHyphen' { $signature.SignerCertificate.Subject = "CN=Flock$([char]0xad) Test" }
        'NoTimestamp' { $signature.TimeStamperCertificate = $null }
        'NoSigner' { $signature.SignerCertificate = $null }
        'BlankSubject' { $signature.SignerCertificate.Subject = '  ' }
        'EmptySubject' { $signature.SignerCertificate.Subject = '' }
        'UnicodeSpace' { $signature.SignerCertificate.Subject = [string][char]0x3000 }
        'Catalog' { $signature.SignatureType = 'Catalog' }
        'Unreadable' { throw 'Signature query failed' }
        default { return [pscustomobject]@{ Status = $state } }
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
        if ($case -eq 'ordinal-path') {
            [pscustomobject]@{ Id = 108; Path = $cli.Replace('Flock ', "Flock$([char]0xad) "); Handle = 8 }
        }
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
    if ($FilePath -eq $env:FLOCK_APP_EXE) {
        if ($case -eq 'dual-locked') {
            Assert-InstalledLocks
            if ($flockExe -cne $rootCli) { throw 'Root CLI lost priority' }
        }
        $script:launches++
        return
    }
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
    if ($case -eq 'redirected-resources') {
        [IO.Directory]::Move($resources, $relocated)
        [void](New-Item -ItemType Junction -Path $resources -Target $relocated)
    }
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

$signatures = [ordered]@{}
function Add-SignatureCase($Name, $Phase, $Original = 'Valid', $Installer = 'Valid',
                           $Desktop = 'Valid', $Cli = 'Valid', $Channel = 'auto', $RootCli = $null) {
    $signatures.Add($Name, @{
        Original = $Original; Installer = $Installer; Desktop = $Desktop; Cli = $Cli
        Phase = $Phase; Channel = $Channel; RootCli = $RootCli
    })
}
# Expected columns: same publisher, another publisher, unsigned, invalid.
$transitions = @{
    Valid = @('complete', 'publisher', 'publisher', 'publisher')
    NotSigned = @('complete', 'complete', 'complete', 'publisher')
    HashMismatch = @('publisher', 'publisher', 'publisher', 'publisher')
}
foreach ($original in 'Valid', 'NotSigned', 'HashMismatch') {
    $column = 0
    foreach ($installer in 'Valid', 'Other', 'NotSigned', 'HashMismatch') {
        $phase = $transitions[$original][$column++]
        Add-SignatureCase "pre-$original-$installer" $phase $original $installer $installer $installer
    }
}
# Both executables must keep the publisher, including on the first signed upgrade.
foreach ($original in 'Valid', 'NotSigned') {
    foreach ($desktop in 'Valid', 'Other', 'NotSigned', 'HashMismatch') {
        foreach ($payload in 'Valid', 'Other', 'NotSigned', 'HashMismatch') {
            $phase = if ($desktop -eq 'Valid' -and $payload -eq 'Valid') { 'complete' } else { 'installed_publisher' }
            Add-SignatureCase "post-$original-$desktop-$payload" $phase $original 'Valid' $desktop $payload
        }
    }
}
foreach ($state in 'NoTimestamp', 'NoSigner', 'BlankSubject', 'EmptySubject', 'UnicodeSpace', 'Catalog', 'NotTrusted', 'Unreadable') {
    Add-SignatureCase "app-$state" publisher -Original $state
    Add-SignatureCase "installer-$state" publisher -Installer $state
    Add-SignatureCase "unsigned-installer-$state" publisher -Original NotSigned -Installer $state
    Add-SignatureCase "desktop-$state" installed_publisher -Desktop $state
    Add-SignatureCase "cli-$state" installed_publisher -Cli $state
}
foreach ($state in 'Case', 'SoftHyphen') {
    Add-SignatureCase "installer-$state" publisher -Installer $state
    Add-SignatureCase "desktop-$state" installed_publisher -Desktop $state
    Add-SignatureCase "cli-$state" installed_publisher -Cli $state
}
foreach ($channel in 'stable', 'beta', 'prerelease', 'all', 'unknown') {
    foreach ($state in 'NotSigned', 'Other') {
        Add-SignatureCase "channel-$channel-$state" publisher -Installer $state -Channel $channel
    }
}
# With no prior signer, a newly signed desktop still anchors the CLI it runs.
$unsignedPayloads = @{
    Valid = @('complete', 'installed_publisher', 'installed_publisher', 'installed_publisher')
    Other = @('installed_publisher', 'complete', 'installed_publisher', 'installed_publisher')
    NotSigned = @('complete', 'complete', 'complete', 'installed_publisher')
    HashMismatch = @('installed_publisher', 'installed_publisher', 'installed_publisher', 'installed_publisher')
}
foreach ($desktop in 'Valid', 'Other', 'NotSigned', 'HashMismatch') {
    $column = 0
    foreach ($payload in 'Valid', 'Other', 'NotSigned', 'HashMismatch') {
        $phase = $unsignedPayloads[$desktop][$column++]
        Add-SignatureCase "unsigned-post-$desktop-$payload" $phase NotSigned NotSigned $desktop $payload
    }
}
# The first existing CLI wins execution priority, but both must be trusted.
foreach ($origin in 'signed', 'first-signed', 'embedded') {
    $before = if ($origin -eq 'signed') { 'Valid' } else { 'NotSigned' }
    $setup = if ($origin -eq 'embedded') { 'NotSigned' } else { 'Valid' }
    foreach ($bad in 'Other', 'NotSigned', 'HashMismatch', 'Case', 'SoftHyphen', 'BlankSubject', 'EmptySubject') {
        Add-SignatureCase "$origin-nested-$bad" installed_publisher $before $setup -RootCli Valid -Cli $bad
        Add-SignatureCase "$origin-root-$bad" installed_publisher $before $setup -RootCli $bad
    }
}
Add-SignatureCase dual-locked complete -RootCli Valid
Add-SignatureCase root-only complete -RootCli Valid
Add-SignatureCase redirected-resources installed_files -RootCli Valid
Add-SignatureCase added-before-apply installed_publisher
Add-SignatureCase added-during-apply relaunch
# Each pair is internally consistent, but differs from the signed preflight.
Add-SignatureCase changed-to-unsigned publisher NotSigned NotSigned NotSigned NotSigned
Add-SignatureCase changed-publisher publisher Other Other Other Other
Add-SignatureCase changed-case publisher Case Case Case Case
Add-SignatureCase missing-preflight publisher
Add-SignatureCase wrong-hash digest
foreach ($name in 'success', 'exited', 'already-running', 'ordinal-path', 'apply-failed', 'dir-blocked',
                   'denied', 'install-failed', 'file-locked', 'dual-failure', 'late-failure') {
    $phase = switch ($name) {
        'denied' { 'process' }
        'apply-failed' { 'cli' }
        'dir-blocked' { 'log' }
        { $_ -in 'install-failed', 'file-locked', 'dual-failure' } { 'installer' }
        default { 'complete' }
    }
    Add-SignatureCase $name $phase
}
$cases = @($signatures.Keys | Where-Object { $_ -notin 'dual-failure', 'late-failure' })
if ($WorkerCase) { $cases = @($WorkerCase) }
foreach ($case in $cases) {
    $script:checked = @()
    $states = $signatures[$case]
    [IO.File]::Delete($rootCli)
    if ($case -eq 'root-only') { [IO.File]::Move($cli, $rootCli) }
    elseif ($states.RootCli) { [IO.File]::Copy($cli, $rootCli) }
    $relocated = Join-Path $root 'relocated'
    $env:FLOCK_TEST_ADD_CLI = if ($case -eq 'added-during-apply') { $rootCli } else { $null }
    $env:FLOCK_UPDATE_CHANNEL = $signatures[$case].Channel
    $env:FLOCK_UPDATE_PREFLIGHT = if ($case -eq 'missing-preflight') { $null }
        elseif ($case -like 'changed-*' -or $states.Original -ne 'NotSigned') { 'Valid|Valid|CN=Flock Test' }
        elseif ($states.Installer -eq 'NotSigned') { 'NotSigned|NotSigned|' }
        elseif ($states.Installer -eq 'Other') { 'NotSigned|Valid|CN=Other' }
        else { 'NotSigned|Valid|CN=Flock Test' }
    $script:stops = 0
    $script:launches = 0
    $script:installed = $false
    $script:target = [pscustomobject]@{
        Id = 101; Handle = 1; HasExited = $false
        Path = (Join-Path $appDir 'sub\..\resources\flock.exe').ToUpperInvariant()
    }
    $env:FLOCK_TEST_CLI_EXIT = if ($case -eq 'apply-failed') { '13' } else { '0' }
    $env:FLOCK_LOG_DIR = Join-Path $root "logs-$case"
    $env:FLOCK_STAGE_DIR = Join-Path $root "$packageLabel stage-$case"
    New-Item -ItemType Directory -Path $env:FLOCK_STAGE_DIR | Out-Null
    $env:FLOCK_INSTALLER = Join-Path $env:FLOCK_STAGE_DIR "$packageLabel setup.exe"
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
        if ($case -eq 'root-only') { [IO.File]::Move($rootCli, $cli) }
        if ($case -eq 'redirected-resources' -and [IO.Directory]::Exists($relocated)) {
            if ([IO.Directory]::Exists($resources)) { [IO.Directory]::Delete($resources) }
            [IO.Directory]::Move($relocated, $resources)
        }
    }
    $outcome = Get-Content -LiteralPath $report -Raw | ConvertFrom-Json
    $expected = $signatures[$case].Phase
    $precheckFailed = $expected -in 'publisher', 'digest'
    $apply = $expected -in 'complete', 'cli', 'log', 'relaunch'
    $expectError = $expected -ne 'complete'
    if ($outcome.phase -ne $expected -or ($null -ne $outcome.cli) -ne $apply) {
        throw "$case expected $expected, got $($outcome.phase) (CLI=$($outcome.cli)): $failure"
    }
    if ($expected -eq 'digest' -and ($script:checked.Count -or $failure -ne 'Flock installer SHA-256 changed after download')) {
        throw "$case did not stop at digest verification"
    }
    if ($expected -eq 'publisher') {
        $original = $signatures[$case].Original
        $expectedFailure = if ($case -like 'changed-*' -or $case -eq 'missing-preflight') { 'Flock signatures changed after preflight' }
            elseif ($original -eq 'Valid') { 'Flock installer publisher does not match the installed app' }
            elseif ($original -eq 'NotSigned') { "Invalid Authenticode state for installer: $env:FLOCK_INSTALLER" }
            else { "Invalid Authenticode state for installed app: $env:FLOCK_APP_EXE" }
        if (-not [string]::Equals($failure, $expectedFailure, [StringComparison]::Ordinal)) {
            throw "$case wrong preflight failure: $failure"
        }
    }
    if ($case -in 'added-before-apply', 'added-during-apply') {
        if ($failure -ne "Installed CLI paths changed: $rootCli") { throw "$case wrong failure: $failure" }
    } elseif ($expected -eq 'installed_publisher') {
        $validDesktop = $states.Desktop -eq 'Valid' -or
            ($states.Installer -eq 'NotSigned' -and $states.Desktop -in 'Other', 'NotSigned')
        $badPath = if (-not $validDesktop) { $env:FLOCK_APP_EXE }
            elseif ($states.RootCli -and $states.RootCli -ne 'Valid') { $rootCli } else { $cli }
        if (-not $failure.EndsWith($badPath, [StringComparison]::Ordinal)) { throw "$case wrong failure: $failure" }
    }
    if ($expected -eq 'installed_files' -and $failure -ne "Unexpected installed reparse point: $resources") {
        throw "$case wrong failure: $failure"
    }
    $order = if ($case -eq 'root-only') { 'Original,Installer,Desktop,RootCli' }
        elseif ($states.RootCli) { 'Original,Installer,Desktop,RootCli,Cli' }
        else { 'Original,Installer,Desktop,Cli' }
    if ($apply -and ($script:checked -join ',') -ne $order) {
        throw "$case incomplete signature checks: $script:checked"
    }
    if ([bool]$failure -ne $expectError -or $script:stops -ne [int](-not $precheckFailed) -or
        $script:installed -ne (-not $precheckFailed -and $case -ne 'denied') -or
        $script:launches -ne [int]($apply -and $case -notin 'already-running', 'added-during-apply')) {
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
    $log = [IO.File]::ReadAllText($log, [Text.UTF8Encoding]::new($false, $true))
    if ($apply -and (($expected -ne 'relaunch' -and -not $log.Contains($env:FLOCK_APP_EXE)) -or
            -not $log.Contains("native warning: $testLabel"))) {
        throw "$case lost the Unicode desktop path or native CLI stderr: $log"
    }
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
foreach ($row in @(
    @('127.0.0.1', '0.0.0.0', 101, $true),
    @('::1', '::', 101, $true),
    @('::1', '::1', 101, $true),
    @('127.0.0.1', '::', 101, $false),
    @('::1', '0.0.0.0', 101, $false),
    @('127.0.0.1', '0.0.0.0', 102, $false),
    @('::1', '::', 102, $false)
)) {
    $env:FLOCK_DAEMON_IP, $script:address, $script:owner, $allowed = $row
    $matched = $false
    try { $matched = (& $readOnly) -eq 101 } catch {
        if ($_.Exception.Message -notmatch 'listener does not match') { throw }
    }
    if ($matched -ne $allowed -or $script:stops -ne 0) {
        throw "Wildcard owner check failed for $row"
    }
}
$env:FLOCK_DAEMON_IP = '127.0.0.1'
$script:owner = 101
$script:address = '0.0.0.0'
$script:target.Handle = 0
foreach ($check in @($readOnly, $stopDaemon)) {
    $rejected = $false
    try { & $check } catch { $rejected = $_.Exception.Message -match 'Cannot inspect daemon' }
    if (-not $rejected -or $script:stops -ne 0) { throw 'Inaccessible process not rejected' }
}
$script:target.Handle = 1
$env:FLOCK_DAEMON_PID = $null
if ((& $readOnly) -ne 101 -or $script:stops -ne 0) { throw 'Legacy identity check failed' }
$rejected = $false
try { & $stopDaemon } catch { $rejected = $_.Exception.Message -match 'Invalid daemon PID' }
if (-not $rejected -or $script:stops -ne 0) { throw 'Missing PID authorized a stop' }
$env:FLOCK_DAEMON_PID = '101'
& $stopDaemon
if ($script:stops -ne 1) { throw 'Matching daemon was not stopped' }
Write-Host "Windows update and daemon checks passed ($($cases.Count) update cases, 16 daemon cases)"
