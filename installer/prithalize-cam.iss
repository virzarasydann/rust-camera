; Inno Setup 6 script for Prithalize Cam (Windows x64)
; Build from repo root via:
;   iscc /DMyAppVersion=0.2.0 installer\prithalize-cam.iss

#ifndef MyAppVersion
  #define MyAppVersion "0.2.0"
#endif

[Setup]
AppId={{7A9E4C1B-5D3E-4B8F-9C2A-8F6D1E4B3A29}
AppName=Prithalize Cam
AppVersion={#MyAppVersion}
AppVerName=Prithalize Cam {#MyAppVersion}
AppPublisher=Prithalize
AppPublisherURL=https://prithalize.my.id
AppSupportURL=https://github.com/virzarasydann/rust-camera/issues
DefaultDirName={autopf}\Prithalize Cam
DefaultGroupName=Prithalize Cam
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=PrithalizeCam-Setup-x64
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
UninstallDisplayIcon={app}\prithalize-cam-desktop.exe

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "..\target\release\prithalize-cam-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\photobooth-cam.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Prithalize Cam"; Filename: "{app}\prithalize-cam-desktop.exe"
Name: "{autodesktop}\Prithalize Cam"; Filename: "{app}\prithalize-cam-desktop.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\prithalize-cam-desktop.exe"; Description: "{cm:LaunchProgram,Prithalize Cam}"; Flags: nowait postinstall skipifsilent
