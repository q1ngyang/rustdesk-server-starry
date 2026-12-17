# Starry 1.4.0 managed relay routing and path observations

[简体中文](Fleet-GEO-v2.zh-CN.md) · [Release notes](RELEASE-NOTES-patch-v1.4.0.md) · [Independent HBBR](../examples/fleet-node/README.md)

This Linux amd64 integration candidate extends Fleet v1 on top of C6. Builds carrying the same patch number may support different Fleet versions. Pin the source commit, image ID and executable hashes. Confirm the capability response of each running instance.

## Deployment

1. Freeze writes and back up Kessoku data, identities, configuration, TLS material, JWKS, the HBBS key pair and database, Fleet state, static configuration, GEO files and node directories. Retain an independent record of the latest revocations, fingerprints, instance UUIDs and generations. Keep test copies on separate networks and volumes.
2. In the local delivery directory `a3/` run `sha256sum -c SHA256SUMS` and repeat inside `debs/`. Load `starry-geo2-a3.tar` into your test daemon. Check `docker image inspect starry-dev:geo2-a3` against `image-id`. Use `--pull never`. The Linux bundle is `starry-geo2-a3-linux-amd64.tar.gz`. The Debian 13 packages carry `1.1.16+patch.1.4.0-1`. HBBS and HBBR print the upstream version. Use `starry-control-agent --version-json` for the patch and base control version.
3. Upgrade HBBR, HBBS, utilities and Agent together. Use the [Agent example](../../examples/control-agent/control-agent.yaml) and [Fleet override](../../examples/control-agent/fleet.yaml). Set `STARRY_FLEET_STATE_FILE=/root/fleet-v1.json` on HBBS. Give its directory one writer, persistent storage and atomic rename support. The existing file name also holds v2 policy, sites, revisions, acknowledgements and revocations. Enable `fleet_sync_enabled: true` in Agent independently of static config writes. Mount read-only Country, City and ASN MMDB files using the existing v4 configuration. Record their versions and hashes.
4. Keep 21115/TCP, 21116/TCP+UDP and 21118/TCP on HBBS, 21117/TCP and 21119/TCP on HBBR. Keep Agent mTLS 21120 internal. Map ID and relay domains on HTTPS 443 to `/ws/id` and `/ws/relay`. Use distinct relay DNS names and valid certificates for stock desktop WSS. Each native endpoint and its WSS route must reach the same HBBR. Overwrite forwarding headers and limit access to trusted proxies. Browser traffic stays on the static allowlist and CSP.
5. Pair independent nodes using the existing one-time file flow, then clear the code. Preserve `STARRY_FLEET_ALLOW` and keep unneeded remote operations disabled. Verify identity, generations and fresh challenges after certificate rotation. Test v1 first. Enable v2 only after the writer supports it and the old writer has stopped. Agent synchronization and HBBS `STARRY_WEBRTC_SIGNAL=true` are separate opt-ins.

## Interface

All routes use existing mTLS and scoped service tokens with the correct instance audience. Check the administrator's authorization before requesting changes. Require UTF-8 JSON with Content-Length and omit absent optional properties. Duplicates, floating point fields, explicit nulls and unknown fields are rejected. Only the decision query accepts query parameters.

| Method and path | Scope | Example |
| --- | --- | --- |
| GET `/control/v2/fleet/capabilities` | `starry.control.read` | [Supported fields, databases, versions and limits](../../contracts/control/v2/examples/capabilities.json) |
| POST `/control/v2/fleet:validate` | `starry.fleet.sync` | [Snapshot](../../contracts/control/v2/examples/sync.json) and [validation result](../../contracts/control/v2/examples/validate-result.json) |
| POST `/control/v2/fleet:sync` | `starry.fleet.sync` | Same snapshot and [persisted acknowledgement](../../contracts/control/v2/examples/ack.json) |
| POST `/control/v2/allocations:simulate` | `starry.relay.simulate` | [Request](../../contracts/control/v2/examples/simulate.json) and [response excerpt](../../contracts/control/v2/examples/preview-excerpt.json) |
| GET `/control/v2/fleet/decisions` | `starry.relay.read` | Optional `decision_id` and `limit` from 1 to 100, default 20 |

Replace all example identifiers, endpoints, references, keys and timestamps with data from the isolated instance. A snapshot has at most 256 members, 128 rules, 60,000 bytes of compact policy and a 1 MiB total body. Use the current `base_revision`, an increasing `revision` on change, Unix milliseconds for `sent_at` and a lease of 1–90 seconds. A duplicate returns the prior acknowledgement without extending the lease. Renew using the current base revision and a new timestamp. Restart requires a fresh lease and challenges. The first v2 write prevents v1 overwrites.

