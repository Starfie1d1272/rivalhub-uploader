# Private native packaging (SPEC-021 F/G)

These packages are for disposable loopback testing. They do not change the
official product, replace 1.0.1, or participate in any update channel. Keep
the packages private. No generated binaries belong in this repository.

## Rebuild and inspect

Use the locked Rust toolchain and populate its cache with the pinned private
DAK source before running either builder. Use a fresh output directory (for
example under ignored target/) and the official [CS2DF 6.2.0 release](https://github.com/Starfie1d1272/cs2-demo-format/releases/tag/v6.2.0).
Both builders enable the private-candidate feature for the CLI and desktop.
It accepts only a literal 127.0.0.1 or [::1] origin (no hostnames) before
credential, job or network access. Both programs share only this package's
Credential Manager/Keychain service com.starfie1d.rivalhub-demo-uploader.candidate
and its .pending/.active entries, even if a legacy client used the same origin.
Use an independent private job directory; don't open the legacy job root.

Both builders check the entire exporter archive before extraction, ask the
packed CLI to verify the binary digest, then run the bundled exporter to
verify its version. User files, state and credentials are not build inputs.
The recipe pins source/tool inputs; filesystem timestamps and native packaging
metadata are not normalized, so record the digest of each resulting artifact.

**Windows x64, PowerShell 7.** Use the x64 MSVC Rust target. Provide the
official Inno 6.2.2 ISCC.exe for the verified private Setup recipe; it can be
used unpacked. The official compiler distribution innosetup-6.2.2.exe used
for this run has SHA-256
8117d10d00a2ad33a1390978ea3872861c330e087914410a6377b22c4c5b8563.

```powershell
pwsh -NoProfile -File scripts/package-candidate-windows.ps1 -ExporterArchive C:\inputs\cs2df-v6.2.0-x86_64-pc-windows-msvc.zip -OutputDir target\private-win -Iscc C:\inputs\inno\ISCC.exe
```

Omit -Iscc for portable ZIP only. With it, Setup is under setup/ and the
portable archive is next to it. The per-user **private test** Setup uses
LOCALAPPDATA\Programs\RivalHub Uploader Private Candidate, refuses another
install directory and a conflicting legacy 1.0.1 registration at that same
path. It does not close running applications and has no
post-install launch or updater. It makes no PATH changes and doesn't bundle
or install any system runtime. All three EXEs import the Windows UCRT and
VCRUNTIME140.dll; the desktop also imports VCRUNTIME140_1.dll and loads
WebView2 Evergreen. Verify the x64 Microsoft Visual C++ 2015–2022
Redistributable/UCRT and WebView2 on a clean machine before GUI acceptance;
the CLI and exporter don't need WebView2. No CLR loader was present in the
import audit. Neither final container is Authenticode-signed. Inspect with an independent ZIP tool and with innoextract
--test / --extract for the verified Inno version; **don't run Setup just to
inspect it**. The portable ZIP never registers a managed install.

**macOS arm64.** Use native Apple Silicon, the arm64 Rust target and Apple's
Command Line Tools. The manual DMG carries a separate test .app; it is not
Developer ID-signed or notarized. The desktop uses the system WKWebView.
Inspect via hdiutil verify, then attach -readonly -nobrowse -noautoopen;
inspect Info.plist, file and otool -L before detaching. No override of Gatekeeper
or Keychain settings is part of the test.

```sh
bash scripts/package-candidate-macos.sh \
  /path/to/cs2df-v6.2.0-aarch64-apple-darwin.tar.gz target/private-mac
```

Desktop and CLI commands use the same packaged exporter. Pass the existing
private test job root and a unique disposable loopback site explicitly; do
not use an existing user's site/configuration. The desktop intentionally has
no production/default site or job root, so launch it by command in a
separately approved GUI window, not via Finder, Setup or a default shortcut.
For Windows run the commands below after unpacking the portable ZIP. For an
already authorized disposable installation, set $payload to the private
Setup directory under LOCALAPPDATA\Programs instead.

```powershell
$payload = 'C:\test\unpacked-candidate'
$exporter = Join-Path $payload 'tools\cs2df.exe'
& "$payload\rivalhub-uploader.exe" exporter $exporter --json
# Only in the approved GUI test window:
& "$payload\rivalhub-uploader-desktop.exe" --site $loopback --job-root $jobs --exporter $exporter
```

For macOS run:

```sh
app='/path/to/RivalHub Uploader Private Candidate.app/Contents'
"$app/MacOS/rivalhub-uploader" exporter "$app/Resources/tools/cs2df" --json
# Only in the approved GUI test window:
"$app/MacOS/rivalhub-uploader-desktop" --site "$LOOPBACK" --job-root "$JOBS" \
  --exporter "$app/Resources/tools/cs2df"
```

Use the same --exporter path when the CLI prepares raw DEM. ZIP inputs don't
need the exporter. Runtime checks read and hash the packaged exporter before
running it; neither CLI nor desktop implicitly downloads/replaces it.

### Native packaging evidence

At application base eaf866ffd552a5fa79c268a7c9a7ff1189a2885d, Windows x64
optimized locked private builds produced a 4,018,176-byte CLI and 4,373,504-byte
desktop EXE. Inno 6.2.2 compiled in 2.703 s after the 44.24 s Rust build.
The Windows exporter archive pinned by the recipe has SHA-256
e0fb7b01e0562a9c10422a5788d6ca4e5d0b4078eeb2fd85bc453d87eb0c0c48;
both extracted packages independently passed the CLI binary check
d7fcbcd75c34ece6f784e1a917f73e02e195e398b5efcac49fca779aee6ef04f
and the exporter reported cs2df 6.2.0. Inno extraction and ZIP extraction
contained byte-identical seven-file payloads: two Uploader EXEs, private
license, CS2DF EXE and the three upstream package notices/docs.
On native macOS arm64 (19.13 s Rust build), the DMG checksum verified and
the app was inspected on a read-only mount: three arm64 Mach-O executables,
system runtime frameworks, its separate bundle ID, CLI/exporter verification
and exact official binary SHA-256
f3f69799520f0d49ec948d51629a2beb276ea9e83a533f6d13698fe4e51941fc.
The packaged CLI refused remote pairing and directory actions on both test
hosts; Windows additionally checked remote submit/resume/archive rejection.
The packaged CLIs paired only against synthetic literal-loopback servers and
removed their test entries from both native credential stores.

| Private artifact | Bytes | SHA-256 |
| --- | ---: | --- |
| Windows x64 portable ZIP | 7,163,379 | 4e1e5f1962cf41405b865aaa478d46bea4a4d7f02bc84fea2b1d4a92cef1715c |
| Windows x64 per-user Setup EXE | 5,437,303 | 1814b68d8a30502afc2522846c9ce73d7569897b38c7c1fd377b54f5e39d9b14 |
| macOS arm64 manual DMG | 8,178,264 | 91085f7ec3b454d3e4ef77f317b508cee70561929605541704d8226f1bf0fe1d |

These are local observations, not CI timings. The existing 180 s PR check and
600 s release workflow budgets are unchanged. Archive inspection and CLI
checks do not qualify installation, GUI, G end-to-end, Defender or an upgrade.

## Read-only compatibility entry fixture

For source and hosted compatibility testing only, build the CLI and desktop
with `--features desktop,legacy-fixture`. It implies the literal-loopback
restriction and uses the separate `.legacy-fixture` credential namespace.
The regular private package remains unchanged.

On a disposable native profile, point
`RIVALHUB_UPLOADER_LEGACY_FIXTURE_ROOT` at an absolute fixture data directory
(under that profile's LOCALAPPDATA on Windows) and put an empty
`.rivalhub-uploader-legacy-fixture` marker in it. Launch the desktop with no
arguments. Use a synthetic legacy `connection.json` there to choose the
loopback address; with no connection file the pairing view uses
`http://127.0.0.1:43123`. An invalid or non-loopback file stops the launch
without substituting the default. The desktop does not discover the real
legacy profile, import credentials or promote the browser intent ID. It
keeps jobs and WebView state inside `rust-compat-v1` and verifies the bundled
exporter before using it. Pair afresh against the test service only.

## Legacy upgrade contract and separate acceptance

The exact legacy source is [uploader-v1.0.1, 1b8bcdd](https://github.com/Starfie1d1272/cs2-demo-analysis-kit/tree/1b8bcdd9791608b3be7cdfb53c807c058a5a8921).

| Surface | Legacy contract and current limit |
| --- | --- |
| Windows registration | Product rivalhub-demo-uploader; Inno AppId {7647899F-A612-4C70-9B49-B7D289609F32}; HKCU 64-bit Uninstall entry with suffix _is1; per-user, default LOCALAPPDATA\Programs\RivalHub Demo Uploader. Real upgrade must continue using the registered original directory, including other valid paths, and the old executable/shortcut entry (rivalhub-demo-uploader.exe). This private setup deliberately does none of that. |
| macOS identity | RivalHub Demo Uploader.app, dev.cs2dak.rivalhub-uploader. The candidate uses a separate .candidate bundle ID. Keep manual DMG in scope; no Sparkle compatibility claimed. |
| Local configuration | Legacy connection.json, log and uploader.instance.lock under LOCALAPPDATA\RivalHub Demo Uploader / ~/Library/Application Support/RivalHub Demo Uploader. Legacy reads connection metadata from disk; the candidate requires explicit site and job-root and does not migrate it. Preserve old user data on upgrade, rollback and uninstall. |
| Credentials | Active service com.starfie1d.rivalhub-demo-uploader, account SHA-256 of the origin; Windows generic Credential Manager target SERVICE:ACCOUNT, username ACCOUNT, UTF-16LE, CRED_PERSIST_LOCAL_MACHINE; Mac Keychain service/account pair. The normal unfeatured CLI retains that location and wire value and adds .pending and .active; this packaged test build instead uses the separate .candidate services listed above and never touches legacy credentials. In the normal lane, new mutations require a matching active identity, so the legacy bearer alone is insufficient. The canonical origin, legacy token migration and signed Keychain ACL still need isolated acceptance. |
| Jobs/receipts | The old UI retains an in-flight unconfirmed receipt for confirmation/retry; the candidate uses its own durable job store. No automatic import from legacy UI state. Before migration drain or independently reconcile each in-flight submission, preserve server import/receipt/archive references and existing local job bytes, and never re-POST Evidence solely because of a version change. |
| Busy/update | Old updater gates applying on busy tokens/window readiness and uses a per-user single-instance lock and installer relaunch args. The isolated no-argument Rust fixture acquires the original instance lock until native worker exit; hosted probes exercise the stock byte range/flock and second-instance rejection. Full installer handoff/relaunch remains unqualified; do not point the old updater at this candidate. No auto-update, old release bridge, manifest signing or production origin is configured by these scripts. |

For a separately authorized acceptance window, use an **existing** disposable
VM/profile with a checkpoint, matching native architecture, WebView2 (Windows)
and a loopback-only RivalHub fixture. Do not substitute an interactive install
on the owner's account:

1. Verify the actual 1.0.1 release bytes and install it in the disposable
   profile. Record the registered per-user product/location, executable and
   shortcut, data hashes, origin-bound test credential metadata (no values),
   and fixture database import IDs/receipts/archive digests. Include both
   default and registered custom Windows paths as separate cases.
2. Test a separately verified **monotonic** compatibility build, not this
   0.1.0 private Setup. First verify no update/below-minimum is not spuriously
   offered, reject bad manifest/signature/platform/bytes, and exercise the
   original R2 path and GitHub-only fallback independently inside the isolated
   harness. Freeze production channels. Follow the established fixed public
   key path under separate release approval; a test key requires an explicitly
   instrumented fixture and doesn't qualify the stock updater's key path.
3. Keep an upload/confirmation in flight. Verify the old updater defers
   replacing files, draining/cancel leaves the exact receipt recoverable,
   no second Evidence write, and only one process relaunches after idle.
   Verify interrupted/failed update leaves working 1.0.1, then successfully
   upgrade on the same registry key/path with test config and credential
   preserved. Inspect the old and new records without exporting secrets.
4. Run the new desktop picker and same-map CLI/GUI recovery with an isolated
   real service, including restarts and archive readback. Verify native
   dependency launch, normal Windows Defender behavior and macOS Gatekeeper,
   notarization and signed Keychain access separately. Restore the VM
   checkpoint; user data and server rows are not cleanup targets.

Until these gates pass, keep the old release, account, installation and live
data intact. Package verification, graphical acceptance, upgrade,
distribution authentication and production rollout remain separate. Before formal distribution, audit and include required notices for the locked Rust dependencies as well as the bundled CS2DF notices.

### Hosted Windows installation fixture

The **Windows legacy installer qualification** workflow has a 600-second
limit, separate from the ordinary 180-second PR workflow. It uses a fresh
GitHub-hosted Windows x64 profile, verifies the exact stock 1.0.1 installer
SHA-256 and builds an unpublished, fixture-only 1.0.2 Setup. This setup accepts
only the marked CI profile with the stock AppId in its explicitly designated,
registered default or fixed Unicode custom directory under RUNNER_TEMP. The build emits no portable fixture ZIP or GitHub release asset.

The harness silently installs 1.0.1 without starting its desktop or updater.
It checks the same AppId, path and shortcut targets, stock-compatible instance
lock exclusion and release, the installed CLI and
no-argument Rust WebView, repair, unchanged synthetic user-data bytes,
in-place downgrade refusal and manual uninstall/reinstall of stock bits.
The two path cases reuse one build; the harness uninstalls only its own stock
fixture and preserves each synthetic profile. It does not qualify arbitrary
custom paths, stock startup, stock auto-update,
installation interruption or automatic rollback, credentials, live service,
production signing, Defender or release channels. No production update
endpoint, signing key, or credential is required or used.
