# Exercise the actual stock installer, never the stock desktop or updater.
param(
    [Parameter(Mandatory)][string]$StockInstaller,
    [Parameter(Mandatory)][string]$FixtureInstaller,
    [Parameter(Mandatory)][ValidateSet('default', 'unicode')][string]$Case
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if (!$IsWindows -or $env:GITHUB_ACTIONS -cne 'true' -or
    $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or !$env:RUNNER_TEMP -or !$env:LOCALAPPDATA) {
    throw 'Requires a disposable GitHub-hosted Windows runner.'
}
$stockDigest = 'a9f0a129e6a64c194f63150f214aa9b7f83cf51b96f7f40d1eaf447c06b2c243'
if ((Get-FileHash -LiteralPath $StockInstaller).Hash -ne $stockDigest) {
    throw 'The stock installer must be the exact 1.0.1 release asset.'
}
$root = Join-Path $env:RUNNER_TEMP "legacy installer qualification $Case"
$target = if ($Case -eq 'unicode') {
    Join-Path $root '程序 中文 空格'
} else {
    Join-Path $env:LOCALAPPDATA 'Programs\RivalHub Demo Uploader'
}
$data = Join-Path $env:LOCALAPPDATA 'RivalHub Demo Uploader'
$preservedName = "RivalHub Demo Uploader.$Case-fixture"
$preservedData = Join-Path $env:LOCALAPPDATA $preservedName
Write-Host "Qualification case: $Case"
$key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\{7647899F-A612-4C70-9B49-B7D289609F32}_is1'
$link = Join-Path ([Environment]::GetFolderPath('Programs')) 'RivalHub Demo Uploader.lnk'
$desktopLink = Join-Path ([Environment]::GetFolderPath('Desktop')) 'RivalHub Demo Uploader.lnk'
foreach ($path in $root, $target, $data, $preservedData, $key, $link, $desktopLink) {
    if (Test-Path -LiteralPath $path) { throw "Nonempty legacy fixture: $path" }
}
if (Get-Process -Name 'rivalhub-demo-uploader' -ErrorAction SilentlyContinue) {
    throw 'A legacy uploader is already running.'
}
New-Item -ItemType Directory -Path $root, $data | Out-Null
$env:RIVALHUB_UPLOADER_LEGACY_FIXTURE_ROOT = $data
$env:RIVALHUB_UPLOADER_LEGACY_FIXTURE_INSTALL_DIR = $target
$marker = Join-Path $data '.rivalhub-uploader-legacy-fixture'
$connection = Join-Path $data 'connection.json'
$userData = Join-Path $data 'synthetic-user-data.txt'
$instanceLock = Join-Path $data 'uploader.instance.lock'
New-Item -ItemType File -Path $marker | Out-Null
Set-Content -LiteralPath $connection -NoNewline '{"baseUrl":"http://127.0.0.1:43123","pairingId":"synthetic-browser-intent"}'
Set-Content -LiteralPath $userData -NoNewline 'keep user bytes'
Set-Content -LiteralPath $instanceLock -NoNewline -Encoding ascii '1'
$before = @(Get-FileHash -LiteralPath $connection, $userData, $instanceLock)
$desktop = Join-Path $target 'rivalhub-demo-uploader.exe'
$cli = Join-Path $target 'rivalhub-uploader.exe'
$exporter = Join-Path $target 'tools\cs2df.exe'
$state = Join-Path $data 'rust-compat-v1'

function Run-Setup($Exe, $Label, $Destination = $target, $Reject = '') {
    $log = Join-Path $root "$Label.log"
    # Stock [Run] is skipped for a silent install unless DAK_UPDATE_RELAUNCH is provided.
    $arguments = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/SP-', '/NOCLOSEAPPLICATIONS',
        '/TASKS=desktopicon', "/DIR=""$Destination""", "/LOG=""$log""")
    $proc = Start-Process -FilePath $Exe -ArgumentList $arguments -WindowStyle Hidden -Wait -PassThru
    if (!(Test-Path -LiteralPath $log -PathType Leaf)) { throw "Missing Setup log for $Label" }
    $setupLog = Get-Content -LiteralPath $log -Raw
    if ($Reject) {
        if ($proc.ExitCode -eq 0 -or !$setupLog.Contains($Reject)) {
            throw "$Label did not produce the expected refusal (exit $($proc.ExitCode))."
        }
    } elseif ($proc.ExitCode -ne 0) {
        throw "$Label failed (exit $($proc.ExitCode)): $($setupLog -split '\r?\n' | Select-Object -Last 16 | Out-String)"
    }
    if ($Exe -eq $StockInstaller -and
        ($setupLog -match 'DAK installer updateMode=1|-- Run entry --' -or
         (Get-Process -Name 'rivalhub-demo-uploader' -ErrorAction SilentlyContinue))) {
        throw 'The stock desktop or updater must not run during this fixture.'
    }
    Write-Host "$Label exit=$($proc.ExitCode)"
}

