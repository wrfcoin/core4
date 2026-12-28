; WRFCoin Node for Windows - Inno Setup 6 script (per-user, no admin).
;
; Built in CI by .github/workflows/windows-node-build.yml:
;   ISCC.exe /DAppVersion=<ver> /DSourceExe=<path\launch_api.exe> /DSourceCli=<path\wrfcoin.exe>
;            /DSourceAttester=<path\oracle_attester.exe> /DOutputDir=<dir> wrfcoin-node.iss
; Installs launch_api.exe, the wrfcoin.exe operator CLI, the oracle_attester.exe service, the chain-888
; sync-node config and the launcher to
; %LOCALAPPDATA%\Programs\WRFCoin Node. Node data goes to %LOCALAPPDATA%\WRFCoin
; (created and locked to the current user by wrfcoin-node.ps1 -Action Setup).

#ifndef AppVersion
  #define AppVersion "0.0.0-dev"
#endif
#ifndef SourceExe
  #define SourceExe "..\..\target\release\launch_api.exe"
#endif
#ifndef SourceCli
  #define SourceCli "..\..\target\release\wrfcoin.exe"
#endif
#ifndef SourceAttester
  #define SourceAttester "..\..\target\release\oracle_attester.exe"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\target\installer"
#endif

#define AppName "WRFCoin Node"
; Windows version info (setup.exe Properties > Details) needs a numeric version: AppVersion
; up to its first "-" (CI passes <VERSION>-g<commit>, e.g. 0.11.0-g7322babf -> 0.11.0).
#if Pos("-", AppVersion) > 0
  #define NumVersion Copy(AppVersion, 1, Pos("-", AppVersion) - 1)
#else
  #define NumVersion AppVersion
#endif
#define Launcher "{sys}\WindowsPowerShell\v1.0\powershell.exe"
; -WindowStyle Hidden: the user sees no console window (a brief flash at most).
; A VBScript shim would hide even that, but VBScript is being retired from
; Windows. Single-quoted ISPP string: the doubled "" survive into the entry
; parameters below, where Inno reads "" as one quote around the path.
#define LauncherArgs '-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File ""{app}\wrfcoin-node.ps1""'

