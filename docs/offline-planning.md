# Offline candidate planning

```text
rivalhub-uploader plan map.zip --directory events.json --json
rivalhub-uploader plan map.zip --directory events.json --map-id UUID --revision REV --json
```

Use a locally saved `rivalhub-dak-events/1` response. Sites supporting
`seriesDisposition=1&archiveStatus=1` expose forfeit and archive status; an
absent archive flag stays unknown. This command does not pair, contact the
site, upload evidence, or write the input. Its result describes candidate
selection, not upload consent or confirmation of official statistics.

The plan checks each candidate against its own event roster and the official
MatchRoster starters. The gameplay Steam64 can be a verified website alias;
the stable Entry, User and EventRoster member IDs connect both roster views.
A completed map can be selected while its series is in progress or later
forfeited, but cancelled series are excluded. Ten unique Steam64 accounts must agree in
both directions for automatic selection. Names are display-only. Results
include the MatchMap ID, evidence revision, orientation, participant
resolutions, and why weaker candidates are reviewable. Matching scores or
dates cannot override conflicting EventRoster identities. An existing
receipt is separate from a new candidate; multiple same-hash targets ask
for selection and never default to the first result.

Contract pin: [RivalHub main at 03ee79f](https://github.com/Starfie1d1272/RivalHub/tree/03ee79f738c54727d853a5adeefb7c6cec98b606),
schema SHA-256 `d10e8c59c2ea459a434d5b86631c93ce9487da3c03100d1cefe4f4d9ff112624`.
`tests/fixtures/directory-v1.json` is the unchanged synthetic
`rivalhub-dak-events-1-disposition.json` at that revision. The CLI integration
case combines the existing pinned public CS2DF sample with a test-only
directory from that fixture; its website identifiers are not real targets.

`prepare_request` freezes already-materialized V1 JSON with the legacy
client's recursive UTF-16 key ordering, array order, JS number formatting,
and UTF-8 SHA-256. This is separate from the server's own parsed payload hash.
The exact RivalHub `parseRivalHubDemoEvidenceV1` validated the encoder output
of the site's unchanged `normal-map-v1.json` fixture (22 rounds, ten players,
client SHA-256 `a5d8f563bc6497f1bb983dfc338882dd442dd5b45e57be1f87a77680d562c97b`).
This checks encoding parity, not derivation of V1 fields from a CS2DF export,
transport, or site acceptance.