Handle [problems](../../contracts/control/v2/examples/problem.json) by status, code and field pointer. Check syntax for 400, credentials and scope for 401/403, deployment and feature availability for 404, current state for 409, size for 411/413 and field errors for 422. Back off on 429/503. Sync and validation share a rate limit separate from read and simulation traffic. Treat authentication and connection errors as failures.

## Selection

Keep controller and target in dialing order, with the actual transport on each side. Provide one IP or a set of scenario facts per endpoint. Pin `expected_revision` and `expected_config_generation`, optionally supplying a complete `draft`. Compare mode, source, evaluated direction, rule, group, eligible order, reasons, generation and the GEO, health and quality snapshots. Previews leave configuration, assignments, leases and affinity unchanged.

Match the first applicable rule. A bidirectional rule can swap its conditions. Fields in an inclusion set must all match, and values within a field are alternatives. Ordinary exclusions skip the rule. Hard bans apply throughout selection, retry and dispatch. Unknown site facts cannot prove that a banned site is safe. Site bans also prevent unverified static fallback. Operator groups use disjoint sets of ASNs. Same-city matching requires known country and city ID. Organization strings use NFKC, whitespace normalization and lowercase.

Visit groups in order. Priority preserves order, weighting uses stable affinity, and quality stays inside the selected group. A scenario without IP affinity returns a weight distribution. When all groups fail use `on_empty`. With no matching rule use `default`. Supported actions are `stop`, `auto`, `static` and `auto_static`. Automatic selection starts at a common city, either country, either continent or global scope, considering operator and service health. A third country may win with comparable data. Both mixed directions require a single eligible node. Recheck admission at dispatch. Established sessions keep their route.

## Measurement and recovery

After at least 500 ms of real relay traffic, 512 bytes per side and 8192 bytes total, HBBR can sample a pair. Native uses Linux TCP_INFO, which measures the TCP peer. Verify the absence of terminating intermediaries. WSS uses one standard Ping with 16 random bytes and a matching Pong on each verified leg. Only set `STARRY_FLEET_WS_PASSTHROUGH` to a comma-separated list of immediate proxy IPs after verifying end-to-end control frame forwarding and authoritative replacement of X-Real-IP. For trusted address forwarding without verified Pong origin use `STARRY_FLEET_WS_PROXY`. A correlated proxy-only observation cannot promote a route. By default untrusted forwarded addresses cannot supply endpoint observations.

HBBS uses the existing native port for signed reads approximately every ten seconds. The request binds center, node, generation, timestamp and nonce. Short-lived pair tags correlate both legs with actual assignment. The in-memory cohorts separate center, node, generation, site, provider definitions, country, ASN, transport and GEO fingerprint. Each session contributes at most once per bucket. Keep up to 8192 buckets, 64 observations per bucket over 15 minutes and a minimum of five per side with a latest observation within five minutes. Missing loss and jitter stay null. A cold or unverified route falls back to geography and service health.

With comparable median RTTs a and b in milliseconds, compare `4 × (a + b) + |a − b|`. Switch when the saving reaches both 60 quarter-millisecond units and 15 percent. Affinity lasts at most 120 seconds and cannot retain a hard failure. The in-memory decision history holds at most 256 items over 15 minutes. Treat offers and assignments separately from verified forwarding. Record first frame, input echo, traffic and close independently. Rotate operational logs and exclude credentials, raw session IDs and endpoint addresses from evidence.

For a policy rollback, intersect the previous rules with the currently authorized inventory and submit a new revision. An empty group resulting from revocation can carry `group_empty`. Clear managed admission with an empty snapshot. To disable direct negotiation, restart HBBS with the signal flag off. For a full rollback, stop writes and new admissions, wait out leases and restore a matched backup in isolation. Reconcile current revocations before enabling old services. Never point a v1 writer at a live v2 journal.

To replay the [shared vectors](../../overlay/src/fleet/v2/fleet-geo-v2.vectors.json), apply the overlay to a clean matching upstream checkout with hbb_common. In the generated tree with cached dependencies run `cargo test --release --locked --offline --lib fleet::v2::vectors -- --nocapture`. The fixture SHA-256 is `2356df881003b905709a018fbe382e1f55ada4488ca4004fef9843d1fd638b8c`. The outer fixture is test-only. Validate an actual isolated deployment separately.
