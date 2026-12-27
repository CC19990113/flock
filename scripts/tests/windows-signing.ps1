# Run in a fresh pwsh process. Use a signed SDK binary as the trusted fixture.
$ErrorActionPreference = 'Stop'
$sign = Join-Path $PSScriptRoot '../sign-windows.ps1'
$bundle = Join-Path $PSScriptRoot '../bundle-windows.ps1'
$verifyUpdater = Join-Path $PSScriptRoot '../../apps/flock-desktop/src-tauri/src/verify-windows-update.ps1'

foreach ($psFile in @($sign, $bundle, $verifyUpdater,
    "$PSScriptRoot/../../apps/flock-desktop/src-tauri/src/stop-windows-daemon.ps1",
    "$PSScriptRoot/../../apps/flock-desktop/src-tauri/tests/windows-updater.ps1",
    "$PSScriptRoot/windows-bundle.ps1")) {
    $resolved = (Get-Item -LiteralPath $psFile -ErrorAction Stop).FullName
    $tokens = $null
    $errors = $null
    [System.Management.Automation.Language.Parser]::ParseFile($resolved, [ref]$tokens, [ref]$errors) | Out-Null
    if ($errors -and $errors.Count -gt 0) {
        $msg = ($errors | ForEach-Object { $_.ToString() }) -join "`n"
        throw "PowerShell syntax errors in $resolved`:`n$msg"
    }
}

$sdk = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits/10/bin'
$fixture = Get-ChildItem -Path "$sdk/10.*/x64/signtool.exe" -File |
    Sort-Object { [version]$_.Directory.Parent.Name } -Descending |
    Select-Object -First 1
if (-not $fixture) { throw 'The x64 Windows SDK SignTool is required for signing tests' }
$subject = (Get-AuthenticodeSignature -LiteralPath $fixture.FullName).SignerCertificate.Subject
$previous = $env:WINDOWS_SIGNER_SUBJECT
$prevAppExe = $env:FLOCK_APP_EXE
$prevInstaller = $env:FLOCK_INSTALLER
$previousMode = $env:ALLOW_UNSIGNED
$previousTool = $env:TAURI_WINDOWS_SIGNTOOL_PATH
try {
    $env:WINDOWS_SIGNER_SUBJECT = $subject
    & $sign -VerifyOnly -Path $fixture.FullName
    # A packaging opt-in must never bypass verification or enable signing
    # without a configured publisher.
    $env:ALLOW_UNSIGNED = 'true'
    $env:WINDOWS_SIGNER_SUBJECT = $null
    $env:TAURI_WINDOWS_SIGNTOOL_PATH = $null
    $rejected = $false
    try { & $sign -Path $sign } catch {
        if ($_.Exception.Message -notmatch 'WINDOWS_SIGNER_SUBJECT') { throw }
        $rejected = $true
    }
    if (-not $rejected) { throw 'Signing accepted missing publisher configuration' }

    foreach ($test in @(
        @{ Path = $sign; Subject = $subject }
        @{ Path = $fixture.FullName; Subject = 'CN=Unexpected Publisher' }
        @{ Path = $fixture.FullName; Subject = '' }
    )) {
        $env:WINDOWS_SIGNER_SUBJECT = $test.Subject
        $rejected = $false
        try { & $sign -VerifyOnly -Path $test.Path } catch {
            if ($_.Exception.Message -notmatch 'unexpected signer|WINDOWS_SIGNER_SUBJECT|Invalid, untimestamped') { throw }
            $rejected = $true
        }
        if (-not $rejected) { throw "Unexpectedly accepted $($test.Path)" }
    }

    $env:FLOCK_APP_EXE = $fixture.FullName
    $env:FLOCK_INSTALLER = $fixture.FullName
    # Check that the detached helper's sharing mode permits both WinVerifyTrust
    # and process creation while denying modifications to the verified image.
    $lock = [IO.File]::Open($fixture.FullName, 'Open', 'Read', 'Read')
    try {
        & $verifyUpdater
        & $fixture.FullName '/?' | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Could not launch signed fixture under the read lock ($LASTEXITCODE)" }
    } finally {
        $lock.Dispose()
    }

    $env:FLOCK_INSTALLER = (Get-Item -LiteralPath $sign -ErrorAction Stop).FullName
    $rejected = $false
    try { & $verifyUpdater } catch {
        if ($_.Exception.Message -ne 'Flock installer publisher does not match the installed app') { throw }
        $rejected = $true
    }
    if (-not $rejected) { throw 'Unexpectedly accepted unsigned installer in verify-windows-update.ps1' }

    $env:ALLOW_UNSIGNED = $previousMode
    if ($PSVersionTable.PSVersion.Major -ge 7) {
        & "$PSScriptRoot/windows-bundle.ps1"
    }
    Write-Host 'Windows signing and updater checks passed (7 cases plus syntax checks)'
} finally {
    $env:WINDOWS_SIGNER_SUBJECT = $previous
    $env:FLOCK_APP_EXE = $prevAppExe
    $env:FLOCK_INSTALLER = $prevInstaller
    $env:TAURI_WINDOWS_SIGNTOOL_PATH = $previousTool
    $env:ALLOW_UNSIGNED = $previousMode
}
