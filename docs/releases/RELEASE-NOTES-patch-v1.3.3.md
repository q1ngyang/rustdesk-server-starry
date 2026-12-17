# Starry 1.1.16-patch-v1.3.3 maintenance candidate

[简体中文](RELEASE-NOTES-patch-v1.3.3.zh-CN.md)

Local Linux amd64 build. No release approval or registry digest. The five contract files in the 1.3.0 release summary remain byte-identical, including config v4, its UI schema, Control v1, Relay Quality v1 and Relay Telemetry v1. The Agent reports peer_registry 2. Existing optional features remain opt-in. Official clients can keep their respective WebSocket switches when exchanging roles.

## Start a centre

Use Kessoku's combined Compose for account management. Set STARRYDESK_API_DOMAIN and STARRYDESK_HBBS_DOMAIN, optionally STARRYDESK_HOME. Select the verified local images and run `docker compose up -d`. The installer owns initial templates, local service credentials, certificates, instance identity and public key export. Follow its local password-file procedure once. Verify login, client settings and the Relay row separately. A third origin is only needed for the optional browser client.

For a standalone centre, load the local image and run the following from the repository root in a private copy on the development disk. Replace desk.example.com. The centre example takes the repository and tag separately.

```sh
export STARRY_IMAGE=starry-dev STARRY_VERSION=b8294271cda6
cd examples/center
umask 077
mkdir -p data/server/starry
test ! -e data/server/starry/config.yaml &&
  sed 's/rustdesk.example.com/desk.example.com/g' ../../config/config.single-host.yaml > data/server/starry/config.yaml
docker compose run --rm --no-deps hbbs rustdesk-utils init-identity
docker compose up -d
docker compose exec -T hbbs sha256sum /root/id_ed25519.pub
docker compose logs hbbs hbbr
```

Keep /root persistent. The initializer prints only the public key. The original pair is private to the service (0600). Export a separate read-only public file. If the pair is incomplete, mismatched or missing alongside an existing database, stop and restore the matching directory. Never regenerate one half.

First check the foreground processes, both identity files and `rustdesk-utils hbbs-ready` (local TCP 21116). Then register a native client. With the default HBBS base port P=21116 use TCP P−1, TCP/UDP P and WebSocket P+2. HBBR uses TCP Q=21117 and WebSocket Q+2. Enable websocket_signal.enabled in the standalone template when ready. Route HTTPS API to 21114, /ws/id to 21118 and /ws/relay to 21119. Keep backend ports private. If WSS is pending, check DNS, certificate trust and Upgrade forwarding. HBBS samples again with bounded backoff. Verify WSS registration, a first frame and remote input before declaring desktop readiness.

## Add or retire a Relay

On the second host use [Relay Compose](../../examples/relay/compose.yaml) with the same image settings, the centre public value in RUSTDESK_PUBLIC_KEY and explicit RELAY_MAX_SESSIONS and RELAY_TOTAL_BANDWIDTH. Start with `docker compose up -d`. Send relay2.example.com:21117 and its /ws/relay to one HBBR. Route restricted /ws/telemetry to that same WebSocket backend. Set RELAY_TELEMETRY_SECRET_FILE=/root/starry/relay2.secret and separately provision the same protected 32–1024 byte file at the centre. Use distinct files per node and TLS. Never send telemetry URLs to clients.

At the centre append relay2.example.com:21117 to relay_servers and append this item to websocket_signal.relay_health.endpoints. For legacy probes use /ws/relay and omit the secret reference.

```yaml
- relay: relay2.example.com:21117
  url: wss://relay2.example.com/ws/telemetry
  telemetry_secret_file: /root/starry/relay2.secret
```

Validate before applying. Check for duplicate IDs, missing pool references and different host/port mappings. Verify a mixed pair in the intended HBBR logs. Track centre instance plus public relay ID, config generation and health snapshot. A changed process_instance_id resets process counters. Treat renames and removal/re-add as inventory changes. Compare observation times and sequence within one process. Active, pending, capacity and bandwidth are gauges. Rejections are cumulative. Probe latency in ms measures the observer path. Unknown metrics stay empty.

Reachability is separate from admission. Mixed needs both transports. Fresh drain or closed admission excludes a new selection and its simulation. Stale samples lose quality eligibility, while ordinary fallback remains possible. Simulation is advisory. To retire a node create data/starry/hbbr.draining on the Relay host, verify the next sample and assignment, let active sessions finish, remove endpoint and pool references together, then stop that HBBR. Remove the marker to reopen it. Existing sessions cannot migrate.

