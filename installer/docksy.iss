; Docksy installer (Inno Setup 6). Build: build-installer.ps1, or
;   ISCC.exe installer\docksy.iss             (ARM64, after cargo build --release)
;   ISCC.exe /DArch=x64 installer\docksy.iss  (x64, after cargo build --release
;                                               --target x86_64-pc-windows-msvc)
;
; Installs per-machine into Program Files (admin once). The tray hook DLL must
; live next to the exe (Explorer loads it from there), and Docksy writes a fresh
; copy of it into {app}\hook on every start, so that folder is user-writable.

#define AppName "Docksy"
#define AppVersion "0.1.2"
#define AppExe "docksy.exe"
; The tray hook DLL must match Explorer's architecture, so each installer only
; installs on its own Windows (the x64 one is refused on ARM64 Windows).
#ifndef Arch
  #define Arch "arm64"
#endif
#if Arch == "arm64"
  #define Target "aarch64-pc-windows-msvc"
  #define Allowed "arm64"
#elif Arch == "x64"
  #define Target "x86_64-pc-windows-msvc"
  #define Allowed "x64os"
#else
  #error Arch must be arm64 or x64
#endif
#define BuildDir "..\target\" + Target + "\release"
; Docksy and its tray hook link VCRUNTIME140.dll (Visual C++ 2015-2022 runtime); the
; rest of the C runtime (UCRT) ships with Windows. Not bundled: when the machine
; lacks a new enough runtime for its architecture, setup downloads Microsoft's
; latest one. Minimum = the MSVC toolset Docksy is built with (14.44).
#define VCRedistUrl "https://aka.ms/vs/17/release/vc_redist." + Arch + ".exe"
#define VCRedistKey "SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\" + Arch
#ifndef VCMinMinor
  ; (ISCC /DVCMinMinor=99 forces the download, to test it)
  #define VCMinMinor "44"
#endif

