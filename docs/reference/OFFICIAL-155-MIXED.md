# Mixed transport with official RustDesk 1.5.5

[简体中文](OFFICIAL-155-MIXED.zh-CN.md) · 2026-12-13 · Linux x86_64

**A desktop using WebSocket can control a native desktop and either side can initiate the session.** Both 1.1.16-patch-v1.3.0 and maintenance commit 73fd787 passed. Each client keeps its own setting. This desktop transport feature works independently of a Kessoku upgrade.

## Deployment checklist

1. Enable `websocket_signal.enabled` in the existing HBBS configuration. The default is off. Keep the deployed configuration version, authentication, proxy and telemetry settings. Every eligible mixed relay must be online on the native side and pass its WSS check. During one cold start a registration failed before readiness, then the client retried successfully.
2. Set both ID servers to a hostname such as `signal.example.com:21116` with the matching public key. Use a valid HTTPS API URL so the client selects WSS. Let HBBS choose the relay. Any explicit relay must agree with the advertised endpoint. IP literals use different path and port rules.
3. Keep native 21116/TCP and UDP, 21117/TCP and existing 21115/TCP services reachable. Route `wss://signal.example.com/ws/id` to HBBS 21118 and `wss://relay.example.com/ws/relay` to HBBR 21119 with the path and upgrade intact. Use valid certificates and trust only actual proxy addresses.
4. **Route both relay legs to the same HBBR process.** Use a distinct hostname for each node or guarantee that both connections land on the same backend. A successful HTTP upgrade cannot establish pairing. Budget relay bandwidth and latency for these sessions.
5. Unattended operation still needs an available desktop service and approved authentication. Keep login and second factor policies intact. Verify both directions with someone present before testing restart and network recovery.

The [configuration reference](../wiki/configuration/Configuration-Reference.md) covers proxy settings and authenticated telemetry. The single-proxy lab used the following fields with lab hostnames. Preserve any existing v4 configuration and telemetry credentials.

```yaml
version: 3
relay_servers:
  - relay.example.com:21117
websocket_signal:
  enabled: true
  trusted_proxies: [127.0.0.1/32]
  relay_health:
    interval_seconds: 5
    timeout_ms: 2000
    success_threshold: 1
    failure_threshold: 1
    endpoints:
      - relay: relay.example.com:21117
        url: wss://relay.example.com/ws/relay
```

## Evidence

A used WSS throughout and B used native signaling and TCP relay. Two isolated X11 desktops used unique fixed lab passwords with normal interactive login on the controller. No target-side acceptance was needed. After A disconnected, B initiated a separate session. Each row includes HBBR pairing, a received first frame and matching calculator results after remote clicks.

| Starry | Direction | First frame in Singapore time | Controller and target |
| --- | --- | --- | --- |
| 1.3.0 · abf1dbcf | A → B | 03:03:05 | [Controller](official-155/ab130.png) · [Target 723](official-155/btarget130.png) |
| 1.3.0 · abf1dbcf | B → A | 03:03:43 | [Controller](official-155/ba130.png) · [Target 921](official-155/atarget130.png) |
| 73fd787 | A → B | 03:00:03 | [Controller](official-155/ab.png) · [Target 723](official-155/btarget.png) |
| 73fd787 | B → A | 03:01:25 | [Controller](official-155/ba.png) · [Target 921](official-155/atarget.png) |

* Both clients reported 1.5.5 and ran the unmodified files extracted from the [official Linux x86_64 deb](https://github.com/rustdesk/rustdesk/releases/tag/1.5.5), SHA-256 `351ad84e10042e061170287ef5332c9fd8d2c8a41596441ea1fefbc452f4f26f`. See [transport selection](https://github.com/rustdesk/rustdesk/blob/c8fcee54fa301850cbe22190e0c2dc38ba4f67bf/src/rendezvous_mediator.rs#L1097-L1148) and [URL mapping](https://github.com/rustdesk/hbb_common/blob/4aa4ed26519b15ede45ca3fa5b955c687b4cd3ae/src/websocket.rs#L471-L535).
* Both builds used rustdesk-server `73523b31`, hbb_common `83419b65` and the corresponding overlay. Mixed routing exists in 1.3.0. The maintenance branch makes HBBR lookup and enqueue atomic and sends the official force-relay field alongside legacy signaling. For ordinary retries the server reuses an eligible offer for up to 30 seconds, up to 4096 entries, subject to source IP, target registration, transports, health, GEO and configuration generation.
* The maintenance build also passed four selection tests, eleven protocol tests, both HBBS signaling directions, and HBBR forwarding with either leg arriving first and eight concurrent rounds. Multiple relay changes have unit coverage only. Upgrade HBBR then HBBS. For rollback restore matching 1.3.0 binaries and configuration, then repeat both directions.
* The lab used a single relay without external connectivity. No business API was attached and audit posts received HTTP 404. The container lacked a normal login session for the click-approval dialog. Production authentication, other operating systems, locked screens, restart persistence and long-running public network sessions remain unverified.
