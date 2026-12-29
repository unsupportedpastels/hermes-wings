; Inno Setup 6 per-user installer script for Hermes Wings (Windows 10/11 x64).
;
; Build example (unsigned by default):
;   .\tools\win-build-wings.ps1 -WebAppDir <path-to-dist-webapp>
;   iscc packaging\windows\wings.iss
;
; Optional overrides:
;   /DAppVersion=0.1.0
;   /DStageDir=..\..\target\wings-win
;   /DUninstallScript=..\..\target\wings-win\win-uninstall-wings.ps1
;   /DOutputDir=..\..\target\wings-win-installer
;   /DAppIconFile=..\..\crates\wings-app\resources\windows\wings.ico
;   /DSignToolCmd="signtool $f"

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef StageDir
  #define StageDir "..\..\target\wings-win"
#endif
#ifndef UninstallScript
  #define UninstallScript StageDir + "\win-uninstall-wings.ps1"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\target\wings-win-installer"
#endif
#ifndef AppIconFile
  #define AppIconFile ""
#endif
#ifndef SignToolCmd
  #define SignToolCmd ""
#endif

#define AppName "Hermes Wings"
#define AppPublisher "Nous Research"
#define AppURL "https://hermes-agent.nousresearch.com"
#define AppExeName "hermes-wings.exe"
#define ProtocolScheme "hermes"

