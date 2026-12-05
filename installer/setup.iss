; Performans - classic Windows installation wizard.
; Per-user installation: no administrator privileges required.
#define MyAppName "Performans"
#ifndef MyAppVersion
  #define MyAppVersion "0.2.6"
#endif
#define MyAppPublisher "Umay"
#define MyAppExeName "Performans.exe"
#define MyAppURL "https://github.com/uurcanfdn1/performans-gosterge-araci"

[Setup]
AppId={{96B9670E-B175-4864-B6D5-2A6CA6363143}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}
DefaultDirName={localappdata}\Programs\Umay\Performans
DefaultGroupName=Performans
DisableDirPage=no
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
MinVersion=10.0
WizardStyle=modern
SetupIconFile=..\assets\performans.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
OutputDir=..\dist
OutputBaseFilename=Performans-Setup
Compression=lzma
SolidCompression=yes
CloseApplications=yes
RestartApplications=no
VersionInfoVersion={#MyAppVersion}.0

[Languages]
Name: "turkish"; MessagesFile: "compiler:Languages\Turkish.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion

[InstallDelete]
Type: files; Name: "{autoprograms}\Umay\Performans.lnk"

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
; The main EXE requests requireAdministrator. ShellExecute with "runas"
; prompts for UAC; plain CreateProcess fails with Windows error 740.
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#MyAppName}}"; Verb: "runas"; Flags: postinstall shellexec skipifsilent nowait
