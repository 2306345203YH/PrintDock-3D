#ifndef AppBinary
  #define AppBinary "..\..\PrintDock.exe"
#endif
[Setup]
AppId={{29D62EA0-0289-4B67-9384-BC52595CCD44}
AppName=PrintDock
AppVersion=0.4.1
AppPublisher=PrintDock
DefaultDirName={localappdata}\Programs\PrintDock
DefaultGroupName=PrintDock
DisableProgramGroupPage=yes
Uninstallable=not IsPortable
CreateUninstallRegKey=not IsPortable
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
SetupIconFile=..\..\desktop\PrintDock.ico
UninstallDisplayIcon={app}\PrintDock.exe
OutputDir=..\..\dist\PC
OutputBaseFilename=PrintDock-PC-0.4.1-win-x64-Setup
WizardStyle=modern
Compression=lzma2/normal
SolidCompression=yes
CloseApplications=no
RestartApplications=no
UsePreviousAppDir=yes
[Languages]
Name: "zh"; MessagesFile: "ChineseSimplified.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"
[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "portable"; Description: "便携安装（不创建快捷方式、不登记系统卸载项）"; Flags: unchecked
[Files]
Source: "{#AppBinary}"; DestDir: "{app}"; DestName: "PrintDock.exe"; Flags: ignoreversion
Source: "..\..\docs\PC.md"; DestDir: "{app}\docs"; Flags: ignoreversion
Source: "..\..\NOTICE.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\app\static\*-LICENSE.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "..\..\desktop\resources\kx\LICENSE.txt"; DestDir: "{app}\licenses"; DestName: "OrcaSlicer-AGPL-3.txt"; Flags: ignoreversion
Source: "ChineseSimplified-LICENSE.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "..\..\deploy\copy-web-password.ps1"; DestDir: "{app}\deploy"; Flags: ignoreversion
Source: "copy-share-code.cmd"; DestDir: "{app}"; Flags: ignoreversion
[Icons]
Name: "{group}\PrintDock"; Filename: "{app}\PrintDock.exe"; WorkingDir: "{app}"; Check: not IsPortable
Name: "{autodesktop}\PrintDock"; Filename: "{app}\PrintDock.exe"; WorkingDir: "{app}"; Tasks: desktopicon; Check: not IsPortable
Name: "{group}\{cm:UninstallProgram,PrintDock}"; Filename: "{uninstallexe}"; Check: not IsPortable
[Run]
Filename: "{app}\PrintDock.exe"; Description: "{cm:LaunchProgram,PrintDock}"; Flags: nowait postinstall skipifsilent
[Code]
function IsPortable: Boolean;
begin
  Result := WizardIsTaskSelected('portable');
end;
