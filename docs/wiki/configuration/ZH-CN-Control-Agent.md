# Control Agent

[English](https://github.com/q1ngyang/rustdesk-server-starry/wiki/Control-Agent) | **简体中文**

`starry-control-agent` 是面向单个本机 Starry HBBS 的可选 Linux 管理组件。Kessoku 或
其他 controller 通过强制 mTLS 和细粒度 service JWT 的 HTTPS 访问 Agent；只有 Agent
使用 `127.0.0.1:21115` 上有界的 loopback `STARRYCTL/1` 协议访问 HBBS。

Agent 不是账户 API，也不是 HBBS 数据面的必需组件。停止 Agent 只会移除管理访问，不会
禁用 HBBS 最后活动配置。

## 安全边界

每个远程请求同时要求：

1. client cert 链到 `tls.ca_file`，且 URI SAN 精确命中一个
   `allowed_client_uri_sans`；
2. 来自独立 `service_jwt.jwks_file` 的 EdDSA service JWT，lifetime 最多五分钟，并具有
   预期 issuer、`azp`、请求 scope 与 audience
   `urn:starry-control:<instance_id>`。

连接 JWT key 与 service JWT key 必须分离。API surface 由
[`contracts/control/v1/openapi.yaml`](https://github.com/q1ngyang/rustdesk-server-starry/blob/main/contracts/control/v1/openapi.yaml)固定；不提供
任意命令、任意路径、Docker/systemd 控制、URL fetch、shell 或裸 `21115` proxy。

同机 controller 应让 Agent 监听 host loopback；远程 controller 应使用 firewall 限制的
私有管理地址。绝不能通过公网 RustDesk 或 reverse-proxy listener 发布 `21120`。

## Linux 安装

Linux archive/container 和 `rustdesk-server-starry-control-agent` DEB 包含 Agent。DEB 安装
后不会自动 enable systemd service。v1.4.0 不发布 Windows Agent，因为原子配置事务只在
Unix filesystem 上属于发布支持范围。

从 [`config/control-agent.example.yaml`](https://github.com/q1ngyang/rustdesk-server-starry/blob/main/config/control-agent.example.yaml)开始：

```yaml
version: 1
instance_id_file: /var/lib/rustdesk-server-starry/control-agent-instance-id
listen: 127.0.0.1:21120
local_control:
  address: 127.0.0.1:21115
  token_file: /etc/rustdesk-server-starry/local-control.token
config:
  write_enabled: false
  path: /etc/rustdesk-server-starry/managed/config.yaml
  backup_dir: /var/lib/rustdesk-server-starry/config-history
  max_bytes: 1048576
```

把 server certificate/key、client CA 与 service public JWKS 安装到配置路径。Agent service
user 只需读取这些文件，只对 managed config/state directory 具有读写权，且不应访问 Docker
socket 或 host service-control interface。

HBBS 与 Agent 必须共享一份独立的本地控制 token。DEB 会以 mode `0600` 创建
`/etc/rustdesk-server-starry/local-control.token`，并通过
`STARRY_LOCAL_CONTROL_TOKEN_FILE` 配置 HBBS。容器部署时，创建仅含 32–256 个
base64url 字符的 `secrets/local-control.token`，只允许 Agent numeric UID 读取，并把同一
只读文件挂载给两个服务。文件缺失、权限过宽、格式错误或值不一致都会 fail closed；
远程 Control API 不接受该 token。

启用写事务时，现有 managed config 必须由 Agent service UID 与 primary GID 所有。仅把
root-owned 文件设为 group-writable 并不够：原子 rename 会创建新 inode，而最小权限 Agent
若不能保留精确 owner，会在启用写入时拒绝启动。DEB 将受管文件设为
`rustdesk-starry:rustdesk-starry`、mode `0640`；container bind mount 必须使用 Compose 环境中
的 numeric UID/GID。配置文件不得允许 group/other 写入，所有 parent component 都必须是
真实、受约束的目录；每次事务会把替换操作绑定到读取源 bytes 时看到的 parent device/inode。
state root 及其生成的子目录必须由 Agent 所有且 mode `0700`，持久 JSON/YAML 必须是 mode
`0600` 的单链接普通文件。TLS key、Agent YAML 与 service JWKS 仍由 root 所有，Agent 只读。

容器使用 [`examples/control-agent/compose.yaml`](https://github.com/q1ngyang/rustdesk-server-starry/blob/main/examples/control-agent/compose.yaml)。
sidecar 共享 HBBS network namespace 仅为了保持 `127.0.0.1:21115` 为本地通道；Agent
读写 Starry config volume，HBBS 以只读方式挂载同一 volume。示例 Agent 绑定 host
loopback，并默认只读。

## 只读接入

首次部署保持 `write_enabled: false`。Agent 仍正常认证请求，但只公布读取/模拟 capability，
对 plan、apply、rollback 与 runtime reload 返回 404。

按顺序验证：

1. 无 client cert、错误 CA、错误 URI SAN 均失败；
2. service JWT missing/expired/错误 audience、`azp` 或 scope 均失败；
3. `GET /control/v1/capabilities`、`/status`、`/relays`、`/config/schema`、`/config`
   返回结构化数据；`/config` 包含精确 managed UTF-8 YAML 与 strong ETag，但绝不读取
   secret-file reference 指向的内容；每个 Relay 条目同时返回最近一次 WSS 握手观测到的
   HBBR Starry 精确版本，legacy 或尚未探测的 endpoint 返回 `null`；
4. `POST /peers:verify` 使用 `starry.peer.verify` 权限。只给 `id` 和 `uuid` 时，按持久注册的 ID 和完整 UUID 字节精确匹配。UUID 使用标准 Base64，支持官方客户端的 32 字节值，中心重启后仍可核验。
   只要出现任何增强字段，就必须同时给出有效的 `activation_epoch`、`activation_id` 和 `route_leases`，按该实例的当前激活和租约核验。普通注册不能证明路由仍然活动。
   同一证书 URI 与服务每分钟最多核验 120 次，与管理和 Fleet 同步分别计数。429 时按 `Retry-After` 秒数等待。只有成功响应中的 `instance_id` 与目标一致且 `registered` 为真，才能确认身份。
5. `POST /allocations:simulate` 返回 trace，重复调用不改变 rotation/health/generation 或
   production counter；
6. 公网无法访问 listener，HBBS `21115` 继续只在 loopback。

patch-v1.4.0 的能力发现包含 `relay_quality: 1`、`relay_active_probe: 1`、
`relay_probe_protocol: 1`、`relay_load_protocol: 1`、`fast_relay_authorization: 1`、
`profile_activation_lease: 1` 与 `peer_registry: 2`。
`/relays` 响应包含聚合的 `quality`、`fast_relay` 和 `profile_activation` 运行
对象。每个 Relay 返回显式 probe/load capability 版本、telemetry 观测时间/年龄/stale
状态及当前是否为质量候选；质量计数聚合 accepted、late、invalid 与 binding mismatch，
以及当前 `adaptive`/`eager` strategy、primary probe/accept、expansion、P2P cancel、估算
节省尝试数、expanded decision/timeout、hysteresis/cache hit、duplicate 和 stage mismatch；
绝不暴露客户端完整 IP、allocation/session UUID、stage token、nonce 或原始报告。极速 Relay 计数用于
区分签发、完全重试复用、送达和 fail-closed 原因，绝不包含
令牌、会话 UUID 或签名授权。Kessoku 应先检查 capability 与 schema v4 digest，再通过与
其他配置相同的 validate/plan/apply/audit 事务提供 FastCompat 控制。

Profile activation 计数区分 lease/ACK/续期/注销/清理、stale、rate、TTL 与有界容量结果，
绝不包含 peer ID、UUID、public key、activation ID 或 route lease。Kessoku 应另外以
`profile_activation_lease: 1` 为 Profile 切换门禁，按 HBBS `instance.id` 保存 lease，并对
每个签发实例调用 `/peers:verify`；lease 不是集群级凭证。详见
[Profile Activation Lease v1](../../reference/PROFILE-ACTIVATION-LEASE-v1.zh-CN.md)。

每个响应包含 `X-Request-ID`；有效 W3C `traceparent` 会进入 mutation 的持久 audit。不得把
用户 raw connection token 或极速 Relay 签名授权发送给该 API。

## 按设备禁止接入

仅在需要接入管理的实例上，在 Agent YAML 顶层设置 `peer_access_enabled: true` 并重启 Agent。
默认关闭。该写权限独立于 `config.write_enabled`、Fleet 同步和身份核验。仅当 HBBS
也支持本机 `peer.access` 时才公布 `capabilities.peer_access = 1`。沿用现有 mTLS、
实例受众、签发者和获准客户端，以实际管理员为 `act.sub`，为此动作单独签发短期
`scope: starry.peer.access`。普通上报服务继续仅用 `starry.peer.verify`。

`POST /control/v1/peers:access` 请求示例为
`{"id":"123456789","uuid":"AQIDBA==","blocked":true}`，使用实例内的真实注册值替换示例。
解除时传 `false`。只接受这三个字段。核对回复中的 `instance_id`、`registered=true`
及 `blocked` 与请求一致。未匹配返回两个 false 且不写入，不能视作解除成功。
重复设置幂等，超时可重试。复原数据库会同时复原策略。停用接口不会解除禁止。

禁止后 HBBS 拒绝该登记的新注册、续期、被寻址和新中继分配，使已有信令路由失效。
普通登记核验仍可用于管理。增强租约不能因此绕过接入限制。独立匿名拨号只提供目标
ID，无法确认主控身份，不能保证阻止此类外拨。不得用出口 IP 连带封禁其他设备。
已建立的直连和中继数据流不会因此被强制断开。回退至不支持的 HBBS 将停止执行该策略。

### 查询每个中心的接听状态

保留 `peer_registry=2` 和 `peer_access=1`。同时收到 `peer_access_state=1`、`peer_access_scope=1`
后才使用新接口。签发独立的 `starry.peer.read`，沿用 mTLS、JWT、实例受众与现有管理员身份。
读权限不能改策略，写权限也不自动授予查询权限。查询、上报、管理分别限流。

```http
POST /control/v1/peers:state
Content-Type: application/json

{"instance_id":"49adbe35-d252-48ce-b0e4-63ca693ec4f7","id":"123456789","uuid":"AQIDBA=="}
```

这里只展示请求体和路径。UUID 填完整登记字节的标准 Base64，保留填充。实例不匹配返回 403，
字段缺失或多余返回 400。Agent 核对实例后只向本机 `peer.state` 传 ID 和登记值。查询不刷新心跳。
示例为已解除禁止且尚未重新登记的设备。

```json
{
  "instance_id": "49adbe35-d252-48ce-b0e4-63ca693ec4f7",
  "registered": true, "blocked": false, "ready": false,
  "state": "awaiting_registration", "transport": "none",
  "enforcement": {
    "mode": "compat", "registration": "deny_when_blocked",
    "target": "deny_when_blocked", "bound_source": "deny_when_blocked",
    "verified_source": "unavailable", "unidentified_source": "compat",
    "existing_sessions": "unaffected"
  }
}
```

| state | 页面提示与判断 |
| --- | --- |
| unregistered | 未登记或登记值不匹配。不返回其他身份的禁令 |
| blocked | 已禁止。普通身份核验仍可匹配 |
| awaiting_registration | 已恢复，等待同一设备完整注册。仅 RegisterPeer 会要求重发 RegisterPk。重复恢复和重启均不清除等待记录 |
| ready | 信令可接听。当前有效 WebSocket 会话或原生路由分别返回 websocket、native。不保证认证、打洞、配对或首帧 |
| offline | 有登记，无新鲜可寻址路由。除 ready 外 transport 均为 none |

按实例分别确认写回执，再轮询只读状态，遇 429 退避。部分失败、无此能力、超时或不同中心
结论不一致时逐项展示，不能推断全网已恢复。要拨号的中心返回 `ready=true` 后再提示可接听。
等待时间由客户端决定，无固定秒数。

### 可选来源证明

默认不设置 HBBS 环境变量 `STARRY_SOURCE_POLICY_FILE`。此时保持原版匿名拨号兼容。
拒绝注册和作为目标、拦截复用登记通道、验证独立来源、无来源处理和已建立会话分别见
`enforcement`。登记通道仅关联当前连接和代次。普通 UDP 注册、登录令牌、显示名、IP、
自报 ID、配对 UUID 均不能单独证明另一个拨号连接的设备身份。

可在独立实例为该变量指定只读 JSON 文件并重启 HBBS。每台设备另配一个独立可信的
Ed25519 密钥。由部署者核验设备后在该中心预置公钥和完整登记值，私钥留在设备。
以下为结构示意，替换占位符后使用。文件错误、空列表、重复 ID 或重复公钥使启动失败。

```json
{"mode":"compat","devices":[{"id":"123456789","uuid":"AQIDBA==","public_key":"<32 字节 Ed25519 公钥的标准 Base64>"}]}
```

1. 配置后声明 `peer_source_proof=1`。用已验证服务端的 WSS 或 Secure TCP 连接发送空
   `RendezvousMessage.PeerSource`（oneof 106）。HBBS 返回字段 1 的 32 字节随机挑战。
2. 在同一连接 15 秒内回送字段 2 的设备 ID、字段 3 的 64 字节分离签名、字段 4 的原始
   RendezvousMessage 字节。签名覆盖 ASCII `starry-source-v1`、一个零字节、挑战和原始字节，
   顺序拼接。字段 1 留空。仅接受 PunchHoleRequest 或 RequestRelay，复用通道还要匹配当前绑定。
   每个请求独立证明。挑战单次消费，验证失败不能在同一连接降级。原有授权与租约继续生效。
3. `compat` 接受独立匿名请求，已核验来源被禁止时拒绝。匹配预置身份时
   `verified_source=deny_when_blocked`。设备也可新开匿名连接，不能签收双向隔离。
4. 只有显式选择 `strict` 才声明 `peer_source_strict=1` 并拒绝一切无证明的新拨号和中继申请。
   现有官方 1.5.5、1.4.9 与 WebClient 不能主动拨号或发起文件连接，可能只显示连接错误。
   先在隔离中心配合 Akari 或其他支持证明的客户端验证。撤销密钥须移除绑定并重启。
   去掉变量并重启恢复默认兼容，数据库禁令仍在。

严格模式只管理 HBBS 的新请求。HBBR 独立配对、既有直连与中继数据会话、直接访问 IP
不在此边界内。完整隔离还需要客户端支持和中继独立验票或其他接入控制。

## 开启配置写入

只有在目标 filesystem 上完成 staging apply/rollback 与 outage recovery 后才设置
`write_enabled: true`。正常变更流程：

1. `GET /config`，保留对磁盘精确 bytes 计算的 strong ETag；
2. `POST /config:validate` 提交 YAML candidate；
3. `POST /config:plan` 携带 `If-Match`，检查 risk、changes、digest、instance、generation
   与 expiry；
4. `POST /config:apply` 携带同一 `If-Match`、candidate digest、plan ID 与唯一 16–128 byte
   `Idempotency-Key`；
5. 轮询 `GET /operations/{id}` 至 `succeeded`，再将 activation ack 与 `GET /config`、
   `/status` 比较。

所有位于 `/relay_quality` 或其子路径的 JSON Pointer 变更至少分类为 `medium`，包括
启用/关闭功能、修改 strategy 或阈值，以及整体替换/删除对象。鉴权模式等更高风险变更
继续保持既有 `high`/`critical` 优先级。

Agent 拒绝并发/stale plan 与外部 disk drift；idempotency key 只能重放完全相同的 mutation。
只有原子替换磁盘文件且 HBBS 确认 source digest、effective digest、generation 与所有必需
subsystem 后才报告 apply 成功。

terminal operation、idempotency、audit 与 recovery record 在 24 小时后过期，并额外受数量
和 256 MiB 总 state budget 限制。pending/running/manual-intervention record 绝不会自动清理；
受保护记录填满 store 时会 fail closed，必须由 operator 先完成 reconciliation。

回退从 `/config/history` 选择目标，每次都产生一笔独立的审计事务。配置历史单独按
100 条或 128 MiB 的上限保留。达到任一上限后继续写入时，代理按时间依次清理较早的
修订。最近两条、匹配现用文件的最新一条，以及内容与现用文件不同的最新一条优先保留。
同一份内容可能有多个修订，旧编号会过期。回退前重新获取列表并核对目标，长期保留需另做备份。

Unix 下收到 SIGTERM 后，代理先停止接收请求，随后等待已接收的操作完成。配置应用和回退的
HTTP 202 仅表示已受理。关闭请求和完成配置事务共用 25 秒。请先停止管理写入，等代理退出后
再停止 HBBS。若超过时限或进程被强行结束，重启时仍有未决事务须按下方流程核对。
启动完成和正常停止分别向标准错误输出固定的 `Starry Control Agent ready` 和
`Starry Control Agent drained`，均不包含实例、地址或请求详情。
`restart_required` 计划不会被应用，代理也不会调用 Docker 或 systemd。

## 恢复 runbook

operation 进入 `rolled_back`、`failed` 或 `manual_intervention_required`、runtime/disk drift、
以及 Agent audit/state 持久化错误都应告警。

普通自动 rollback 后，先确认 disk ETag 与 HBBS source digest 已恢复到操作前值，再用新
plan 和 idempotency key 重试。遇到 `manual_intervention_required`：

1. disable/stop Agent 或切回只读；
2. 保留 `config-history/operations`、`audit`、`recovery`、`revisions`、`idempotency` 作为
   incident evidence；
3. 对比 managed file 精确 bytes/owner/mode、local HBBS runtime generation/digest 与
   operation recovery manifest；
4. 恢复经过审核的 last-known-good bytes，并执行本机 acknowledged reload；
5. 只有证明 disk/runtime 一致后才重启 Agent。

绝不能为了清除阻断而直接删除 state directory；这会丢失判断哪些 bytes/runtime 曾活动所需
的证据。
