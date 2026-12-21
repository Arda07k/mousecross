; MouseCross Inno Setup script.
; Built by scripts\package.ps1 — do not run against a missing dist\staging folder.

#define MyAppName "MouseCross"
#define MyAppVersion "0.4.32"
#define MyAppPublisher "MouseCross"
#define MyAppURL "https://github.com/Arda07k/mousecross"
#define MyAppExeName "mousecross.exe"

[Setup]
AppId={{8F3C9A21-6B47-4E0D-9C5A-MOUSECROSS001}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=MouseCross-Setup
SetupIconFile=..\dist\staging\app.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=force
RestartApplications=no
AppMutex=Local\MouseCross.SingleInstance
MinVersion=10.0
LicenseFile=LICENSE.txt

[Languages]
Name: "turkish"; MessagesFile: "compiler:Languages\Turkish.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: checkedonce
Name: "autostart"; Description: "Windows açılışında başlat"; GroupDescription: "Başlangıç"; Flags: checkedonce

[Files]
Source: "..\dist\staging\mousecross.exe"; DestDir: "{app}"; Flags: ignoreversion restartreplace

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Parameters: "run"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Parameters: "run"; Tasks: desktopicon

[Run]
; runascurrentuser = same (elevated) token as Setup. Without it, postinstall
; launches as the unelevated user and CreateProcess fails with error 740.
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""MouseCross"" dir=in action=allow program=""{app}\{#MyAppExeName}"" enable=yes profile=any"; Flags: runhidden runascurrentuser; StatusMsg: "Güvenlik duvarı ayarlanıyor…"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""MouseCross iPhone"" dir=in action=allow protocol=TCP localport=24951 enable=yes profile=any"; Flags: runhidden runascurrentuser; StatusMsg: "iPhone portu açılıyor…"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""MouseCross Wi-Fi"" dir=in action=allow protocol=UDP localport=24901 enable=yes profile=any"; Flags: runhidden runascurrentuser; StatusMsg: "Wi-Fi keşif portu açılıyor…"
Filename: "{app}\{#MyAppExeName}"; Parameters: "run --setup"; Description: "{cm:LaunchProgram,{#MyAppName}}"; Flags: nowait postinstall skipifsilent runascurrentuser

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "MouseCross"; ValueData: """{app}\{#MyAppExeName}"" run --autostart"; Flags: uninsdeletevalue; Tasks: autostart
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "MouseCross"; Flags: deletevalue; Tasks: not autostart

[UninstallRun]
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""MouseCross"""; Flags: runhidden; RunOnceId: "MouseCrossFw"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""MouseCross iPhone"""; Flags: runhidden; RunOnceId: "MouseCrossFwPhone"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""MouseCross Wi-Fi"""; Flags: runhidden; RunOnceId: "MouseCrossFwWifi"
Filename: "{app}\{#MyAppExeName}"; Parameters: "uninstall --keep-config --keep-files"; RunOnceId: "MouseCrossCleanup"; Flags: runhidden runascurrentuser

[UninstallDelete]
Type: filesandordirs; Name: "{app}"

[Code]
function InitializeSetup(): Boolean;
begin
  Result := True;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
  Excl: String;
begin
  { Running mousecross.exe locks Program Files copy — Inno cannot replace it. }
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM mousecross.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(800);
  { Keyboard hooks look like persistence to Defender ML. Allow our own folder. }
  Excl := ExpandConstant('{app}');
  Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -ExecutionPolicy Bypass -Command "Add-MpPreference -ExclusionPath ''' + Excl + '''"',
    '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := '';
end;
