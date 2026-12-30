#Requires -Version 7.3
[CmdletBinding()]
param([string]$Destination = "$PSScriptRoot\..\dist\PrintDock-Release")
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$out = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Destination)
$desktop = '0.4.1'
$android = '2.0.0'
$setup = "PrintDock-PC-$desktop-win-x64-Setup.exe"
$portable = "PrintDock-PC-$desktop-win-x64-Portable.zip"
$apk = "PrintDock-Android-$android.apk"
$serverZip = "Server/PrintDock-Server-$desktop.zip"
$sourceZip = "PrintDock-Source-$desktop.zip"
$source = Join-Path $out 'GitHub-Source'
if ((Test-Path -LiteralPath $out) -or (Test-Path -LiteralPath "$out.zip")) {
    throw 'Choose a new release directory with -Destination.'
}
$files = Get-Content -LiteralPath "$PSScriptRoot/source-files.txt"
$copies = [ordered]@{
    "PC/$setup" = "dist/PC/$setup"
    "PC/$portable" = "dist/PC/$portable"
    'PC/PC.md' = 'docs/PC.md'
    "Android/$apk" = "dist/$apk"
    'Android/Android.md' = 'docs/Android.md'
    'Server/README.md' = 'deploy/README.md'
}
foreach ($file in ($files + @($copies.Values))) {
    if ($file -notmatch '^[a-zA-Z0-9_./-]+$' -or $file -match '(^/|\.\.|(^|/)(\.local|\.git|id_ed25519|known_hosts)(/|$)|\.(pdock|dpapi|sqlite3|p12|jks|key)$)') {
        throw "Invalid release path $file"
    }
    $item = Get-Item -LiteralPath (Join-Path $root $file) -Force
    if ($item.PSIsContainer -or $item.LinkType -or !$item.Length) { throw "Invalid file $file" }
}
foreach ($artifact in @("$root/dist/PC/$setup","$root/dist/$apk")) {
    $expected = (Get-Content -LiteralPath "$artifact.sha256" -Raw).Split(' ')[0]
    if ((Get-FileHash -LiteralPath $artifact).Hash -ne $expected) { throw "Checksum mismatch $artifact" }
}
foreach ($file in $files) {
    $target = Join-Path $source $file
    $null = [IO.Directory]::CreateDirectory((Split-Path -Parent $target))
    [IO.File]::Copy((Join-Path $root $file),$target)
}
foreach ($name in $copies.Keys) {
    $target = Join-Path $out $name
    $null = [IO.Directory]::CreateDirectory((Split-Path -Parent $target))
    [IO.File]::Copy((Join-Path $root $copies[$name]),$target)
}
[IO.Compression.ZipFile]::CreateFromDirectory("$source/deploy","$out/$serverZip")
[IO.Compression.ZipFile]::CreateFromDirectory($source,"$out/$sourceZip")
$archives = @("PC/$setup","PC/$portable","Android/$apk",$serverZip,$sourceZip)
$archives | ForEach-Object {
    (Get-FileHash -LiteralPath "$out/$_").Hash.ToLowerInvariant() + '  ' + $_
} | Set-Content -LiteralPath "$out/SHA256SUMS.txt" -Encoding ascii
@"
PrintDock 电脑端 $desktop · 服务器部署 $desktop · 安卓端 $android

在局域网管理设备只需 PC 文件夹。安装程序和便携 ZIP 任选一个，步骤见 PC/PC.md。
迁移设备请向管理员分别索取加密文件和口令。打开「打印机总览 → 导入配置」。
手机需要能访问电脑的 HTTPS 服务。已有服务时安装 Android 目录中的 APK，按 Android/Android.md 登录。
首次部署时请管理员阅读 Server/README.md，使用专用 VPS。不要在已有站点直接执行安装。
源码见 $sourceZip，解压后从 README.md 开始。校验方法见 docs/Release.md。
本发布包不含私人迁移文件、服务器地址、账号密码、切片器或视觉模型。
"@ | Set-Content -LiteralPath "$out/README.txt" -Encoding utf8BOM
$zip = [IO.Compression.ZipFile]::Open("$out.zip",[IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($name in (@($copies.Keys) + @($serverZip,$sourceZip,'SHA256SUMS.txt','README.txt'))) {
        $null = [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip,"$out/$name",$name)
    }
} finally { $zip.Dispose() }
$out
"$out.zip"
