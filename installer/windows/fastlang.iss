#ifndef AppVersion
  #define AppVersion "0.1.6-a4nsnf"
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
OutputBaseFilename=FastLang-Setup-{#AppVersion}-x64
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
  SelectedCompiler: String;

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

procedure InitializeWizard;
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

  SelectedCompiler := 'g++';
  if GppPath <> '' then
    SelectedCompiler := 'g++'
  else if ClangPath <> '' then
    SelectedCompiler := 'clang++'
  else if ClPath <> '' then
    SelectedCompiler := 'cl';

  ToolchainPage := CreateCustomPage(wpWelcome, 'Toolchain status',
    'The installer checks for native and Rust toolchains.');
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
    'cxx_compiler = "' + SelectedCompiler + '"' + #13#10 + #13#10 +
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
begin
  ConfigPath := ExpandConstant('{userprofile}\.fast\config.toml');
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

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    if WizardIsTaskSelected('addtopath') then
      AddFastLangToPath;
    if WizardIsTaskSelected('initializeconfig') then
      InitializeUserConfig;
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