[Setup]
AppId={{408EB92E-F98C-47E6-AFBF-1A4226024AE5}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion} (chain 888)
AppPublisher=WRFCoin
AppPublisherURL=https://github.com/wrfcoin/core4
; Product name and version on the setup.exe (and its uninstaller), which code-signing
; programmes require on every signed file. Without these Inno leaves the file version 0.0.0.0.
VersionInfoVersion={#NumVersion}
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#NumVersion}
VersionInfoProductTextVersion={#AppVersion}
VersionInfoTextVersion={#AppVersion}
VersionInfoCompany=WRFCoin
VersionInfoDescription={#AppName} setup
VersionInfoCopyright=WRFCoin contributors, Apache-2.0
; Per-user: never asks for administrator rights; {autopf} resolves to
; %LOCALAPPDATA%\Programs and shortcuts go to the user's own Start menu.
PrivilegesRequired=lowest
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
DisableDirPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir={#OutputDir}
OutputBaseFilename=wrfcoin-node-{#AppVersion}-windows-x86_64-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\launch_api.exe
CloseApplications=yes
RestartApplications=no

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "launch_api.exe"; Flags: ignoreversion
Source: "{#SourceCli}"; DestDir: "{app}"; DestName: "wrfcoin.exe"; Flags: ignoreversion
Source: "{#SourceAttester}"; DestDir: "{app}"; DestName: "oracle_attester.exe"; Flags: ignoreversion
Source: "chain-888.conf"; DestDir: "{app}"; Flags: ignoreversion
Source: "attester-888.conf"; DestDir: "{app}"; Flags: ignoreversion
Source: "wrfcoin-node.ps1"; DestDir: "{app}"; Flags: ignoreversion
; Not installed: setup runs it from its temporary folder before it replaces anything.
Source: "wrfcoin-setup-check.ps1"; Flags: dontcopy

[InstallDelete]
; Earlier versions wrote a fixed http://127.0.0.1:8556 shortcut; the Status entry now asks the
; launcher, which follows the API port chosen in reachable.conf.
Type: files; Name: "{app}\WRFCoin Node Status.url"

[Tasks]
Name: "startup"; Description: "Start the WRFCoin node when I sign in to Windows"; Flags: unchecked
Name: "recovery"; Description: "Restart the node after a crash. This adds a background check, a Windows task that runs every 5 minutes. Turn it off at any time: Start menu, WRFCoin Node, Crash Recovery Off."

[Icons]
Name: "{group}\WRFCoin Node"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action Start"; WorkingDir: "{app}"; IconFilename: "{app}\launch_api.exe"; Comment: "Start the WRFCoin sync node (chain 888) and open its status page"
Name: "{group}\Stop WRFCoin Node"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action Stop"; WorkingDir: "{app}"; IconFilename: "{app}\launch_api.exe"; Comment: "Stop the WRFCoin node cleanly"
Name: "{group}\Create Attester Key"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action NewOracleKey"; WorkingDir: "{app}"; IconFilename: "{app}\oracle_attester.exe"; Comment: "Create the testnet oracle attester key (shows only its public key)"
Name: "{group}\Start WRFCoin Attester"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action StartAttester"; WorkingDir: "{app}"; IconFilename: "{app}\oracle_attester.exe"; Comment: "Start the oracle attester against the running node"
Name: "{group}\Stop WRFCoin Attester"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action StopAttester"; WorkingDir: "{app}"; IconFilename: "{app}\oracle_attester.exe"; Comment: "Stop the oracle attester cleanly"
Name: "{group}\Attester Auto-Start On"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action AttesterTimer"; WorkingDir: "{app}"; IconFilename: "{app}\oracle_attester.exe"; Comment: "Start the attester by itself once your oracle key is seated"
Name: "{group}\Attester Auto-Start Off"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action AttesterAutoStartOff"; WorkingDir: "{app}"; IconFilename: "{app}\oracle_attester.exe"; Comment: "Never start the attester by itself"
Name: "{group}\Crash Recovery On"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action RecoveryTimer"; WorkingDir: "{app}"; IconFilename: "{app}\launch_api.exe"; Comment: "Start the node again if it crashes (a background check every 5 minutes)"
Name: "{group}\Crash Recovery Off"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action RecoveryOff"; WorkingDir: "{app}"; IconFilename: "{app}\launch_api.exe"; Comment: "Never start the node by itself"
Name: "{group}\WRFCoin Node Status"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action Status"; WorkingDir: "{app}"; IconFilename: "{app}\launch_api.exe"; Comment: "Open the node's status page in your browser"
Name: "{group}\WRFCoin Node Data Folder"; Filename: "{localappdata}\WRFCoin"; Comment: "Chain data, identity key and logs"
Name: "{group}\Uninstall WRFCoin Node"; Filename: "{uninstallexe}"
Name: "{userstartup}\WRFCoin Node"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action Start -NoBrowser"; WorkingDir: "{app}"; IconFilename: "{app}\launch_api.exe"; Tasks: startup

[Run]
; Create %LOCALAPPDATA%\WRFCoin, lock it to this user and create the operator token.
Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action Setup -Quiet"; Flags: runhidden waituntilterminated; StatusMsg: "Preparing the node data folder..."
; The checkbox above, if the user decided it: in the window, or with /TASKS on the command line. Any other
; silent setup shows none, so it changes no choice.
Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action RecoveryTimer -Quiet"; Flags: runhidden waituntilterminated; Tasks: recovery; Check: RecoveryDecided
Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action RecoveryOff -Quiet"; Flags: runhidden waituntilterminated; Tasks: not recovery; Check: RecoveryDecided
Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action Start"; WorkingDir: "{app}"; Description: "Start the WRFCoin node now"; Flags: postinstall nowait skipifsilent

[UninstallRun]
; Remove the background check first, and wait for a pass that is under way, so nothing starts the node again.
Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action StopBackgroundCheck -Quiet"; Flags: runhidden waituntilterminated; RunOnceId: "StopBackgroundCheck"
; Stop a running node cleanly (Ctrl+C on its hidden console) before its files go.
Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action Stop -Quiet"; Flags: runhidden waituntilterminated; RunOnceId: "StopNode"
; Remove the receipt Scheduled Task if this user set one up (-Action ReceiptTimer).
Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action StopReceiptTimer -Quiet"; Flags: runhidden waituntilterminated; RunOnceId: "StopReceiptTimer"
; Remove the address Scheduled Task if this user set one up (-Action AddressTimer).
Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action StopAddressTimer -Quiet"; Flags: runhidden waituntilterminated; RunOnceId: "StopAddressTimer"

[UninstallDelete]
Type: files; Name: "{app}\WRFCoin Node Status.url"

[Code]
var
  RecoveryPreset: Boolean;

function TasksOnCommandLine: Boolean;
begin
  Result := ExpandConstant('{param:TASKS|-}') <> '-';
end;

function RecoveryDecided: Boolean;
begin
  Result := (not WizardSilent) or TasksOnCommandLine;
end;

// Setup remembers this box from the last setup, but the Start menu may have changed the choice since. Show
// what is chosen now (background.json, written by the launcher). No file: a first install, ticked.
procedure PresetRecovery;
var
  Choices: AnsiString;
  Text: String;
begin
  if not LoadStringFromFile(ExpandConstant('{localappdata}\WRFCoin\background.json'), Choices) then
    WizardSelectTasks('recovery')
  else
  begin
    Text := String(Choices);
    StringChangeEx(Text, ' ', '', True);
    if Pos('"recovery":true', Text) > 0 then
      WizardSelectTasks('recovery')
    else
      WizardSelectTasks('!recovery');
  end;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  // Once, when the page first shows: going back and forth keeps what the user ticked.
  if (CurPageID = wpSelectTasks) and not RecoveryPreset and not TasksOnCommandLine then
  begin
    RecoveryPreset := True;
    PresetRecovery;
  end;
end;

// Upgrading over a running node: stop it cleanly first, so its files can be
// replaced without killing it mid-checkpoint. Setup continues only when its own
// check answers that nothing of this install is running. An error, or any other
// answer, stops setup with nothing changed.
function RunPowerShell(Arguments: String): Integer;
var
  ResultCode: Integer;
begin
  Result := -1;
  if Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
       '-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass ' + Arguments,
       '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
    Result := ResultCode;
end;

// 10: nothing of this install is running. 11: something is.
function CheckRunning: Integer;
begin
  Result := RunPowerShell('-File "' + ExpandConstant('{tmp}\wrfcoin-setup-check.ps1') + '" -InstallDir "' + ExpandConstant('{app}') + '"');
  Log('Running-node check: ' + IntToStr(Result));
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  State: Integer;
  Installed: String;
begin
  Result := '';
  ExtractTemporaryFile('wrfcoin-setup-check.ps1');
  ExtractTemporaryFile('wrfcoin-node.ps1');
  State := CheckRunning;
  if State = 11 then
  begin
    Installed := ExpandConstant('{app}\wrfcoin-node.ps1');
    if FileExists(Installed) then
      RunPowerShell('-File "' + Installed + '" -Action Stop -Quiet');
    State := CheckRunning;
  end;
  // The installed launcher could not do it (damaged install). The copy this setup
  // carries stops the node the same clean way. Ask first; a silent setup refuses.
  if State = 11 then
    if not WizardSilent then
      if SuppressibleMsgBox('WRFCoin is still running and the installed Stop did not work.' + #13#10#13#10 +
           'Setup can stop it cleanly with the copy it carries. Stop it now and continue?',
           mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES then
      begin
        RunPowerShell('-File "' + ExpandConstant('{tmp}\wrfcoin-node.ps1') + '" -Action Stop -Quiet -InstallDir "' + ExpandConstant('{app}') + '"');
        State := CheckRunning;
      end;
  // Nothing runs now. Before any file changes, make sure nothing starts either: remove the background
  // check (the next node start sets it up again), which waits for a pass that is under way, and
  // look again, as that pass may have started the node.
  if State = 10 then
  begin
    Log('Background check removal: ' + IntToStr(RunPowerShell('-File "' + ExpandConstant('{tmp}\wrfcoin-node.ps1') + '" -Action StopBackgroundCheck -Quiet')));
    State := CheckRunning;
    if State = 11 then
    begin
      RunPowerShell('-File "' + ExpandConstant('{tmp}\wrfcoin-node.ps1') + '" -Action Stop -Quiet -InstallDir "' + ExpandConstant('{app}') + '"');
      State := CheckRunning;
    end;
  end;
  if State = 11 then
    Result := 'WRFCoin is still running, so nothing was changed. Run setup again with its normal window and answer Yes when it asks to stop the node. ' +
      'If that does not work: press Ctrl+Shift+Esc, open the Details tab, select launch_api.exe and oracle_attester.exe, choose End task, then run setup again. ' +
      'If they belong to another Windows user, have that user sign out first.'
  else if State <> 10 then
    Result := 'Setup could not check whether WRFCoin is running (code ' + IntToStr(State) + '), so nothing was changed. ' +
      'Restart Windows without starting WRFCoin Node, then run setup again.';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataRoot: String;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    DataRoot := ExpandConstant('{localappdata}\WRFCoin');
    if DirExists(DataRoot) and not UninstallSilent then
      if MsgBox('Also delete the node''s chain data and identity key in ' + DataRoot + '?' + #13#10#13#10 +
                'Choose No to keep them (a reinstall then resumes where it stopped).',
                mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
        DelTree(DataRoot, True, True, True);
  end;
end;
