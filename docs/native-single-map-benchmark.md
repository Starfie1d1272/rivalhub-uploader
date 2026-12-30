# Native uploader single-map measurement (2026-12-31)

One controlled, warm-cache comparison; not a p95 or full platform benchmark. Windows Ryzen 7 7800X3D (8C/16T); BelowNormal processes; no game or exporter detected before either command. Local authorized public-match Dust2 DEM (639,903,643 bytes; SHA-256 `52115c87b1226f6347617c876987618d311760c3fa365e6577f3a7ec60ce8bee`). Raw rehash unchanged after testing. No real credential, endpoint, upload, installation or published artifact involved. Build exact uploader `de03aa25fce43dd0d0fb55d4150b72cfa22748ac`, squash-merged tree `3d7de604bde691d66403e1a72bad4e7dc0175bce`; `cargo build --release --locked --offline -j2` finished in 70 s, excluded from timings.

Old `uploader-v1.0.1` source `c6be349805645f6c0c1900969d50f972ef9ec8e9` selected `research=True, compress_level=6`; installed old CS2DF 6.2.0 and official candidate binary were byte-identical (SHA-256 `d7fccbd75c34ece6f784e1a917f73e02e195e398b5efcac49fca779aee6ef04f`). The measured new candidate used compression 3 without the research flag. Both native processes were isolated and used one raw export each.

| Operation | Wall time | Result |
|---|---:|---|
| Old actual native export command (`--research --compress-level 6`) | 5.3705 s | 1,566,723 B ZIP; exporter itself reports 5.3 s |
| New complete optimized CLI `prepare` | 5.3940 s | 1,097,895 B ZIP + canonical V1 and durable job |
| New child first/last observed (polling, approximate) | 0.562 to 4.932 s | approx 4.37 s in exporter; remainder is parent overhead |
| New exact same generated ZIP `prepare` | 0.0826 s | same job ID and all three artifact SHA-256s identical |
| New DAK Full CLI, same ZIP | 0.1222 s | separate process (single sample) |
| New DAK + V1 CLI, same ZIP | 0.0632 s | separate process (single sample) |
| Raw SHA-256 first read / final warm read | 3.4731 / 0.5624 s | raw unchanged |
| Earlier end-to-end debug `prepare` (actual G) | 32.372 s | not comparable as optimized benchmark; different cache conditions |

Old standalone exporter is only one segment, not full former Python/JS host; old SHA, copy/Base64 bridge, JS derivation and persistence excluded. No claim about full legacy speedup. Debug-versus-release differed by about 6x in elapsed time across these two observations; exact contribution of unoptimized SHA vs OS cache not measured. New DAK/V1 is already sub-second; prioritize release-only performance measurement, separate export/hash and avoid removing identity checks. Historical June 2026 pro-spike 24 maps 764.8s/14.9 MB/s and local 55-map 16-worker batch 155.407s/129.246 MB/s are different workload/version/concurrency; neither a same-file old uploader baseline.

## Archive coverage (same bytes when decompressed)

Both outputs have `cs2-demo-format/3.2`, exporter `cs2df/6.2.0`. Old 15 data streams + manifest, new 14 + manifest. Only omitted stream: `duels.json` from `--research` (6,931,915 uncompressed bytes, 502,830 compressed bytes). All 14 shared data entries independently decompressed and hashed: **14/14 equal**, including `match`, `players`, `rounds`, `playerStats`, `playerEconomies`, `kills`, `damages`, `blinds`, `bombs`, `grenades`, `clutches`, `shots`, `weapons`, `replay`. Manifest export timestamp/stream inventory and ZIP compression differ. DAK Full reads only 11 named core streams and does not require replay/shots/duels/weapons; archive is a separate product policy. G public PRISM playback passed with default archive, but does not prove future research capability. The subsequent candidate restores explicit `--research` for generated uploader archives while keeping compression level 3 and reading only core streams for V1. The corrected combination has not been benchmarked: the 5.394s measurement predates that change. Public [RivalHub PRISM reader](https://github.com/Starfie1d1272/RivalHub/blob/b6416edc/src/lib/stats/prism-zip.ts) reads scoring tables only, not the duel windows. Existing user-supplied ZIP must remain exact and never be reconstructed. No extra raw export was run.
