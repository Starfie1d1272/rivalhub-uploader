# Materialize Evidence V1 offline

Use an explicit MatchMap and revision from `plan`:

```text
rivalhub-uploader evidence map.zip --directory events.json --map-id UUID --revision REV --json
```

The command reads the original CS2DF ZIP once through the pinned DAK analyzer,
rechecks identity against the local directory, and returns an Evidence V1
payload plus its transport digest and idempotency key. It requires an exact
new candidate and trusted full facts. Existing receipts, stale revisions, and
ambiguous targets are not regenerated. Nothing is posted, archived, or
confirmed; the export manifest's declared Demo hash is not independent
verification of the original DEM.

The adapter orients observed teams for the official slots and projects
DAK's combat, utility, economy, and equipment facts. It only aggregates the
legacy V1 counters absent from the analysis contract. It preserves raw kill
weapon spellings for the site's breakdown, and checks DAK's weapon totals
separately against its per-kill normalized identities. A conservation
mismatch is rejected instead of rewriting source facts.
Absent optional fields stay absent or null as defined by V1. QA counts stay
visible; the optional diagnostics extension is not emitted.

## Verification

- DAK source is pinned to `245fd7d19102507cedf88183ea1994e9fca2e426`.
  Its original exporter/parser identities and source timestamp are serialized
  into V1 using UTC millisecond format.
- The actual RivalHub parser at `03ee79f738c54727d853a5adeefb7c6cec98b606`
  accepted the reversed public 3.0 fixture through the Windows CLI: 23 rounds,
  ten participants, 230 player-rounds. The legacy JavaScript encoder matched
  the Rust request SHA-256 `cd8425205aa727cbd9e873f4175c22e512371add8b504a97e39a1bbf681f7fb2`.
- A derived test copy of the public ZIP varies three existing enemy-kill raw
  spellings (prefix, case, and spaces). The V1 parser accepted all three
  separate raw summary keys; DAK's canonical counts were still conserved.
- A locally authorized 3.2 export from actual cs2df/6.2.0 also passed the same
  offline parser and digest probe. The source and payload stayed local.
- For that one public ZIP, the old official `uploader-v1.0.1` and old main
  `f5fd86c678f07d09bb6e51fa94da17323665b4ba` projections were deeply equal.
  The new projection differs exactly at `contract.analysisVersion`,
  `source.producerVersion`, and the deliberately omitted optional
  `extensions.cs2dak/diagnostics`. Source event order, QA counts, identity,
  all per-round values, team conversions, and summaries matched.

To rerun real contract validation, save the JSON emitted by `evidence` as
`result.json`, then run from the uploader repo:

```sh
# Node 24+, and the pinned RivalHub commit available in an existing checkout.
# If its Zod is not installed, use an isolated development prefix.
npm install --ignore-scripts --prefix /tmp/rivalhub-v1-zod zod@4.6.7
node scripts/validate-v1.mjs /path/to/RivalHub result.json /tmp/rivalhub-v1-zod
```

This is a development-only probe that reads the actual parser source at
the recorded Git commit, verifies the schema hash and reports round and
participant counts. It makes no website request. Private fixture paths,
accounts, payloads, and diagnostics must not be checked in.
