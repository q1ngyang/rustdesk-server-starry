# Fleet 运维扩展 1

从 Starry 根目录重放只读查询。用 SERVICE_HEADER 指定仅服务账号可读的短期 Authorization 请求头文件。使用隔离中心的 mTLS、既有实例与读取授权，先核对中心和修订，旧 Agent 返回不支持时保留原路径。

```sh
python3 -m json.tool contracts/control/v2/examples/operations.json
for resource in operations/capabilities relays; do
  curl --fail-with-body --cacert "$CA" --cert "$CERT" --key "$KEY" --header "@$SERVICE_HEADER" "$AGENT/control/v2/fleet/$resource" || break
done
python3 -B scripts/test_fleet_node.py "$HBBR" --operations
```

GET /control/v2/fleet/operations/capabilities 需要 starry.control.read。relay_inventory 为 1 后 GET /control/v2/fleet/relays 需要 starry.relay.read。未改原 capabilities。仅同中心同修订、未过期且唯一的 node_id + generation 可与有效心跳关联。字段缺失为未知。静态行无成员标识。

每次启动先走原 POST /api/fleet/v1/report，基于同源 HTTPS，客户端声明 X-Starry-Fleet-Ops: 1。只有该次成功响应也带该头且通过身份和授权检查，下一次才用 POST /api/fleet/v2/report。v2 使用 Ed25519 对 ASCII starry-fleet/v2/report 后接单个 LF 与原始请求体签名，X-Starry-Signature 用标准 base64。沿用 65536 字节、±90 秒、同一持久严格递增计数器、同一公钥与代次，初次配对仅 v1。v2 请求为旧字段加顶层 operations，响应结构同 v1，持续返回协商头。缺头后下轮 v1，v2 404/405 下轮新计数 v1，403 关接入，超时、5xx、签名或解析错误不降级续租。不得将 v2 正文投递给旧解析器。

样例是字段片段。upgrade_check 与 upgrade 使用不同 UUID，命令仅 id/action/state/expires_at/version，预检不携带 URL、命令行、路径或限额。预检需要本地和中心的 drain、upgrade 双授权。回执保留顶层 receipt，扩展在 operations.receipt。成功预检的 valid_until 为 Unix 秒，最长 60 秒。逐台执行前重新预检，绑定目标、当前进程及本代。旧 v1 仍执行本地即时复核。先检查整批，再确认备用容量、严格路由、排空和零会话，逐台替换，确认新进程、新心跳、中心同步、恢复接入和业务实传。失败立即停止。中心编排由 Kessoku 承担。

## 安装方式和诊断

- `STARRY_FLEET_UPGRADE_BACKEND=external_image` 由部署方维护整个容器。仅在本地显式设置时标为外部更新，不能据此判断使用了哪种工具。示例用 `compose.yaml` 叠加 `external-image.yaml`。不勾选 upgrade，也不要挂载 approved。先暂停外部计划，检查备用线路，排空并核对新的零会话心跳，再在维护窗口运行一次限定标签的更新。成功配对后将 pair.code 清空并保留原文件和 data。只给独立更新工具 Docker 权限。更新失败由部署方按原摘要重建。
- `approved_worker` 使用 `compose.yaml` 叠加 `upgrades.yaml`。中心与本机同时允许 drain、upgrade。本机只读挂载 approved，目录及清单只允许 root 或当前用户所有，组和其他人不可写。清单 approved.json 是版本到小写 SHA-256 的映射，程序名为 hbbr-版本，必须可执行且 ELF 平台匹配。不要原地覆盖运行包。执行前再次校验目标和当前回退包，使用已校验的文件描述符启动。已安装版本通过管理进程自身的可执行文件回退。保留上一次成功的独立包及其清单记录。此模式的容器须排除在外部更新计划之外。
- 显式 `none` 禁用工作进程升级。未提供变量且本机原本允许 upgrade 的 Linux 部署继续使用本地清单。未选择管理进程时，直接运行的 hbbr 同时承担上报和工作职责。supervisor_version 表示上报程序版本。worker_version、process_id 只在实际在线时提供，取自工作进程。selected_release 为 installed 或已验证的包版本。可选 STARRY_FLEET_IMAGE_DIGEST 仅接受部署方提供的 sha256 加冒号及 64 位小写十六进制，标签、版本和工作进程摘要都不能替代它。更新后如不能同步此元数据，请省略。
- 接入与路径取自清单中的 HBBS 中心探测和有效资格，observed_at 为 UTC 探测时间。缺观测、过期或中心失联时不补零，重新拉取清单。工作进程读数来自签名心跳的 timestamp、sample.process_id、sequence。静态节点不合并心跳或按瞬时带宽估算账单。auth 仍属于 HBBS 连接认证。

## 回执与恢复

预检不会排空、重启或运行目标包，仅写命令去重、回执和心跳状态。INVALID_CHECK、INVALID_VERSION 表示输入不合规，ACTION_NOT_ALLOWED 表示方式或权限不符，INVALID_MANIFEST、UNAPPROVED_RELEASE、UNSAFE_PACKAGE、NOT_EXECUTABLE、WRONG_PLATFORM、PACKAGE_UNREADABLE、PACKAGE_MISSING、DIGEST_MISMATCH、ROLLBACK_UNAVAILABLE 要求本地修复。CHECK_REQUIRED 需要重新预检。DRAIN_REQUIRED、ACTIVE_SESSIONS 需等待真实排空。过期与重放不能重启工作进程。

WORKER_ROLLED_BACK 表示新进程未能报告预期版本或启动失败，先前程序已恢复。ROLLBACK_FAILED 需要人工处理。INTERRUPTED 表示命令已保留但结果未落盘，检查新的实际心跳。重建时不延续预检，先核对选中包和保留摘要，异常时保持排空，尝试上一包，再回到镜像内置程序。recovery 为 NONE 或最近故障码。只有新心跳、进程标识、版本、中心同步、接入和实际业务全部恢复，才能进入下一台。根据当前代次、命令 ID 和结果去重，重复发送不得作为新流量。保持原有撤销和身份校验。

## 外部镜像退出计量

Linux 上仅对显式设置 `STARRY_FLEET_UPGRADE_BACKEND=external_image`、未启用工作进程监管的受管 hbbr 生效。替换镜像前先排空，等待会话归零和中心确认，保留同一私有数据卷。使用正常停止信号，建议沿用示例中 30 秒的宽限期。直接替换仍会中断已有连接。

有流量的进程在转发运行时退出后，将旧进程标识、实际版本、身份、采样序号和累计收发量写入状态目录的 `closing.json`，按原签名 v1 心跳发送，网络等待最多三秒。末样本记录停机时的在线观测，会话数为零，临时标记排空。回复不授予租约，不执行命令，不写入本地排空意图。未获匹配确认时，新进程先用原样本、递增请求计数和新时间戳补报，再上报自身状态。每次启动仍须取得有效接入租约。

看到 `Fleet final sample pending` 时核对中心可达性、证书、时钟、卷权限和代次。恢复前不开放新连接。旧代次待发样本不能在重配后补签。不要跨节点复制或手工改写状态文件。旧镜像、强制终止、存储故障或回退至不支持补报的程序可能遗留缺口，只能按已有记录核算。可在隔离网络执行 `python3 -B scripts/test_fleet_node.py "$HBBR" --closing` 复测丢回执重启。
