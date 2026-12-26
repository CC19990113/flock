$ErrorActionPreference = 'Stop'
# Certificates may rotate. Require a timestamp and the same verified publisher.
function Get-FlockPublisher([string]$Path) {
    $signature = Get-AuthenticodeSignature -LiteralPath $Path
    if ($signature.Status -ne 'Valid' -or $signature.SignatureType -ne 'Authenticode' -or
        $null -eq $signature.TimeStamperCertificate -or
        $null -eq $signature.SignerCertificate -or
        [string]::IsNullOrWhiteSpace($signature.SignerCertificate.Subject)) {
        throw "Missing, invalid or untimestamped Authenticode signature on $Path"
    }
    return $signature.SignerCertificate.Subject
}

$publisher = Get-FlockPublisher $env:FLOCK_APP_EXE
if ((Get-FlockPublisher $env:FLOCK_INSTALLER) -cne $publisher) {
    throw 'Flock installer publisher does not match the installed app'
}
