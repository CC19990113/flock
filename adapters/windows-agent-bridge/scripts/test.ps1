$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$files = @(Get-ChildItem -LiteralPath (Join-Path $root 'tests') -Filter '*.test.mjs' -File | Sort-Object Name | Select-Object -ExpandProperty FullName)
if ($files.Count -eq 0) { throw 'No bridge tests were found.' }
$node = (Get-Command -Name node.exe -CommandType Application -ErrorAction Stop).Source
& $node --test --test-reporter=spec @files
exit $LASTEXITCODE
