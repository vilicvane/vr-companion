; VR Companion — Windows Installer (Inno Setup 6)
; Per-user installation by default (zero UAC required); administrator elevation
; is requested only on demand inside the app when enabling Touchscreen Guard.

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef ArchSlug
  #define ArchSlug "windows-x64"
#endif
#ifndef ArchMode
  #define ArchMode "x64compatible"
#endif
#ifndef BinaryPath
  #define BinaryPath "..\target\release\vr-companion.exe"
#endif
#ifndef OutputDir
  #define OutputDir "..\release-assets"
#endif

[Setup]
AppId={{8E9E7A26-4D1B-4C7A-9E3E-71D0B4F3C8A2}}
AppName=VR Companion
AppVersion={#AppVersion}
AppPublisher=vilicvane
AppPublisherURL=https://github.com/vilicvane/vr-companion
AppSupportURL=https://github.com/vilicvane/vr-companion/issues
DefaultDirName={autopf}\VR Companion
DefaultGroupName=VR Companion
PrivilegesRequired=lowest
ArchitecturesAllowed={#ArchMode}
ArchitecturesInstallIn64BitMode={#ArchMode}
DisableProgramGroupPage=yes
SetupIconFile=..\assets\app.ico
UninstallDisplayIcon={app}\vr-companion.exe
UninstallDisplayName=VR Companion
OutputDir={#OutputDir}
OutputBaseFilename=vr-companion-{#ArchSlug}-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
CloseApplicationsFilter=vr-companion.exe
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "autostart"; Description: "Start VR Companion automatically when signing in to Windows"; GroupDescription: "Additional options:"

[Files]
Source: "{#BinaryPath}"; DestDir: "{app}"; DestName: "vr-companion.exe"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\VR Companion"; Filename: "{app}\vr-companion.exe"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "VRCompanion"; ValueData: """{app}\vr-companion.exe"""; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\vr-companion.exe"; Parameters: "--replace --open-settings"; Description: "Launch VR Companion"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\vr-companion.exe"; Parameters: "--cleanup"; Flags: runhidden; RunOnceId: "VRCompanionCleanup"

[Code]
const
  WM_CLOSE = $0010;
  WM_APP_REQUEST_EXIT = $8035;

function CloseRunningTrayInstance(): Boolean;
var
  Wnd: HWND;
  Attempts: Integer;
begin
  Result := True;
  Wnd := FindWindowByClassName('VRCompanionControllerWindow');
  if Wnd = 0 then
    Exit;

  // Send the UIPI-allowed exit message first so this standard-privilege
  // installer can cleanly close an elevated Administrator instance, plus
  // WM_CLOSE as fallback for older builds.
  PostMessage(Wnd, WM_APP_REQUEST_EXIT, 0, 0);
  PostMessage(Wnd, WM_CLOSE, 0, 0);
  for Attempts := 1 to 40 do
  begin
    Sleep(100);
    if FindWindowByClassName('VRCompanionControllerWindow') = 0 then
    begin
      // Allow the exiting process a brief moment to release its executable handle.
      Sleep(250);
      Exit;
    end;
  end;
  Result := False;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  // Close any running (including elevated) tray instance right as the user
  // confirms Install, before wpPreparing / Restart Manager probes locked files.
  if CurPageID = wpReady then
    CloseRunningTrayInstance();
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if not CloseRunningTrayInstance() then
    Result := 'VR Companion is currently running (possibly as administrator from an older build). Please exit it from the system tray and retry installation.';
end;

function InitializeUninstall(): Boolean;
begin
  Result := True;
  if not CloseRunningTrayInstance() then
  begin
    MsgBox('VR Companion is currently running (possibly as administrator from an older build). Please exit it from the system tray before uninstalling.', mbError, MB_OK);
    Result := False;
  end;
end;
