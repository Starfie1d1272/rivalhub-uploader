param(
    [Parameter(Mandatory)][string]$ExporterArchive,
    [Parameter(Mandatory)][string]$OutputDir,
    [string]$Iscc,
    [switch]$LegacyFixture
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if (!$IsWindows -or [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'Run this script on native Windows x64.'
}

if ($LegacyFixture -and (!$Iscc -or $env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted')) {
    throw 'The same-AppId fixture is only built with ISCC on a disposable GitHub-hosted runner.'
}
$Features = if ($LegacyFixture) { 'desktop,legacy-fixture' } else { 'desktop,private-candidate' }

$Archive = (Resolve-Path -LiteralPath $ExporterArchive).Path
$PackageSha = 'e0fb7b01e0562a9c10422a5788d6ca4e5d0b4078eeb2fd85bc453d87eb0c0c48'
if ((Get-FileHash -LiteralPath $Archive).Hash -ne $PackageSha) {
    throw 'Expected the official Windows x64 CS2DF 6.2.0 archive.'
}
if (Test-Path -LiteralPath $OutputDir) { throw 'Choose a new output directory.' }
$Out = (New-Item -ItemType Directory -Path $OutputDir).FullName
$Source = (Resolve-Path "$PSScriptRoot/..").Path
$Build = New-Item -ItemType Directory -Path "$Out/build"
Push-Location $Source
try {
    cargo build --offline --locked --release --features $Features --bins --target x86_64-pc-windows-msvc --target-dir $Build.FullName
} finally {
    Pop-Location
}
$Bins = "$Build/x86_64-pc-windows-msvc/release"
$Payload = (New-Item -ItemType Directory -Path "$Out/payload").FullName
Copy-Item -LiteralPath "$Bins/rivalhub-uploader.exe", "$Bins/rivalhub-uploader-desktop.exe", "$Source/LICENSE" -Destination $Payload
$Tools = (New-Item -ItemType Directory -Path "$Payload/tools").FullName
Expand-Archive -LiteralPath $Archive -DestinationPath $Tools
$Cli = "$Payload/rivalhub-uploader.exe"
$Exporter = "$Tools/cs2df.exe"
$Version = (& $Cli version --json | ConvertFrom-Json).version
if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw 'Expected a numeric candidate version.' }
& $Cli exporter $Exporter --json
if ((& $Exporter --version) -ne 'cs2df 6.2.0') { throw 'CS2DF version mismatch.' }

if (!$LegacyFixture) {
    Compress-Archive -Path "$Payload/*" -DestinationPath "$Out/rivalhub-uploader-candidate-$Version-windows-x64-portable.zip"
}
if ($Iscc) {
    $Compiler = (Resolve-Path -LiteralPath $Iscc).Path
    New-Item -ItemType Directory -Path "$Out/setup" | Out-Null
    $Definition = if ($LegacyFixture) { 'windows-legacy-fixture.iss' } else { 'windows-candidate.iss' }
    & $Compiler "/DAppVersion=$Version" "/DPayloadDir=$Payload" "/DOutputDir=$Out\setup" "$PSScriptRoot/../packaging/$Definition"
}
Get-ChildItem -LiteralPath $Out -Filter '*.zip' | Get-FileHash
if ($Iscc) { Get-ChildItem -LiteralPath "$Out/setup" -Filter '*.exe' | Get-FileHash }