# Reuse the old fixture's Unicode IShellLinkW reader; WScript can return ANSI paths.
if (-not ('UploaderFixtureShortcut' -as [type])) {
Add-Type @'
using System;
using System.Text;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
[ComImport, Guid("000214F9-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface UploaderFixtureShellLinkW {
  void GetPath([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder path, int max, IntPtr data, uint flags);
  void GetIDList(out IntPtr value);
  void SetIDList(IntPtr value);
  void GetDescription([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder value, int max);
  void SetDescription([MarshalAs(UnmanagedType.LPWStr)] string value);
  void GetWorkingDirectory([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder value, int max);
  void SetWorkingDirectory([MarshalAs(UnmanagedType.LPWStr)] string value);
  void GetArguments([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder value, int max);
}
public static class UploaderFixtureShortcut {
  public static string[] Read(string path) {
    var link = (UploaderFixtureShellLinkW)Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid("00021401-0000-0000-C000-000000000046")));
    try {
      ((IPersistFile)link).Load(path, 0);
      var target = new StringBuilder(32768); var directory = new StringBuilder(32768);
      link.GetPath(target, target.Capacity, IntPtr.Zero, 4);
      link.GetWorkingDirectory(directory, directory.Capacity);
      var arguments = new StringBuilder(32768);
      link.GetArguments(arguments, arguments.Capacity);
      return new string[] {target.ToString(), directory.ToString(), arguments.ToString()};
    } finally { Marshal.FinalReleaseComObject(link); }
  }
}
'@
}

function Assert-Registration($Version) {
    $entry = Get-ItemProperty -LiteralPath $key
    if ($entry.DisplayVersion -ne $Version -or
        $entry.'Inno Setup: App Path'.TrimEnd('\') -ne $target) {
        throw "Expected version $Version in the original HKCU AppId and registered directory."
    }
    foreach ($shortcut in $link, $desktopLink) {
        if (!(Test-Path -LiteralPath $shortcut -PathType Leaf)) { throw "Missing shortcut $shortcut" }
        $entry = [UploaderFixtureShortcut]::Read($shortcut)
        if ($entry[0] -ne $desktop -or $entry[2] -or $entry[1].TrimEnd('\') -ne $target) {
            throw 'The legacy no-argument shortcut changed.'
        }
    }
}

function Assert-Preserved {
    foreach ($original in $before) {
        if ((Get-FileHash -LiteralPath $original.Path).Hash -ne $original.Hash) {
            throw "Legacy fixture data was changed: $($original.Path)"
        }
    }
}

function Wait-ForFixtureReady($Process) {
    # Match the status returned via the real Rust IPC bridge, not the initial HTML.
    # Windows PowerShell supplies the native UI Automation assemblies on this worker.
    $probe = @'
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
$proc = Get-Process -Id __UPLOADER_PID__
$condition = [Windows.Automation.PropertyCondition]::new(
    [Windows.Automation.AutomationElement]::NameProperty,
    '请为此隔离测试重新配对设备。旧版授权保留不变。'
)
for ($attempt = 0; $attempt -lt 80; $attempt++) {
    $proc.Refresh()
    if ($proc.HasExited) { exit 3 }
    if ($proc.MainWindowHandle -ne [IntPtr]::Zero) {
        $window = [Windows.Automation.AutomationElement]::FromHandle($proc.MainWindowHandle)
        if ($window.FindFirst([Windows.Automation.TreeScope]::Descendants, $condition)) { exit 0 }
    }
    Start-Sleep -Milliseconds 250
}
exit 4
'@
    $probe = $probe.Replace('__UPLOADER_PID__', [string]$Process.Id)
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($probe))
    $uia = Start-Process powershell.exe -ArgumentList '-NoProfile', '-NonInteractive', '-EncodedCommand', $encoded -WindowStyle Hidden -PassThru
    if (!$uia.WaitForExit(30000)) {
        Stop-Process -Id $uia.Id -Force
        throw 'Native UI Automation probe timed out.'
    }
    if ($uia.ExitCode -ne 0) { throw "Isolated pairing did not render through the native IPC bridge (probe exit $($uia.ExitCode))." }
}

Run-Setup $StockInstaller stock-install
Assert-Registration '1.0.1'
$stockExeDigest = (Get-FileHash -LiteralPath $desktop).Hash
if (Test-Path -LiteralPath $state) { throw 'Unexpected Rust state before candidate installation.' }

$env:RIVALHUB_UPLOADER_LEGACY_FIXTURE_ROOT = ''
try { Run-Setup $FixtureInstaller unmarked-fixture $target 'Only the disposable GitHub-hosted legacy fixture' }
finally { $env:RIVALHUB_UPLOADER_LEGACY_FIXTURE_ROOT = $data }
$env:RIVALHUB_UPLOADER_LEGACY_FIXTURE_INSTALL_DIR = Join-Path $root 'foreign'
try { Run-Setup $FixtureInstaller wrong-designation $target 'Setup must use the original registered fixture directory' }
finally { $env:RIVALHUB_UPLOADER_LEGACY_FIXTURE_INSTALL_DIR = $target }
Run-Setup $FixtureInstaller wrong-directory (Join-Path $root 'foreign') 'Setup must use the original registered fixture directory'
Assert-Registration '1.0.1'
if ((Get-FileHash -LiteralPath $desktop).Hash -ne $stockExeDigest) { throw 'Rejected setup modified the old executable.' }
Assert-Preserved

Run-Setup $FixtureInstaller same-appid-install
Assert-Registration '1.0.2'
$fixtureExeDigest = (Get-FileHash -LiteralPath $desktop).Hash
if ($fixtureExeDigest -eq $stockExeDigest) { throw 'The old entry did not receive the fixture desktop.' }
& $cli exporter $exporter --json
if ((& $exporter --version) -ne 'cs2df 6.2.0') { throw 'Installed exporter version mismatch.' }

# Exercise the stock exclusive byte-0/length-1 lock, without starting the stock desktop.
function Open-InstanceLock {
    [IO.File]::Open($instanceLock, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::ReadWrite)
}
function Assert-FixtureLaunchRefused {
    $second = Start-Process -FilePath $desktop -WorkingDirectory $target -WindowStyle Hidden -PassThru
    try {
        if (!$second.WaitForExit(10000) -or $second.ExitCode -ne 2) {
            throw 'An occupied stock instance lock did not reject the Rust fixture.'
        }
    } finally {
        if (!$second.HasExited) {
            [void]$second.CloseMainWindow()
            if (!$second.WaitForExit(3000)) { Stop-Process -Id $second.Id -Force }
        }
    }
}
$oldLock = Open-InstanceLock
try {
    $oldLock.Lock(0, 1)
    Assert-FixtureLaunchRefused
    if (Test-Path -LiteralPath $state) { throw 'A blocked fixture initialized its state directory.' }
} finally {
    $oldLock.Dispose()
}
Write-Host 'Stock-style byte lock rejected the native fixture before state initialization.'

$guiFailure = $null
$proc = Start-Process -FilePath $desktop -WorkingDirectory $target -PassThru
try {
    for ($attempt = 0; $attempt -lt 80; $attempt++) {
        $proc.Refresh()
        if ($proc.HasExited) { throw "Installed desktop exited before showing a window: $($proc.ExitCode)" }
        if ($proc.MainWindowHandle -ne [IntPtr]::Zero) { break }
        Start-Sleep -Milliseconds 250
    }
    # The app makes its window visible only after creating WebView2. The
    # incognito browser is not required to materialize a cache directory.
    if ($proc.MainWindowHandle -eq [IntPtr]::Zero -or !(Test-Path -LiteralPath $state -PathType Container)) {
        throw 'Installed no-argument desktop did not show a window with an isolated job root.'
    }
    Wait-ForFixtureReady $proc
    Write-Host 'Installed no-argument desktop rendered isolated pairing through the native bridge.'
    $probe = Open-InstanceLock
    try {
        $blocked = $false
        try { $probe.Lock(0, 1) } catch [IO.IOException] { $blocked = $true }
        if (!$blocked) {
            $probe.Unlock(0, 1)
            throw 'Running Rust fixture did not hold the stock byte lock.'
        }
    } finally { $probe.Dispose() }
    Assert-FixtureLaunchRefused
    $proc.Refresh()
    if (!$proc.CloseMainWindow()) { throw 'The ready desktop did not accept a normal close.' }
    if (!$proc.WaitForExit(10000)) { throw 'The ready desktop did not exit within 10 seconds after normal close.' }
    if ($proc.ExitCode -ne 0) { throw "The ready desktop exited with code $($proc.ExitCode)." }
    $probe = Open-InstanceLock
    try { $probe.Lock(0, 1); $probe.Unlock(0, 1) } finally { $probe.Dispose() }
    Write-Host 'Installed desktop closed normally and released the original instance lock.'
} catch {
    # Check the independent installer stages after disposing of our process,
    # but retain a red qualification if the GUI failed.
    $guiFailure = $_
    Write-Warning $_.Exception.Message
} finally {
    if (!$proc.HasExited) {
        Stop-Process -Id $proc.Id -Force
        if (!$proc.WaitForExit(10000)) { throw 'Fixture desktop still running; refusing further installation.' }
    }
}
Assert-Preserved

Remove-Item -LiteralPath $exporter
Run-Setup $FixtureInstaller fixture-repair
& $cli exporter $exporter --json
Run-Setup $StockInstaller downgrade-rejected $target 'DAK installer stage=directory.rejected'
Assert-Registration '1.0.2'
if ((Get-FileHash -LiteralPath $desktop).Hash -ne $fixtureExeDigest) { throw 'Rejected downgrade modified the new executable.' }
Assert-Preserved

# This is an explicit fixture uninstall and clean reinstall, not in-place rollback.
function Remove-FixtureInstallation {
    $uninstaller = @(Get-ChildItem -LiteralPath $target -Filter 'unins*.exe' -File)
    if ($uninstaller.Count -ne 1) { throw 'Expected a single uninstaller for the shared AppId.' }
    $result = Start-Process -FilePath $uninstaller[0].FullName -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' -WindowStyle Hidden -Wait -PassThru
    if ($result.ExitCode -ne 0) { throw 'Fixture uninstall failed.' }
    foreach ($path in $desktop, $cli, $exporter, $key, $link, $desktopLink) {
        if (Test-Path -LiteralPath $path) { throw "Installed program file or registration remained: $path" }
    }
    Assert-Preserved
}
Remove-FixtureInstallation
Run-Setup $StockInstaller stock-reinstall
Assert-Registration '1.0.1'
if ((Get-FileHash -LiteralPath $desktop).Hash -ne $stockExeDigest) { throw 'Reinstalled stock executable bytes differ.' }
Assert-Preserved
Write-Host "$Case path install, rejected setup, native CLI, repair, downgrade refusal and explicit stock reinstall verified."
# Preserve this synthetic profile intact before the next disposable install.
Remove-FixtureInstallation
$local = (Resolve-Path -LiteralPath $env:LOCALAPPDATA).Path
if ((Resolve-Path -LiteralPath $data).Path -ne (Join-Path $local 'RivalHub Demo Uploader') -or
    ((Get-Item -LiteralPath $data).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
    $preservedData -ne (Join-Path $local $preservedName) -or (Test-Path -LiteralPath $preservedData)) {
    throw 'Unexpected fixture profile or preservation target.'
}
Rename-Item -LiteralPath $data -NewName $preservedName
foreach ($original in $before) {
    $preserved = Join-Path $preservedData (Split-Path -Leaf $original.Path)
    if ((Get-FileHash -LiteralPath $preserved).Hash -ne $original.Hash) { throw 'Preserved fixture data changed.' }
}
if ($guiFailure) { throw $guiFailure }
