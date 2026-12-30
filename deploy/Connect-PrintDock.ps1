# Run under the Windows account that runs PrintDock, in PowerShell 7.3+.
# The deployment key is used by ssh.exe only. No private key is sent to the VPS.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ServerIP,
    [Parameter(Mandatory)][string]$HostPublicKey,
    [string]$InstallDir = "$env:LOCALAPPDATA\Programs\PrintDock",
    [string]$AdminKey,
    [switch]$PrepareOnly
)
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion -lt [version]'7.3') { throw 'Use PowerShell 7.3 or later.' }
if (-not $IsWindows) { throw 'Run this script on the Windows PC.' }
$ip = [IPAddress]::Parse($ServerIP)
if ($ip.AddressFamily -ne 'InterNetwork' -or $ip.ToString() -ne $ServerIP) { throw 'Expected canonical IPv4 address.' }
if ($HostPublicKey.Trim() -notmatch '^ssh-ed25519\s+([A-Za-z0-9+/]{68})(?:\s+.*)?$') { throw 'Use the Ed25519 host public key printed on the VPS console.' }
$pin = "$ServerIP ssh-ed25519 " + $Matches[1]
if (!(Test-Path -LiteralPath "$InstallDir\PrintDock.exe" -PathType Leaf)) { throw 'PrintDock.exe not found in InstallDir.' }
$homeDir = (Resolve-Path -LiteralPath $InstallDir).Path
$remoteDir = Join-Path $homeDir '.local\remote'
$active = Join-Path $remoteDir 'config.json'
$pending = Join-Path $remoteDir 'pending.json'
if (Test-Path -LiteralPath $active) { throw 'An active configuration already exists. No changes made.' }
if (!$PrepareOnly -and !$AdminKey) { throw 'Supply -AdminKey with the path of your VPS administrator SSH private key.' }
if (!$PrepareOnly) { $AdminKey = (Get-Item -LiteralPath $AdminKey).FullName }
$keygen = "$env:SystemRoot\System32\OpenSSH\ssh-keygen.exe"
$ssh = "$env:SystemRoot\System32\OpenSSH\ssh.exe"
if (!(Test-Path $keygen) -or !(Test-Path $ssh)) { throw 'Install the Windows OpenSSH Client.' }
function Protect-PrintDockValue([string]$Plain) {
    $bytes = [Text.Encoding]::UTF8.GetBytes($Plain)
    try {
        return 'dpapi:' + [Convert]::ToBase64String([Security.Cryptography.ProtectedData]::Protect(
            $bytes,$null,[Security.Cryptography.DataProtectionScope]::CurrentUser))
    } finally { [Array]::Clear($bytes,0,$bytes.Length) }
}
function Read-PrintDockValue([string]$Protected) {
    if (!$Protected.StartsWith('dpapi:')) { throw 'Invalid pending configuration.' }
    $bytes = [Security.Cryptography.ProtectedData]::Unprotect([Convert]::FromBase64String($Protected.Substring(6)),
        $null,[Security.Cryptography.DataProtectionScope]::CurrentUser)
    try { return [Text.Encoding]::UTF8.GetString($bytes) }
    finally { [Array]::Clear($bytes,0,$bytes.Length) }
}
function New-PrintDockRandom([int]$Size) {
    return [Convert]::ToHexString([Security.Cryptography.RandomNumberGenerator]::GetBytes($Size)).ToLowerInvariant()
}
if (!(Test-Path -LiteralPath $pending)) {
    if (Test-Path -LiteralPath $remoteDir) { throw 'Unexpected remote directory. Keep backups and use a fresh installation directory.' }
    $null = New-Item -Path $remoteDir -ItemType Directory -Force
    $sid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    & icacls.exe $remoteDir /inheritance:r /grant:r ("*"+$sid+':(OI)(CI)F') | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not restrict the private directory.' }
    & $keygen -q -t ed25519 -N '' -C 'printdock-tunnel' -f "$remoteDir\id_ed25519"
    if ($LASTEXITCODE -ne 0) { throw 'SSH key generation failed.' }
    $pin | Set-Content -LiteralPath "$remoteDir\known_hosts" -Encoding ascii
    & $keygen -lf "$remoteDir\known_hosts" | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Invalid server key.' }
    $config = [ordered]@{
        address=$ServerIP
        ssh=$ServerIP
        proxy=Protect-PrintDockValue (New-PrintDockRandom 32)
        password=Protect-PrintDockValue (New-PrintDockRandom 18)
    }
    $config | ConvertTo-Json | Set-Content -LiteralPath $pending -Encoding utf8NoBOM
}
$config = Get-Content -LiteralPath $pending -Raw | ConvertFrom-Json
if ($config.address -ne $ServerIP -or $config.ssh -ne $ServerIP -or (Get-Content -LiteralPath "$remoteDir\known_hosts" -Raw).Trim() -cne $pin) {
    throw 'Pending server or host key mismatch.'
}
if ($PrepareOnly) { Write-Output 'Local configuration prepared. No remote connection made.'; return }
$public = (Get-Content -LiteralPath "$remoteDir\id_ed25519.pub" -Raw).Trim()
Push-Location -LiteralPath $remoteDir
try {
    $inputLines = @($public,(Read-PrintDockValue $config.proxy),(Read-PrintDockValue $config.password))
    $inputLines | & $ssh -4 -T -F none -o StrictHostKeyChecking=yes -o IdentitiesOnly=yes -o UserKnownHostsFile=known_hosts -o GlobalKnownHostsFile=none -i $AdminKey "root@$ServerIP" "bash /opt/printdock/deploy/nginx/activate.sh $ServerIP"
    if ($LASTEXITCODE -ne 0) { throw 'Installation did not report success. Pending configuration retained.' }
    Move-Item -LiteralPath $pending -Destination $active
} finally {
    $inputLines = $null
    Pop-Location
}
Write-Output "Restart PrintDock. Use its tray menu to read the password for https://$ServerIP/ ."
