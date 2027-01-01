# Starry 1.1.16-patch-v1.4.1 开发候选

[English](RELEASE-NOTES-patch-v1.4.1.md) · [机器契约](../../contracts/patch/v1/compatibility.json) · [本地结果](patch-v1.4.1-linux-amd64.json) · [复测步骤](../reference/PATCH-141-REPLAY.zh-CN.md)

**暂缓发布。** 基线为正式标签 `1.1.16-patch-v1.4.0` 的 `622e78431ed954ea1cc83174cd7132748861999d`。此处的二进制仅供 Linux amd64 隔离验证。未制作正式镜像。功能完整性、首次安装 A26、新增中继 A27、日常维护 A28 各自都有否决权。缺少异机与公网结果、Kessoku 接收和 S6 无协助试用证据。旧正式锁保持不变。

新建 Linux amd64 站点，若需要账户、管理后台、信令和中继，推荐 [StarryDesk S6](https://github.com/q1ngyang/starrydesk-s6)。部署前请确认 S6 已为目标版本提供正式镜像和配套编排。 独立部署见 [Docker](https://github.com/q1ngyang/rustdesk-server-starry/wiki/ZH-CN-Docker-Deployment) 和[原生安装](https://github.com/q1ngyang/rustdesk-server-starry/wiki/ZH-CN-Native-Deployment)。

## S01 官方桌面原生 UDP

复现时，同一测试中心桥接地址上的 TCP 21115 回映成功，UDP 21116 超时。固定上游实际生成的协议缺少三个字段。生成器现追加 `PunchHoleRequest.udp_port=7`、`PunchHole.udp_port=4`、`PunchHoleResponse.is_udp=9`，分别用 int32、int32、bool。

1. 官方 1.5.5 主控的 `test_udp_uat` 发送空请求。HBBS 只对精确的三个字节 `a2 01 00` 返回发件端口。端口观测只用于候选资格。探测和 UDP 应答共享每秒 4096 个、每 IP 96 个的预算，最多 2048 个来源桶和 8192 条短期映射。应答上限 1400 字节。
2. 发起打洞仍走原有 TCP 或 WebSocket 授权。仅原生 IPv4 双端、近期同出口探测与有效端口匹配、允许直连时附加 UDP 候选。禁直连、对称 NAT 策略、零或越界端口、缺字段、混合、可信双 WSS 和扩展选路保留相应原路径。UDP 不能发起 PunchHoleRequest。
3. 被控端 `handle_punch_hole` 从打洞套接字发送 PunchHoleSent。该端口可以不同于登记端口。服务器要求 6 秒内原始关联值、当前目标和登记端点代次、来源出口及接入状态一致。回程只消费一次已存在的发起 TCP 通道，携带真实 UDP 来源、服务器选择的中继及原有公钥签名。拒绝旧回复、错配和 UDP LocalAddr 回送。主控还须有本地 UDP 套接字并读到 is_udp。IP 和探测本身都不证明设备身份。
4. 客户端决定最终承载。分别核对客户端选路、套接字、流量、真实桌面和文件摘要。原版 1.5.5 在使用 `/r` 后可能保存该设备的强制中继偏好。重新比较自动选路时用干净测试配置。服务器不改客户端优先级。

临时回退可给 HBBS 设置 `STARRY_NATIVE_UDP=false` 后重建，停止新增探测应答和候选，保留登记。旧端无需更新。此开关不恢复向自报地址回送的行为。

## S02 诊断和边界

在需要的一侧进程设置 `STARRY_STAGE_DIAGNOSTICS=true` 并重建。默认关闭。通过原有受信 Agent 的 `GET /control/v1/status` 读取 stages。totals 为本进程事件数，recent 最多 128 条、30 秒，按进程内短期编号关联请求、代次、心跳年龄、路由资格、排队、发送和回答。锁忙可能跳过记录。没有记录不能证明没有流量。关闭后返回 null 或旧端缺字段。

HBBR 的 STARRY_RELAY_END 最多每 30 秒 128 条。first 是首先观察到结束的连接槽位，reason 区分 EOF、读写错误、空闲及策略，next 为释放配对。不能据此断言两台机器上 TCP FIN 的物理先后。新增阶段数据不输出地址、ID、密钥、配对码、SDP 或 ICE 候选。不要外发未经筛选的原始应用日志。

原生登记心跳、传统 UDP、TCP、双可信 WSS 的 WebRTC、实际 HBBR 转发分列。WebRTC 沿用 STARRY_WEBRTC_STATS，另核对两方向 offer、answer、ICE 与主控最终选择。隔离测试中即使已配对也可能最终走 WebRTC。短映射过期同时阻断对端 TCP 的一次拨号没有首帧，下一次有效心跳后观察到了 TCP 应答。保留该失败，不对公网 ICE 超时或历史混合断开归因。

### 双向 WebSocket 转发的修正和复测

冻结的 R4 来自 `0c4d2edc`。此前已补上大文件传送进度探测，并从接收空闲时间中扣除阻塞写入的等待。R4 仍可复现单向写满后反向消息停滞。开发提交 `0ee682a2` 让双 WebSocket 会话在等待可写时继续接收反向消息。每向最多保留一帧，刷新成功后才计入转发量。原生和混合路径当时仍在等待发送的循环内阻塞。现已对原生和混合配对使用同样的单帧上限，保留原生双端的字节流和混合配对的分帧格式。旧测试在恢复读取后才检查反向标记，现要求恢复前已收到。混合计量用例同时核对第 256 KiB 前的空 Ping、对应 Pong 和两个方向的精确负载字节。开启阶段诊断后，可在本机按同一 HBBR 进程和 generation 对照配对行与首个退出槽位。序号只在该进程内有效，勿导出含连接信息的原始配对行。采样缺失或配对不唯一时保留未知。

用真实 HBBR 和 `scripts/test_relay_backpressure.py` 复测两种配对顺序。在释放接收窗口前，反向消息就应到达。放开窗口后检查帧序、内容、双向后续消息与空闲清退。直接 WS 和经 Caddy 的可信 WSS 已在隔离环境复测。R4 的公网记录中，一台中继两轮双向文件均完成，另一台双向和单向均曾重拨。新提交仍需用官方 1.5.5 在两条线路分别核对原连接、重拨、接收端文件散列及计量。

纯 TCP 还需交换发起方向复验。出现过对端 SYN 先到、本机先发 RST 再主动发 SYN 的情况。另一次注册端口变化与切换测试桌面同时发生。保留端点代次与心跳检查，未确认映射自然过期。

## S05 安装、接入、维护

- A26 在原 mTLS 和服务 JWT 管理通道查询 capabilities 及 status，要求 `starry.control.read`。检查 readiness.hbbs、local_control、agent_control、static_native、static_wss 各项和时间。原 ready 字段保持原义。无静态节点时为 NO_STATIC_RELAY，路径失败或不可见时逐项检查。中心进程存活不证明公网可达。
- A27 轻量节点沿用单 HBBR 直接模式。可用 `STARRY_FLEET_BINDING_FILE` 传入 C03 无密约束，配对码仍单独用原文件交付。核验 HTTPS 来源、中心和节点 UUID、代次、完整地址、WSS 和能力集。本机授权仍由本机给出。错配、重复或未知能力、回包增加能力均不得放行。中断后保留原持久目录与同一身份，配对成功清空邀请。显式更换代次沿用原撤销重配流程。旧端继续手工登记，不能假定它能验证绑定文件。
- A28 可指定已有私有运行目录 `STARRY_FLEET_STATUS_DIR`，建议 tmpfs。节点原子写入权限 0600 的 status.json，默认不写，不新增服务或网络入口。时间为 Unix 秒。先看 observed_at、sampled_at、stale_after、lease_until。超过样本期限即按 STALE 处理。时间、会话或权限未知时保持未知。区分 PENDING_PAIR、PENDING_CENTER、REPORT_TIMEOUT、PAIR_REJECTED、BINDING_MISMATCH、FEATURE_MISMATCH、DRAINING、FULL、STOPPED、WORKER_UNAVAILABLE 和 READY_LOCAL。retryable 说明能否自动重试。主动停止需显式启动，忙时 ACTIVE_SESSIONS 先排空等待。center_eligible 始终为 null。
- 中心使用 `starry.relay.read` 查询 `GET /control/v1/relays`，按实例、完整主机及端口、eligible_for 和各路径原因核实。已过期、缺少中心观测或旧协议仅能给出笼统不可用时，不推断停机意图或实时会话。可分配仍须实际转发验证。

## S03 和 S04 计量

C01 为待联调协议。监管节点仅在本机 `STARRY_FLEET_FINAL_METER=1` 且有效普通 HTTPS 回应恰好一次返回 `X-Starry-Fleet-Final: 1` 时启用。与 Fleet Ops 独立。旧中心的普通 v1/v2 报文不增加字段，末次未确认。直接模式 external_image 保留原 closing.json 和普通成功响应语义，不能据此声称获得精确 ACK。

先排空再换工作进程。监管端关闭准入，检查活动数，读取旧进程期次、版本和双向累计，持久化 supervised-closing.json 后方可切换。退出时尽力发送。重启先补报，未确认时不让新流量越过旧样本。按 C01 用原 v1 签名域和新 counter 发送同一份样本。接收方应按中心、节点、代次、进程和样本序号去重，持久化后才回同一累计。错误确认、断网保留重试，403 或 409 冻结并检查撤销和冲突。旧副本不得覆盖新身份。最终回包不发租约、不执行命令。强杀时若尚无快照，缺口字节未知。

使用 external_image 管理工作进程时，空闲 HBBR 过去会因双向字节数均为零跳过退出上报。现在已确认激活的进程正常退出时也会尝试发送一次带签名的 v1 离线样本。只预留本次上报序号，不生成零流量结账单，不执行响应中的命令，不在重启后补发旧进程的离线状态。非空闲进程和监管模式继续按原规则结算。

接收端支持快速撤回时，中心可提前向 HBBS 同步。旧中心仍按原周期发布。突然断电、强制终止、中心不可用或未确认激活时仍须依靠有效期和实测状态。计划停机请先排空，等待分配器确认关闭并核对活动数。退出通知的回执不能证明分配器已经更新。可用 `python3 -B scripts/test_fleet_node.py /path/to/hbbr --withdraw` 复核正常退出、响应丢失和新进程再次上线。

C02 复用已认证的私有 WSS 遥测。HBBS 请求 `X-Starry-Static-Meter: 1`，仅静态 HBBR 将 static_meter 纳入原签名载荷。Agent 的 static_meter=1 表示可投影，实际值以每条中继为准。按实例 UUID、完整中继地址、进程期次与序号读累计。时间为 Unix 毫秒。rx 为转发循环读到的字节，tx 为成功写出的字节，分别求增量。不可把收发相加当单向流量或按快照反复累加。换期分段，拒绝同一期次倒退和重复序号。受管、旧端、过期或失败的 meter 缺失或为空。Kessoku 侧持久化、去重、历史和账期仍待验证。

## 静态中继与配置确认

配置验证、启动及重载都检查完整的 `relay_servers`。错误端口等格式问题会拒绝整份清单，失败时请修正提示位置并重新预览。合法但暂不可用的名称留在清单里。控制确认说明已配置的数量，接单资格取决于当前通道的实际状态。对照同一配置代次的运行清单，旧代缓存不能证明本次生效结果。

重载保留已有的原生可用状态。新增、之前离线或删除后重新加入的地址需先通过原生检查。WebSocket 和混合路径仍须满足各自的健康、容量和排空条件。

## 升级与回退

保持 config/v4。先停自动更新、逐台排空，核实无活动会话和未处理确认，停写并保存同一时点的配置、数据库、身份、证书、节点目录、批准清单和二进制摘要。先在隔离副本试验。独立镜像的替换由部署方负责。监管的 approved_worker 只切换本机批准的 hbbr 文件，检查实际版本、进程变化和镜像标识不变。不可用同一节点同时试验两种升级机制。

关闭新增诊断时去掉开关，移除状态输出时同时停用旧文件的读取。不要以移除登记绑定来解决权限冲突。撤下 C01 前先核对待确认，无法确认时停写、隔离保存并对账。旧程序不识别监管待确认文件。不得删除待确认、重置计数或把新目录直接交给旧程序。整组回退用原 1.4.0 程序和升级前同一时点备份还原至空目录，核对中心代次后再恢复流量。

### 受管中继在 WebRTC 应答前失去资格

RustDesk 1.5.5 的首次打洞分支直接消费 RelayResponse 地址。HBBS 对已经绑定到打洞请求的 WebRTC 应答做最终路由复核，若本地拒绝该地址，先按原规则撤销 ICE，再返回带固定原因的 PunchHoleResponse。不会返回地址、签名材料或 SDP。独立 RequestRelay 的拒绝与旧版空确认保持原样。对端提供的文本不能触发此转换。

在应用 overlay 后运行 `cargo test --locked --offline --test websocket_signal fleet_retired_address_rejection_precedes_wss_close`，覆盖已撤销、不可用、健康、旧确认和显式重新请求。历史空地址日志没有保留拒绝字段，仍不能仅依错误 115 判断该次原因。

## 满载时的第一笔新分配

两个受管 HBBR 刚被占满时，HBBS 仍可能读到上一轮可接单状态。对已确定需要中继的新选择，HBBS 会用现有受管状态接口再确认所选工作进程。会话和带宽上限由该进程的原生及 WSS 入口共享。收到明确的关闭答复后，HBBS 立即排除该进程，再按当前规则选择其他合格节点。策略允许静态兜底时可以选用本地 HBBR。旧的在途状态更新不能重新开启分配，恢复仍需一次新的周期确认。

这个检查不会预留会话。它最多检查首选和一个替代节点，合计等待预算 300 毫秒。并发检查会合并，受全局并发和单节点频率约束。超时、无有效答复或预算用尽时仍按既有有效状态判断，不续期，也不放宽工作进程的接单限制。检查之后才占满、同时抢最后一个名额、明确指定旧地址等情况仍可能需要重连。保留有余量的备用节点。普通原生直连、未强制中继的桌面 WebRTC 竞速和浏览器静态路径无需此次额外等待。

## Debian 打包中断

HBBS、HBBR、工具和控制代理的安装包现在先写到目标目录内的临时子目录。控制信息和数据都能完整读回后，才替换最终文件。写入失败时保留原来的完整包，首次构建失败也不会留下同名残包。若整机异常退出，请核对并清理该次构建的临时文件再重试。使用旧脚本生成的包，在安装或覆盖前请先核对发行摘要。

## 独立安装包的声明

Linux 压缩包包含四个程序、LICENSE 和 Starry-Cargo.txt。单独下载程序时，请同时保留这两份声明。镜像内的两份文件位于 /usr/share/doc/rustdesk-server-starry/。各 Debian 包的 copyright 同时包含许可证和依赖声明。即使精简系统过滤单独的 Starry-Cargo.txt，仍可从该文件读取两份文本。清单含锁文件中的可选工具与其他平台依赖。横线表示未找到文本。分发前仍需复核新来源、变更声明和对应源码。

自 2027-01-01 的本地修订起，公共库使用 [RustDesk 工作区固定版本](https://github.com/rustdesk/rustdesk/tree/4b066b1fbaa8d5d6f9b53cb1e5b25e484f229da1/libs/hbb_common)，连同根目录 LICENCE 一起导出。构建不再使用拆分后的 hbb_common 子模块或 default_net。HBBS 不再定期发送设备指纹来检查服务端新版本，维护者需自行关注更新。管理员通过 `--software-url` 配置的客户端下载地址保持有效。旧归档和旧测试结论只对应原提交。