## Control, recovery and supervision

Use the [Agent example](../examples/control-agent/README.md). Share host networking or a network namespace for loopback access. Keep local control on 127.0.0.1:21115 and Agent mTLS on 127.0.0.1:21120. HBBS reads STARRY_LOCAL_CONTROL_TOKEN_FILE. Agent UID 65532 needs the matching token, service JWKS, TLS files, read-only config and writable /control-state including instance-id and history. Match the client URI SAN and service token audience to the expected instance. Check capabilities, status, relays and simulation. Rate limits are per service and certificate. Coalesce polling and retry later on 429.

For writes enable config.write_enabled, mount the config directory writable to the Agent only and grant explicit starry.config.validate, plan, apply and rollback scopes under the same prefix. Validate, review the plan against the current ETag, apply once, read operation and generation back, then verify audit history. Roll back by revision and current ETag. Resolve drift before retrying. Do not run a second configuration writer.

Before upgrading from 1.3.0 stop writes and back up the complete deployment, including keys, configs, Agent state and matching database. Upgrade HBBR first, HBBS with Agent next, then migrate Kessoku and start its API. On rollback stop writes, preserve the failed copy and restore the original API with its database, HBBS with Agent, then HBBR from one backup. Check fingerprint, generation, login and desktop again. Inventory preview-only settings and data separately before any 1.3.1 transition. Automatic downgrade is unsupported.

S6 should supervise /usr/bin/hbbs, hbbr and starry-control-agent in the foreground, capture stdout/stderr, send SIGTERM and wait for exit. Use /usr/bin/rustdesk-utils for initialization. HBBS and HBBR report upstream 1.1.16. Check OCI revision/version and `starry-control-agent --version-json` for the patch. `starry-control-agent --check-config FILE` checks structure only (0 valid, 2 invalid or unreadable). Startup still needs actual credentials. The local Debian 13 build uses glibc and libgcc, not the Alpine musl loader. Recheck the loader and shared libraries for each future build. Run `python3 -B scripts/write_development_summary.py IMAGE NEW_FILE` from the checkout to record local identity. Keep release locks separate.

## Local reproduction

Use a clean maintenance checkout. SERVER points to a local upstream checkout including hbb_common. Use separate empty SRC and STAGE directories on the development disk and the configured CARGO_TARGET_DIR. The exact tested image was built from b8294271cda6. Later test and documentation commits use their own revision and tag. This Debian recipe is for local verification.

```sh
git -C "$SERVER" archive 73523b31cfd25d77dee862e6fc9f5e1fb5e485ef | tar -x -C "$SRC"
git -C "$SERVER/libs/hbb_common" archive 83419b6549636ee39dacef7776c473f5802e08d6 | tar -x -C "$SRC/libs/hbb_common"
python3 -B scripts/apply_overlay.py "$SRC"
(cd "$SRC" && cargo build --locked --release --bins)
mkdir "$STAGE/bin"
for f in hbbs hbbr rustdesk-utils starry-control-agent
do
  cp "$CARGO_TARGET_DIR/release/$f" "$STAGE/bin/"
done
cp /etc/ssl/certs/ca-certificates.crt "$STAGE/"
revision=$(git rev-parse HEAD)
docker build --network none -f docker/Dockerfile.dev --build-arg REVISION="$revision" --build-arg VERSION="1.1.16-patch-v$(cat PATCH_VERSION)" -t "starry-dev:$(git rev-parse --short=12 HEAD)" "$STAGE"
python3 -B scripts/test_identity.py "$STAGE/bin/rustdesk-utils"
(cd "$SRC" && cargo test --release --locked --test websocket_signal --no-run)
```

Run the two-node check with openssl and socat inside a dedicated network namespace containing only loopback with 192.0.2.33/32 added. From a private directory on the development disk, run `python3 -B "$PATCH/scripts/test_two_relays.py" "$STAGE/bin" "$TEST_BIN" run1`. PATCH is this repository and TEST_BIN is the executable printed by Cargo above. The test checks pending pairs, drain, delayed rejection, a live pair, path outage, restart and recovery. Keep the generated keys private. Only share reviewed JSON and the landed files.
