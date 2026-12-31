#!/usr/bin/env bash
# Run against stock 1.0.1 and the unpublished 1.0.2 DMG only on a disposable worker.
set -euo pipefail
if [[ $# != 2 || $(uname -s) != Darwin || $(uname -m) != arm64 ||
      ${GITHUB_ACTIONS:-} != true || ${RUNNER_ENVIRONMENT:-} != github-hosted ||
      -z ${RUNNER_TEMP:-} ]]; then
    echo 'Requires stock and fixture DMGs on a disposable GitHub-hosted macOS ARM64 runner.' >&2
    exit 1
fi
digest() { shasum -a 256 "$1" | awk '{print $1}'; }
[[ $(digest "$1") == 45b88ac1082672ba430b69dd959981d2802024eb12ffa2f5feb6de7815d07125 ]]
hdiutil verify "$1"
hdiutil verify "$2"
printf 'source=%s stock_dmg=%s fixture_dmg=%s\n' "$(git rev-parse HEAD)" "$(digest "$1")" "$(digest "$2")"

umask 077
root="$(mktemp -d "$RUNNER_TEMP/uploader-manual-dmg.XXXXXX")"
mount="$root/mount"
mkdir "$mount" "$root/Applications"
app_name='RivalHub Demo Uploader.app'
app="$root/Applications/$app_name"
desktop="$app/Contents/MacOS/rivalhub-demo-uploader"
info="$app/Contents/Info.plist"
data="$HOME/Library/Application Support/RivalHub Demo Uploader"
[[ ! -e "$data" && ! -L "$data" && ! -L "$(dirname "$data")" ]]
mkdir -p "$data"
state="$data/rust-compat-v1"
origin=http://127.0.0.1:43127
account="$(printf '%s' "$origin" | shasum -a 256 | awk '{print $1}')"
service=com.starfie1d.rivalhub-demo-uploader
fixture_value='synthetic-legacy-fixture-bearer'
mounted=false
seeded=false
cleanup() {
    if "$mounted"; then hdiutil detach "$mount"; fi
    if "$seeded"; then security delete-generic-password -s "$service" -a "$account" >/dev/null; fi
}
trap cleanup EXIT

# Original on-disk layout and native Keychain service/account contract.
touch "$data/.rivalhub-uploader-legacy-fixture"
printf '{"baseUrl":"%s","pairingId":"synthetic-browser-intent"}' "$origin" > "$data/connection.json"
printf 'keep user bytes' > "$data/synthetic-user-data.txt"
printf '1' > "$data/uploader.instance.lock"
shasum -a 256 "$data/connection.json" "$data/synthetic-user-data.txt" "$data/uploader.instance.lock" > "$root/original.sha256"
# No -U: an unexpected existing item causes the fixture to fail rather than overwrite.
security add-generic-password -s "$service" -a "$account" -w "$fixture_value" -T /usr/bin/security
seeded=true
assert_preserved() {
    shasum -a 256 -c "$root/original.sha256"
    [[ $(security find-generic-password -s "$service" -a "$account" -w) == "$fixture_value" ]]
}

copy_app() {
    [[ ! -e "$app" && ! -L "$app" ]]
    hdiutil attach "$1" -readonly -nobrowse -noautoopen -mountpoint "$mount"
    mounted=true
    [[ -L "$mount/Applications" && $(readlink "$mount/Applications") == /Applications ]]
    ditto "$mount/$app_name" "$app"
    hdiutil detach "$mount"
    mounted=false
    [[ $(plutil -extract CFBundleIdentifier raw "$info") == dev.cs2dak.rivalhub-uploader ]]
    [[ $(plutil -extract CFBundleExecutable raw "$info") == rivalhub-demo-uploader ]]
    [[ $(lipo -archs "$desktop") == arm64 ]]
}

# A fresh copy from stock. Never start stock's background updater.
copy_app "$1"
stock_exe="$(digest "$desktop")"
stock_plist="$(digest "$info")"
printf 'stock entry=%s plist=%s\n' "$stock_exe" "$stock_plist"
assert_preserved
[[ ! -e "$state" ]]

# Replace the app bundle, not a merge into the stock bundle or any data directory.
mv "$app" "$root/stock.app"
copy_app "$2"
[[ $(plutil -extract CFBundleShortVersionString raw "$info") == 1.0.2 ]]
[[ $(plutil -extract CFBundleVersion raw "$info") == 1.0.2 ]]
fixture_exe="$(digest "$desktop")"
[[ "$fixture_exe" != "$stock_exe" ]]
printf 'fixture entry=%s plist=%s\n' "$fixture_exe" "$(digest "$info")"
exporter="$app/Contents/Resources/tools/cs2df"
"$app/Contents/MacOS/rivalhub-uploader" exporter "$exporter" --json
[[ $("$exporter" --version) == 'cs2df 6.2.0' ]]
assert_preserved

