# Metadata only. Invoked by Node with a private child environment and no profile.
[CmdletBinding()]
param(
  [Parameter(Mandatory=$true)][string]$Modules,
  [Parameter(Mandatory=$true)][string]$UserRoot,
  [Parameter(Mandatory=$true)][string]$LocalRoot,
  [Parameter(Mandatory=$true)][string]$RoamingRoot
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$ids = $Modules.Split(',')
$known = @('flock','omp','pi','hermes','ngrok')
if (@($ids | Where-Object { $_ -notin $known }).Count -gt 0) { exit 2 }
$names = [System.Collections.Generic.List[string]]::new()
foreach ($id in $ids) {
  if ($id -eq 'hermes') { $names.Add("Name LIKE 'hermes%'") }
  else { $names.Add("Name = '$id.exe'") }
  if ($id -eq 'pi') { $names.Add("Name = 'herdr-core.exe'") }
}
$filter = $names -join ' OR '
$processes = @(Get-CimInstance -Query "SELECT Name, ProcessId, ExecutablePath FROM Win32_Process WHERE $filter")
function Find-BridgeProcessIds([string]$Pattern) {
  foreach($item in $processes) { if ($item.Name -like $Pattern) { [int]$item.ProcessId } }
}
function Find-BridgeProgram([string]$Name, [string[]]$Paths) {
  foreach ($file in $Paths) {
    if ($file -and (Test-Path -LiteralPath $file -PathType Leaf)) { return $file }
  }
  $first = Get-Command -Name "$Name.exe" -CommandType Application -All -ErrorAction SilentlyContinue |
    Where-Object { $_.Source -match '^[A-Za-z]:\\[^@]*\.exe$' } | Select-Object -First 1
  if ($first) { return $first.Source }
  return $null
}
function Get-BridgeListener([int]$Port) {
  foreach ($socket in $listeners) {
    if ($socket.LocalPort -eq $Port) {
      $address = if ($socket.LocalAddress -eq '127.0.0.1') {'127.0.0.1'} else {'other'}
      [ordered]@{address=$address; pid=[int]$socket.OwningProcess}
    }
  }
}
$info = [ordered]@{}
if ('flock' -in $ids -or 'ngrok' -in $ids) {
  # State 2 is Listen in the MSFT_NetTCPConnection CIM class.
  $ports = @()
  if ('flock' -in $ids) { $ports += 'LocalPort=47200' }
  if ('ngrok' -in $ids) { $ports += 'LocalPort=4040' }
  $portFilter = $ports -join ' OR '
  $listeners = @(Get-CimInstance -Namespace 'root/StandardCimv2' -Query "SELECT LocalAddress,LocalPort,OwningProcess FROM MSFT_NetTCPConnection WHERE State=2 AND ($portFilter)")
}
if ('flock' -in $ids) {
  $info.flock = [ordered]@{
    exe=Find-BridgeProgram 'flock' @("$LocalRoot\Programs\Flock\flock.exe","$env:ProgramFiles\Flock\flock.exe")
    pids=@(Find-BridgeProcessIds 'flock.exe')
    listeners=@(Get-BridgeListener 47200)
  }
}
if ('omp' -in $ids) {
  $info.omp = [ordered]@{
    exe=Find-BridgeProgram 'omp' @("$LocalRoot\Tern\omp\bin\omp.exe","$RoamingRoot\npm\omp.exe")
    pids=@(Find-BridgeProcessIds 'omp.exe')
  }
}
if ('pi' -in $ids) {
  $package = "$RoamingRoot\npm\node_modules\@oh-my-pi\pi-coding-agent"
  $info.pi = [ordered]@{
    exe=Find-BridgeProgram 'pi' @("$UserRoot\.local\bin\pi.exe","$RoamingRoot\npm\pi.exe")
    pids=@(Find-BridgeProcessIds 'pi.exe')
    shim=[bool](Get-Command -Name 'pi.cmd','pi.ps1' -CommandType Application,ExternalScript -ErrorAction SilentlyContinue)
    profile=(Test-Path -LiteralPath "$UserRoot\.pi\agent" -PathType Container)
    sessions=(Test-Path -LiteralPath "$UserRoot\.pi\agent\sessions" -PathType Container)
    ompPackageDir=(Test-Path -LiteralPath $package -PathType Container)
    ompManifest=(Test-Path -LiteralPath "$package\package.json" -PathType Leaf)
    piManifest=((Test-Path -LiteralPath "$RoamingRoot\npm\node_modules\@mariozechner\pi-coding-agent\package.json") -or
                (Test-Path -LiteralPath "$RoamingRoot\npm\node_modules\@earendil-works\pi-coding-agent\package.json"))
    herdrPids=@(Find-BridgeProcessIds 'herdr-core.exe')
  }
}
if ('hermes' -in $ids) {
  # Never run a discovered executable, installer, interpreter, package manager or agent.
  $locations = [ordered]@{
    profile="$UserRoot\.hermes"; config="$UserRoot\.config\hermes"; repository="$UserRoot\hermes-agent"
    localExe="$UserRoot\.local\bin\hermes.exe"; localBin="$UserRoot\.local\bin\hermes"
    uv="$UserRoot\.local\share\uv\tools\hermes-agent"; pipx="$UserRoot\.local\share\pipx\venvs\hermes-agent"
    userPrograms="$LocalRoot\Programs\Hermes"; programs="$env:ProgramFiles\Hermes"
    roaming="$RoamingRoot\Hermes"; store="$LocalRoot\Microsoft\WindowsApps\hermes.exe"
    data="$UserRoot\.local\share\hermes"
  }
  $markers = @($locations.Keys | Where-Object { Test-Path -LiteralPath $locations[$_] })
  foreach ($base in @("$LocalRoot\Python","$RoamingRoot\Python","$LocalRoot\Programs\Python")) {
    foreach($d in @(Get-ChildItem -LiteralPath $base -Directory -ErrorAction SilentlyContinue)) {
      if ($d.Name -notmatch '^(python|cpython|core-|[0-9])') { continue }
      foreach ($rel in @('Scripts\hermes.exe','Lib\site-packages\hermes_cli','Lib\site-packages\hermes_agent','site-packages\hermes_cli','site-packages\hermes_agent')) {
        if (Test-Path -LiteralPath (Join-Path $d.FullName $rel)) { $markers += 'python'; break }
      }
    }
  }
  $info.hermes = [ordered]@{
    command=[bool](Get-Command -Name 'hermes.exe','hermes.cmd','hermes.ps1','hermes' -CommandType Application,ExternalScript -ErrorAction SilentlyContinue)
    pids=@(Find-BridgeProcessIds 'hermes*')
    service=[bool](Get-Service -Name '*hermes*' -ErrorAction SilentlyContinue)
    markers=@($markers | Sort-Object -Unique)
    locationsChecked=$locations.Count
  }
}
if ('ngrok' -in $ids) {
  $service = Get-CimInstance -Query "SELECT Name, State, ProcessId, StartMode FROM Win32_Service WHERE Name = 'ngrok'"
  $info.ngrok = [ordered]@{
    exe=Find-BridgeProgram 'ngrok' @("$LocalRoot\Microsoft\WindowsApps\ngrok.exe","$env:ProgramFiles\ngrok\ngrok.exe")
    pids=@(Find-BridgeProcessIds 'ngrok.exe')
    listeners=@(Get-BridgeListener 4040)
    service=if ($service) { [ordered]@{state=$service.State; startMode=$service.StartMode; pid=[int]$service.ProcessId} } else { $null }
  }
}
$info | ConvertTo-Json -Depth 6 -Compress
