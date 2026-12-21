# Starry 1.4.0 · 受管中继双端 GEO 与线路观测

[English](Fleet-GEO-v2.md)

适用于自 C6 开发的 Linux amd64 联测候选。版本号相同的旧包可能仅支持 v1。部署前同时核对提交、镜像 ID、运行中可执行文件 SHA-256 和实例能力。沿用[原版客户端与独立 HBBR 的部署说明](RELEASE-NOTES-patch-v1.4.0.zh-CN.md)，可先仅运行 v1。本文也是 S6 的增量输入。

## 安装与切换

1. 停止配置写入。按同一时点备份 Kessoku 数据库、中心实例 ID、配置、管理证书、JWKS、HBBS 身份和数据库、Fleet 状态、静态 v4 与 GEO 库、各节点工作目录和授权。记录静态代次、受管修订、已撤销身份清单、各节点代次和公钥指纹。隔离的副本应有自己的端口、网络、挂载和命名空间。禁止两个写入者共用运行目录。
2. 在本地交付目录 `a3/` 执行 `sha256sum -c SHA256SUMS`，在 `debs/` 单独校验。私有测试 daemon 可用 `docker load -i starry-geo2-a3.tar`，用 `docker image inspect starry-dev:geo2-a3` 核对 `image-id`。使用 `--pull never`。二进制包为 `starry-geo2-a3-linux-amd64.tar.gz`。Debian 13 的四个 DEB 版本为 `1.1.16+patch.1.4.0-1`。`hbbs --version` 和 `hbbr --version` 打印上游版本，`starry-control-agent --version-json` 标明补丁和基础协议。工具可在新建空数据目录运行 `rustdesk-utils init-identity`，禁止在原有部署重新生成身份。
3. 使用同组 HBBR、HBBS、Agent 和工具。中心沿用 [Agent 配置](../../examples/control-agent/control-agent.yaml) 和 [Fleet 叠加文件](../../examples/control-agent/fleet.yaml)。HBBS 设 `STARRY_FLEET_STATE_FILE=/root/fleet-v1.json`，目录需持久化、可原子替换、单写。路径名兼容 v1，其中包含修订、最近确认、策略、站点与撤销记录。Agent 设 `fleet_sync_enabled: true`，无需另开静态配置写权限。默认不启用同步。地理库沿用静态 v4 配置，以只读方式挂载可用的 Country、City、ASN MMDB，记录版本和文件摘要。重启后确认实际加载字段。
4. 默认端口仍为 HBBS 的 21115/TCP、21116/TCP+UDP 和 21118/TCP，HBBR 的 21117/TCP 和 21119/TCP。控制面沿用内网 mTLS 21120 与本机控制通道。管理、ID、Relay 可经各自的 443/TLS 入口。每个可供官方桌面 WSS 使用的中继配置独立可解析域名、证书与 `/ws/relay`，同域名的原生和 WebSocket 入口必须到同一 HBBR。只变更后端端口不足以区分共享 443 上的节点。HBBS 反代必须覆盖来源头并限定可信来源。浏览器继续使用静态映射和 CSP 允许列表。
5. 按[节点手册](../examples/fleet-node/README.zh-CN.md)用一次码配对，清空已用码文件。远程操作仍受节点本机 `STARRY_FLEET_ALLOW` 限制。控制面证书轮换后复核实例、HBBS 公钥、在线代次及连续同步。终端至 HBBR 的测量条件见下文。未经验证的链路保持默认设置。
6. 先检查原有 Fleet、静态和浏览器路径，再切换 Kessoku。新控制端逐实例发现能力，确保旧写入者停止后，校验完整草稿、预览正反方向、同步、读回并核验签名挑战和真实落点。首个 v2 写入会阻止后续 v1 覆盖。未适配 v2 的 Kessoku 应继续使用 v1，避免用独立测试写入器抢占正式实例。`STARRY_WEBRTC_SIGNAL=true` 只用于 HBBS 的直连协商，默认关闭，和 GEO 策略版本独立。

## 控制接口

基础契约仍为 control v1。扩展路由走相同 mTLS、实例受众、服务身份和短期签名令牌校验。同步和校验由受信服务执行，管理端自行核验操作人。试算、读取和普通账户权限分别检查。Agent 将请求交给实际 HBBS。除决策查询外拒绝额外查询参数。POST 使用 UTF-8 JSON、明确 Content-Length，无外层包装、重复字段、浮点数或 null 占位。可选字段缺省时直接省略。

