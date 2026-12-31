# Exercise the actual stock installer, never the stock desktop or updater.
param(
    [Parameter(Mandatory)][string]$StockInstaller,
    [Parameter(Mandatory)][string]$FixtureInstaller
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
$root = Join-Path $env:RUNNER_TEMP 'legacy installer qualification'
$target = Join-Path $env:LOCALAPPDATA 'Programs\RivalHub Demo Uploader'
$data = Join-Path $env:LOCALAPPDATA 'RivalHub Demo Uploader'
$key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\{7647899F-A612-4C70-9B49-B7D289609F32}_is1'
$link = Join-Path ([Environment]::GetFolderPath('Programs')) 'RivalHub Demo Uploader.lnk'
$desktopLink = Join-Path ([Environment]::GetFolderPath('Desktop')) 'RivalHub Demo Uploader.lnk'
foreach ($path in $root, $target, $data, $key, $link, $desktopLink) {
    if (Test-Path -LiteralPath $path) { throw "Nonempty legacy fixture: $path" }
}
if (Get-Process -Name 'rivalhub-demo-uploader' -ErrorAction SilentlyContinue) {
    throw 'A legacy uploader is already running.'
}
New-Item -ItemType Directory -Path $root, $data | Out-Null
$env:RIVALHUB_UPLOADER_LEGACY_FIXTURE_ROOT = $data
$marker = Join-Path $data '.rivalhub-uploader-legacy-fixture'
$connection = Join-Path $data 'connection.json'
$userData = Join-Path $data 'synthetic-user-data.txt'
New-Item -ItemType File -Path $marker | Out-Null
Set-Content -LiteralPath $connection -NoNewline '{"baseUrl":"http://127.0.0.1:43123","pairingId":"synthetic-browser-intent"}'
Set-Content -LiteralPath $userData -NoNewline 'keep user bytes'
$before = @(Get-FileHash -LiteralPath $connection, $userData)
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

function Assert-Registration($Version) {
    $entry = Get-ItemProperty -LiteralPath $key
    if ($entry.DisplayVersion -ne $Version -or
        $entry.'Inno Setup: App Path'.TrimEnd('\') -ne $target) {
        throw "Expected version $Version in the original HKCU AppId and default directory."
    }
    $shell = New-Object -ComObject WScript.Shell
    foreach ($shortcut in $link, $desktopLink) {
        if (!(Test-Path -LiteralPath $shortcut -PathType Leaf)) { throw "Missing shortcut $shortcut" }
        $entry = $shell.CreateShortcut($shortcut)
        if ($entry.TargetPath -ne $desktop -or $entry.Arguments -or
            $entry.WorkingDirectory.TrimEnd('\') -ne $target) {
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
    $proc.Refresh()
    if (!$proc.CloseMainWindow()) { throw 'The ready desktop did not accept a normal close.' }
    if (!$proc.WaitForExit(10000)) { throw 'The ready desktop did not exit within 10 seconds after normal close.' }
    if ($proc.ExitCode -ne 0) { throw "The ready desktop exited with code $($proc.ExitCode)." }
    Write-Host 'Installed desktop closed normally.'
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
$uninstaller = @(Get-ChildItem -LiteralPath $target -Filter 'unins*.exe' -File)
if ($uninstaller.Count -ne 1) { throw 'Expected a single uninstaller for the shared AppId.' }
$result = Start-Process -FilePath $uninstaller[0].FullName -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' -WindowStyle Hidden -Wait -PassThru
if ($result.ExitCode -ne 0) { throw 'Fixture uninstall failed.' }
foreach ($path in $desktop, $cli, $exporter, $key, $link, $desktopLink) {
    if (Test-Path -LiteralPath $path) { throw "Installed program file or registration remained: $path" }
}
Assert-Preserved
Run-Setup $StockInstaller stock-reinstall
Assert-Registration '1.0.1'
if ((Get-FileHash -LiteralPath $desktop).Hash -ne $stockExeDigest) { throw 'Reinstalled stock executable bytes differ.' }
Assert-Preserved
Write-Host 'Default-path install, rejected setup, native CLI, repair, downgrade refusal and explicit stock reinstall verified.'
if ($guiFailure) { throw $guiFailure }
