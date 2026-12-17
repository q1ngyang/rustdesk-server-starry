# Local GEO routing and relay pairing tests

**English** | [简体中文](README.zh-CN.md)

The fixture lives in [`overlay/tests/route_lab/`](../../../overlay/tests/route_lab) and appears under `tests/route_lab/` in a generated tree.

The lab uses three HBBR processes, one HBBS and four TLS listeners to check which relay each connection reaches and how many bytes it transfers in each direction. The test client uses the desktop wire format from Starry’s existing `hbb_common` dependency. Each run creates temporary device identities, verifies the target’s signed public key and connects to the HBBR assigned by HBBS. Desktop login, direct connections and network changes still require separate tests with the official clients.

## Run on a development volume

Run these commands at the root of a fresh generated tree with the current overlay applied. Copy the CLI only into this disposable build tree. Use a clean tree for release builds. Set `TMPDIR` and `CARGO_TARGET_DIR` on the development volume. The lab requires Linux with user namespaces, Python 3, OpenSSL, socat, iproute2 and util-linux.

```sh
set -eu
test ! -e src/bin/starry-route-lab.rs
cp tests/route_lab/starry-route-lab.rs src/bin/
cargo build --locked --offline --bin hbbs --bin hbbr --bin starry-route-lab
lab_dir="$(mktemp -d "$TMPDIR/starry-route-lab.XXXXXXXX")"
cp "$CARGO_TARGET_DIR/debug/hbbs" "$CARGO_TARGET_DIR/debug/hbbr" \
   "$CARGO_TARGET_DIR/debug/starry-route-lab" "$lab_dir/"
unshare --user --map-root-user --net -- \
   python3 -B tests/route_lab/run.py "$lab_dir" > "$lab_dir/results.jsonl"
```

The runner checks for a fresh network namespace with only the loopback interface. It creates a working directory under `TMPDIR` and generates a temporary CA and server certificate. The test uses a static v4 relay pool, `secure_tcp.mode=auto` and a synthetic country database. After the run, it stops child processes and removes temporary identities. This static configuration works offline without Kessoku. Managed pools need a separate integration run.

| Input addresses | Synthetic country | Expected native address |
| --- | --- | --- |
| 192.0.2.10, .11, .12 | JP | 192.0.2.31:36117 |
| 198.51.100.10, .11, .12 | SG | 192.0.2.32:36217 |
| 203.0.113.10, .11, .12 and all other addresses | Unknown | 192.0.2.33:36317 |

For each group, .10 initiates a connection to .11 in four modes, `native`, `wss`, `mixed` (native controller) and `mixed-reverse` (WSS controller). All 12 JSONL records must show a zero exit code, the expected relay, a verified signature and 65,537 bytes checked in each direction. One mixed connection spreads the payload over two seconds. Native pairs use a raw TCP stream. The native side of a mixed pair uses RustDesk framing.

## Run one pairing in a separate lab

Use isolated test instances and temporary public keys. Generate a synthetic country database with `python3 -B tests/route_lab/country_fixture.py "$lab_dir/fixture.mmdb"`. The output file must be new. Mount it as `mmdb/GeoLite2-Country.mmdb` under the test HBBS working directory. Keep this test file out of production deployments and release artifacts.

```sh
"$lab_dir/starry-route-lab" --secure-tcp \
  --hbbs 192.0.2.30:35116 --key-file "$lab_dir/id_ed25519.pub" \
  --source 192.0.2.10 --target 192.0.2.11 --mode mixed \
  --id-url wss://id.lab.invalid:35443/ws/id --ca "$lab_dir/ca.pem" \
  --resolve id.lab.invalid=192.0.2.30 --resolve jp.lab.invalid=192.0.2.31 \
  --relay-wss '192.0.2.31:36117=wss://jp.lab.invalid:36120/ws/relay' \
  --expect 192.0.2.31:36117 --bytes 65537 --hold 2
```

- Use `--secure-tcp` with HBBS auto mode to verify the server signature and negotiate a session key for native signaling. Omit it for off mode. WSS checks hostnames against the system trust store or the PEM supplied with `--ca`.
- Repeat `--resolve` and `--relay-wss` as needed. Destinations are limited to loopback, private and documentation IPv4 addresses. Assign the source and target addresses inside the namespace before the run. By default the client binds each socket to its configured address. Use `--forwarded` only behind an isolated test TLS proxy to pass the synthetic WSS address via `X-Real-IP`. Production proxies should overwrite forwarding headers. Use `--origin` to check an allowed browser origin against the static relay pool.
- `--expect` checks the native address returned by HBBS. Omit the option to report the assigned address without comparing it. `--expect none` requires an explicit no-relay response. A timeout or registration failure fails the test.
- `--bytes` sets the total payload in each direction. `--hold` sets the duration in seconds. Look for the events `offered`, `paired` and `complete` in order. Only `complete` confirms success. The client computes `expected_hbbr_rx` and `expected_hbbr_tx` from verified payloads. To check actual telemetry, sample the same dedicated HBBR process before and after the run and compare the difference once its counters settle.
