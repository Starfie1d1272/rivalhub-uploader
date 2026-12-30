# Native RivalHub credentials and directory

Pairing requires Windows Credential Manager or macOS Keychain. Offline
analysis, planning and Evidence generation remain usable without pairing.
The application never falls back to a plaintext credential file.

```sh
rivalhub-uploader pair start --site https://your-site.example --json
# Open the returned approval link on that site and authorize the device.
rivalhub-uploader pair poll --site https://your-site.example --json
rivalhub-uploader targets --site https://your-site.example --json > events.json
rivalhub-uploader plan map.zip --directory events.json --json
```

Pass the site origin, not a specific page. HTTPS uses the platform certificate
store. Plain HTTP applies only to loopback development, and redirects are
never followed. The authorization link must be the exact site's
`/integrations/dak/connect` link for the returned intent. Neither the poll
proof nor bearer is printed. Poll again when the browser has been approved;
the displayed intent expiry does not expire an already-authorized device.
The directory read uses the website's authorized scope and requests both
series disposition and archive status.

`pair revoke` revokes the bound active device on the website. This requires
a server that returns the exact active pairing ID through the negotiated
`activePairingId=1` extension, or an existing locally stored matching
identity obtained from that extension. A browser intent ID is not a device
ID. On an older host, directory reads still work and the website can revoke
the device through its normal settings. `pair forget-local` just removes
this origin's local entries; it does not revoke anything on the website.

The active bearer keeps the legacy Credential Manager / Keychain item name
and value. Windows writes retain LOCAL_MACHINE persistence, so credentials do not roam.
Intent and active pairing metadata use separate native items.
A credential changed by an older uploader cannot inherit the previous
pairing ID: metadata must match the current token fingerprint. The app
serializes local pairing mutations across processes. No account token is
stored in a catalog or job record.

Contract: [RivalHub actual routes at b6416edc](https://github.com/Starfie1d1272/RivalHub/tree/b6416edc2c0059f305d71e76d26ac23f9a3d658d/src/app/api/integrations/dak)
and [the opt-in active pairing identity change](https://github.com/Starfie1d1272/RivalHub/pull/1708).
Native validation uses a loopback HTTP service and synthetic credentials,
never a production site. The Windows-only opt-in test runs the built CLI and
reads back/cleans up actual Credential Manager entries scoped to an ephemeral
port. This slice does not submit Evidence or upload archives.

A separate native Apple Silicon qualification used the same isolated five-request
flow with a real unlocked Keychain and verified all synthetic items were removed.
