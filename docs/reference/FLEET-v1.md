# Managed Relay Fleet v1

[1.4.1 development](../releases/RELEASE-NOTES-patch-v1.4.1.md) · [简体中文](FLEET-v1.zh-CN.md) · [Enable and roll back](../releases/RELEASE-NOTES-patch-v1.4.0.md) · [Node operations](../examples/fleet-node/README.md)

## Trust and persistence

Enable both Kessoku 3.1.0 and Starry 1.4.0 for this extension. The instance UUID owns the lease. The admin alias is for routing. Kessoku confirms instance identity over mTLS with a service JWT before calling `POST /control/v1/fleet:sync` with the separate `starry.fleet.sync` scope. Delegated user `act` claims are rejected. A disabled route returns 404. The Fleet permission is independent of `config.write_enabled: false`. The Agent forwards the full request over authenticated local control. HBBS confirms applied only after atomic persistence. Managed entries stay outside v4 YAML.

HBBS stores centre identity, server public key, current inventory, high-water revision and retired generations, keys and addresses in `STARRY_FLEET_STATE_FILE`, with an adjacent lock. Restart restores constraints and requires new sync and fresh proofs. A failed write closes the lease. Protect this directory. HBBR keeps its node key, counters and command state in `STARRY_FLEET_DIR`, defaulting to `.starry-fleet` under its working directory. Keep the HBBS private key, control certificates and Docker socket off independent nodes. Restore coherent backups preserving revocation history. Revoke and explicitly re-pair nodes with counters behind the centre.

## Node reports

Independent HBBR obtains leases from the HTTPS origin `KESSOKU_URL`. `POST /api/fleet/v1/report` carries at most 65536 raw JSON bytes. `X-Starry-Signature` contains the node's Ed25519 signature over the ASCII prefix `starry-fleet/v1/report`, LF and the exact body, encoded in padded standard Base64. Kessoku accepts 90 seconds of clock skew. Send `center_id, node_id, generation, counter, timestamp, public_key, version`. A one-time code expires in 15 minutes. Empty its mounted file after confirmation. Forward signatures and bodies unchanged and disable request body logging.

Subsequent reports include feature checks, samples, limits, drain state and receipts. Local checks and centre proofs gate `pending → checking → active`. Inspect `checks[].feature` and `reason` on failure and re-pair after correcting the fault. New pairs require active status, an accepted centre key, valid lease, open admission and available capacity. `403` closes admission immediately. Outages never renew a lease. Zero seconds issues no new lease. An earlier lease lasts at most until its own deadline. The centre excludes nodes without samples for 75 seconds. Draining or revoking a node allows established traffic to finish.

## Full inventories and proofs

Each sync replaces the managed pool. `members: []` clears it. The limit is 256 nodes. `center_id` is the instance UUID, `sent_at` is Unix milliseconds, and `lease_seconds` is at most 90. An equal `revision` requires a newer timestamp and allows dynamic load and availability updates. This shape example uses placeholder identity and time.

```json
{"center_id":"01000000-0000-4000-8000-000000000001","revision":4,"sent_at":1797206400000,"lease_seconds":90,"members":[],"geo":[]}
```

Each member includes `id, generation, address, wss_url, public_key, weight, checking, available, sessions, bandwidth_bps`. Native-only nodes have an empty `wss_url`. Ordered `geo` rules carry `name, countries, nodes, strategy` with stable member IDs. Strategies are `priority`, `weighted` and `quality`. The last country array is empty. Managed rules precede the independent static fallback. Read the current configuration generation for simulations. Compare the health snapshot, exclusions, actual connections and traffic deltas at the same time.

HBBS verifies each native and WSS path independently. The challenge consists of `starry-fleet/v1/challenge`, centre UUID, node UUID, decimal generation, `native` or `wss` and a standard Base64 encoding of 32 random bytes. Join with LF and omit a trailing newline. Native uses BytesCodec and WSS uses a binary frame. The reply contains a 64-byte Ed25519 signature followed by an admission byte of 0 or 1. Sign the raw challenge plus that byte. Checking can prove ownership while admission remains closed. Proofs time out after 3 seconds per path and expire after 45 seconds. Mixed requires both paths. The response includes `center_id, revision, applied, server_key, probes`. Only checking members in this inventory receive probe evidence.

## Accounting

Each worker boot changes `process_id`. Sample sequence and cumulative RX/TX are monotonic within a worker. Count payload bytes actually read and written, including standby pairs. Kessoku buckets by receipt time and apportions a cross-month interval by elapsed time. Gaps are estimates. Abrupt termination can lose the delta since the last report. In-memory diagnostics are limited to five 8192-byte chunks, 24 hours and 200 returned lines. Configure separate host limits for log size, count and age.
