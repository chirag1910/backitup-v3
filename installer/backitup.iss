; Per-user installer for BackItUp. Build the release binary first, then:
;   iscc /DAppVersion=0.1.0 installer\backitup.iss
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

[Setup]
CloseApplications=force
AppId={{B6E1D0F4-2C8A-4E53-9D67-1A0C5F3B7E92}
AppName=BackItUp
AppVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\BackItUp
DefaultGroupName=BackItUp
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=BackItUp-Setup-{#AppVersion}
SetupIconFile=..\crates\backitup-app\assets\icon.ico
UninstallDisplayIcon={app}\backitup.exe
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ChangesEnvironment=no
ChangesAssociations=yes

[Tasks]
Name: "contextmenu"; Description: "Add BackItUp to the Explorer context menu"
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[Files]
Source: "..\target\release\backitup.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\backitupw.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\crates\backitup-app\assets\fonts\OFL.txt"; DestDir: "{app}"; DestName: "InstrumentSans-OFL.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\BackItUp"; Filename: "{app}\backitupw.exe"; Parameters: "ui"; AppUserModelID: "BackItUp"
Name: "{userdesktop}\BackItUp"; Filename: "{app}\backitupw.exe"; Parameters: "ui"; AppUserModelID: "BackItUp"; Tasks: desktopicon

[Registry]
; Double-clicking a backup opens it on the Restore page.
Root: HKCU; Subkey: "Software\Classes\.bku"; ValueType: string; ValueData: "BackItUp.Backup"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKCU; Subkey: "Software\Classes\BackItUp.Backup"; ValueType: string; ValueData: "BackItUp backup"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\BackItUp.Backup\DefaultIcon"; ValueType: string; ValueData: "{app}\backitup.exe,0"
Root: HKCU; Subkey: "Software\Classes\BackItUp.Backup\shell\open\command"; ValueType: string; ValueData: """{app}\backitupw.exe"" ui ""%1"""

[Run]
Filename: "{app}\backitup.exe"; Parameters: "shell install"; Flags: runhidden; Tasks: contextmenu
Filename: "{app}\backitupw.exe"; Parameters: "ui"; Description: "Open BackItUp"; Flags: nowait postinstall skipifsilent
; "Update now" in the app installs silently; open it again afterwards.
Filename: "{app}\backitupw.exe"; Parameters: "ui"; Flags: nowait; Check: WizardSilent

[UninstallRun]
; The window may still be running in the tray.
; By full path: the old BackItUp app has a program with the same name.
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -Command ""Get-Process backitup -ErrorAction SilentlyContinue | Where-Object Path -eq '{code:QuotedExe}' | Stop-Process -Force"""; Flags: runhidden; RunOnceId: "close"
; Backups and settings under %LOCALAPPDATA%\BackItUp-v3 are left in place.
Filename: "{app}\backitup.exe"; Parameters: "shell uninstall"; Flags: runhidden; RunOnceId: "shell"
Filename: "{app}\backitup.exe"; Parameters: "schedule apply --disable"; Flags: runhidden; RunOnceId: "schedule"

[Code]
// The program path, safe inside a single-quoted PowerShell string.
function QuotedExe(Param: String): String;
begin
  Result := ExpandConstant('{app}\backitup.exe');
  StringChangeEx(Result, '''', '''''', True);
end;
