# Tauri calls this once per patched binary, including its NSIS uninstaller.
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$Path,

    [switch]$VerifyOnly
)

$ErrorActionPreference = 'Stop'
$target = (Get-Item -LiteralPath $Path -ErrorAction Stop).FullName
if ([string]::IsNullOrWhiteSpace($env:WINDOWS_SIGNER_SUBJECT)) {
    throw 'WINDOWS_SIGNER_SUBJECT must be the full expected certificate subject'
}

if (-not $VerifyOnly) {
    $tool = (Get-Item -LiteralPath $env:TAURI_WINDOWS_SIGNTOOL_PATH).FullName
    $dir = Join-Path $env:RUNNER_TEMP 'flock-signing'
    $plugin = (Get-Item -LiteralPath "$dir/bin/x64/Azure.CodeSigning.Dlib.dll").FullName
    $metadata = (Get-Item -LiteralPath "$dir/metadata.json").FullName
    & $tool sign /fd SHA256 /tr http://timestamp.acs.microsoft.com /td SHA256 `
        /dlib $plugin /dmdf $metadata $target
    if ($LASTEXITCODE -ne 0) { throw "SignTool failed ($LASTEXITCODE) for $target" }
}

$signature = Get-AuthenticodeSignature -LiteralPath $target
if ($signature.Status -ne 'Valid' -or $signature.SignatureType -ne 'Authenticode' -or
    $null -eq $signature.TimeStamperCertificate -or
    $null -eq $signature.SignerCertificate -or
    $signature.SignerCertificate.Subject -cne $env:WINDOWS_SIGNER_SUBJECT) {
    $actualSubject = if ($signature.SignerCertificate) { $signature.SignerCertificate.Subject } else { '<none>' }
    throw "Invalid, untimestamped or unexpected signer for $target ($($signature.Status), $actualSubject)"
}
Write-Host "Verified $target"
