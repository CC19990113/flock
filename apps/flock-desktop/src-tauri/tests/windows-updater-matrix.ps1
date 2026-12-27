# Run once per host. An explicit BOM preserves literals in Windows PowerShell 5.1.
param([ValidateSet('Worker', 'Unsigned', 'BadApp', 'BadInstaller', 'PreInstall', 'PostInstall', 'PreUninstall')]
      [string]$Probe, [string]$InstallDir)

$ErrorActionPreference = 'Stop'
if ($Probe) {
    # Do not let a UTF-8 system code page or the parent mask a missing setup.
    [Console]::OutputEncoding = [Text.Encoding]::ASCII
    if ($Probe -eq 'Worker') {
        $env:FLOCK_TEST_ROOT = $null
        & (Join-Path $PSScriptRoot 'windows-updater.ps1')
        exit 0
    }
    if ($Probe -in 'PreInstall', 'PostInstall', 'PreUninstall') {
        & (Join-Path $PSScriptRoot '..\nsis\stop-flock-installed-cli.ps1') -Mode $Probe -InstallDir $InstallDir
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        [Console]::Out.WriteLine("清理完成 $Probe $InstallDir")
        exit 0
    }
    if ($Probe -ne 'Unsigned') {
        function Get-AuthenticodeSignature([string]$LiteralPath) {
            $bad = if ($Probe -eq 'BadApp') { $env:FLOCK_APP_EXE } else { $env:FLOCK_INSTALLER }
            if ($LiteralPath -eq $bad) { return [pscustomobject]@{ Status = 'HashMismatch' } }
            return [pscustomobject]@{ Status = 'NotSigned' }
        }
    }
    try {
        . (Join-Path $PSScriptRoot '..\src\verify-windows-update.ps1')
        if ($appSig.State -ne 'NotSigned' -or $installerSig.State -ne 'NotSigned') {
            throw 'Expected unsigned test executables'
        }
        [Console]::Out.WriteLine("校验完成 $env:FLOCK_APP_EXE $env:FLOCK_INSTALLER")
    } catch {
        [Console]::Error.WriteLine("签名校验失败 $($_.Exception.Message)")
        exit 19
    }
    exit 0
}

$engine = if ($PSVersionTable.PSVersion.Major -eq 5) { 'powershell.exe' } else { 'pwsh.exe' }
$strict = [Text.UTF8Encoding]::new($false, $true)
function Assert-Probe($Name, $ExpectedOut, $ExpectedError = '', $ExpectedExit = 0) {
    $child = [Diagnostics.Process]::new()
    $stdout = [IO.MemoryStream]::new()
    $stderr = [IO.MemoryStream]::new()
    try {
        $info = $child.StartInfo
        $info.FileName = Join-Path $PSHOME $engine
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $info.RedirectStandardOutput = $true
        $info.RedirectStandardError = $true
        $info.Arguments = '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "{0}" -Probe {1} -InstallDir "{2}\."' -f $PSCommandPath, $Name, $app
        $info.EnvironmentVariables['FLOCK_APP_EXE'] = $desktop
        $info.EnvironmentVariables['FLOCK_INSTALLER'] = $installer
        if (-not $child.Start()) { throw "Cannot start $Name" }
        # Drain both pipes concurrently. StreamReader would silently replace bad bytes.
        $outTask = $child.StandardOutput.BaseStream.CopyToAsync($stdout)
        $errTask = $child.StandardError.BaseStream.CopyToAsync($stderr)
        if (-not $child.WaitForExit(30000)) {
            $child.Kill()
            throw "Timed out waiting for $Name"
        }
        [Threading.Tasks.Task]::WaitAll([Threading.Tasks.Task[]]@($outTask, $errTask))
        $out = $strict.GetString($stdout.ToArray()).TrimEnd([char[]](13, 10))
        $err = $strict.GetString($stderr.ToArray()).TrimEnd([char[]](13, 10))
        $matchesOutput = if ($Name -eq 'Worker') {
            # The embedded worker falls back to real stderr when update-sync.log
            # is locked. Include Unicode from both the native CLI and the desktop.
            $out.Contains($ExpectedOut) -and $err.Contains($ExpectedError) -and
                $err.Contains('Flock 测试 Test') -and $err.Contains('Cannot write update-sync.log')
        } else {
            $out.Equals($ExpectedOut, [StringComparison]::Ordinal) -and
                $err.Equals($ExpectedError, [StringComparison]::Ordinal)
        }
        if ($child.ExitCode -ne $ExpectedExit -or ($out + $err).Contains([char]0xfffd) -or -not $matchesOutput) {
            throw "$engine $Name exit=$($child.ExitCode) stdout=[$out] stderr=[$err]"
        }
    } finally {
        $stdout.Dispose()
        $stderr.Dispose()
        $child.Dispose()
    }
}

$root = Join-Path ([IO.Path]::GetTempPath()) ('update-utf8-' + [guid]::NewGuid())
$app = Join-Path $root 'Flock 测试 目录'
$resources = Join-Path $app 'resources'
$desktop = Join-Path $app 'flock-desktop.exe'
$cli = Join-Path $resources 'flock.exe'
$package = Join-Path $root '安装 包'
$installer = Join-Path $package '桌面 安装程序.exe'
$backup = Join-Path $resources ('.flock-old-' + [guid]::NewGuid() + '.exe')
try {
    [void][IO.Directory]::CreateDirectory($resources)
    [void][IO.Directory]::CreateDirectory($package)
    # Use a real unsigned PE for the system Authenticode cmdlet on both engines.
    $env:FLOCK_TEST_OUTPUT = $installer
    $env:FLOCK_TEST_SOURCE = 'public class Fixture { public static void Main() {} }'
    & "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command 'Add-Type -OutputAssembly $env:FLOCK_TEST_OUTPUT -OutputType ConsoleApplication -TypeDefinition $env:FLOCK_TEST_SOURCE -ErrorAction Stop'
    if ($LASTEXITCODE) { throw 'Could not build unsigned fixture' }
    [IO.File]::Copy($installer, $desktop)
    [IO.File]::Copy($installer, $cli)
    Assert-Probe Unsigned "校验完成 $desktop $installer"
    Assert-Probe BadApp '' "签名校验失败 Invalid Authenticode state for installed app: $desktop" 19
    Assert-Probe BadInstaller '' "签名校验失败 Invalid Authenticode state for installer: $installer" 19

    foreach ($mode in 'PreInstall', 'PostInstall', 'PreUninstall') {
        [IO.File]::Copy($installer, $backup)
        Assert-Probe $mode "清理完成 $mode $app\."
        if ([IO.File]::Exists($backup)) { throw "$mode left a stale backup" }
        if ($mode -eq 'PreInstall') {
            [IO.File]::Copy($installer, $desktop)
            [IO.File]::Copy($installer, $cli)
        } elseif (-not [IO.File]::Exists($desktop) -or [IO.File]::Exists($cli) -ne ($mode -eq 'PostInstall')) {
            throw "$mode changed the wrong executable"
        }
    }
    Assert-Probe Worker 'Windows update and daemon checks passed' 'native warning: 测试'
    Write-Host "Strict UTF-8 checks passed ($engine, 7 cases, 14 raw streams)"
} finally {
    if ([IO.Directory]::Exists($root)) { Remove-Item -LiteralPath $root -Recurse -Force }
}
