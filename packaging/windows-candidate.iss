; Test-only managed install. Do not use this identity in the legacy upgrade lane.
[Setup]
AppId={{12ABE3BA-65F8-443A-85BC-BCE513F36443}
AppName=RivalHub Uploader Private Candidate
AppVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\RivalHub Uploader Private Candidate
DisableDirPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
; x64 is the x64-only name in the candidate's Inno 6.2.2 compiler.
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
MinVersion=10.0.17763
OutputDir={#OutputDir}
OutputBaseFilename=RivalHub-Uploader-Private-Candidate-{#AppVersion}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
UsePreviousAppDir=no
CloseApplications=no
RestartApplications=no
SetupLogging=yes

[Files]
Source: "{#PayloadDir}\rivalhub-uploader.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\rivalhub-uploader-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\tools\cs2df.exe"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "{#PayloadDir}\tools\LICENSE"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "{#PayloadDir}\tools\README.md"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "{#PayloadDir}\tools\THIRD-PARTY-LICENSES.txt"; DestDir: "{app}\tools"; Flags: ignoreversion

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if CompareText(RemoveBackslashUnlessRoot(ExpandFileName(WizardDirValue)),
    ExpandConstant('{localappdata}\Programs\RivalHub Uploader Private Candidate')) <> 0 then
    Result := 'The private candidate requires its separate test installation directory.';
end;