[Setup]
AppId={{6EF96F47-2F31-43D2-9262-F1B34311BA05}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}
AppUpdatesURL={#AppURL}
AppCopyright=Copyright (c) 2026 {#AppPublisher}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableDirPage=auto
DisableProgramGroupPage=yes
AllowNoIcons=yes
PrivilegesRequired=lowest
MinVersion=10.0
#if VER >= 0x06030000
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#else
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
#endif
OutputDir={#OutputDir}
OutputBaseFilename=HermesWings-{#AppVersion}-win-x64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\{#AppExeName}
CloseApplications=yes
RestartApplications=no
ChangesAssociations=yes
VersionInfoVersion={#AppVersion}.0
VersionInfoCompany={#AppPublisher}
VersionInfoDescription={#AppName} Setup
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#AppVersion}
VersionInfoCopyright=Copyright (c) 2026 {#AppPublisher}
#if AppIconFile != ""
SetupIconFile={#AppIconFile}
#endif
#if SignToolCmd != ""
SignTool={#SignToolCmd}
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "registerprotocol"; Description: "Register the hermes:// URL protocol handler"; GroupDescription: "Integration:"

[Files]
Source: "{#StageDir}\{#AppExeName}"; DestDir: "{app}"; Flags: ignoreversion
; Unlike a portable build, the installer must include the embedded pages.
Source: "{#StageDir}\dist-webapp\index.html"; DestDir: "{app}\dist-webapp"; Flags: ignoreversion
Source: "{#StageDir}\dist-webapp\*"; Excludes: "\index.html"; DestDir: "{app}\dist-webapp"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#StageDir}\fonts\*"; DestDir: "{app}\fonts"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#UninstallScript}"; DestDir: "{app}"; DestName: "win-uninstall-wings.ps1"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Registry]
; Register hermes:// under HKCU for the current user.
; Do not add uninsdeletekey here: CurUninstallStepChanged removes the key only
; if shell\open\command still points to this installed executable.
Root: HKCU; Subkey: "Software\Classes\{#ProtocolScheme}"; ValueType: string; ValueName: ""; ValueData: "URL:Hermes Wings Protocol"; Tasks: registerprotocol; Check: ShouldRegisterProtocol
Root: HKCU; Subkey: "Software\Classes\{#ProtocolScheme}"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Tasks: registerprotocol; Check: ShouldRegisterProtocol
Root: HKCU; Subkey: "Software\Classes\{#ProtocolScheme}\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExeName}"",0"; Tasks: registerprotocol; Check: ShouldRegisterProtocol
Root: HKCU; Subkey: "Software\Classes\{#ProtocolScheme}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExeName}"" ""%1"""; Tasks: registerprotocol; Check: ShouldRegisterProtocol

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[Code]
const
  WebView2ClientGuid = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  WebView2DownloadUrl = 'https://developer.microsoft.com/en-us/microsoft-edge/webview2/';
  ProtocolRegKey = 'Software\Classes\hermes';
  ProtocolCommandRegKey = 'Software\Classes\hermes\shell\open\command';

function ShouldRegisterProtocol: Boolean;
begin
  Result := GetEnv('HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION') <> '1';
end;

function HasValidWebView2Version(const RootKey: Integer; const SubKey: String): Boolean;
var
  Version: String;
begin
  Result := False;
  if RegQueryStringValue(RootKey, SubKey, 'pv', Version) then
  begin
    Version := Trim(Version);
    Result := (Version <> '') and (Version <> '0.0.0.0');
  end;
end;

function IsWebView2Installed: Boolean;
var
  MachineSubKey: String;
  UserSubKey: String;
begin
  MachineSubKey := 'SOFTWARE\Microsoft\EdgeUpdate\Clients\' + WebView2ClientGuid;
  UserSubKey := 'Software\Microsoft\EdgeUpdate\Clients\' + WebView2ClientGuid;
  Result :=
    HasValidWebView2Version(HKLM32, MachineSubKey) or
    (IsWin64 and HasValidWebView2Version(HKLM64, MachineSubKey)) or
    HasValidWebView2Version(HKCU, UserSubKey);
end;

function InitializeSetup: Boolean;
var
  ErrorCode: Integer;
  Notice: String;
begin
  Result := True;
  if not IsWebView2Installed then
  begin
    Log('Microsoft Edge WebView2 Runtime (' + WebView2ClientGuid + ') was not detected.');
    Notice :=
      'Microsoft Edge WebView2 Runtime (Evergreen) was not detected on this computer.' + #13#10#13#10 +
      'Hermes Wings uses WebView2 for secondary screens such as Settings and Marketplace.' + #13#10 +
      'Download page: ' + WebView2DownloadUrl + #13#10#13#10 +
      'Would you like to open the WebView2 download page now? ' +
      'You can continue installing Hermes Wings either way.';
    if SuppressibleMsgBox(Notice, mbInformation, MB_YESNO, IDNO) = IDYES then
    begin
      if not ShellExec('open', WebView2DownloadUrl, '', '', SW_SHOWNORMAL, ewNoWait, ErrorCode) then
        Log('Failed to open WebView2 download page (error ' + IntToStr(ErrorCode) + ').');
    end;
  end;
end;

function ExtractCommandExe(const CommandLine: String): String;
var
  Trimmed: String;
  CloseQuote: Integer;
  SpacePos: Integer;
begin
  Result := '';
  Trimmed := Trim(CommandLine);
  if Trimmed = '' then
    Exit;
  if Trimmed[1] = '"' then
  begin
    Delete(Trimmed, 1, 1);
    CloseQuote := Pos('"', Trimmed);
    if CloseQuote > 1 then
      Result := Copy(Trimmed, 1, CloseQuote - 1);
  end
  else
  begin
    SpacePos := Pos(' ', Trimmed);
    if SpacePos > 0 then
      Result := Copy(Trimmed, 1, SpacePos - 1)
    else
      Result := Trimmed;
  end;
end;

procedure RemoveOwnedProtocolHandler;
var
  RegisteredCommand: String;
  RegisteredExe: String;
  InstalledExe: String;
begin
  if not ShouldRegisterProtocol then
    Exit;
  if not RegQueryStringValue(HKCU, ProtocolCommandRegKey, '', RegisteredCommand) then
    Exit;
  RegisteredExe := ExtractCommandExe(RegisteredCommand);
  StringChange(RegisteredExe, '/', '\');
  InstalledExe := ExpandConstant('{app}\{#AppExeName}');
  if (RegisteredExe <> '') and (CompareText(RegisteredExe, InstalledExe) = 0) then
  begin
    if RegDeleteKeyIncludingSubkeys(HKCU, ProtocolRegKey) then
      Log('Removed HKCU\' + ProtocolRegKey + ' protocol registration.')
    else
      Log('Failed to remove HKCU\' + ProtocolRegKey + ' protocol registration.');
  end
  else
    Log('Keeping HKCU\' + ProtocolRegKey + ' because it points to another handler.');
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RemoveOwnedProtocolHandler;
end;
