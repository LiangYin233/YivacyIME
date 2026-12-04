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
Source: "{#SourceDir}\yivacy.exe"; DestDir: "{app}"; BeforeInstall: RenameLockedTarget; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\yivacy-server.exe"; DestDir: "{app}"; BeforeInstall: RenameLockedTarget; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\yivacy-ui.exe"; DestDir: "{app}"; BeforeInstall: RenameLockedTarget; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\yivacy_tsf.dll"; DestDir: "{app}"; BeforeInstall: RenameLockedTarget; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\yivacy_tsf_x86.dll"; DestDir: "{app}"; BeforeInstall: RenameLockedTarget; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\onnxruntime.dll"; DestDir: "{app}"; BeforeInstall: RenameLockedTarget; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\config.default.json"; DestDir: "{app}"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\manifest.json"; DestDir: "{app}"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\logo.ico"; DestDir: "{app}\assets"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\yivacy-zh.ico"; DestDir: "{app}\assets"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\yivacy-en.ico"; DestDir: "{app}\assets"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\extensions\emoji.json"; DestDir: "{app}\assets\extensions"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\extensions\symbol.json"; DestDir: "{app}\assets\extensions"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\extensions\LICENSES"; DestDir: "{app}\assets\extensions"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\reranker\yivacyime_lm_v2.int8.onnx"; DestDir: "{app}\assets\reranker"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\reranker\tokenizer.json"; DestDir: "{app}\assets\reranker"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\reranker\reranker.json"; DestDir: "{app}\assets\reranker"; Flags: ignoreversion uninsrestartdelete
Source: "{#SourceDir}\assets\reranker\LICENSES"; DestDir: "{app}\assets\reranker"; Flags: ignoreversion uninsrestartdelete

[Icons]
Name: "{autoprograms}\Yivacy IME 设置"; Filename: "{app}\yivacy-ui.exe"; Parameters: "--settings"; IconFilename: "{app}\assets\logo.ico"

[Run]
Filename: "{sys}\icacls.exe"; Parameters: """{app}"" /grant ""*S-1-15-2-1:(OI)(CI)(RX)"" /grant ""*S-1-15-2-2:(OI)(CI)(RX)"" /T /C /Q"; StatusMsg: "正在配置应用沙盒访问权限..."; Flags: runhidden
Filename: "{app}\yivacy.exe"; Parameters: "tsf register ""{app}\yivacy_tsf.dll"" --dll-x86 ""{app}\yivacy_tsf_x86.dll"""; StatusMsg: "正在注册输入法组件..."; Flags: runhidden
Filename: "{app}\yivacy.exe"; Parameters: "data init"; Tasks: not cleardata; StatusMsg: "正在初始化默认资源与词典..."; Flags: runasoriginaluser runhidden
Filename: "{app}\yivacy.exe"; Parameters: "data init --clear"; Tasks: cleardata; StatusMsg: "正在清空并重建默认资源与词典..."; Flags: runasoriginaluser runhidden
Filename: "{app}\yivacy.exe"; Parameters: "tsf enable"; StatusMsg: "正在为当前用户启用输入法..."; Flags: runasoriginaluser runhidden
Filename: "{app}\yivacy.exe"; Parameters: "runtime refresh"; StatusMsg: "正在刷新系统输入服务..."; Flags: runasoriginaluser runhidden
Filename: "{app}\yivacy.exe"; Parameters: "runtime verify"; StatusMsg: "正在启动并校验输入法服务..."; Flags: runasoriginaluser runhidden

[UninstallDelete]
Type: filesandordirs; Name: "{app}\.yivacy-pending-delete"

[Code]
const
  MOVEFILE_DELAY_UNTIL_REBOOT = 4;

function MoveFileExW(lpExistingFileName: string; lpNewFileName: Integer; dwFlags: DWORD): BOOL;
  external 'MoveFileExW@kernel32.dll stdcall';

procedure RunYivacyCommand(YivacyExe: string; Params: string);
var
  ResultCode: Integer;
begin
  Exec(YivacyExe, Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  YivacyExe: string;
begin
  ExtractTemporaryFile('yivacy.exe');
  YivacyExe := ExpandConstant('{tmp}\yivacy.exe');
  RunYivacyCommand(YivacyExe, 'runtime stop --root "' + ExpandConstant('{app}') + '"');
  RunYivacyCommand(YivacyExe, 'tsf unregister --machine');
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
  YivacyExe: string;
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

  YivacyExe := ExpandConstant('{app}\yivacy.exe');
  if not FileExists(YivacyExe) then
    Exit;

  RunYivacyCommand(YivacyExe, 'tsf disable');
  RunYivacyCommand(YivacyExe, 'runtime stop --root "' + ExpandConstant('{app}') + '"');
  RunYivacyCommand(YivacyExe, 'tsf unregister --machine');
  if ClearUserData then
    RunYivacyCommand(YivacyExe, 'data clear');
  RunYivacyCommand(YivacyExe, 'runtime refresh');
end;
