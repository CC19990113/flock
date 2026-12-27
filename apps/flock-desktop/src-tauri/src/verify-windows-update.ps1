try { [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false) } catch {}
$ErrorActionPreference = 'Stop'

# Return a three-state Authenticode summary so unsigned beta installs remain
# possible without allowing a signed installation to downgrade silently.
function Get-FlockAuthenticodeState([string]$Path) {
    try {
        $signature = Get-AuthenticodeSignature -LiteralPath $Path
    } catch {
        return [pscustomobject]@{ State = 'Invalid'; Publisher = $null }
    }
    if ($null -eq $signature) {
        return [pscustomobject]@{ State = 'Invalid'; Publisher = $null }
    }
    if ($signature.Status -eq 'NotSigned') {
        return [pscustomobject]@{ State = 'NotSigned'; Publisher = $null }
    }
    if ($signature.Status -eq 'Valid' -and
        $signature.SignatureType -eq 'Authenticode' -and
        $null -ne $signature.TimeStamperCertificate -and
        $null -ne $signature.SignerCertificate -and
        -not [string]::IsNullOrWhiteSpace($signature.SignerCertificate.Subject)) {
        return [pscustomobject]@{
            State = 'Valid'
            Publisher = $signature.SignerCertificate.Subject
        }
    }
    return [pscustomobject]@{ State = 'Invalid'; Publisher = $null }
}

$appSig = Get-FlockAuthenticodeState $env:FLOCK_APP_EXE
$installerSig = Get-FlockAuthenticodeState $env:FLOCK_INSTALLER
if ($appSig.State -eq 'Valid') {
    $publisher = $appSig.Publisher
    if ($installerSig.State -ne 'Valid' -or $installerSig.Publisher -cne $publisher) {
        throw "Signed Flock app requires a Valid installer with the same publisher (installer state: $($installerSig.State))"
    }
} elseif ($appSig.State -eq 'NotSigned') {
    $publisher = $null
    if ($installerSig.State -ne 'NotSigned' -and $installerSig.State -ne 'Valid') {
        throw "Unsigned Flock beta requires a NotSigned or Valid installer (installer state: $($installerSig.State))"
    }
} else {
    throw "Installed Flock app has an Invalid Authenticode signature state: $($appSig.State)"
}
