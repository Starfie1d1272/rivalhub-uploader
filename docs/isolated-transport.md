# Isolated Evidence and archive transport

The private integration uses `auth::AuthorizedTransport::isolated(site)`.
It requires the actual active pairing ID tied to the native-store credential,
not the browser intent ID, and rejects non-loopback mutation origins.
Obtaining a client does not send an upload. A real durable integration must
compare its stored binding to `client.binding()` before either write, and
use `client.targets()` for the directory read with that same credential.

- `post_evidence` sends the exact prepared JSON body and its matching
  `dak:<map-id>:<digest>` header, with the actual executable version in
  `X-Uploader-Version`. It accepts a receipt only when MatchMap and Demo hash match the frozen request
  and the returned import ID is a valid GUID. Site status is `synced` or
  `needs_attention`; raw remote diagnostic messages are not propagated.
- `put_archive` sends the exact ZIP and the complete verified export headers,
  including the name/version as `X-Exporter-Version`. The caller must
  revalidate its current import, target, revision and archive metadata before
  passing the descriptor. The reply must match import ID, ZIP digest and byte
  size; both `stored` and same-byte `already_stored` are valid responses.
- There is no automatic HTTP retry or redirect. Timeouts, connection errors,
  server errors and malformed receipts produce `Unconfirmed`. An update
  requirement is distinct from an archive content conflict. Durably deciding
  whether to reconcile or make an exact retry belongs to the job layer.

The two Route Handlers are pinned against [RivalHub b6416edc](https://github.com/Starfie1d1272/RivalHub/tree/b6416edc2c0059f305d71e76d26ac23f9a3d658d/src/app/api/integrations/dak).
This source slice has isolated loopback transport tests; it neither runs
requests against production nor exposes a production submission command.
