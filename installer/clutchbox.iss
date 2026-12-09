; ClutchBox Windows Installer (Inno Setup 6)
; CI overrides supported via ISCC flags, e.g.:
;   iscc /DAppVersion=1.0.0 /DDistDir=..\dist\windows-x86_64 /DIconFile=..\apps\clutchbox-viewer\src-tauri\icons\icon.ico /DOutputDir=..\dist\installer installer\clutchbox.iss

#ifndef AppVersion
  #define AppVersion "0.2.2"
#endif
#ifndef DistDir
  #define DistDir "..\dist\windows-x86_64"
#endif
#ifndef IconFile
  #define IconFile "..\apps\clutchbox-viewer\src-tauri\icons\icon.ico"
#endif
#ifndef OutputDir
  #define OutputDir "..\dist\installer"
#endif

[Setup]
AppId={{9F4E2A7C-6B18-4D92-A31C-8E51B7F204D1}
AppName=ClutchBox
AppVersion={#AppVersion}
AppPublisher=ClutchBox
DefaultDirName={autopf}\ClutchBox
PrivilegesRequired=lowest
DefaultGroupName=ClutchBox
OutputDir={#OutputDir}
OutputBaseFilename=ClutchBox-Setup-{#AppVersion}-x86_64
SetupIconFile={#IconFile}
UninstallDisplayIcon={app}\clutchbox-viewer.exe
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "turkish"; MessagesFile: "compiler:Languages\Turkish.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut for ClutchBox Viewer"; GroupDescription: "Additional icons:"
Name: "autostart"; Description: "Start ClutchBox background daemon automatically with Windows"; GroupDescription: "Startup & integration:"
Name: "cs2gsi"; Description: "Automatically configure CS2 Game State Integration"; GroupDescription: "Startup & integration:"

[Files]
Source: "{#DistDir}\clutchbox-daemon.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DistDir}\clutchbox-viewer.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DistDir}\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DistDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\ClutchBox"; Filename: "{app}\clutchbox-daemon.exe"; WorkingDir: "{app}"; IconFilename: "{app}\clutchbox-viewer.exe"
Name: "{group}\ClutchBox Viewer"; Filename: "{app}\clutchbox-viewer.exe"; WorkingDir: "{app}"
Name: "{group}\ClutchBox Diagnostics"; Filename: "cmd.exe"; Parameters: "/k """"{app}\clutchbox-daemon.exe"" --diagnose"""; WorkingDir: "{app}"; IconFilename: "{app}\clutchbox-viewer.exe"
Name: "{group}\ClutchBox 10s Record Test"; Filename: "cmd.exe"; Parameters: "/k """"{app}\clutchbox-daemon.exe"" --record-test 10 --scaling stretch"""; WorkingDir: "{app}"; IconFilename: "{app}\clutchbox-viewer.exe"
Name: "{group}\Uninstall ClutchBox"; Filename: "{uninstallexe}"
Name: "{autodesktop}\ClutchBox Viewer"; Filename: "{app}\clutchbox-viewer.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "ClutchBox"; ValueData: """{app}\clutchbox-daemon.exe"""; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\clutchbox-daemon.exe"; Parameters: "--install-gsi"; WorkingDir: "{app}"; Flags: runhidden; Tasks: cs2gsi; StatusMsg: "Configuring CS2 Game State Integration..."
Filename: "{app}\clutchbox-daemon.exe"; Description: "Launch ClutchBox background daemon"; WorkingDir: "{app}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\clutchbox-viewer.exe"; Description: "Launch ClutchBox Viewer"; WorkingDir: "{app}"; Flags: nowait postinstall skipifsilent

[Code]
procedure StopClutchBoxProcesses;
var
  ResultCode: Integer;
  KilledAny: Boolean;
begin
  KilledAny := False;
  if Exec('taskkill.exe', '/F /T /IM clutchbox-daemon.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
  begin
    if ResultCode = 0 then
      KilledAny := True;
  end;
  if Exec('taskkill.exe', '/F /T /IM clutchbox-viewer.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
  begin
    if ResultCode = 0 then
      KilledAny := True;
  end;
  if KilledAny then
    Sleep(250);
end;

function IsWebView2Installed: Boolean;
var
  Version: String;
begin
  Result := False;
  if RegQueryStringValue(HKLM32, 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) and (Version <> '') then
    Result := True
  else if RegQueryStringValue(HKLM64, 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) and (Version <> '') then
    Result := True
  else if RegQueryStringValue(HKCU, 'Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) and (Version <> '') then
    Result := True;
end;

function InitializeSetup(): Boolean;
begin
  if not IsWebView2Installed then
  begin
    SuppressibleMsgBox(
      'Microsoft Edge WebView2 Runtime was not detected on this system.' + #13#10 + #13#10 +
      'ClutchBox Viewer requires WebView2 Runtime to display its interface (pre-installed on Windows 11, optional on Windows 10).' + #13#10 + #13#10 +
      'Installation will continue normally. If ClutchBox Viewer fails to open, please install the Evergreen Standalone Installer from:' + #13#10 +
      'https://developer.microsoft.com/en-us/microsoft-edge/webview2/',
      mbInformation, MB_OK, IDOK
    );
  end;
  Result := True;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopClutchBoxProcesses;
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  StopClutchBoxProcesses;
  Result := True;
end;
