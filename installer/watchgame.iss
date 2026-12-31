#ifndef MyAppVersion
  #define MyAppVersion "1.0.0-beta"
#endif

#ifndef MyNumericVersion
  #define MyNumericVersion "1.0.0.0"
#endif

#ifndef SourceDir
  #define SourceDir "..\dist\watchgame-install"
#endif

#ifndef OutputDir
  #define OutputDir "..\dist"
#endif

#ifndef OutputBaseFilename
  #define OutputBaseFilename "WatchGame-Setup-v" + MyAppVersion + "-windows-x64"
#endif

[Setup]
AppId={{B5D7698E-9687-4818-A262-E46DE1BEC172}
AppName=WatchGame
AppVersion={#MyAppVersion}
AppVerName=WatchGame {#MyAppVersion}
AppPublisher=CnRuQi
DefaultDirName={autopf}\WatchGame
DefaultGroupName=WatchGame
DisableProgramGroupPage=yes
AllowNoIcons=yes
LicenseFile=..\LICENSE
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
SetupIconFile=..\assets\app.ico
UninstallDisplayIcon={app}\WatchGame.exe
UninstallDisplayName=WatchGame 游戏硬件与帧率监控
VersionInfoVersion={#MyNumericVersion}
VersionInfoProductName=WatchGame
VersionInfoDescription=WatchGame 游戏硬件与帧率监控安装程序
VersionInfoCompany=CnRuQi
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog commandline
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ShowLanguageDialog=no
AppMutex=Local\WatchGame_SingleInstance_v1
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "chinesesimplified"; MessagesFile: "ChineseSimplified.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "autostart"; Description: "开机自动启动 WatchGame（后台托盘待机）"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\WatchGame.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\modules\*"; DestDir: "{app}\modules"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#SourceDir}\*"; DestDir: "{app}"; Excludes: "WatchGame.exe,modules\*,portable.flag,data\*,config\*,logs\*"; Flags: ignoreversion recursesubdirs createallsubdirs skipifsourcedoesntexist

[UninstallDelete]
Type: filesandordirs; Name: "{app}\modules"

[Icons]
Name: "{autoprograms}\WatchGame"; Filename: "{app}\WatchGame.exe"
Name: "{autodesktop}\WatchGame"; Filename: "{app}\WatchGame.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "WatchGame"; ValueData: """{app}\WatchGame.exe"" --minimized"; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\WatchGame.exe"; Description: "{cm:LaunchProgram,WatchGame}"; Flags: nowait postinstall skipifsilent

[Code]
function InitializeSetup(): Boolean;
var
  ResultCode: Integer;
begin
  // 安装前自动结束旧版 WatchGame（含托盘常驻与 UI 子进程），防止单实例互斥锁阻断升级。
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM WatchGame.exe /T', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(300);
  Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  LocalDataDir: string;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'WatchGame');

    if not UninstallSilent then
    begin
      LocalDataDir := ExpandConstant('{localappdata}\WatchGame');
      if DirExists(LocalDataDir) then
      begin
        if MsgBox('是否同时清理 WatchGame 的本地数据（配置、历史记录数据库与日志）？' + #13#10 +
                  LocalDataDir + #13#10 +
                  '（选择“否”将保留这些数据，便于日后重新安装时继续使用。）',
                  mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
        begin
          DelTree(LocalDataDir, True, True, True);
        end;
      end;
    end;
  end;
end;