[Setup]
AppId={{6B2F3C1E-8D4A-4F7B-9E21-D0C5A7B3E914}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppName}
AppComments=Lightweight big-icon taskbar for Windows 11. Based on Seelen UI by eythaann (AGPL-3.0).
DefaultDirName={autopf}\{#AppName}
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=admin
ArchitecturesAllowed={#Allowed}
ArchitecturesInstallIn64BitMode={#Allowed}
LicenseFile=..\LICENSE
SetupIconFile=..\taskbar\assets\docksy.ico
; generated from taskbar\assets\logo.png by taskbar\assets\make_icon.py
WizardImageFile=wizard-100.bmp,wizard-150.bmp,wizard-200.bmp
WizardSmallImageFile=wizard-small-100.bmp,wizard-small-150.bmp,wizard-small-200.bmp
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
OutputDir=Output
OutputBaseFilename=Docksy-Setup-{#AppVersion}-{#Arch}
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
CloseApplications=no
MinVersion=10.0.22000

[Tasks]
Name: "startup"; Description: "Start Docksy when I sign in"; GroupDescription: "Startup:"

[Dirs]
Name: "{app}\hook"; Permissions: users-modify

[Files]
Source: "{#BuildDir}\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildDir}\docksy_trayhook.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"; Comment: "Big-icon taskbar"

[Registry]
; same entry Docksy's own "Start with Windows" menu item uses
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "{#AppName}"; ValueData: """{app}\{#AppExe}"""; Tasks: startup; Flags: uninsdeletevalue

[Run]
Filename: "{app}\{#AppExe}"; Description: "Start Docksy now"; Flags: nowait postinstall runasoriginaluser

[UninstallRun]
; close it cleanly: it gives the screen edge back to the Windows taskbar
Filename: "{app}\{#AppExe}"; Parameters: "--quit"; RunOnceId: "QuitDocksy"; Flags: runhidden waituntilterminated
Filename: "{app}\{#AppExe}"; Parameters: "--restore"; RunOnceId: "RestoreTaskbar"; Flags: runhidden waituntilterminated

[Code]
const
  MOVEFILE_DELAY_UNTIL_REBOOT = 4;

function MoveFileEx(Existing: String; New: Cardinal; Flags: Cardinal): Boolean;
  external 'MoveFileExW@kernel32.dll stdcall';

var
  DownloadPage: TDownloadWizardPage;
  RuntimeNeedsRestart: Boolean;

{ --- Visual C++ runtime ------------------------------------------------------ }

{ True if this machine has the VC++ 2015-2022 runtime for this architecture,
  version 14.{#VCMinMinor} or newer. }
function VCRuntimeInstalled(): Boolean;
var
  Installed, Major, Minor: Cardinal;
begin
  Result :=
    RegQueryDWordValue(HKLM64, '{#VCRedistKey}', 'Installed', Installed) and (Installed = 1) and
    RegQueryDWordValue(HKLM64, '{#VCRedistKey}', 'Major', Major) and
    RegQueryDWordValue(HKLM64, '{#VCRedistKey}', 'Minor', Minor) and
    ((Major > 14) or ((Major = 14) and (Minor >= {#VCMinMinor})));
end;

{ Runs the downloaded redistributable silently. }
procedure InstallVCRuntime(const Redist: String);
var
  Code: Integer;
begin
  if not Exec(Redist, '/install /quiet /norestart', '', SW_HIDE, ewWaitUntilTerminated, Code) then
    Code := -1;
  Log(Format('VC++ runtime installer exit code: %d', [Code]));
  case Code of
    0, 1638: ;                            { installed / a newer one is already there }
    3010: RuntimeNeedsRestart := True;    { installed, restart to finish }
  else
    SuppressibleMsgBox(
      'The Microsoft Visual C++ Runtime could not be installed (code ' + IntToStr(Code) + ').' + #13#10 + #13#10 +
      'Docksy needs it to start. Install it from:' + #13#10 + '{#VCRedistUrl}',
      mbError, MB_OK, IDOK);
  end;
end;

procedure InitializeWizard();
begin
  DownloadPage := CreateDownloadPage(SetupMessage(msgWizardPreparing), SetupMessage(msgPreparingDesc), nil);
end;

{ After "Install" is clicked: fetch and install the runtime if it is missing. }
function NextButtonClick(CurPageID: Integer): Boolean;
var
  Redist: String;
begin
  Result := True;
  if (CurPageID <> wpReady) or VCRuntimeInstalled() then
    exit;
  DownloadPage.Clear;
  DownloadPage.Add('{#VCRedistUrl}', 'vc_redist.{#Arch}.exe', '');
  DownloadPage.SetText('Downloading the Microsoft Visual C++ Runtime ({#Arch})...', '');
  DownloadPage.Show;
  try
    try
      DownloadPage.Download;
      Redist := ExpandConstant('{tmp}\vc_redist.{#Arch}.exe');
      DownloadPage.SetText('Installing the Microsoft Visual C++ Runtime ({#Arch})...', '');
      DownloadPage.ProgressBar.Style := npbstMarquee;
      InstallVCRuntime(Redist);
    except
      if DownloadPage.AbortedByUser then
        Log('VC++ runtime download cancelled')
      else
        Log('VC++ runtime download failed: ' + GetExceptionMessage);
      Result := SuppressibleMsgBox(
        'The Microsoft Visual C++ Runtime, which Docksy needs, could not be downloaded.' + #13#10 + #13#10 +
        'Install Docksy anyway? It will not start until the runtime is installed from:' + #13#10 +
        '{#VCRedistUrl}',
        mbConfirmation, MB_YESNO, IDYES) = IDYES;
    end;
  finally
    DownloadPage.ProgressBar.Style := npbstNormal;
    DownloadPage.Hide;
  end;
end;

{ Before installing over a running Docksy: close it. Also covers silent installs,
  where the wizard pages (and their download step) may not run. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  if FileExists(ExpandConstant('{app}\{#AppExe}')) then
    Exec(ExpandConstant('{app}\{#AppExe}'), '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  if WizardSilent() and not VCRuntimeInstalled() then
    try
      DownloadTemporaryFile('{#VCRedistUrl}', 'vc_redist.{#Arch}.exe', '', nil);
      InstallVCRuntime(ExpandConstant('{tmp}\vc_redist.{#Arch}.exe'));
    except
      Log('VC++ runtime download failed: ' + GetExceptionMessage);
    end;
  Result := '';
end;

function NeedRestart(): Boolean;
begin
  Result := RuntimeNeedsRestart;
end;

{ Explorer keeps loaded hook DLL copies locked until it restarts: delete what can
  be deleted now and the rest at the next reboot. }
procedure RemoveHookFolder();
var
  Dir: String;
  FindRec: TFindRec;
begin
  Dir := ExpandConstant('{app}\hook');
  if FindFirst(Dir + '\*', FindRec) then
  begin
    try
      repeat
        if (FindRec.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0 then
          if not DeleteFile(Dir + '\' + FindRec.Name) then
            MoveFileEx(Dir + '\' + FindRec.Name, 0, MOVEFILE_DELAY_UNTIL_REBOOT);
      until not FindNext(FindRec);
    finally
      FindClose(FindRec);
    end;
  end;
  if not RemoveDir(Dir) then
    MoveFileEx(Dir, 0, MOVEFILE_DELAY_UNTIL_REBOOT);
  if not RemoveDir(ExpandConstant('{app}')) then
    MoveFileEx(ExpandConstant('{app}'), 0, MOVEFILE_DELAY_UNTIL_REBOOT);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Data: String;
begin
  if CurUninstallStep = usUninstall then
    { the app may have added it itself (Start with Windows menu item) }
    RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', '{#AppName}');
  if CurUninstallStep = usPostUninstall then
  begin
    RemoveHookFolder();
    Data := ExpandConstant('{userappdata}\{#AppName}');
    if DirExists(Data) and not UninstallSilent() then
      if MsgBox('Keep your Docksy settings and pinned apps?' + #13#10 + #13#10 +
                'Yes: keep them (' + Data + '), for example to reinstall later.' + #13#10 +
                'No: delete them.', mbConfirmation, MB_YESNO) = IDNO then
        DelTree(Data, True, True, True);
  end;
end;