| 方法与路径 | scope | 输入与结果 |
| --- | --- | --- |
| GET `/control/v2/fleet/capabilities` | `starry.control.read` | [能力](../../contracts/control/v2/examples/capabilities.json)中核对中心、版本、是否可写、修订、字段、库和限制 |
| POST `/control/v2/fleet:validate` | `starry.fleet.sync` | [完整快照](../../contracts/control/v2/examples/sync.json)返回[校验结果](../../contracts/control/v2/examples/validate-result.json)，不续租 |
| POST `/control/v2/fleet:sync` | `starry.fleet.sync` | 同一结构，由 HBBS 持久化后返回[确认](../../contracts/control/v2/examples/ack.json) |
| POST `/control/v2/allocations:simulate` | `starry.relay.simulate` | [试算请求](../../contracts/control/v2/examples/simulate.json)与[回包节选](../../contracts/control/v2/examples/preview-excerpt.json)，可附完整 `draft` |
| GET `/control/v2/fleet/decisions` | `starry.relay.read` | `limit` 默认 20、范围 1–100，可用 `decision_id` 过滤。返回本实例的 `items` |

样例中的时间、地址、版本和公钥仅用于结构演示。运行时需要本实例授权和真实节点清单，先把中心 UUID、成员身份、站点、规则引用替换为本副本数据，再将 `base_revision` 设为读回值，变更时递增 `revision`，用当前 Unix 毫秒填写 `sent_at`。总请求最多 1 MiB，紧凑策略最多 60,000 字节，成员最多 256，规则最多 128。租期 1–90 秒，时间不能超前超过 5 秒。确认丢失可重发完全相同的请求，返回原确认且不延长租期。续租应使用当前修订作基线、更新发送时间，同版不得变更策略、站点、权重或身份。过期和重启均需新租约及有效挑战。

处理[错误](../../contracts/control/v2/examples/problem.json)时以 `code`、HTTP 状态和 `errors[].path` 为准，文案可变化。400 先核对结构，401/403 检查证书、令牌与权限，404 区分旧端和已禁用功能，409 重读中心和快照，411/413 核对长度，422 按指针修正字段和库，429/503 有界退避。读和试算与 Fleet 同步权限各有独立限流窗口，同步和校验共用该权限预算。禁止把鉴权失败或超时当作 v1 发现成功。

## 策略、试算与分配

- 配对的发起方为 `controller`，被控方为 `target`。每侧设置 `native` 或 `wss`，独立传一个 IP 或一组事实。事实可包含 `continent/country/city_id/asn/org`，仅供管理试算。以 `expected_revision` 锁定 Fleet，以 `expected_config_generation` 锁定静态配置。核对 `mode`、`source`、方向、规则、组序号、代次、候选、排除原因、地理、健康和质量快照。试算与分配使用同一决策函数。试算不写配置、亲和、会话统计或业务历史。
- `providers` 将互不重叠的 ASN 集映射到自定义运营商 ID。城市按正整数 ID 匹配，同城关系还要求已知且同国。`org` 经 NFKC、空白折叠和小写归一化。库缺失、私有地址或查无结果仍为未知。站点标签来自中心的成员配置，不能用节点名称臆测。
- 按数组顺序匹配。每端 `include` 同字段可多选，不同字段同时满足。`exclude` 跳过当前规则。`relations` 可限定 `same_country`、`same_city`、`same_asn` 和 `same_provider`。`forward` 只测正向，`bidirectional` 可交换两组条件，保留实际的传输方向。`forbid` 在所有受管候选中生效。站点禁止项无法核实时排除，静态接管同样受限。
- 第一条命中的规则逐组寻找可用节点。`priority` 按显式顺序，`weighted` 按固定输入及权重稳定分配，事实试算缺少真实 IP 时给出 `affinity_unknown` 和权重分布。`quality` 只比较组内候选。首组合格即可结束。各组都为空时执行该规则的 `on_empty`，无规则命中使用 `default`。`stop` 终止，`auto` 自动选择受管节点，`static` 转静态，`auto_static` 先受管再静态。浏览器始终限于原有静态允许列表。
- 自动基线依次考虑共同城市、任一端国家或地区、任一端所在洲、全球。同层考虑站点 ASN 与运营商匹配、服务健康等。有条件的第三国可凭双侧质量胜出。排空、满额、租约、签名挑战、代次和传输检查优先。Mixed 要求同一节点两条路径合格。实际派发复核修订和候选，旧选择失效时拒绝旧派发，后续新请求按新状态选择。已建立会话没有热迁移。
- 官方 1.5.5 在后续中继请求中沿用初始地址。自动或质量组尚无可比较的双端样本时，HBBS 从实际发出选择起最多保留 10 秒首选，避免一次握手跨过健康探测后因时延排名改变而失败。重试不续期。窗口按中心、修订、配置、地理库、两端有序地址、传输和合格成员身份集合隔离。同一对公网地址后的并发连接可能共享这一短时排序。单进程内最多 4,096 项，超限淘汰最早一项。模拟不创建选择。
- 每次派发仍重算准入并核对首选，排空、失效、撤销、换代和传输变化不继承旧资格。显式优先级、加权、浏览器、静态以及已有可比较路径样本的策略沿用原规则。观察到 sticky 时需结合样本来源区分握手期间的保留与双侧实测质量策略。
- 真实分配另查 `offered`、`assigned` 和 `relaying` 记录。记录按中心过滤，内存最多 256 条、15 分钟，每次最多约 1 MB。关联首帧、输入、两向字节和结束时刻后才能判断业务结果。避免记录终端 IP、令牌、设备 ID、原始会话 ID 或消息内容。基础日志由部署方配置限量轮转，长期保留和计费需另验。

