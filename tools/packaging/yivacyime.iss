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
Source: "{#SourceDir}\assets\reranker\yivacyime_lm_v4.int8.onnx"; DestDir: "{app}\assets\reranker"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\reranker\tokenizer.json"; DestDir: "{app}\assets\reranker"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\reranker\reranker.json"; DestDir: "{app}\assets\reranker"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\reranker\LICENSES"; DestDir: "{app}\assets\reranker"; Flags: ignoreversion uninsrestartdelete

[InstallDelete]
Type: files; Name: "{app}\yivacy.exe"

[Icons]
Name: "{autoprograms}\Yivacy IME 设置"; Filename: "{app}\yivacy-ui.exe"; Parameters: "--settings"; IconFilename: "{app}\assets\logo.ico"

[Run]
Filename: "{sys}\icacls.exe"; Parameters: """{app}"" /grant ""*S-1-15-2-1:(OI)(CI)(RX)"" /grant ""*S-1-15-2-2:(OI)(CI)(RX)"" /T /C /Q"; StatusMsg: "正在配置应用沙盒访问权限..."; Flags: runhidden
Filename: "{sys}\regsvr32.exe"; Parameters: "/s ""{app}\yivacy_tsf.dll"""; StatusMsg: "正在注册输入法组件..."; Flags: 64bit runhidden
Filename: "{app}\yivacy-ui.exe"; Parameters: "--init-data"; Tasks: not cleardata; StatusMsg: "正在初始化默认资源与词典..."; Flags: runasoriginaluser runhidden
Filename: "{app}\yivacy-ui.exe"; Parameters: "--init-data --clear"; Tasks: cleardata; StatusMsg: "正在清空并重建默认资源与词典..."; Flags: runasoriginaluser runhidden
Filename: "{sys}\regsvr32.exe"; Parameters: "/s /n /i ""{app}\yivacy_tsf.dll"""; StatusMsg: "正在为当前用户启用输入法..."; Flags: 64bit runasoriginaluser runhidden
Filename: "{app}\yivacy-ui.exe"; Parameters: "--refresh-runtime"; StatusMsg: "正在刷新系统输入服务..."; Flags: runasoriginaluser runhidden
Filename: "{app}\yivacy-ui.exe"; Parameters: "--verify-runtime"; StatusMsg: "正在启动并校验输入法服务..."; Flags: runasoriginaluser runhidden

[UninstallDelete]
Type: filesandordirs; Name: "{app}\.yivacy-pending-delete"

[Code]
const
  MOVEFILE_DELAY_UNTIL_REBOOT = 4;

function MoveFileExW(lpExistingFileName: string; lpNewFileName: Integer; dwFlags: DWORD): BOOL;
  external 'MoveFileExW@kernel32.dll stdcall';

procedure RunMaintenance(ProgramPath, Params: string);
var
  ResultCode: Integer;
begin
  if not Exec(ProgramPath, Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode) or
     (ResultCode <> 0) then
    Log(Format('Maintenance failed: %s %s (%d)', [ProgramPath, Params, ResultCode]));
end;

procedure UnregisterTsf(DllPath: string);
begin
  RunMaintenance(ExpandConstant('{sys}\regsvr32.exe'), '/s /u "' + DllPath + '"');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  ExtractTemporaryFile('yivacy-ui.exe');
  ExtractTemporaryFile('yivacy_tsf.dll');
  RunMaintenance(ExpandConstant('{tmp}\yivacy-ui.exe'), '--stop-runtime "' + ExpandConstant('{app}') + '"');
  UnregisterTsf(ExpandConstant('{tmp}\yivacy_tsf.dll'));
  Result := '';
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
    SweepPendingInstallArtifacts;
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
  UiPath, DllPath: string;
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
  DllPath := ExpandConstant('{app}\yivacy_tsf.dll');
  RunMaintenance(ExpandConstant('{sys}\regsvr32.exe'), '/s /u /n /i "' + DllPath + '"');
  RunMaintenance(UiPath, '--stop-runtime "' + ExpandConstant('{app}') + '"');
  UnregisterTsf(DllPath);
  if ClearUserData then
    RunMaintenance(UiPath, '--clear-data');
  RunMaintenance(UiPath, '--refresh-runtime');
end;
