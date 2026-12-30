# Isolated batch and cancellation

Run one explicitly selected map per UTF-8 NDJSON line:

    rivalhub-uploader batch jobs.ndjson --job-root /path/to/private-jobs --site http://127.0.0.1:43123 --isolated --ndjson

    {"action":"prepare_submit","source":"maps/Ancient.zip","mapId":"...","revision":"..."}
    {"action":"prepare_submit","source":"maps/Mirage.dem","exporter":"bin/cs2df","mapId":"...","revision":"..."}
    {"action":"resume","jobId":"..."}

Other frozen-job actions are "submit" and "archive_retry". For a stale unresolved job, use the exact job ID with an explicit "resume" or "archive_retry" row after review. A "prepare_submit" or "submit" row cannot recover that stale frozen job; its outcome uses "JOB_NEEDS_RECONCILE" with row exit 3. Source and exporter paths are relative to the current working directory. Use "plan" to resolve a choice before supplying it. A row never selects a map or revision on your behalf. Use an existing private app-data directory as the job root. Site and job root apply to the whole batch, and the isolated origin must be a loopback site. The first eligible row pins the pairing for the invocation; a later row cannot adopt a replacement credential.

The command reads a local file, runs one map at a time, and retains at most one 32 KiB input line (excluding its newline). Each consumed row yields one versioned stdout object with its one-based "line" and "exitCode". Progress on stderr contains line numbers, not local file paths or credentials. A malformed or blocked row does not stop later rows. On normal completion the process exits with the highest row exit code. Invalid batch arguments, input read errors, an unwritable stdout, and cancellation stop the batch.

Ctrl+C (also SIGTERM on Unix) stops after the next safe checkpoint and exits 130. Later rows are not processed. A cancellation between rows reports the first unprocessed line; a cancelled row can report a "jobId". Before an HTTP write the uploader durably records the attempt. If a signal arrives in flight, the request finishes or hits its existing bounded timeout, and the real ACK or uncertain outcome remains available through "status". A known Evidence ACK is not replaced or posted again. A previously sent request without a valid ACK is reconciled against the site's current target and import before any permitted exact retry. Archive presence by itself is not an ACK for these bytes.

After cancellation, inspect the latest emitted "jobId" with "status" and follow "nextAction"; continue only the rows you still want. The mutable state for a cancelled execution records "interrupted":true without replacing Evidence or archive progress. Force-killing cannot guarantee a cancellation report, but the pre-send record still governs recovery. Jobs and receipts are not deleted by cancellation.

Evidence submission reserves its site and map in the private job root before reading the directory. The reservation survives an unresolved attempt. A different package or revised selection for the same map returns the original job ID as "EARLIER_EVIDENCE_UNRESOLVED"; other maps can proceed. Use "status" on that original job before resuming it. The reservation lasts until the acknowledged import is visible in the current directory or the attempt is known not to have written. It is root-local, not a substitute for the server's authoritative conflict checks, and does not retroactively index previously attempted jobs from older private candidates. Reopen any such existing pending jobs before starting new submissions for those maps.
