; DozeWall Windows 安装向导脚本（Inno Setup 6，免管理员权限安装到当前用户目录）

#ifndef AppVersion
  #define AppVersion "0.5.0"
#endif

#ifndef DistDir
  #define DistDir "..\dist\dozewall-windows-x86_64"
#endif

#ifndef OutputDir
  #define OutputDir "..\dist"
#endif

[Setup]
AppId={{7D9B4A1E-42C6-4E91-9A3B-5C8120D02E01}
AppName=DozeWall
AppVersion={#AppVersion}
AppVerName=DozeWall {#AppVersion}
AppPublisher=DozeWall Open Source
AppPublisherURL=https://github.com/lufe12138/dozewall
AppSupportURL=https://github.com/lufe12138/dozewall/issues
AppUpdatesURL=https://github.com/lufe12138/dozewall/releases
DefaultDirName={autopf}\DozeWall
DefaultGroupName=DozeWall
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename=DozeWall-Setup-x86_64
SetupIconFile=..\apps\dozewall-ui\assets\dozewall.ico
UninstallDisplayIcon={app}\dozewall-ui.exe
UninstallDisplayName=DozeWall 轻量动态壁纸
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
CloseApplicationsFilter=*.exe
RestartApplications=no

[Languages]
Name: "default"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式（DozeWall 管理中心）"; GroupDescription: "附加选项:"
Name: "autostart"; Description: "登录 Windows 时静默自启后台守护（约 1.7 MB，不弹出管理窗口）"; GroupDescription: "附加选项:"

[Files]
Source: "{#DistDir}\dozewalld.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DistDir}\dozewall-ui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DistDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DistDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DistDir}\docs\*"; DestDir: "{app}\docs"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\DozeWall"; Filename: "{app}\dozewall-ui.exe"; Comment: "打开 DozeWall 轻量动态壁纸管理中心"
Name: "{autodesktop}\DozeWall"; Filename: "{app}\dozewall-ui.exe"; Tasks: desktopicon; Comment: "打开 DozeWall 轻量动态壁纸管理中心"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "DozeWall"; ValueData: """{app}\dozewalld.exe"" --restore"; Tasks: autostart; Flags: uninsdeletevalue

[Run]
Filename: "{app}\dozewall-ui.exe"; Description: "立即启动 DozeWall 管理中心"; Flags: nowait postinstall skipifsilent
Filename: "{app}\dozewalld.exe"; Parameters: "--restore"; Flags: nowait skipifnotsilent
Filename: "{app}\dozewall-ui.exe"; Flags: nowait skipifnotsilent; Check: ShouldReopenUiAfterSilentUpdate

[Code]
function ShouldReopenUiAfterSilentUpdate(): Boolean;
var
  I: Integer;
begin
  Result := True;
  for I := 1 to ParamCount do
  begin
    if CompareText(ParamStr(I), '/verysilent') = 0 then
    begin
      Result := False;
      Break;
    end;
  end;
end;

procedure StopRunningDozeWall();
var
  ResultCode: Integer;
  DaemonExe: String;
begin
  { 先通过 --shutdown 通知后台优雅恢复原壁纸与隐藏的桌面图标，再兜底强杀残留进程 }
  DaemonExe := ExpandConstant('{app}\dozewalld.exe');
  if FileExists(DaemonExe) then
  begin
    Exec(DaemonExe, '--shutdown', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Sleep(200);
  end;
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM dozewall-ui.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM dozewalld.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(250);
end;

function IsWebView2Installed(): Boolean;
var
  Ver: String;
begin
  Result :=
    (RegQueryStringValue(HKLM64, 'SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Ver) and (Ver <> '') and (Ver <> '0.0.0.0')) or
    (RegQueryStringValue(HKLM32, 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Ver) and (Ver <> '') and (Ver <> '0.0.0.0')) or
    (RegQueryStringValue(HKCU, 'Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Ver) and (Ver <> '') and (Ver <> '0.0.0.0'));
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopRunningDozeWall();
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ErrCode: Integer;
begin
  if (CurStep = ssPostInstall) and (not WizardSilent) and (not IsWebView2Installed()) then
  begin
    if MsgBox(
      '检测到当前系统尚未安装 Microsoft Edge WebView2 运行时（DozeWall 管理界面需要它才能显示窗口）。' + #13#10 +
      '是否立即打开微软官方下载页面安装 WebView2？',
      mbInformation,
      MB_YESNO
    ) = IDYES then
    begin
      ShellExec('open', 'https://developer.microsoft.com/microsoft-edge/webview2/', '', '', SW_SHOWNORMAL, ewNoWait, ErrCode);
    end;
  end;
end;

function InitializeUninstall(): Boolean;
begin
  StopRunningDozeWall();
  RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'DozeWall');
  Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ResultCode: Integer;
  DataDir: String;
begin
  if (CurUninstallStep = usPostUninstall) and (not UninstallSilent) then
  begin
    DataDir := ExpandConstant('{userappdata}\DozeWall');
    if DirExists(DataDir) then
    begin
      if MsgBox(
        '是否同时删除 DozeWall 的配置文件、缩略图缓存、已保存凭据与默认壁纸库？' + #13#10 +
        '（数据目录：' + DataDir + '；您自定义的外部壁纸文件夹不会被删除）',
        mbConfirmation,
        MB_YESNO or MB_DEFBUTTON2
      ) = IDYES then
      begin
        DelTree(DataDir, True, True, True);
        Exec(ExpandConstant('{sys}\cmdkey.exe'), '/delete:DozeWall:WebDAV', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
      end;
    end;
  end;
end;