## 线路证据

HBBR 为已有真实双向配对取样，每侧至少 512 字节、总量至少 8192 字节、已持续至少 500 毫秒，超过 90 秒不再启动测量。原生端使用 Linux `TCP_INFO` 的平滑 RTT。它反映该 TCP 连接的对端；如有 TCP 终止代理，必须先验证拓扑，不能把代理 RTT 当成终端 RTT。WSS 端只在已确认的帧透传入口发一个携带 16 字节随机载荷的标准 Ping，匹配 Pong，包含代理转发、队列和客户端响应时间。无需修改官方客户端。控制帧和取样查询不计为被转发的业务字节。

| HBBR 环境 | 使用前提与结果 |
| --- | --- |
| 默认未配置 | 不信任外部声明的转发地址。无法关联的样本不入桶 |
| `STARRY_FLEET_WS_PROXY` | 逗号分隔的可信 TCP 直邻 IP，代理须覆盖 `X-Real-IP`。只认来源，可关联时标为 `proxy_only`，不会据此提升节点 |
| `STARRY_FLEET_WS_PASSTHROUGH` | 只填已验证能把 Ping、Pong 原样转发到官方客户端的直邻代理 IP。后端仅允许该代理访问。会代答控制帧、重写来源不可靠或无法验证时不得设置 |

HBBS 沿用签名健康检查，约每 10 秒在原生口进行有时限的观测读取，无需新公网端口。请求绑定中心、节点、代次、时间和随机数，响应签名覆盖请求与结果。按配对标识、规范化地址和传输生成短时摘要，与 HBBS 实际分配的两侧标签对应。只接受近期、身份一致且可核对的成对测量。只建立备用握手、仅一侧可用、错代和错传输都不能提供跨层优势。`client_probe` 为接口来源枚举，当前官方端的实际证据来自 `cohort` 与 `server_health`。

样本按中心、节点、代次、站点、运营商映射、终端国家、ASN、传输和库指纹隔离。同一配对落在同桶只记一次，最多 8192 桶，每桶保留最近 64 个值，滚动 15 分钟。返回样本数、最新时间、中位 RTT 和 p95。未测的丢包与抖动保留 null。两侧均至少 5 个样本，最近一次在 5 分钟内，且基线和挑战者可比，才允许成本比较。设两侧中位数为 a 和 b 毫秒，

`cost_x4 = 4 × (a + b) + |a − b|`

至少改善 60 个四分之一毫秒单位且改善比例至少 15% 才换路。亲和最多 120 秒，硬失效立即剔除。冷启动、低样本、过期、已知明显劣化或归因不足时按地区和服务健康回退。中心 RTT 不能证明跨国体验改善。

## 回退与重放

1. 只回退策略时，从上一份有效策略提取规则，按**当前**允许的代次和成员清单做交集，以新修订提交。撤销导致的空组允许返回 `group_empty`。清空全部受管准入要发送空成员快照并明确兜底行为。不得恢复过期的节点授权。丢失撤销记录时先停受管准入并对账。
2. 只回退直连时关闭 `STARRY_WEBRTC_SIGNAL` 并重建 HBBS，核对双向 WSS 和原生连接。需要回到旧协议时先停同步和受管新连接，等待租约失效，在隔离副本中恢复版本匹配的整套程序、证书、配置、身份和数据库。按当前撤销记录核对并重新挑战后再启用受管节点。不可直接用旧 v1 写入者覆盖已有 v2 文件。恢复旧软件前先确认保留授权的语义能被旧版本表达。
3. 核对[共享向量](../../overlay/src/fleet/v2/fleet-geo-v2.vectors.json) SHA-256 为 `2356df881003b905709a018fbe382e1f55ada4488ca4004fef9843d1fd638b8c`。在干净的上游源码与匹配的 hbb_common 中应用本仓库覆盖层，在生成目录运行 `cargo test --release --locked --offline --lib fleet::v2::vectors -- --nocapture`，先确认依赖已缓存。此测试调用实际匹配器，包括成本、方向和两种 Mixed。向量外层是测试输入，禁止整体提交同步接口。再运行完整测试及独立双中继、负载与原版端到端验收。
