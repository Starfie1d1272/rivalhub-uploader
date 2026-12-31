; Non-distributable fixture. The normal private installer uses a separate AppId.
#define LegacyKey "Software\Microsoft\Windows\CurrentVersion\Uninstall\{7647899F-A612-4C70-9B49-B7D289609F32}_is1"
#define StockVersion "1.0.1"
#define FixtureVersion "1.0.2"

[Setup]
AppId={{7647899F-A612-4C70-9B49-B7D289609F32}
AppName=RivalHub Demo Uploader
AppVersion={#FixtureVersion}
DefaultDirName={localappdata}\Programs\RivalHub Demo Uploader
DisableDirPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
MinVersion=10.0.17763
OutputDir={#OutputDir}
OutputBaseFilename=RivalHub-Uploader-Legacy-Qualification-ONLY
Compression=lzma2
SolidCompression=yes
UsePreviousAppDir=yes
UninstallLogMode=append
CloseApplications=no
RestartApplications=no
SetupLogging=yes

[Files]
Source: "{#PayloadDir}\rivalhub-uploader.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\rivalhub-uploader-desktop.exe"; DestDir: "{app}"; DestName: "rivalhub-demo-uploader.exe"; Flags: ignoreversion
Source: "{#PayloadDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\tools\cs2df.exe"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "{#PayloadDir}\tools\LICENSE"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "{#PayloadDir}\tools\README.md"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "{#PayloadDir}\tools\THIRD-PARTY-LICENSES.txt"; DestDir: "{app}\tools"; Flags: ignoreversion

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  RegisteredDir, InstalledVersion, Target, Fixture, RunnerTemp, CustomTarget: String;
begin
  Result := 'Only the disposable GitHub-hosted legacy fixture can install this package.';
  if (GetEnv('GITHUB_ACTIONS') <> 'true') or
     (GetEnv('RUNNER_ENVIRONMENT') <> 'github-hosted') then Exit;
  Fixture := ExpandConstant('{localappdata}\RivalHub Demo Uploader');
  if (GetEnv('RIVALHUB_UPLOADER_LEGACY_FIXTURE_ROOT') <> Fixture) or
     not FileExists(Fixture + '\.rivalhub-uploader-legacy-fixture') then Exit;
  Result := 'The required 1.0.1 fixture or its installed qualification build was not found.';
  if not RegQueryStringValue(HKCU64, '{#LegacyKey}', 'Inno Setup: App Path', RegisteredDir) then Exit;
  if not RegQueryStringValue(HKCU64, '{#LegacyKey}', 'DisplayVersion', InstalledVersion) then Exit;
  if (InstalledVersion <> '{#StockVersion}') and (InstalledVersion <> '{#FixtureVersion}') then Exit;
  Target := RemoveBackslashUnlessRoot(ExpandFileName(WizardDirValue));
  Result := 'Setup must use the original registered fixture directory.';
  if (CompareText(Target, RemoveBackslashUnlessRoot(ExpandFileName(RegisteredDir))) <> 0) or
     (CompareText(Target, GetEnv('RIVALHUB_UPLOADER_LEGACY_FIXTURE_INSTALL_DIR')) <> 0) then Exit;
  RunnerTemp := GetEnv('RUNNER_TEMP');
  if RunnerTemp = '' then Exit;
  { Fixed Unicode custom path under the disposable runner's temp directory. }
  CustomTarget := ExpandFileName(AddBackslash(RunnerTemp) +
    'legacy installer qualification unicode\' + #31243#24207 + ' ' + #20013#25991 + ' ' + #31354#26684);
  if (CompareText(Target, ExpandConstant('{localappdata}\Programs\RivalHub Demo Uploader')) <> 0) and
     (CompareText(Target, CustomTarget) <> 0) then Exit;
  Result := '';
end;
