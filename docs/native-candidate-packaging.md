# Private native packaging (SPEC-021 F/G)

These packages are for disposable loopback testing. They do not change the
official product, replace 1.0.1, or participate in any update channel. Keep
the packages private. No generated binaries belong in this repository.

## Rebuild and inspect

Use the locked Rust toolchain and populate its cache with the pinned private
DAK source before running either builder. Use a fresh output directory (for
example under ignored target/) and the official [CS2DF 6.2.0 release](https://github.com/Starfie1d1272/cs2-demo-format/releases/tag/v6.2.0).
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
install directory, does not close running applications, and has no
post-install launch or updater. It doesn't install WebView2, write to PATH
or need .NET/Python/Node. The Windows desktop needs a working Microsoft
WebView2 Evergreen Runtime; the CLI does not. Neither final container is
Authenticode-signed. Inspect with an independent ZIP tool and with innoextract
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
For Windows the paths are PAYLOAD\rivalhub-uploader-desktop.exe and
PAYLOAD\tools\cs2df.exe. For macOS run:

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

### Windows packaging evidence

At application base eaf866ffd552a5fa79c268a7c9a7ff1189a2885d, Windows x64
optimized locked builds produced a 4,018,688-byte CLI and 4,372,992-byte
desktop EXE. Inno 6.2.2 compiled in 2.672 s after the 38.91 s Rust build.
The Windows exporter archive pinned by the recipe has SHA-256
e0fb7b01e0562a9c10422a5788d6ca4e5d0b4078eeb2fd85bc453d87eb0c0c48;
both extracted packages independently passed the CLI binary check
d7fcbcd75c34ece6f784e1a917f73e02e195e398b5efcac49fca779aee6ef04f
and the exporter reported cs2df 6.2.0. Inno extraction and ZIP extraction
contained byte-identical seven-file payloads: two Uploader EXEs, private
license, CS2DF EXE and the three upstream package notices/docs.

| Private artifact | Bytes | SHA-256 |
| --- | ---: | --- |
| Windows x64 portable ZIP | 7,163,560 | 1584ea2e0543e77bc63691d2876b73c2149f36d45c581da91a35de9c247cd5f2 |
| Windows x64 per-user Setup EXE | 5,437,121 | bfe53866a7528d23b70552167dfd44fe9c297f7e429b7b81d585f83d1f11a6fa |

These are local observations, not CI timings. The existing 180 s PR check and
600 s release workflow budgets are unchanged. Archive inspection and CLI
checks do not qualify installation, GUI, G end-to-end, Defender or an upgrade.

## Legacy upgrade contract and separate acceptance

The exact legacy source is [uploader-v1.0.1, 1b8bcdd](https://github.com/Starfie1d1272/cs2-demo-analysis-kit/tree/1b8bcdd9791608b3be7cdfb53c807c058a5a8921).

| Surface | Legacy contract and current limit |
| --- | --- |
| Windows registration | Product rivalhub-demo-uploader; Inno AppId {7647899F-A612-4C70-9B49-B7D289609F32}; HKCU 64-bit Uninstall entry with suffix _is1; per-user, default LOCALAPPDATA\Programs\RivalHub Demo Uploader. Real upgrade must continue using the registered original directory, including other valid paths, and the old executable/shortcut entry (rivalhub-demo-uploader.exe). This private setup deliberately does none of that. |
| macOS identity | RivalHub Demo Uploader.app, dev.cs2dak.rivalhub-uploader. The candidate uses a separate .candidate bundle ID. Keep manual DMG in scope; no Sparkle compatibility claimed. |
| Local configuration | Legacy connection.json, log and uploader.instance.lock under LOCALAPPDATA\RivalHub Demo Uploader / ~/Library/Application Support/RivalHub Demo Uploader. Legacy reads connection metadata from disk; the candidate requires explicit site and job-root and does not migrate it. Preserve old user data on upgrade, rollback and uninstall. |
| Credentials | Active service com.starfie1d.rivalhub-demo-uploader, account SHA-256 of the origin; Windows generic Credential Manager target SERVICE:ACCOUNT, username ACCOUNT, UTF-16LE, CRED_PERSIST_LOCAL_MACHINE; Mac Keychain service/account pair. Candidate matches active location and value and adds independent .pending and .active service entries. That is location/wire compatibility, not proof that an older token can authenticate the new protocol, shares the same canonical origin string, or survives Keychain ACL under the new signed binary. |
| Jobs/receipts | The old UI retains an in-flight unconfirmed receipt for confirmation/retry; the candidate uses its own durable job store. No automatic import from legacy UI state. Before migration drain or independently reconcile each in-flight submission, preserve server import/receipt/archive references and existing local job bytes, and never re-POST Evidence solely because of a version change. |
| Busy/update | Old updater gates applying on busy tokens/window readiness and uses a per-user single-instance lock and installer relaunch args. Existing protection has not been implemented or proven across these two clients; do not point the old updater at this candidate. No auto-update, old release bridge, manifest signing or production origin is configured by these scripts. |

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
distribution authentication and production rollout remain separate.
