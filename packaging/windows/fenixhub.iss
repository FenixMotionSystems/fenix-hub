; Instalador de Fenix Hub para Windows, con Inno Setup 6.
;   ISCC.exe /DVersion=0.4.2 /DExe=C:\ruta\fenix-hub.exe packaging\windows\fenixhub.iss
; Se instala para el usuario, sin administrador, y encima de la versión que haya.

#ifndef Version
  #error Falta /DVersion=x.y.z
#endif
#ifndef Exe
  #define Exe "..\..\target\release\fenix-hub.exe"
#endif

[Setup]
AppId={{A29AC513-1760-4892-BE89-67A4FFEA8955}
AppName=FenixHub
AppVersion={#Version}
AppPublisher=Fenix Motion Systems
AppPublisherURL=https://github.com/FenixMotionSystems/fenix-hub
VersionInfoVersion={#Version}
DefaultDirName={localappdata}\Programs\FenixHub
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
LicenseFile=..\..\LICENSE
SetupIconFile=..\..\src-tauri\icons\icon.ico
UninstallDisplayIcon={app}\fenix-hub.exe
UninstallFilesDir={app}\uninstall
OutputDir=..\release-output
OutputBaseFilename=FenixHub_{#Version}_x64-Setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
; La app vive en la bandeja y no se cierra al pedírselo: la cierra StopHub.
CloseApplications=no

[Languages]
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[InstallDelete]
; Restos del instalador anterior.
Type: files; Name: "{app}\unins000.exe"
Type: files; Name: "{app}\.installer-state.json"

[Files]
Source: "{#Exe}"; DestDir: "{app}"; DestName: "fenix-hub.exe"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\FenixHub\FenixHub"; Filename: "{app}\fenix-hub.exe"
Name: "{userdesktop}\FenixHub"; Filename: "{app}\fenix-hub.exe"; Tasks: desktopicon

[Registry]
; La entrada del instalador anterior: si no, saldría dos veces en «Aplicaciones instaladas».
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Uninstall\fenixhub"; Flags: deletekey

[Run]
Filename: "{app}\fenix-hub.exe"; Description: "{cm:LaunchProgram,FenixHub}"; Flags: nowait postinstall skipifsilent

[Code]
procedure StopHub;
var
  Code: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM fenix-hub.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
  // Windows tarda un momento en soltar el archivo.
  if Code = 0 then
    Sleep(800);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopHub;
  Result := '';
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
begin
  if Step = usUninstall then
    StopHub;
end;
