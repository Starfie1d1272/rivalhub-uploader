# SPEC-021 G: macOS arm64 native headless qualification

Executed 2026-12-30 UTC (2026-12-31 UTC+8). Private candidate; not a release.

## Candidate and isolation
- Hardware: Apple Silicon MacBook Air; macOS 27.3 (26C62); arm64 Mach-O CLI and exporter.
- Uploader 0.1.0 commit ef274e2e9215fa659f19d31c7238b21ab57581e6, tree e38d0ea24a14400b4f12419dd1496d1b4acc1718, 53/53 export source blobs independently matched; Rust 1.101.0, optimized locked compilation with 2 jobs, 37.16 seconds. CLI SHA-256 7b4062d99400adba638abd5d241d44f3189a40f45f5cb2238dcefc95cd938ebe.
- Private DAK candidate 245fd7d19102507cedf88183ea1994e9fca2e426 (tree bdaa42c37c960be244a6b74cd96de0b435035df1), semantic profile dak-stable/3. Reader c63a00bdfd6b8f040728970ad22b9f2b1fa9523b; official CS2DF 6.2.0 aarch64 package SHA-256 `b215be7ef951b2b3fa62a674d0fa995549e7c9b1fc70da4ebf9ca74ac4503e22` and binary checks passed (binary SHA-256 f3f69799520f0d49ec948d51629a2beb276ea9e83a533f6d13698fe4e51941fc).
- Backend exact authoritative WSL archive commit 0f70e36567c17b27f949a1b4776eb35f17ec2ea8, executed as real Next.js 16.5.3 dev server with frozen lock and canonical migration chain against dedicated macOS-local PostgreSQL 17.12. Web/PG bound only to loopback, scheduler and runtime health disabled, minimum candidate version pinned locally with `DAK_UPLOADER_MIN_VERSION=0.1.0` to avoid any remote policy connection. Canonical WSL tree and production untouched. Browser/UI was never opened.
- Input: previously authorized public Spirit–Falcons PGL Astana Dust2 16:12, same raw 639,903,643-byte file as Windows acceptance; SHA-256 52115c87b1226f6347617c876987618d311760c3fa365e6577f3a7ec60ce8bee matched before and after. Matched synthetic event/players created only in disposable database from public fixture metadata.

## Reproducible command sequence

The following shows the actual CLI entry points with fixture, site, map, revision, and job values replaced by placeholders. The test material was private and disposable; no token, raw DEM, ZIP, or job files are retained in the repository.

```sh
cargo build --locked --release --bin rivalhub-uploader -j 2
rivalhub-uploader exporter "$CS2DF" --json
rivalhub-uploader pair start --site "$SITE" --json
# Approve the synthetic intent through the isolated RivalHub authorization service.
rivalhub-uploader pair poll --site "$SITE" --json
rivalhub-uploader targets --site "$SITE" --json
rivalhub-uploader prepare "$DEM" --site "$SITE" --map-id "$MAP" --revision "$REV" --job-root "$JOBS" --exporter "$CS2DF" --isolated --json
rivalhub-uploader status "$JOB" --job-root "$JOBS" --json
rivalhub-uploader submit "$JOB" --job-root "$JOBS" --site "$SITE" --isolated --json
rivalhub-uploader prepare "$JOBS/$JOB/map.zip" --site "$SITE" --map-id "$MAP" --revision "$REV" --job-root "$JOBS" --isolated --json
rivalhub-uploader resume "$JOB" --job-root "$JOBS" --site "$SITE" --isolated --json
# Deliberately remove only the synthetic archive row; observe HTTP 404.
# Prepare an archive-only job from the original frozen ZIP.
# Change the fixture score, verify stale archive retry remains in review without PUT,
# restore the score, recheck current revision and prepare in a fresh private job root.
rivalhub-uploader archive retry "$RECHECKED_JOB" --job-root "$RECHECKED_JOBS" --site "$SITE" --isolated --json
rivalhub-uploader pair revoke --site "$SITE" --json
```

Readback used the actual `/api/public/v1/seasons/{slug}/stats/players`,
`/api/public/v1/maps/{mapId}/data`, and
`/api/public/v1/maps/{mapId}/data/package` routes, the archive HTTP ETag,
`cmp` and SHA-256 of the downloaded ZIP, and a PostgreSQL join of
`match_demo_imports` and `match_demo_archives` verifying the confirmed import,
byte count, stored archive hash and SHA-256 computed over stored bytes.

## Observed results
- Real native Keychain intent/active records created by the exact CLI on a unique loopback origin; task synthetic account approved through actual RivalHub domain function, not admin web UI. Existing Keychain remained unlocked with no interactivity or settings changes; pending record disappeared on poll, targets authenticated on a separate CLI invocation, server revoke 200, database revoked, all three task items verified absent.
- Actual RAW prepare → official research export including duels.json → DAK Full/V1 frozen Evidence: 4.82 s, ZIP 1,646,369 B, request 190,669 B. SHA-256 ZIP 2b95a3140b18b579678e88347fa1182532faecb8de0c783e77ba0f2e394f7838; request digest cb193135c98c2511c9c2f4b68698617a54f53cfa5968560a9cdcbaaece055eea.
- CLI actual submit + archive 0.27 s; Evidence HTTP 200, receipt synced with no issues, exactly one confirmed DB import; archive HTTP 200/verified stored/current/1. Public Stats API 10 unique players and match map data 10 participants. Public archive HTTP 200 with matching ETag; downloaded bytes, frozen ZIP and DB ZIP digest all matched.
- Real same-hash reprepare returned ALREADY_SYNCED; reopening the successful job did not resend Evidence. Exactly one successful Evidence POST throughout.
- Archive-only case: removed only the archive row from the dedicated database after establishing full-flow proof, so public archive became 404; reprepare selected existing confirmed import as archive_only with no V1 request. Changed only synthetic score 16→17 temporarily; old archive-only job showed review with changed evidence and sent no PUT. Restored fixture score; the stale job remained in review by design. Fresh preparation after checking current revision used exact same ZIP and existing import, sent guarded PUT/current/1 without POST and restored byte-identical public download and 10-player Stats. Two successful PUTs total (initial, deliberate recovery), one final confirmed import/archive.
- No GUI, installed upgrade, signing, release, release registry, Studio, or production assessment. Timings are single local observations, not cross-device benchmark claims.

## Closeout
All three task Keychain entries removed; task-only Next and PostgreSQL processes stopped; working dependencies, binaries, copied source/demo and disposable database removed. Retained command/receipt evidence only.
