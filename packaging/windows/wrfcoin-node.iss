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

[InstallDelete]
; Earlier versions wrote a fixed http://127.0.0.1:8556 shortcut; the Status entry now asks the
; launcher, which follows the API port chosen in reachable.conf.
Type: files; Name: "{app}\WRFCoin Node Status.url"

[Tasks]
Name: "startup"; Description: "Start the WRFCoin node when I sign in to Windows"; Flags: unchecked

[Icons]
Name: "{group}\WRFCoin Node"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action Start"; WorkingDir: "{app}"; IconFilename: "{app}\launch_api.exe"; Comment: "Start the WRFCoin sync node (chain 888) and open its status page"
Name: "{group}\Stop WRFCoin Node"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action Stop"; WorkingDir: "{app}"; IconFilename: "{app}\launch_api.exe"; Comment: "Stop the WRFCoin node cleanly"
Name: "{group}\Create Attester Key"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action NewOracleKey"; WorkingDir: "{app}"; IconFilename: "{app}\oracle_attester.exe"; Comment: "Create the testnet oracle attester key (shows only its public key)"
Name: "{group}\Start WRFCoin Attester"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action StartAttester"; WorkingDir: "{app}"; IconFilename: "{app}\oracle_attester.exe"; Comment: "Start the oracle attester against the running node"
Name: "{group}\Stop WRFCoin Attester"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action StopAttester"; WorkingDir: "{app}"; IconFilename: "{app}\oracle_attester.exe"; Comment: "Stop the oracle attester cleanly"
Name: "{group}\Attester Auto-Start On"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action AttesterTimer"; WorkingDir: "{app}"; IconFilename: "{app}\oracle_attester.exe"; Comment: "Start the attester by itself once your oracle key is seated"
Name: "{group}\Attester Auto-Start Off"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action AttesterAutoStartOff"; WorkingDir: "{app}"; IconFilename: "{app}\oracle_attester.exe"; Comment: "Never start the attester by itself"
Name: "{group}\WRFCoin Node Status"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action Status"; WorkingDir: "{app}"; IconFilename: "{app}\launch_api.exe"; Comment: "Open the node's status page in your browser"
Name: "{group}\WRFCoin Node Data Folder"; Filename: "{localappdata}\WRFCoin"; Comment: "Chain data, identity key and logs"
Name: "{group}\Uninstall WRFCoin Node"; Filename: "{uninstallexe}"
Name: "{userstartup}\WRFCoin Node"; Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action Start -NoBrowser"; WorkingDir: "{app}"; IconFilename: "{app}\launch_api.exe"; Tasks: startup

[Run]
; Create %LOCALAPPDATA%\WRFCoin, lock it to this user and create the operator token.
Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action Setup -Quiet"; Flags: runhidden waituntilterminated; StatusMsg: "Preparing the node data folder..."
Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action Start"; WorkingDir: "{app}"; Description: "Start the WRFCoin node now"; Flags: postinstall nowait skipifsilent

[UninstallRun]
; Stop a running node cleanly (Ctrl+C on its hidden console) before its files go.
Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action Stop -Quiet"; Flags: runhidden waituntilterminated; RunOnceId: "StopNode"
; Remove the receipt Scheduled Task if this user set one up (-Action ReceiptTimer).
Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action StopReceiptTimer -Quiet"; Flags: runhidden waituntilterminated; RunOnceId: "StopReceiptTimer"
; Remove the address Scheduled Task if this user set one up (-Action AddressTimer).
Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action StopAddressTimer -Quiet"; Flags: runhidden waituntilterminated; RunOnceId: "StopAddressTimer"
; Remove the attester auto-start Scheduled Task if one was registered (-Action AttesterTimer).
Filename: "{#Launcher}"; Parameters: "{#LauncherArgs} -Action StopAttesterTimer -Quiet"; Flags: runhidden waituntilterminated; RunOnceId: "StopAttesterTimer"

[UninstallDelete]
Type: files; Name: "{app}\WRFCoin Node Status.url"

[Code]
// Upgrading over a running node: stop it cleanly first, so its files can be
// replaced without killing it mid-checkpoint.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Script: String;
  ResultCode: Integer;
begin
  Result := '';
  Script := ExpandConstant('{app}\wrfcoin-node.ps1');
  if FileExists(Script) then
    Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
         '-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File "' + Script + '" -Action Stop -Quiet',
         '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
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
