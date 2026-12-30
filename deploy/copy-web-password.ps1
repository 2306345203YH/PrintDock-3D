# Run manually in the Windows account that configured PrintDock.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Security
$path = Join-Path (Split-Path -Parent $PSScriptRoot) '.local\remote\config.json'
$config = Get-Content -Raw -LiteralPath $path -Encoding UTF8 | ConvertFrom-Json
if (-not $config.password.StartsWith('dpapi:')) { throw 'Invalid PrintDock password format.' }
$sealed = [Convert]::FromBase64String($config.password.Substring(6))
$plain = [System.Security.Cryptography.ProtectedData]::Unprotect(
    $sealed, $null, [System.Security.Cryptography.DataProtectionScope]::CurrentUser
)
try {
    Set-Clipboard -Value ([Text.Encoding]::UTF8.GetString($plain))
    Write-Output "https://$($config.address)/  |  operator  |  Password copied to clipboard."
} finally {
    [Array]::Clear($plain, 0, $plain.Length)
}
