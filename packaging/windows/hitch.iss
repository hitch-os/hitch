; Inno Setup installer script for Hitch (Windows x64).
; Built in CI with: iscc /DAppVersion=0.1.0-rc.1 /DSourceDir=..\..\dist\hitch-windows-x64 packaging\windows\hitch.iss

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\dist\hitch-windows-x64"
#endif

[Setup]
AppId={{8E9B7D4C-4B61-4C7A-9F3E-1C6F8F5B2D4E}
AppName=Hitch
AppVersion={#AppVersion}
AppVerName=Hitch {#AppVersion}
AppPublisher=The Hitch Authors
AppPublisherURL=https://github.com/hitch-os/hitch
AppSupportURL=https://github.com/hitch-os/hitch/issues
DefaultDirName={autopf}\Hitch
DefaultGroupName=Hitch
DisableProgramGroupPage=yes
LicenseFile=..\..\LICENSE
OutputDir=..\..\dist
OutputBaseFilename=Hitch-{#AppVersion}-Setup
SetupIconFile=..\..\assets\brand\icon\hitch.ico
UninstallDisplayIcon={app}\hitch-os.exe
Compression=lzma2/normal
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
CloseApplications=yes
RestartApplications=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Hitch"; Filename: "{app}\hitch-os.exe"
Name: "{autodesktop}\Hitch"; Filename: "{app}\hitch-os.exe"; Tasks: desktopicon

[UninstallDelete]
; Offline copies of the builder VM's parts (Alpine and its packages), made by the app.
Type: filesandordirs; Name: "{app}\offline"
; Update downloads, kept only while an update is under way.
Type: filesandordirs; Name: "{app}\updates"

[Run]
Filename: "{app}\hitch-os.exe"; Description: "{cm:LaunchProgram,Hitch}"; Flags: nowait postinstall skipifsilent runasoriginaluser
Filename: "{app}\hitch-os.exe"; Flags: nowait skipifnotsilent runasoriginaluser; Check: ShouldRelaunch

[Code]
function ShouldRelaunch: Boolean;
begin
  Result := ExpandConstant('{param:relaunch|0}') = '1';
end;
