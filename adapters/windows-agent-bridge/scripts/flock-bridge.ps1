# Forward only public command options. No account input belongs in this script.
$ErrorActionPreference = 'Stop'
$node = (Get-Command -Name node.exe -CommandType Application -ErrorAction Stop).Source
$entry = Join-Path $PSScriptRoot '..\src\cli\index.mjs'
if ($args.Count -eq 0) {
  & $node $entry ngrok-wizard --interactive --write
} else {
  & $node $entry @args
}
exit $LASTEXITCODE
