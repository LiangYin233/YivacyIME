#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\artifacts"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\artifacts"
#endif

[Setup]
AppId={{81071AD1-BCF4-4EE4-A598-93CC8954DC01}
AppName=Yivacy IME 字在输入法
AppVersion={#AppVersion}
AppPublisher=Yivacy IME
DefaultDirName={autopf}\YivacyIME
DefaultGroupName=Yivacy IME
DisableProgramGroupPage=yes
UsePreviousTasks=no
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
CloseApplications=yes
CloseApplicationsFilter=*.exe
RestartApplications=no
SetupIconFile=..\..\assets\logo.ico
UninstallDisplayIcon={app}\assets\logo.ico
UninstallDisplayName=Yivacy IME 字在输入法
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ShowLanguageDialog=no
OutputDir={#OutputDir}
OutputBaseFilename=YivacyIME-Setup-{#AppVersion}

[Languages]
Name: "chinesesimplified"; MessagesFile: "ChineseSimplified.isl"

[Tasks]
Name: "cleardata"; Description: "清空现有用户数据并重新初始化"; Flags: unchecked

[Files]
Source: "{#SourceDir}\yivacy-server.exe"; DestDir: "{app}"; BeforeInstall: RenameLockedTarget; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\yivacy-ui.exe"; DestDir: "{app}"; BeforeInstall: RenameLockedTarget; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\yivacy_tsf.dll"; DestDir: "{app}"; BeforeInstall: RenameLockedTarget; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\yivacy_tsf_x86.dll"; DestDir: "{app}"; BeforeInstall: RenameLockedTarget; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\onnxruntime.dll"; DestDir: "{app}"; BeforeInstall: RenameLockedTarget; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\manifest.json"; DestDir: "{app}"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\logo.ico"; DestDir: "{app}\assets"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\yivacy-zh.ico"; DestDir: "{app}\assets"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\yivacy-en.ico"; DestDir: "{app}\assets"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\extensions\emoji.json"; DestDir: "{app}\assets\extensions"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\extensions\symbol.json"; DestDir: "{app}\assets\extensions"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\extensions\LICENSES"; DestDir: "{app}\assets\extensions"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\reranker\yivacyime_lm_v6.int8.onnx"; DestDir: "{app}\assets\reranker"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\reranker\tokenizer.json"; DestDir: "{app}\assets\reranker"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\reranker\reranker.json"; DestDir: "{app}\assets\reranker"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\reranker\LICENSES"; DestDir: "{app}\assets\reranker"; Flags: ignoreversion uninsrestartdelete

[InstallDelete]
Type: files; Name: "{app}\yivacy.exe"

[Icons]
Name: "{autoprograms}\Yivacy IME 设置"; Filename: "{app}\yivacy-ui.exe"; Parameters: "--settings"; IconFilename: "{app}\assets\logo.ico"

[UninstallDelete]
Type: filesandordirs; Name: "{app}\.yivacy-pending-delete"

[Code]
const
  MOVEFILE_DELAY_UNTIL_REBOOT = 4;

var
  InstallFailed: Boolean;

function MoveFileExW(lpExistingFileName: string; lpNewFileName: Integer; dwFlags: DWORD): BOOL;
  external 'MoveFileExW@kernel32.dll stdcall';

procedure RunChecked(Step, ProgramPath, Params: string; OriginalUser: Boolean);
var
  Started: Boolean;
  Code: Integer;
begin
  if not IsUninstaller then
    WizardForm.StatusLabel.Caption := '正在' + Step + '...';
  Log(Step + ': ' + ProgramPath + ' ' + Params);
  if OriginalUser then
    Started := ExecAsOriginalUser(ProgramPath, Params, '', SW_HIDE, ewWaitUntilTerminated, Code)
  else
    Started := Exec(ProgramPath, Params, '', SW_HIDE, ewWaitUntilTerminated, Code);
  if not Started then
    RaiseException(Format('%s失败，无法启动 %s（%d）：%s', [Step, ProgramPath, Code, SysErrorMessage(Code)]));
  if Code <> 0 then
    RaiseException(Format('%s失败，退出码 %d。', [Step, Code]));
end;

procedure StopAndUnregister(Dir: string);
begin
  RunChecked('停止输入法服务', Dir + '\yivacy-ui.exe', '--stop-runtime "' + ExpandConstant('{app}') + '"', False);
  RunChecked('注销输入法组件', ExpandConstant('{sys}\regsvr32.exe'), '/s /u "' + Dir + '\yivacy_tsf.dll"', False);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  try
    ExtractTemporaryFile('yivacy-ui.exe');
    ExtractTemporaryFile('yivacy_tsf.dll');
    StopAndUnregister(ExpandConstant('{tmp}'));
  except
    Result := GetExceptionMessage;
  end;
end;

procedure ConfigureInstallation;
var
  UiPath, RegSvr, Dll, InitArgs: string;
begin
  UiPath := ExpandConstant('{app}\yivacy-ui.exe');
  RegSvr := ExpandConstant('{sys}\regsvr32.exe');
  Dll := ExpandConstant('"{app}\yivacy_tsf.dll"');
  InitArgs := '--init-data';
  if WizardIsTaskSelected('cleardata') then
    InitArgs := InitArgs + ' --clear';

  RunChecked('配置应用沙盒访问权限', ExpandConstant('{sys}\icacls.exe'),
    ExpandConstant('"{app}" /grant "*S-1-15-2-1:(OI)(CI)(RX)" /grant "*S-1-15-2-2:(OI)(CI)(RX)" /T /Q'), False);
  RunChecked('注册输入法组件', RegSvr, '/s ' + Dll, False);
  RunChecked('初始化用户数据与词典', UiPath, InitArgs, True);
  RunChecked('启用输入法', RegSvr, '/s /n /i ' + Dll, True);
  RunChecked('刷新系统输入服务', UiPath, '--refresh-runtime', True);
  RunChecked('启动并校验输入法服务', UiPath, '--verify-runtime', True);
end;

function PendingDeleteDir: string;
begin
  Result := ExpandConstant('{app}\.yivacy-pending-delete');
end;

procedure SweepMatchingFiles(DirPath: string; Pattern: string);
var
  FindRec: TFindRec;
begin
  if not FindFirst(DirPath + '\' + Pattern, FindRec) then
    Exit;
  try
    repeat
      if (FindRec.Name <> '.') and (FindRec.Name <> '..') and
         ((FindRec.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0) then
        DeleteFile(DirPath + '\' + FindRec.Name);
    until not FindNext(FindRec);
  finally
    FindClose(FindRec);
  end;
end;

procedure SweepPendingInstallArtifacts;
var
  AppDir: string;
  PendingDir: string;
begin
  AppDir := ExpandConstant('{app}');
  PendingDir := PendingDeleteDir;
  SweepMatchingFiles(PendingDir, '*');
  RemoveDir(PendingDir);
  SweepMatchingFiles(AppDir, 'is-*.tmp');
end;

function BuildBackupPath(PendingDir: string; TargetPath: string): string;
var
  BaseName: string;
  Stamp: string;
  Counter: Integer;
  Candidate: string;
begin
  BaseName := ExtractFileName(TargetPath);
  Stamp := GetDateTimeString('yyyymmddhhnnss', #0, #0);
  Counter := 0;
  repeat
    Candidate := PendingDir + '\' + BaseName + '.' + Stamp + '.' + IntToStr(Counter) + '.old';
    Counter := Counter + 1;
  until not FileExists(Candidate);
  Result := Candidate;
end;

procedure RenameLockedTarget;
var
  TargetPath: string;
  PendingDir: string;
  BackupPath: string;
begin
  TargetPath := ExpandConstant(CurrentFileName);
  if not FileExists(TargetPath) then
    Exit;
  PendingDir := PendingDeleteDir;
  if not ForceDirectories(PendingDir) then
  begin
    Log('RenameLockedTarget: ForceDirectories failed for ' + PendingDir);
    Exit;
  end;
  BackupPath := BuildBackupPath(PendingDir, TargetPath);
  if not RenameFile(TargetPath, BackupPath) then
  begin
    Log('RenameLockedTarget: RenameFile failed for ' + TargetPath);
    Exit;
  end;
  if DeleteFile(BackupPath) then
    RemoveDir(PendingDir)
  else if not MoveFileExW(BackupPath, 0, MOVEFILE_DELAY_UNTIL_REBOOT) then
    Log('RenameLockedTarget: MoveFileExW failed for ' + BackupPath);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssInstall then
    SweepPendingInstallArtifacts
  else if CurStep = ssPostInstall then
  begin
    // Files are already installed. An exception alone cannot change Setup's result.
    try
      ConfigureInstallation;
    except
      InstallFailed := True;
      Log(GetExceptionMessage);
      SuppressibleMsgBox('安装未完成。' + #13#10 + GetExceptionMessage, mbError, MB_OK, IDOK);
    end;
  end;
end;

function ShouldSkipPage(PageID: Integer): Boolean;
begin
  Result := InstallFailed and (PageID = wpFinished);
end;

function GetCustomSetupExitCode: Integer;
begin
  Result := 0;
  if InstallFailed then
    Result := 10;
end;

function HasCommandLineSwitch(SwitchName: string): Boolean;
var
  I: Integer;
begin
  for I := 1 to ParamCount do
  begin
    if CompareText(ParamStr(I), SwitchName) = 0 then
    begin
      Result := True;
      Exit;
    end;
  end;
  Result := False;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  UiPath: string;
  ClearUserData: Boolean;
begin
  if CurUninstallStep <> usUninstall then
    Exit;

  if UninstallSilent then
  begin
    ClearUserData := HasCommandLineSwitch('/CLEARDATA');
  end
  else
  begin
    ClearUserData :=
      MsgBox(
        '是否同时删除用户数据（词库、学习记录与个人配置）？' + #13#10 +
        '选择“否”将保留您的个人数据以便日后重装。',
        mbConfirmation,
        MB_YESNO or MB_DEFBUTTON2
      ) = IDYES;
  end;

  UiPath := ExpandConstant('{app}\yivacy-ui.exe');
  RunChecked('禁用输入法', ExpandConstant('{sys}\regsvr32.exe'),
    ExpandConstant('/s /u /n /i "{app}\yivacy_tsf.dll"'), False);
  StopAndUnregister(ExpandConstant('{app}'));
  if ClearUserData then
    RunChecked('清空用户数据', UiPath, '--clear-data', False);
  RunChecked('刷新系统输入服务', UiPath, '--refresh-runtime', False);
end;