# Use LaunchServices on the installed .app, with no arguments, no Accessibility
# or Screen Recording permission, and no changes to Gatekeeper.
swift - "$app" "$data" <<'SWIFT'
import AppKit
import CoreGraphics
import Darwin

let bundle = URL(fileURLWithPath: CommandLine.arguments[1])
let data = CommandLine.arguments[2]
func wait(_ seconds: TimeInterval, for condition: () -> Bool) -> Bool {
    let deadline = Date().addingTimeInterval(seconds)
    while Date() < deadline {
        if condition() { return true }
        RunLoop.main.run(until: Date().addingTimeInterval(0.2))
    }
    return false
}
func fixtureLaunchRefused() -> Bool {
    let child = Process()
    child.executableURL = bundle.appendingPathComponent("Contents/MacOS/rivalhub-demo-uploader")
    var environment = ProcessInfo.processInfo.environment
    environment["RIVALHUB_UPLOADER_LEGACY_FIXTURE_ROOT"] = data
    child.environment = environment
    do { try child.run() } catch { return false }
    guard wait(10, for: { !child.isRunning }) else {
        child.terminate()
        return false
    }
    return child.terminationStatus == 2
}
// The real 1.0.1 uses flock(LOCK_EX | LOCK_NB) on this same profile file.
let lockFD = Darwin.open(data + "/uploader.instance.lock", O_RDWR | O_CLOEXEC)
guard lockFD >= 0, Darwin.flock(lockFD, LOCK_EX | LOCK_NB) == 0 else {
    fputs("Cannot acquire the stock-style fixture lock.\n", stderr)
    exit(1)
}
let oldLockBlockedLaunch = fixtureLaunchRefused()
_ = Darwin.flock(lockFD, LOCK_UN)
guard oldLockBlockedLaunch, !FileManager.default.fileExists(atPath: data + "/rust-compat-v1") else {
    fputs("Stock-style flock did not reject fixture launch before state initialization.\n", stderr)
    exit(1)
}
print("Stock-style flock rejected native fixture launch before state initialization.")

let config = NSWorkspace.OpenConfiguration()
config.createsNewApplicationInstance = true
config.environment = ["RIVALHUB_UPLOADER_LEGACY_FIXTURE_ROOT": data]
var started = false
var application: NSRunningApplication?
NSWorkspace.shared.openApplication(at: bundle, configuration: config) { app, error in
    DispatchQueue.main.async {
        application = app
        if let error { fputs("Fixture launch failed: \(error)\n", stderr) }
        started = true
    }
}
guard wait(20, for: { started }), let application,
      application.bundleURL?.resolvingSymlinksInPath().path == bundle.resolvingSymlinksInPath().path else {
    fputs("LaunchServices did not start the installed fixture bundle.\n", stderr)
    exit(1)
}

let pid = application.processIdentifier
let visible = wait(20) {
    guard !application.isTerminated, FileManager.default.fileExists(atPath: data + "/rust-compat-v1") else { return false }
    let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
    return (windows as? [[String: Any]])?.contains {
        ($0[kCGWindowOwnerPID as String] as? Int32) == pid && ($0[kCGWindowLayer as String] as? Int) == 0
    } == true
}
let probe = Darwin.flock(lockFD, LOCK_EX | LOCK_NB)
let oldLockBlocked = probe != 0 && errno == EWOULDBLOCK
if probe == 0 { _ = Darwin.flock(lockFD, LOCK_UN) }
let secondRejected = visible && oldLockBlocked && fixtureLaunchRefused()
let quit = application.terminate() && wait(10, for: { application.isTerminated })
let released = quit && Darwin.flock(lockFD, LOCK_EX | LOCK_NB) == 0
if released { _ = Darwin.flock(lockFD, LOCK_UN) }
_ = Darwin.close(lockFD)
guard visible, oldLockBlocked, secondRejected, quit, released else {
    fputs("Fixture lifecycle failed: visible=\(visible), oldLockBlocked=\(oldLockBlocked), secondRejected=\(secondRejected), quit=\(quit), released=\(released).\n", stderr)
    exit(1)
}
print("LaunchServices started the no-argument fixture; native window, original flock and release verified.")
SWIFT
[[ -d "$state" ]]
assert_preserved

# Manual rollback: replace with another fresh copy from the same stock image.
mv "$app" "$root/fixture.app"
copy_app "$1"
[[ $(digest "$desktop") == "$stock_exe" && $(digest "$info") == "$stock_plist" ]]
[[ ! -e "$app/Contents/MacOS/rivalhub-uploader" && -d "$state" ]]
assert_preserved
echo 'Manual DMG replacement and rollback, legacy data bytes, and synthetic Keychain item verified.'
