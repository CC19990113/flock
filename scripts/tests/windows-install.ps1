# Offline contract tests. Never write the user PATH or contact a release server.
$ErrorActionPreference = 'Stop'
$source = Get-Content -LiteralPath "$PSScriptRoot/../install.ps1" -Raw
$source = $source.Replace('[Environment]::GetEnvironmentVariable("Path", "User")', '$env:FLOCK_INSTALL_DIR')
$source = $source.Replace('[Environment]::SetEnvironmentVariable("Path", $NewPath, "User")', 'throw "Unexpected PATH update"')
if ($source.Contains('SetEnvironmentVariable(')) { throw 'Unexpected PATH writer' }
$source = $source.Replace('[IO.File]::Move($DestExe, $Backup)', 'if ($scenario -eq "locked") { throw "locked" } else { [IO.File]::Move($DestExe, $Backup) }')
$source = $source.Replace('[IO.File]::Move($Stage, $DestExe)', 'if ($scenario -eq "rollback") { throw "failed move" } else { [IO.File]::Move($Stage, $DestExe) }')
$install = [scriptblock]::Create($source)
$dir = Join-Path ([IO.Path]::GetTempPath()) ("flock-install-test-" + [IO.Path]::GetRandomFileName())
$oldDir, $oldVersion = $env:FLOCK_INSTALL_DIR, $env:FLOCK_VERSION
function Invoke-WebRequest {
    param($Uri, $OutFile, [switch]$UseBasicParsing)
    if ($scenario -eq 'bad-version') { throw 'Unexpected download' }
    if ($Uri.EndsWith('.zip')) {
        [IO.File]::WriteAllText($OutFile, 'archive')
        return
    }
    if ($scenario -eq 'fallback' -and $Uri.EndsWith('SHA256SUMS.txt')) { throw 'missing' }
    $hash = (Get-FileHash -LiteralPath $ArchivePath -Algorithm SHA256).Hash
    $entry = "$hash  $Archive"
    $lines = switch ($scenario) {
        'binary' { "$hash *$Archive" }
        'duplicate' { $entry; $entry }
        'malformed' { $entry; 'invalid line' }
        'nested' { "$hash  folder/$Archive" }
        'case' { "$hash  $($Archive.ToUpperInvariant())" }
        'mismatch' { "$((Get-FileHash -LiteralPath $dest -Algorithm SHA256).Hash)  $Archive" }
        default { $entry }
    }
    [IO.File]::WriteAllLines($OutFile, [string[]]$lines)
}
function Expand-Archive {
    param([Alias('LiteralPath')]$Path, $DestinationPath, [switch]$Force)
    $content = if ($scenario -eq 'empty') { '' } else { 'new' }
    [IO.File]::WriteAllText((Join-Path $DestinationPath 'flock.exe'), $content)
}
try {
    $env:FLOCK_INSTALL_DIR = $dir
    New-Item -ItemType Directory -Path $dir | Out-Null
    $dest = Join-Path $dir 'flock.exe'
    $ok = @('normal', 'binary', 'fallback')
    $cases = $ok + @('duplicate', 'malformed', 'nested', 'case', 'mismatch', 'empty', 'bad-version', 'locked', 'rollback')
    foreach ($scenario in $cases) {
        $env:FLOCK_VERSION = if ($scenario -eq 'bad-version') { '1.0[0]' } else { 'v1.0.0-beta.1+test' }
        [IO.File]::WriteAllText($dest, 'old')
        $failed = $false
        try { & $install 6>$null } catch {
            if ($_.Exception.Message -eq 'Unexpected download') { throw }
            $failed = $true
        }
        $want = if ($ok -contains $scenario) { 'new' } else { 'old' }
        if (@(Get-ChildItem -LiteralPath $dir -Force).Count -ne 1) {
            throw "FAIL Windows install case $scenario"
        }
        if ($failed -eq ($ok -contains $scenario) -or [IO.File]::ReadAllText($dest) -cne $want) {
            throw "FAIL Windows install case $scenario"
        }
    }
    Write-Host "Windows install checks passed ($($cases.Count) cases)"
} finally {
    $env:FLOCK_INSTALL_DIR = $oldDir
    $env:FLOCK_VERSION = $oldVersion
    Remove-Item -LiteralPath $dir -Force -Recurse -ErrorAction SilentlyContinue
}
