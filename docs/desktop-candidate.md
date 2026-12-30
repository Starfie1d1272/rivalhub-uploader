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
2. Pair against a disposable site with one click, approve in the native-opened
   browser and wait for automatic bounded polling. Check reopen/cancel waiting.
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
An abrupt process or power failure can leave staging. The bounded preview
cleanup introduced in #22 reclaims only eligible expired owned previews after
checking their cross-process lease and integrity; active, unknown or otherwise
ineligible directories are retained. A staged preview is never an uploaded
receipt or a resumable frozen submission.

## Native Windows rendering regression

The 3395843 private Setup installed successfully per-user on Windows (WebView2
159.0.4402.78 and the native runtime present), but its actual desktop window
was completely blank. A disposable navigation callback recorded only the
initial scheme and length: WebView2 NavigateToString reported a data URI
(6464 characters), not about:blank. The previous allowlist canceled loading
its own document. The fix permits only about:blank or the exact base64
encoding of the native-owned embedded HTML, not arbitrary data or remote
navigation. New windows remain denied.

The corrected Windows portable candidate ZIP (7,166,065 bytes; SHA-256
5b19803bd750ce9ec5a7faee19b61e232d32ce4c81fa28437630a92ebb8d5ee9)
was unpacked and its actual desktop exercised. A unique literal-loopback
synthetic service accepted pairing; the native picker selected the exact
public Ancient ZIP (SHA-256
f08227f253fab13466e6f91c83cda5f7578d7313c7936519d6111b6767ae49be).
The preview showed de_ancient 13:10 and the fixture match. GUI confirmation
sent one Evidence POST. The first archive PUT deliberately returned HTTP 503.
The UI showed a waiting archive receipt; its recovery button sent a second
PUT, receiving a verified current/1 archive receipt for the exact ZIP bytes.
The CLI reopened the same durable job, reported complete, and a same-map
prepare returned ALREADY_SYNCED; the service saw no duplicate Evidence POST.

The task synthetic pairings were revoked and forgotten, backend stopped,
private install uninstalled through its distinct registered identity, and
the original 1.0.1 registry version, executable and connection-file hashes
were unchanged. This is native mechanics validation against a synthetic
service, not new GUI design acceptance or a production/legacy upgrade.
The old prototype's visual presentation is not approved as the final UI;
retain the prior Uploader frontend's visual experience in the separate port.

## Legacy frontend

The desktop page deliberately restores the visual structure of the shipped
uploader-v1.0.1, release commit 1b8bcdd9791608b3be7cdfb53c807c058a5a8921
in cs2-demo-analysis-kit: header, step indicator, connection card, task table,
candidate dialog and original stylesheet. The embedded inline icons are the
exact Lucide 1.96.0 assets from its lockfile; their license is included in
the HTML. No React, Vite, Node, or Python runtime is required by the Rust app.

The isolated candidate retains a fixed loopback site, so the address field
is read-only. Production site switching, log-export and automatic-update
controls are not rendered as nonfunctional buttons. Pairing, file selection,
native serial processing, per-row retries, and durable recovery communicate
through the typed IPC; displayed data does not include source paths or tokens.
The Rust-owned pairing session opens the validated browser link once, polls
within the returned expiry and a bounded local timeout, and supports cancel
and reopen without exposing credentials. The current batch remains available
when exiting local history; history actions are tied to the displayed opaque
job ID and generation. Ambiguous candidate cards show the actual map ID.

Visual acceptance compared the actual legacy JSX rendered with React 19.3.1
and Lucide 1.96.0 against the restored page at 1080x800 using identical
synthetic disconnected, paired, two-row queue and ambiguous modal states.
The original CSS and visual hierarchy are unchanged; the candidate adds a
truthful Cancel operation and durable task details. Conflicting candidates
have no automatic selection. This comparison is not a substitute for the
installed WebView and native-dialog acceptance steps above.
