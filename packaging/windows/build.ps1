[CmdletBinding()]
param([string]$Binary)
$ErrorActionPreference='Stop'
$project=Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
if (!$Binary) { $Binary=Join-Path $project 'PrintDock.exe' }
$file=(Get-Item -LiteralPath $Binary).FullName
$compiler=Get-Command ISCC.exe -ErrorAction SilentlyContinue
if ($compiler) { $iscc=$compiler.Source } else {
    $iscc=@("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe","C:\Program Files (x86)\Inno Setup 6\ISCC.exe") | Where-Object {Test-Path -LiteralPath $_} | Select-Object -First 1
}
if (!$iscc) {throw 'Install Inno Setup 6.5 or newer.'}
& $iscc /Q "/DAppBinary=$file" "$PSScriptRoot\PrintDock.iss"
if ($LASTEXITCODE -ne 0) {throw 'PC installer build failed'}
$out=Get-Item "$project\dist\PC\PrintDock-PC-0.4.1-win-x64-Setup.exe"
(Get-FileHash $out.FullName).Hash.ToLowerInvariant()+'  '+$out.Name | Set-Content -LiteralPath ($out.FullName+'.sha256') -Encoding ascii
Copy-Item -LiteralPath "$project\docs\PC.md" -Destination "$project\dist\PC\PC.md" -Force
$portable="$project\dist\PC\PrintDock-PC-0.4.1-win-x64-Portable.zip"
$payload=[ordered]@{
    'PrintDock.exe'=$file
    'docs/PC.md'="$project\docs\PC.md"
    'NOTICE.md'="$project\NOTICE.md"
    'licenses/lucide-LICENSE.txt'="$project\app\static\lucide-LICENSE.txt"
    'licenses/three-LICENSE.txt'="$project\app\static\three-LICENSE.txt"
    'licenses/OrcaSlicer-AGPL-3.txt'="$project\desktop\resources\kx\LICENSE.txt"
    'licenses/ChineseSimplified-LICENSE.txt'="$PSScriptRoot\ChineseSimplified-LICENSE.txt"
    'deploy/copy-web-password.ps1'="$project\deploy\copy-web-password.ps1"
    'copy-share-code.cmd'="$PSScriptRoot\copy-share-code.cmd"
}
$stream=[IO.File]::Create($portable)
try {
    $zip=[IO.Compression.ZipArchive]::new($stream,[IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach($name in $payload.Keys){
            $null=[IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip,$payload[$name],$name)
        }
    } finally {$zip.Dispose()}
} finally {$stream.Dispose()}
$portable
$out.FullName
