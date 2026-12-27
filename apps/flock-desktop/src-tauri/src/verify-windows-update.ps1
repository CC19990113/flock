try { [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false) } catch {}
$ErrorActionPreference = 'Stop'

# Keep unsigned beta builds distinct from broken signatures. Valid
# Authenticode signatures must carry a timestamp and a non-empty publisher.
function Get-FlockAuthenticodeState([string]$Path) {
    try {
        $sig = Get-AuthenticodeSignature -LiteralPath $Path
    } catch {
        # Failure to read the signature must never opt a build into unsigned updates.
        return [pscustomobject]@{ State = 'Invalid'; Publisher = $null }
    }
    if ($sig.Status -eq 'Valid' -and $sig.SignatureType -eq 'Authenticode' -and
        $null -ne $sig.TimeStamperCertificate -and
        $null -ne $sig.SignerCertificate -and
        -not [string]::IsNullOrWhiteSpace($sig.SignerCertificate.Subject)) {
        return [pscustomobject]@{
            State = 'Valid'
            Publisher = [string]$sig.SignerCertificate.Subject
        }
    }
    if ($sig.Status -eq 'NotSigned') {
        return [pscustomobject]@{ State = 'NotSigned'; Publisher = $null }
    }
    return [pscustomobject]@{ State = 'Invalid'; Publisher = $null }
}

$appSig = Get-FlockAuthenticodeState $env:FLOCK_APP_EXE
if ($appSig.State -eq 'Invalid') {
    throw "Invalid Authenticode state for installed app: $env:FLOCK_APP_EXE"
}
$publisher = $null
$installerSig = Get-FlockAuthenticodeState $env:FLOCK_INSTALLER
if ($appSig.State -eq 'Valid') {
    $publisher = $appSig.Publisher
    if (-not ($installerSig.State -eq 'Valid' -and $installerSig.Publisher -ceq $publisher)) {
        throw 'Flock installer publisher does not match the installed app'
    }
} elseif ($installerSig.State -eq 'Invalid') {
    throw "Invalid Authenticode state for installer: $env:FLOCK_INSTALLER"
}
