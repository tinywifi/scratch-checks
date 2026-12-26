; package.ps1 compiles this and passes Version, StageX64 and StageArm64.
; One installer holds both programs, so nobody has to know which one they need.
#define Numbers Copy(Version, 1, Pos("-", Version + "-") - 1)

[Setup]
; Upgrades and the uninstaller find the program by this id, so it never changes.
AppId={{CBC0E224-E587-409B-9F73-76330F875D70}
AppName=Hoardling
AppVersion={#Version}
AppPublisher=Hoardling contributors
VersionInfoVersion={#Numbers}
DefaultDirName={autopf}\Hoardling
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
MinVersion=10.0
; Windows 10 on ARM cannot run x64 programs, hence both names.
ArchitecturesAllowed=x64compatible or arm64
ArchitecturesInstallIn64BitMode=x64compatible or arm64
RestartApplications=no
WizardStyle=modern dynamic
SetupIconFile=..\icon\hoardling.ico
UninstallDisplayIcon={app}\hoardling.exe
OutputBaseFilename=Hoardling-{#Version}-setup
Compression=lzma2/max
SolidCompression=yes
#ifdef Sign
SignTool=sign
#endif

[Messages]
ConfirmUninstall=Remove %1 from this computer?

[Files]
Source: "{#StageX64}\hoardling.exe"; DestDir: "{app}"; Flags: ignoreversion; Check: not IsArm64
Source: "{#StageArm64}\hoardling.exe"; DestDir: "{app}"; Flags: ignoreversion; Check: IsArm64
Source: "{#StageX64}\LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageX64}\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Hoardling"; Filename: "{app}\hoardling.exe"

[Run]
Filename: "{app}\hoardling.exe"; Description: "Start Hoardling"; Flags: nowait postinstall skipifsilent

[Code]
var
  DeleteClips: Boolean;

function IsRunning: Boolean;
var
  Exe: String;
  Opened: TFileStream;
begin
  Exe := ExpandConstant('{app}\hoardling.exe');
  Result := FileExists(Exe);
  if Result then
  try
    Opened := TFileStream.Create(Exe, fmOpenReadWrite or fmShareDenyNone);
    Opened.Free;
    Result := False;
  except
    { Windows never opens a running program for writing. }
  end;
end;

{ Runs one of Hoardling's commands and gives it ten seconds. A program that does }
{ not know the command ends at once with an error, which is fine here. }
procedure Tell(Command: String);
var
  Code, Tries: Integer;
begin
  Exec(ExpandConstant('{app}\hoardling.exe'), Command, '', SW_HIDE, ewNoWait, Code);
  Tries := 0;
  while IsRunning and (Tries < 100) do
  begin
    Sleep(100);
    Tries := Tries + 1;
  end;
end;

{ Closes Hoardling through its own command for this, which keeps the history even if it is to be }
{ cleared when quitting. Never ends it by force. }
function CloseHoardling(Silent: Boolean): Boolean;
begin
  while IsRunning do
  begin
    if not Silent and (MsgBox('Hoardling is running. Click OK to close it and continue.',
      mbConfirmation, MB_OKCANCEL) <> IDOK) then
      Break;
    Tell('quit-for-update');
    if Silent then
      Break;
  end;
  Result := not IsRunning;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  if FileExists(ExpandConstant('{app}\portable')) then
    Result := ExpandConstant('There is a portable copy of Hoardling in {app}. ') +
      'Update it with the portable zip, or install into another folder.'
  { After a silent failure Setup still asks through the Restart Manager, }
  { which only ends the program if it was told to with /FORCECLOSEAPPLICATIONS. }
  else if not CloseHoardling(WizardSilent) and not WizardSilent then
    Result := 'Hoardling is still running. Quit it, then run Setup again.';
end;

function UsualDataFolder: String;
begin
  Result := ExpandConstant('{userappdata}\Hoardling');
end;

{ Where this copy keeps its clips, if we must not delete them there. Follows }
{ data_dir in crates/app/src/settings.rs. Empty for a plain folder in the usual place. }
function OtherDataFolder: String;
var
  Found: TFindRec;
begin
  Result := GetEnv('HOARDLING_DATA');
  if (Result = '') and FileExists(ExpandConstant('{app}\portable')) then
    Result := ExpandConstant('{app}\data');
  if (Result = '') and FindFirst(UsualDataFolder, Found) then
  begin
    { Deleting a link to another folder would leave the clips in that folder. }
    if Found.Attributes and FILE_ATTRIBUTE_REPARSE_POINT <> 0 then
      Result := UsualDataFolder;
    FindClose(Found);
  end;
end;

function AskWhatToRemove: Boolean;
var
  Form: TSetupForm;
  Note: TNewStaticText;
  Box: TNewCheckBox;
  Next, Stop: TNewButton;
begin
  Form := CreateCustomForm(ScaleX(400), ScaleY(154), False, True);
  try
    Form.Caption := 'Uninstall Hoardling';

    Note := TNewStaticText.Create(Form);
    Note.Parent := Form;
    Note.AutoSize := False;
    Note.WordWrap := True;
    Note.SetBounds(ScaleX(16), ScaleY(16), Form.ClientWidth - ScaleX(32), ScaleY(52));
    Note.Caption := 'Your clips and settings stay on this computer unless you tick the box. ' +
      'Hoardling finds them again if you install it later. ' +
      'Backups in a folder you chose always stay.';

    Box := TNewCheckBox.Create(Form);
    Box.Parent := Form;
    Box.SetBounds(ScaleX(16), ScaleY(76), Form.ClientWidth - ScaleX(32), ScaleY(20));
    Box.Caption := '&Delete my clips and settings too';

    Next := TNewButton.Create(Form);
    Next.Parent := Form;
    Next.SetBounds(Form.ClientWidth - ScaleX(182), Form.ClientHeight - ScaleY(39), ScaleX(80), ScaleY(23));
    Next.Caption := '&Continue';
    Next.ModalResult := mrOk;
    Next.Default := True;

    Stop := TNewButton.Create(Form);
    Stop.Parent := Form;
    Stop.SetBounds(Form.ClientWidth - ScaleX(96), Next.Top, Next.Width, Next.Height);
    Stop.Caption := 'Cancel';
    Stop.ModalResult := mrCancel;
    Stop.Cancel := True;

    Form.ActiveControl := Next;
    Result := Form.ShowModal = mrOk;
    DeleteClips := Result and Box.Checked;
  finally
    Form.Free;
  end;
end;

{ A portable copy uses the same name for its entry, and that one stays. }
procedure RemoveLoginEntry;
var
  Command: String;
begin
  if RegQueryStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'Hoardling', Command)
    and (Pos(Lowercase(ExpandConstant('"{app}\hoardling.exe"')), Lowercase(Command)) = 1) then
  begin
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'Hoardling');
    { Where Task Manager remembers that the entry was switched off. }
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run', 'Hoardling');
  end;
end;

{ If Hoardling took Win+V from Windows, only Hoardling knows how to hand it back. }
procedure GiveBackWinV;
begin
  Tell('give-back-win-v');
end;

{ DelTree removes a link inside the folder, but not what the link points to. }
function HoldsLink(Folder: String): Boolean;
var
  Found: TFindRec;
begin
  Result := False;
  if FindFirst(Folder + '\*', Found) then
  try
    repeat
      if (Found.Name <> '.') and (Found.Name <> '..') then
        if Found.Attributes and FILE_ATTRIBUTE_REPARSE_POINT <> 0 then
          Result := True
        else if Found.Attributes and FILE_ATTRIBUTE_DIRECTORY <> 0 then
          Result := HoldsLink(Folder + '\' + Found.Name);
    until Result or not FindNext(Found);
  finally
    FindClose(Found);
  end;
end;

{ Clips that were edited in another program and hold changes that Hoardling did not take over. }
{ The folder is `folder` in crates/app/src/external.rs. }
procedure RemoveEditing;
var
  Folder: String;
begin
  Folder := ExpandConstant('{%USERPROFILE}\.hoardling');
  if DirExists(Folder) and not DelTree(Folder, True, True, True) then
    MsgBox('Some files from editing clips in another program could not be deleted. They are still in ' +
      Folder + '. Another program may be using them.', mbError, MB_OK);
end;

procedure RemoveClips;
var
  Linked: Boolean;
begin
  RemoveEditing;
  if not DirExists(UsualDataFolder) then
    Exit;
  Linked := HoldsLink(UsualDataFolder);
  if not DelTree(UsualDataFolder, True, True, True) then
    MsgBox('Some of your clips or settings could not be deleted. They are still in ' + UsualDataFolder +
      '. Another program may be using them.', mbError, MB_OK);
  if Linked then
    MsgBox('Something in your clips folder was a link to another place. ' +
      'The files it pointed to are still there. Delete them yourself if you want them gone.',
      mbInformation, MB_OK);
end;

function InitializeUninstall: Boolean;
var
  Folder: String;
begin
  Folder := OtherDataFolder;
  if UninstallSilent then
    Result := True
  else if Folder <> '' then
    Result := MsgBox('Your clips and settings are in ' + Folder + ' and stay there.',
      mbInformation, MB_OKCANCEL) = IDOK
  else
    Result := AskWhatToRemove;
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
begin
  case Step of
    { After the confirmation, before anything is removed. }
    usAppMutexCheck:
      if not CloseHoardling(UninstallSilent) then
        Abort;
    { The program has quit and its files are still there. }
    usUninstall:
      GiveBackWinV;
    usPostUninstall:
      begin
        RemoveLoginEntry;
        if DeleteClips then
          RemoveClips;
      end;
  end;
end;
