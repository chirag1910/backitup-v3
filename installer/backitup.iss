; Per-user installer for BackItUp. Build the release binary first, then:
;   iscc /DAppVersion=0.1.0 installer\backitup.iss
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

[Setup]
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

[Tasks]
Name: "contextmenu"; Description: "Add BackItUp to the Explorer context menu"
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[Files]
Source: "..\target\release\backitup.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\crates\backitup-app\assets\fonts\OFL.txt"; DestDir: "{app}"; DestName: "InstrumentSans-OFL.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\BackItUp"; Filename: "{app}\backitup.exe"; Parameters: "ui"; AppUserModelID: "BackItUp"
Name: "{userdesktop}\BackItUp"; Filename: "{app}\backitup.exe"; Parameters: "ui"; AppUserModelID: "BackItUp"; Tasks: desktopicon

[Run]
Filename: "{app}\backitup.exe"; Parameters: "shell install"; Flags: runhidden; Tasks: contextmenu
Filename: "{app}\backitup.exe"; Parameters: "ui"; Description: "Open BackItUp"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Backups and settings under %LOCALAPPDATA%\BackItUp are left in place.
Filename: "{app}\backitup.exe"; Parameters: "shell uninstall"; Flags: runhidden; RunOnceId: "shell"
Filename: "{app}\backitup.exe"; Parameters: "schedule apply --disable"; Flags: runhidden; RunOnceId: "schedule"
