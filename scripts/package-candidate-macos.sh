#!/usr/bin/env bash
# Assemble an isolated, non-notarized macOS arm64 candidate, not an update.
set -euo pipefail
fixture=false
if [[ ${1:-} == --legacy-fixture ]]; then
    fixture=true
    shift
fi
if [[ $# != 2 || $(uname -s) != Darwin || $(uname -m) != arm64 ]]; then
    echo "Usage on native Apple Silicon: $0 [--legacy-fixture] <official-cs2df-tar.gz> <new-output-directory>" >&2
    exit 1
fi
features=desktop,private-candidate
app_name='RivalHub Uploader Private Candidate'
bundle_id=dev.cs2dak.rivalhub-uploader.candidate
entry=rivalhub-uploader-desktop
if "$fixture"; then
    if [[ ${GITHUB_ACTIONS:-} != true || ${RUNNER_ENVIRONMENT:-} != github-hosted || -z ${RUNNER_TEMP:-} ]]; then
        echo 'The legacy DMG fixture can only be built on a disposable GitHub-hosted runner.' >&2
        exit 1
    fi
    features=desktop,legacy-fixture
    app_name='RivalHub Demo Uploader'
    bundle_id=dev.cs2dak.rivalhub-uploader
    entry=rivalhub-demo-uploader
fi
archive="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
expected=b215be7ef951b2b3fa62a674d0fa995549e7c9b1fc70da4ebf9ca74ac4503e22
if [[ $(shasum -a 256 "$archive" | awk '{print $1}') != "$expected" ]]; then
    echo "Expected the official macOS arm64 CS2DF 6.2.0 archive." >&2
    exit 1
fi
mkdir -p -- "$(dirname "$2")"
mkdir -- "$2"
out="$(cd "$2" && pwd)"
cd "$(dirname "$0")/.."
cargo build --offline --locked --release --features "$features" --bins --target aarch64-apple-darwin --target-dir "$out/build"
bins="$out/build/aarch64-apple-darwin/release"
app="$out/payload/$app_name.app"
contents="$app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
cp "$bins/rivalhub-uploader" "$contents/MacOS/"
cp "$bins/rivalhub-uploader-desktop" "$contents/MacOS/$entry"
cp LICENSE "$contents/Resources/"
mkdir "$contents/Resources/tools"
tar -xf "$archive" -C "$contents/Resources/tools" cs2df LICENSE README.md THIRD-PARTY-LICENSES.txt

cli="$contents/MacOS/rivalhub-uploader"
exporter="$contents/Resources/tools/cs2df"
version="$("$cli" version --json | plutil -extract version raw -)"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
"$cli" exporter "$exporter" --json
[[ $("$exporter" --version) == 'cs2df 6.2.0' ]]

dmg="$out/rivalhub-uploader-candidate-$version-macos-arm64.dmg"
volume="$app_name"
if "$fixture"; then
    # Bundle version is the upgrade fixture version, not the candidate CLI's version.
    version=1.0.2
    volume='Uploader Legacy Qualification ONLY'
    dmg="$out/rivalhub-uploader-legacy-qualification-ONLY-$version-macos-arm64.dmg"
    ln -s /Applications "$out/payload/Applications"
fi
cat > "$contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key><string>$bundle_id</string>
    <key>CFBundleName</key><string>$app_name</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleExecutable</key><string>$entry</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
</dict>
</plist>
EOF
plutil -lint "$contents/Info.plist"
hdiutil create -volname "$volume" -srcfolder "$out/payload" -format UDZO "$dmg"
hdiutil verify "$dmg"
shasum -a 256 "$dmg"
