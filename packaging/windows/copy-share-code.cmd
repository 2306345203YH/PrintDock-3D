@echo off
setlocal
set "PD_CODE=%~dp0share-code.dpapi"
if not "%~1"=="" set "PD_CODE=%~f1"
powershell.exe -NoProfile -Command "$ErrorActionPreference='Stop'; Add-Type -AssemblyName System.Security; $s=[IO.File]::ReadAllText($env:PD_CODE); if(-not $s.StartsWith('dpapi:')){throw 'Invalid PrintDock key'}; $b=[Security.Cryptography.ProtectedData]::Unprotect([Convert]::FromBase64String($s.Substring(6)),$null,[Security.Cryptography.DataProtectionScope]::CurrentUser); try{Set-Clipboard -Value ([Text.Encoding]::UTF8.GetString($b));Write-Host 'PrintDock transfer code copied. Send it separately. Do not send this folder.'}finally{[Array]::Clear($b,0,$b.Length)}"
if errorlevel 1 pause
