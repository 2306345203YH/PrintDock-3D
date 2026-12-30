[CmdletBinding()]
param([switch]$TestApp,[switch]$Offline)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$unity = 'C:\Program Files\Unity\Hub\Editor\6000.5.5f1\Editor\Data\PlaybackEngines\AndroidPlayer'
$javaHome = 'C:\Program Files\Android\Android Studio\jbr'
if (!(Test-Path "$javaHome\bin\java.exe")) { $javaHome = $env:JAVA_HOME }
if (!(Test-Path "$javaHome\bin\java.exe")) { throw '需要 JDK 17 或 21' }
$env:JAVA_HOME = $javaHome
$sdk = "$root\.local\android\sdk"
if (!(Test-Path "$sdk\platforms\android-36\android.jar")) { $sdk = $env:ANDROID_HOME }
if (!(Test-Path "$sdk\platforms\android-36\android.jar")) { $sdk = "$unity\SDK" }
$tools = "$sdk\build-tools\36.0.0"
if (!(Test-Path "$tools\lib\apksigner.jar")) { throw '缺少 Android SDK 36 和 Build Tools 36.0.0' }
$env:ANDROID_HOME = $sdk
$env:ANDROID_SDK_ROOT = $sdk
$java = "$javaHome\bin\java.exe"
$launcher = "$unity\Tools\gradle\lib\gradle-gradle-cli-main-9.1.0.jar"
$opts = @('-p',$PSScriptRoot,'--console=plain')
if ($Offline) { $opts += '--offline' }
if ($TestApp) { $opts += @('-Pisolated','assembleDebug') } else { $opts += 'assembleRelease' }
if (Test-Path $launcher) {
    & $java -classpath $launcher org.gradle.launcher.GradleMain @opts
} else {
    & "$PSScriptRoot\gradlew.bat" @opts
}
if ($LASTEXITCODE -ne 0) { throw 'Android 构建失败' }
if ($TestApp) {
    Get-Item "$PSScriptRoot\app\build\outputs\apk\debug\app-debug.apk"
    return
}
$private = "$root\.local\android-signing"
$null = New-Item -ItemType Directory -Path $private,"$root\dist" -Force
$store = "$private\printdock.p12"
$key = "$private\password.dpapi"
if ((Test-Path $key) -ne (Test-Path $store)) { throw '签名证书或密码缺失，请恢复备份' }
$unsigned = "$PSScriptRoot\app\build\outputs\apk\release\app-release-unsigned.apk"
$release = "$root\dist\PrintDock-Android-2.0.0.apk"
try {
    if (!(Test-Path $store)) {
        $bytes = New-Object byte[] 32
        [Security.Cryptography.RandomNumberGenerator]::Fill($bytes)
        $env:PRINTDOCK_STOREPASS = [Convert]::ToBase64String($bytes)
        $protected = [Security.Cryptography.ProtectedData]::Protect($bytes,$null,[Security.Cryptography.DataProtectionScope]::CurrentUser)
        [IO.File]::WriteAllBytes($key,$protected)
        & "$javaHome\bin\keytool.exe" -genkeypair -keystore $store -storetype PKCS12 -storepass:env PRINTDOCK_STOREPASS -keypass:env PRINTDOCK_STOREPASS -alias printdock -keyalg RSA -keysize 3072 -validity 10000 -dname 'CN=PrintDock Android'
        if ($LASTEXITCODE -ne 0) { throw '无法生成签名证书' }
    } else {
        $bytes = [Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes($key),$null,[Security.Cryptography.DataProtectionScope]::CurrentUser)
        $env:PRINTDOCK_STOREPASS = [Convert]::ToBase64String($bytes)
    }
    & $java -jar "$tools\lib\apksigner.jar" sign --ks $store --ks-key-alias printdock --ks-pass env:PRINTDOCK_STOREPASS --v4-signing-enabled false --out $release $unsigned
    if ($LASTEXITCODE -ne 0) { throw '签名失败' }
} finally {
    $env:PRINTDOCK_STOREPASS = $null
    if ($bytes) { [Array]::Clear($bytes,0,$bytes.Length) }
}
& $java -jar "$tools\lib\apksigner.jar" verify --verbose --print-certs $release
if ($LASTEXITCODE -ne 0) { throw 'APK 签名校验失败' }
& "$tools\zipalign.exe" -c -P 16 4 $release
if ($LASTEXITCODE -ne 0) { throw 'APK 对齐校验失败' }
(Get-FileHash -LiteralPath $release).Hash.ToLowerInvariant() + '  ' + (Split-Path -Leaf $release) | Set-Content -LiteralPath "$release.sha256" -Encoding ascii
Get-Item $release
