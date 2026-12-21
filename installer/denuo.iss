; Inno Setup script for DenuoSetup.exe.
; Built automatically by .github/workflows/build.yml. To build by hand on Windows:
;   iscc /DAppVersion=0.1.0 installer\denuo.iss

#define AppName "Denuo"
#define AppExe "denuo.exe"
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

[Setup]
; Keep this id the same forever: it's how updates find the installed app.
AppId={{44F03CC1-6A24-4AE6-B661-04E640BF86E9}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
; Per-user install, like Medal and Discord: no admin prompt.
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\{#AppName}
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
OutputDir=Output
OutputBaseFilename=DenuoSetup
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 version 1903 or newer (needed for window capture).
MinVersion=10.0.18362
CloseApplications=force
RestartApplications=no

[Tasks]
Name: "startup"; Description: "Start {#AppName} when Windows starts"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "{#AppName}"; ValueData: """{app}\{#AppExe}"" --background"; Flags: uninsdeletevalue; Tasks: startup

[Run]
Filename: "{app}\{#AppExe}"; Description: "Start {#AppName} now"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/IM {#AppExe} /F"; Flags: runhidden; RunOnceId: "StopDenuo"

[UninstallDelete]
; Settings and the temporary buffer. Saved clips in Videos\Denuo are kept.
Type: files; Name: "{app}\config.toml"
Type: filesandordirs; Name: "{localappdata}\Denuo"
