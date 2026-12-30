# Isolated desktop candidate

The desktop and CLI are separate binaries built from the same Rust application
service. The desktop uses native file selection and one local WebView: WebView2
on Windows, WKWebView on macOS. It does not ship a browser, Node, or Python.
Compared with separate Win32/AppKit widget implementations, this keeps one
layout and interaction surface across both target platforms while staying on
the desktop runtime used by the previous Windows app. The feature is opt-in;
the CLI starts and runs without the desktop crates or runtime.

The embedded page renders snapshots and sends small commands (e.g. select
candidate index). The host owns paths, the paired account, HTTP, export,
analysis, durable jobs and recovery. The page never sees the selected path,
archive bytes, authorization URL, or access/poll credentials; only the native
host opens the validated pairing link in the default browser. No listening
port, remote content, or production origin is configured by this application.

## Build

    cargo build --locked --features desktop --bin rivalhub-uploader-desktop

The binary requires a loopback origin and an existing private jobs directory.
Use separate candidate state and a disposable loopback RivalHub environment.
On Windows the jobs directory must be under LOCALAPPDATA. On macOS create it
with mode 0700. Pass the pinned official CS2DF executable to select raw DEM;
ZIP inputs do not require it. Candidate example:

    ./target/debug/rivalhub-uploader-desktop --site http://127.0.0.1:3000 --job-root /private/jobs --exporter /path/to/cs2df

On Windows use the .exe path and the corresponding Windows paths. This build
does not install, update, sign, or migrate the old app. The old product ID,
installer AppId, credential namespace and release channels remain unchanged.
For isolated native packaging and legacy acceptance, see the
[private packaging recipe](native-candidate-packaging.md).

## Graphical acceptance to run separately

1. On Windows x64 with WebView2 and macOS arm64, open the candidate from its
   build output. Check that it opens offline without spawning a console or
   server (use a release build for the Windows console check), and that the
   picker handles filenames with spaces and Chinese characters.
2. Pair against a disposable site, approve in the browser and check status.
   Select a new DEM; verify the title and score match the website. With two
   eligible maps, verify no candidate is chosen until the operator selects
   one. Confirm, and compare the frozen job and receipt with the CLI for the
   exact same map/revision in an independent sandbox.
3. Test an already-synced map, a missing archive, an unavailable site and a
   malformed input. When the archive alone is missing, record that only the
   ZIP is sent. A bad map must not prevent the next file from being selected.
4. Cancel during work, restart, and open the local task. Simulate a lost
   response after acceptance and use the exact recovery action shown. Verify
   the durable receipt and archive state separately, including manual review
   once the recovery window expires. Do not inject delays into production.

CI links both desktop targets without starting a GUI. The headless fixture test
verifies ambiguity and equality of the desktop/CLI frozen job against real ZIP
bytes and a read-only loopback catalog. Neither replaces graphical acceptance
or proves upgrade, signing, distribution, or production behavior.

Normal preview expiry drops its in-memory analysis and owned temporary archive.
An abrupt process or power failure can still leave an uncommitted staging
directory, as with the CLI. It is not eligible for recovery or automatic cleanup;
proper cross-process orphan cleanup remains a separate G acceptance item.
