; Inno Setup 6 script for Blitz: a per-user installer, no administrator rights.
;
; Build it:
;   1. cargo build --release            (in the repository root)
;   2. Open this file in the Inno Setup Compiler and press Compile, or run
;        iscc packaging\windows\blitz.iss
;   The installer is written to target\installer\blitz-<version>-setup.exe
;
; THINGS TO EDIT
;   AppVersion   Keep it the same as "version" in Cargo.toml.
;   AppPublisher Your name or organisation (shown under Installed apps).
;   AppId        Leave it alone once an installer has been published: Windows
;                uses it to recognise an upgrade of the same program. Only
;                generate a new one (Tools > Generate GUID) for a fork that
;                should install side by side.
;
; This installer and install.ps1 register themselves separately, so use one
; or the other on a machine, not both.

#define AppName "Blitz"
#define AppVersion "0.1.0"
#define AppPublisher "Blitz"
#define AppExeName "blitz.exe"
; Path of the built program, relative to this file.
#define SourceExe "..\..\target\release\blitz.exe"

[Setup]
AppId={{6A45D7A5-17B4-400C-801A-CD1A6962C14C}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
; Per-user install: never asks for administrator rights. With "lowest",
; {autopf} is %LOCALAPPDATA%\Programs and HKA below is HKEY_CURRENT_USER.
PrivilegesRequired=lowest
DefaultDirName={autopf}\{#AppName}
; One Start Menu shortcut, so no program group page is needed.
DisableProgramGroupPage=yes
UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\{#AppExeName}
; Paths are relative to this file. "target" is already ignored by git.
OutputDir=..\..\target\installer
OutputBaseFilename=blitz-{#AppVersion}-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
; The release build is 64-bit. "x64compatible" needs Inno Setup 6.3 or newer;
; on an older 6.x write "x64" in both lines instead.
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Lets Explorer pick up the new right-click entries without signing out.
ChangesAssociations=yes
; If Blitz is running, offer to close it so blitz.exe can be replaced.
CloseApplications=yes
; Uncomment once the repository has a licence file:
;LicenseFile=..\..\LICENSE

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "contextmenu"; Description: "Add ""Open in Blitz"" to the right-click menu of folders"; GroupDescription: "Explorer:"

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "{#AppExeName}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"; Tasks: desktopicon

[Registry]
; "Open in Blitz" on a folder ...
Root: HKA; Subkey: "Software\Classes\Directory\shell\Blitz"; ValueType: string; ValueName: ""; ValueData: "Open in Blitz"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\Blitz"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#AppExeName}"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\Blitz\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExeName}"" ""%1"""; Tasks: contextmenu
; ... and on the empty background of an open folder (%V is that folder).
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\Blitz"; ValueType: string; ValueName: ""; ValueData: "Open in Blitz"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\Blitz"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#AppExeName}"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\Blitz\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExeName}"" ""%V"""; Tasks: contextmenu

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

; Settings (%APPDATA%\blitz) and temporary state (%LOCALAPPDATA%\blitz) are
; left in place on uninstall, like install.ps1 / uninstall.ps1 do by default.
