# 受管中继 Fleet v1

[1.4.1 开发候选](../releases/RELEASE-NOTES-patch-v1.4.1.zh-CN.md) · [English](FLEET-v1.md) · [启用和回退](../releases/RELEASE-NOTES-patch-v1.4.0.zh-CN.md) · [节点操作](../examples/fleet-node/README.zh-CN.md)

## 信任与持久化

仅在 Kessoku 3.1.0 与 Starry 1.4.0 共同启用时使用。控制实例的 UUID 绑定租约，管理路径的别名只作寻址。Kessoku 先通过 mTLS 和服务 JWT 核对实例，再用独立的 `starry.fleet.sync` 服务权限提交 `POST /control/v1/fleet:sync`。带用户 `act` 的委托无效。禁用时路由返回 404。`config.write_enabled: false` 与 Fleet 授权互相独立。Agent 转交本机授权控制通道。只在 HBBS 原子保存成功后确认 applied。租约不向 v4 YAML 写入节点。

HBBS 在 `STARRY_FLEET_STATE_FILE` 及相邻锁文件保存中心归属、服务器公钥、当前清单、最高修订、已撤销代次和退役公钥、地址。重启只恢复约束，准入需要新同步和新挑战。保存失败会关闭本次租约。妥善保护状态目录，勿公开。HBBR 的 `STARRY_FLEET_DIR` 默认为工作目录的 `.starry-fleet`，包含本机密钥、单调计数和命令状态。独立节点无需 HBBS 私钥、管理证书或 Docker 套接字。恢复要用同一时点的完整数据，保留撤销记录。节点计数落后于中心时应撤销并显式重配。

## 节点与中心

独立 HBBR 从 `KESSOKU_URL` 指定的 HTTPS 来源获取租约。`POST /api/fleet/v1/report` 请求体为原始 JSON，最多 65536 字节。`X-Starry-Signature` 是节点 Ed25519 对 ASCII 前缀 `starry-fleet/v1/report`、LF 和原始正文的签名，以含填充的标准 Base64 编码。中心接受时间偏差 90 秒。节点发送 `center_id`、`node_id`、`generation`、`counter`、`timestamp`、`public_key` 和 `version`。首次握手使用一次码，15 分钟内有效。确认后清空挂载文件。代理应原样传递签名和正文，关闭正文日志。

后续上报包含功能检查、采样、限制、排空状态及命令回执。`pending → checking → active` 需要本机检查和中心路径证明。失败时核对 `checks[].feature` 和 `reason`，处理后重配。仅 active、受认可的中心公钥、有效租约、开放准入和剩余容量共同允许新配对。`403` 立即关闭准入。断网不得续租。0 秒不颁新租期，旧租期最多维持到既定截止。中心 75 秒无样本会停止分配。撤销和排空保留已建会话的结束策略。

## 清单与挑战

每次同步全量替换，`members: []` 清空受管池。最多 256 个成员。`center_id` 为实例 UUID，`sent_at` 为 Unix 毫秒，`lease_seconds` 上限 90。同一 `revision` 只接受更新的发送时间及动态负载、可用性更新。示例为结构演示，时间和标识需使用真实控制实例给出的值。

```json
{"center_id":"01000000-0000-4000-8000-000000000001","revision":4,"sent_at":1797206400000,"lease_seconds":90,"members":[],"geo":[]}
```

每个成员含 `id, generation, address, wss_url, public_key, weight, checking, available, sessions, bandwidth_bps`。纯原生节点的 `wss_url` 为空。`geo` 按顺序给出 `name, countries, nodes, strategy`，节点引用稳定 ID。策略为 `priority`、`weighted` 或 `quality`。末组国家数组为空。受管优先，无合格节点时按静态规则兜底。模拟需先读取当前配置代次，结果只代表该时刻。健康快照、排除原因、实际连接和统计增量要一起核对。

HBBS 在真实原生和 WSS 路径分别发送有界挑战。正文是以 LF 分隔的 `starry-fleet/v1/challenge`、中心 UUID、节点 UUID、十进制代次、`native` 或 `wss`、32 字节随机数的标准 Base64，无结尾换行。原生使用 BytesCodec，WSS 使用二进制帧。应答为 64 字节 Ed25519 签名和一个值为 0 或 1 的准入字节，签名覆盖挑战正文和该字节。检查期可证明身份，准入仍关闭。HBBS 每路径超时 3 秒，观测满 45 秒失效。原生和 WSS 同时有效才可进入 Mixed。确认包含 `center_id, revision, applied, server_key, probes`，只为本次 checking 节点返回证据。

## 计量

进程每次启动更换 `process_id`。同一进程的采样序列和累计 RX/TX 单调增长。按中继实际收发载荷计量，包含备用配对真实发生的字节。中心按接收时间归桶，跨月按时间比例分摊。缺样区间属于估算，突停可能丢失末次上报后的增量。日志仅提供内存状态快照，最多五个 8192 字节块、24 小时，单次最多 200 行。另配宿主日志大小、数量与时间期限。
