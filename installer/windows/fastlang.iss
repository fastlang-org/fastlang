#ifndef AppVersion
  #define AppVersion "0.1.6-a8nf"
#endif

[Setup]
AppId={{AC164D80-35E2-4F27-A3F1-8F9D7D1E4F30}
AppName=FastLang
AppVersion={#AppVersion}
AppPublisher=FastLang
DefaultDirName={autopf}\FastLang
DefaultGroupName=FastLang
UninstallDisplayName=FastLang
UninstallDisplayIcon={app}\bin\fast.exe
OutputDir=..\dist
OutputBaseFilename=FastLang-Setup-{#AppVersion}-win64
SetupIconFile=..\assets\fastlang.ico
WizardImageFile=..\assets\wizard_banner.bmp
WizardSmallImageFile=..\assets\wizard_small.bmp
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
ChangesEnvironment=yes
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "addtopath"; Description: "Add FastLang's bin folder to the current user's PATH"; GroupDescription: "Additional options:"
Name: "associatefast"; Description: "Associate .fast files with FastLang"; GroupDescription: "Additional options:"
Name: "initializeconfig"; Description: "Create ~/.fast/config.toml if it does not already exist"; GroupDescription: "Additional options:"

[Dirs]
Name: "{app}\lib"

[Files]
Source: "..\..\target\release\fast_lang.exe"; DestDir: "{app}\bin"; DestName: "fast.exe"; Flags: ignoreversion
Source: "..\..\target\release\fast_lang.exe"; DestDir: "{app}\bin"; DestName: "{code:GetCliExeName}"; Flags: ignoreversion; Check: IsCustomCliName
Source: "..\assets\fastlang.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\src\std\*"; DestDir: "{app}\std"; Flags: ignoreversion recursesubdirs createallsubdirs; Excludes: "*.o,*.obj"
Source: "..\..\src\std\clib\*"; DestDir: "{app}\clib"; Flags: ignoreversion recursesubdirs createallsubdirs; Excludes: "*.o,*.obj"

[Registry]
Root: HKCR; Subkey: ".fast"; ValueType: string; ValueName: ""; ValueData: "FastLang.Source"; Flags: uninsdeletevalue; Tasks: associatefast
Root: HKCR; Subkey: "FastLang.Source"; ValueType: string; ValueName: ""; ValueData: "FastLang source file"; Flags: uninsdeletekey; Tasks: associatefast
Root: HKCR; Subkey: "FastLang.Source\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\fastlang.ico"; Tasks: associatefast
Root: HKCR; Subkey: "FastLang.Source\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\bin\fast.exe"" ""%1"""; Tasks: associatefast

[Code]
var
  ToolchainPage: TWizardPage;
  CliPage: TWizardPage;
  CompilerCombo: TNewComboBox;
  CompilerPathEdit: TNewEdit;
  CompilerBrowseButton: TNewButton;
  CliNameEdit: TNewEdit;
  InstallMissingToolsCheck: TNewCheckBox;
  GppStatus: TNewStaticText;
  ClangStatus: TNewStaticText;
  ClStatus: TNewStaticText;
  RustStatus: TNewStaticText;
  CargoStatus: TNewStaticText;
  WarningStatus: TNewStaticText;
  GppPath: String;
  ClangPath: String;
  ClPath: String;
  RustPath: String;
  CargoPath: String;
  InstallWarning: String;

function SearchOnPath(const FileName: String): String;
var
  Remaining: String;
  Directory: String;
  Candidate: String;
  Separator: Integer;
begin
  Result := '';
  Remaining := GetEnv('PATH');
  while Remaining <> '' do
  begin
    Separator := Pos(';', Remaining);
    if Separator = 0 then
    begin
      Directory := Remaining;
      Remaining := '';
    end
    else
    begin
      Directory := Copy(Remaining, 1, Separator - 1);
      Delete(Remaining, 1, Separator);
    end;

    Directory := Trim(Directory);
    if (Length(Directory) >= 2) and (Directory[1] = '"') and
       (Directory[Length(Directory)] = '"') then
      Directory := Copy(Directory, 2, Length(Directory) - 2);
    if Directory <> '' then
    begin
      if Directory[Length(Directory)] = '\' then
        Candidate := Directory + FileName
      else
        Candidate := Directory + '\' + FileName;
      if FileExists(Candidate) then
      begin
        Result := Candidate;
        Exit;
      end;
    end;
  end;
end;

procedure AddToolStatus(const Parent: TWinControl; const Caption: String;
  const FoundPath: String; const Top: Integer; Output: TNewStaticText);
begin
  Output := TNewStaticText.Create(WizardForm);
  Output.Parent := Parent;
  Output.Left := ScaleX(0);
  Output.Top := ScaleY(Top);
  Output.Width := Parent.Width;
  Output.Height := ScaleY(24);
  Output.AutoSize := False;
  if FoundPath = '' then
    Output.Caption := Caption + ': Not found'
  else
    Output.Caption := Caption + ': Found (' + FoundPath + ')';
end;

function CompilerSetting: String;
begin
  if Trim(CompilerPathEdit.Text) <> '' then
    Result := CompilerPathEdit.Text
  else
    Result := CompilerCombo.Text;
end;

function TomlEscape(const Value: String): String;
begin
  Result := Value;
  StringChangeEx(Result, '\', '\\', True);
  StringChangeEx(Result, '"', '\"', True);
  StringChangeEx(Result, #13, '\r', True);
  StringChangeEx(Result, #10, '\n', True);
  StringChangeEx(Result, #9, '\t', True);
end;

function GetCliExeName(Param: String): String;
begin
  Result := Trim(CliNameEdit.Text);
  if Length(Result) < 4 then
    Result := Result + '.exe'
  else if CompareText(Copy(Result, Length(Result) - 3, 4), '.exe') <> 0 then
    Result := Result + '.exe';
end;

function IsCustomCliName: Boolean;
begin
  Result := CompareText(GetCliExeName(''), 'fast.exe') <> 0;
end;

function IsValidCliName(const Value: String): Boolean;
var
  I: Integer;
  Character: String;
begin
  Result := False;
  if (Trim(Value) = '') or (Value = '.') or (Value = '..') then
    Exit;
  for I := 1 to Length(Value) do
  begin
    Character := Copy(Value, I, 1);
    if Pos(Character, 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._-') = 0 then
      Exit;
  end;
  Result := True;
end;

procedure CompilerComboChanged(Sender: TObject);
begin
  if CompilerCombo.Text = 'g++' then
    CompilerPathEdit.Text := GppPath
  else if CompilerCombo.Text = 'clang++' then
    CompilerPathEdit.Text := ClangPath
  else if CompilerCombo.Text = 'cl.exe' then
    CompilerPathEdit.Text := ClPath
  else
    CompilerPathEdit.Text := '';
end;

procedure BrowseCompilerPath(Sender: TObject);
var
  SelectedFile: String;
begin
  SelectedFile := CompilerPathEdit.Text;
  if GetOpenFileName('Select C++ compiler executable', SelectedFile,
    ExtractFileDir(SelectedFile), 'Executable files (*.exe)|*.exe|All files (*.*)|*.*',
    SelectedFile) then
    CompilerPathEdit.Text := SelectedFile;
end;

procedure InitializeWizard;
var
  CompilerLabel: TNewStaticText;
  CompilerPathLabel: TNewStaticText;
  CliNameLabel: TNewStaticText;
begin
  WizardForm.WelcomeLabel2.Caption :=
    'This is a preliminary installer prototype prepared with AI assistance.' + #13#10 +
    'The FastLang logo is original artwork by the project author.' + #13#10 +
    'FastLang does not endorse or encourage AI-generated content.';
  WizardForm.WelcomeLabel2.Height := ScaleY(72);

  GppPath := SearchOnPath('g++.exe');
  ClangPath := SearchOnPath('clang++.exe');
  ClPath := SearchOnPath('cl.exe');
  RustPath := SearchOnPath('rustc.exe');
  CargoPath := SearchOnPath('cargo.exe');

  ToolchainPage := CreateCustomPage(wpWelcome, 'Toolchain status',
    'Choose the C++ compiler and optionally install missing build tools.');
  AddToolStatus(ToolchainPage.Surface, 'g++', GppPath, 8, GppStatus);
  AddToolStatus(ToolchainPage.Surface, 'clang++', ClangPath, 38, ClangStatus);
  AddToolStatus(ToolchainPage.Surface, 'cl.exe', ClPath, 68, ClStatus);
  AddToolStatus(ToolchainPage.Surface, 'rustc', RustPath, 98, RustStatus);
  AddToolStatus(ToolchainPage.Surface, 'cargo', CargoPath, 128, CargoStatus);

  WarningStatus := TNewStaticText.Create(WizardForm);
  WarningStatus.Parent := ToolchainPage.Surface;
  WarningStatus.Left := ScaleX(0);
  WarningStatus.Top := ScaleY(170);
  WarningStatus.Width := ToolchainPage.Surface.Width;
  WarningStatus.Height := ScaleY(42);
  WarningStatus.AutoSize := False;
  if (GppPath = '') and (ClangPath = '') and (ClPath = '') then
    WarningStatus.Caption := 'Warning: No C++ compiler was detected. FastLang native builds may not work.'
  else
    WarningStatus.Caption := 'A C++ compiler is available for native builds.';

  CompilerLabel := TNewStaticText.Create(WizardForm);
  CompilerLabel.Parent := ToolchainPage.Surface;
  CompilerLabel.Left := ScaleX(0);
  CompilerLabel.Top := ScaleY(210);
  CompilerLabel.Caption := 'C++ compiler';
  CompilerCombo := TNewComboBox.Create(WizardForm);
  CompilerCombo.Parent := ToolchainPage.Surface;
  CompilerCombo.Left := ScaleX(0);
  CompilerCombo.Top := ScaleY(230);
  CompilerCombo.Width := ScaleX(140);
  CompilerCombo.Style := csDropDownList;
  CompilerCombo.Items.Add('g++');
  CompilerCombo.Items.Add('clang++');
  CompilerCombo.Items.Add('cl.exe');
  CompilerCombo.Items.Add('Custom');
  if GppPath <> '' then
    CompilerCombo.ItemIndex := 0
  else if ClangPath <> '' then
    CompilerCombo.ItemIndex := 1
  else if ClPath <> '' then
    CompilerCombo.ItemIndex := 2
  else
    CompilerCombo.ItemIndex := 0;

  CompilerPathLabel := TNewStaticText.Create(WizardForm);
  CompilerPathLabel.Parent := ToolchainPage.Surface;
  CompilerPathLabel.Left := ScaleX(150);
  CompilerPathLabel.Top := ScaleY(210);
  CompilerPathLabel.Caption := 'Executable path or command';
  CompilerPathEdit := TNewEdit.Create(WizardForm);
  CompilerPathEdit.Parent := ToolchainPage.Surface;
  CompilerPathEdit.Left := ScaleX(150);
  CompilerPathEdit.Top := ScaleY(230);
  CompilerPathEdit.Width := ToolchainPage.Surface.Width - ScaleX(245);
  CompilerComboChanged(CompilerCombo);
  CompilerCombo.OnChange := @CompilerComboChanged;
  CompilerBrowseButton := TNewButton.Create(WizardForm);
  CompilerBrowseButton.Parent := ToolchainPage.Surface;
  CompilerBrowseButton.Left := ToolchainPage.Surface.Width - ScaleX(85);
  CompilerBrowseButton.Top := ScaleY(228);
  CompilerBrowseButton.Width := ScaleX(80);
  CompilerBrowseButton.Caption := 'Browse...';
  CompilerBrowseButton.OnClick := @BrowseCompilerPath;

  InstallMissingToolsCheck := TNewCheckBox.Create(WizardForm);
  InstallMissingToolsCheck.Parent := ToolchainPage.Surface;
  InstallMissingToolsCheck.Left := ScaleX(0);
  InstallMissingToolsCheck.Top := ScaleY(265);
  InstallMissingToolsCheck.Width := ToolchainPage.Surface.Width;
  InstallMissingToolsCheck.Height := ScaleY(34);
  InstallMissingToolsCheck.Caption := 'Try installing missing C++ and Rust tools with winget (optional)';
  InstallMissingToolsCheck.Checked := False;

  CliPage := CreateCustomPage(ToolchainPage.ID, 'CLI command name',
    'Choose the command name installed in FastLang''s bin folder.');
  CliNameLabel := TNewStaticText.Create(WizardForm);
  CliNameLabel.Parent := CliPage.Surface;
  CliNameLabel.Left := ScaleX(0);
  CliNameLabel.Top := ScaleY(8);
  CliNameLabel.Caption := 'Command name (default: fast)';
  CliNameEdit := TNewEdit.Create(WizardForm);
  CliNameEdit.Parent := CliPage.Surface;
  CliNameEdit.Left := ScaleX(0);
  CliNameEdit.Top := ScaleY(30);
  CliNameEdit.Width := CliPage.Surface.Width;
  CliNameEdit.Text := 'fast';
end;

function IsPathEntry(const Candidate: String; const Entry: String): Boolean;
var
  Value: String;
begin
  Value := Trim(Candidate);
  if (Length(Value) >= 2) and (Value[1] = '"') and
     (Value[Length(Value)] = '"') then
    Value := Copy(Value, 2, Length(Value) - 2);
  Result := Lowercase(Value) = Lowercase(Entry);
end;

function PathContainsEntry(const ExistingPath: String; const Entry: String): Boolean;
var
  Remaining: String;
  Candidate: String;
  Separator: Integer;
begin
  Result := False;
  Remaining := ExistingPath;
  while Remaining <> '' do
  begin
    Separator := Pos(';', Remaining);
    if Separator = 0 then
    begin
      Candidate := Remaining;
      Remaining := '';
    end
    else
    begin
      Candidate := Copy(Remaining, 1, Separator - 1);
      Delete(Remaining, 1, Separator);
    end;
    if IsPathEntry(Candidate, Entry) then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

function ConfigContents: String;
begin
  Result :=
    'library_paths = []' + #13#10 +
    'default_backend = "cpp"' + #13#10 +
    'cxx_compiler = "' + TomlEscape(CompilerSetting) + '"' + #13#10 + #13#10 +
    '[dependencies.sqlite3]' + #13#10 +
    'name = "sqlite3"' + #13#10 +
    'version = "3.36.0"' + #13#10 +
    'url = "https://www.sqlite.org/2021/sqlite-amalgamation-3360000.zip"' + #13#10 +
    'description = "SQLite Embedded Database Engine C Amalgamation"' + #13#10 + #13#10 +
    '[dependencies.curl]' + #13#10 +
    'name = "curl"' + #13#10 +
    'version = "7.80.0"' + #13#10 +
    'url = "https://github.com/curl/curl/archive/refs/tags/curl-7_80_0.zip"' + #13#10 +
    'description = "Command line tool and library for transferring data with URLs"' + #13#10 + #13#10 +
    '[dependencies.zlib]' + #13#10 +
    'name = "zlib"' + #13#10 +
    'version = "1.2.11"' + #13#10 +
    'url = "https://github.com/madler/zlib/archive/refs/tags/v1.2.11.zip"' + #13#10 +
    'description = "Zlib Compression Library"' + #13#10 + #13#10 +
    '[dependencies.openssl]' + #13#10 +
    'name = "openssl"' + #13#10 +
    'version = "3.0.0"' + #13#10 +
    'url = "https://github.com/openssl/openssl/archive/refs/tags/openssl-3.0.0.zip"' + #13#10 +
    'description = "OpenSSL Cryptography and SSL/TLS Toolkit"' + #13#10;
end;

procedure InitializeUserConfig;
var
  ConfigPath: String;
  UserProfile: String;
begin
  UserProfile := GetEnv('USERPROFILE');
  if UserProfile = '' then
    RaiseException('Could not determine the current user profile directory.');
  ConfigPath := UserProfile + '\.fast\config.toml';
  if FileExists(ConfigPath) then
    Exit;
  if not ForceDirectories(ExtractFileDir(ConfigPath)) then
    RaiseException('Could not create the .fast configuration directory.');
  if FileExists(ConfigPath) then
    Exit;
  if not SaveStringToFile(ConfigPath, ConfigContents, False) then
    RaiseException('Could not write the FastLang configuration file.');
end;

procedure AddFastLangToPath;
var
  ExistingPath: String;
  BinPath: String;
begin
  BinPath := ExpandConstant('{app}\bin');
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', ExistingPath) then
    ExistingPath := '';
  if not PathContainsEntry(ExistingPath, BinPath) then
  begin
    if ExistingPath = '' then
      ExistingPath := BinPath
    else
      ExistingPath := BinPath + ';' + ExistingPath;
    RegWriteStringValue(HKCU, 'Environment', 'Path', ExistingPath);
  end;
end;

function InstallWingetPackage(const PackageId: String; const ExtraArgs: String): Boolean;
var
  WingetPath: String;
  ResultCode: Integer;
  Args: String;
begin
  Result := False;
  WingetPath := SearchOnPath('winget.exe');
  if WingetPath = '' then
  begin
    InstallWarning := InstallWarning + 'winget was not found. ';
    Exit;
  end;
  Args := 'install --id ' + PackageId + ' --exact --silent --accept-package-agreements --accept-source-agreements';
  if ExtraArgs <> '' then
    Args := Args + ' ' + ExtraArgs;
  if Exec(WingetPath, Args, '', SW_HIDE, ewWaitUntilTerminated, ResultCode) and
     (ResultCode = 0) then
    Result := True
  else
    InstallWarning := InstallWarning + 'Could not install ' + PackageId + ' with winget. ';
end;

procedure InstallMsys2Gpp;
var
  BashPath: String;
  ResultCode: Integer;
begin
  if InstallWingetPackage('MSYS2.MSYS2', '') then
  begin
    BashPath := 'C:\msys64\usr\bin\bash.exe';
    if FileExists(BashPath) and
       Exec(BashPath, '-lc "pacman -S --noconfirm mingw-w64-ucrt-x86_64-gcc"',
         'C:\msys64', SW_HIDE, ewWaitUntilTerminated, ResultCode) and
       (ResultCode = 0) then
    begin
      CompilerPathEdit.Text := 'C:\msys64\ucrt64\bin\g++.exe';
      InstallWarning := InstallWarning + 'Open a new terminal after installing MSYS2 tools. ';
    end
    else
      InstallWarning := InstallWarning + 'MSYS2 was installed, but g++ setup did not complete. ';
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  CompilerMissing: Boolean;
  CompilerInstalled: Boolean;
  RustMissing: Boolean;
  RustupPath: String;
  UserProfile: String;
  ResultCode: Integer;
begin
  if CurStep = ssPostInstall then
  begin
    if WizardIsTaskSelected('addtopath') then
      AddFastLangToPath;
    if InstallMissingToolsCheck.Checked then
    begin
      CompilerMissing := False;
      if CompilerCombo.Text = 'g++' then
        CompilerMissing := (GppPath = '') and not FileExists(CompilerSetting)
      else if CompilerCombo.Text = 'clang++' then
        CompilerMissing := (ClangPath = '') and not FileExists(CompilerSetting)
      else if CompilerCombo.Text = 'cl.exe' then
        CompilerMissing := (ClPath = '') and not FileExists(CompilerSetting)
      else
        CompilerMissing := not FileExists(CompilerSetting);
      RustMissing := (RustPath = '') or (CargoPath = '');
      InstallWarning := '';
      if CompilerMissing then
      begin
        if CompilerCombo.Text = 'clang++' then
        begin
          CompilerInstalled := InstallWingetPackage('LLVM.LLVM', '');
          if CompilerInstalled then
            CompilerPathEdit.Text := 'C:\Program Files\LLVM\bin\clang++.exe';
        end
        else if CompilerCombo.Text = 'cl.exe' then
          CompilerInstalled := InstallWingetPackage('Microsoft.VisualStudio.2022.BuildTools',
            '--override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"')
        else if CompilerCombo.Text = 'g++' then
          InstallMsys2Gpp;
        if (CompilerCombo.Text = 'Custom') and CompilerMissing then
          InstallWarning := InstallWarning +
            'The selected custom compiler cannot be installed automatically. ';
      end;
      if RustMissing and InstallWingetPackage('Rustlang.Rustup', '') then
      begin
        RustupPath := SearchOnPath('rustup.exe');
        if RustupPath = '' then
        begin
          UserProfile := GetEnv('USERPROFILE');
          if UserProfile <> '' then
            RustupPath := UserProfile + '\.cargo\bin\rustup.exe';
        end;
        if FileExists(RustupPath) then
        begin
          if not Exec(RustupPath, 'toolchain install stable', '', SW_HIDE,
            ewWaitUntilTerminated, ResultCode) or (ResultCode <> 0) then
            InstallWarning := InstallWarning + 'Rust was installed, but the stable toolchain setup did not complete. ';
        end
        else
          InstallWarning := InstallWarning + 'Rustup was installed, but rustup.exe was not found. ';
      end;
      if InstallWarning <> '' then
        MsgBox(InstallWarning + #13#10 + 'FastLang is installed; the missing tools can be installed later.',
          mbInformation, MB_OK);
    end;
    if WizardIsTaskSelected('initializeconfig') then
      InitializeUserConfig;
  end;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if CurPageID = ToolchainPage.ID then
  begin
    if (CompilerCombo.Text = 'Custom') and (Trim(CompilerPathEdit.Text) = '') then
    begin
      MsgBox('Enter the custom C++ compiler executable or choose a built-in compiler.',
        mbError, MB_OK);
      Result := False;
    end;
  end
  else if CurPageID = CliPage.ID then
  begin
    if not IsValidCliName(Trim(CliNameEdit.Text)) then
    begin
      MsgBox('Use a CLI name containing only letters, numbers, period, underscore, or hyphen.',
        mbError, MB_OK);
      Result := False;
    end;
  end;
end;

procedure RemoveFastLangFromPath;
var
  ExistingPath: String;
  BinPath: String;
  Remaining: String;
  Candidate: String;
  UpdatedPath: String;
  Separator: Integer;
begin
  BinPath := ExpandConstant('{app}\bin');
  if RegQueryStringValue(HKCU, 'Environment', 'Path', ExistingPath) and
     PathContainsEntry(ExistingPath, BinPath) then
  begin
    Remaining := ExistingPath;
    UpdatedPath := '';
    while Remaining <> '' do
    begin
      Separator := Pos(';', Remaining);
      if Separator = 0 then
      begin
        Candidate := Remaining;
        Remaining := '';
      end
      else
      begin
        Candidate := Copy(Remaining, 1, Separator - 1);
        Delete(Remaining, 1, Separator);
      end;
      if (Trim(Candidate) <> '') and not IsPathEntry(Candidate, BinPath) then
      begin
        if UpdatedPath <> '' then
          UpdatedPath := UpdatedPath + ';';
        UpdatedPath := UpdatedPath + Candidate;
      end;
    end;
    RegWriteStringValue(HKCU, 'Environment', 'Path', UpdatedPath);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    RemoveFastLangFromPath;
end;