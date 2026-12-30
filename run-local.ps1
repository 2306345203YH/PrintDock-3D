$ErrorActionPreference = 'Stop'
$app = Join-Path $PSScriptRoot 'PrintDock.exe'
if (-not (Test-Path -LiteralPath $app)) {
    & (Join-Path $PSScriptRoot 'desktop\build.ps1')
}
& $app
